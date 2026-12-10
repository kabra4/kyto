"""Line coverage tracer writing per-worker shards."""

from __future__ import annotations

import fnmatch
import json
import os
import sys
import types
import weakref
from typing import Any, Dict, List, Optional, Sequence, Set

from kyto_worker.state import _WORKER_FILES


_COV_CACHE_MISS = object()
_ALWAYS_SKIP_DIRS = frozenset(("site-packages", "dist-packages", "htmlcov", ".kyto_cache"))


class _KytoCoverageTracer:
    """
    Fast, zero-dependency line coverage tracer writing per-worker shards.
    Uses PEP 669 `sys.monitoring` with global `PY_START` + per-code-object `LINE`
    events and per-site `DISABLE` on Python 3.12+ (avoiding all line callbacks and
    line instrumentation in stdlib, `site-packages`, and omitted directories),
    falling back cleanly to `sys.settrace` on Python 3.9-3.11.
    """

    def __init__(
        self,
        rootdir: str,
        source_roots: Sequence[str],
        omit_patterns: Sequence[str],
        shard_path: str,
        norecursedirs: Sequence[str] = (),
        include_patterns: Sequence[str] = (),
    ) -> None:
        self._dir_realpath_cache: Dict[str, str] = {}
        self.rootdir = self._realpath(rootdir)
        self.shard_path = shard_path
        self.omit_patterns = tuple(omit_patterns)
        # If any `include` pattern uses globset-only syntax (`{a,b}` or `[^...]`) that
        # `fnmatch` cannot evaluate, skip trace-time include filtering rather than risking
        # false-negative 0% coverage; Rust's `collect_target_py_files` still filters accurately.
        if any("{" in p or "[^" in p for p in include_patterns):
            self.include_patterns: Sequence[str] = ()
        else:
            self.include_patterns = tuple(include_patterns)

        self.source_files: Set[str] = set()
        self.source_dirs: List[str] = []
        for s in source_roots:
            real = self._realpath(s)
            if os.path.isfile(real):
                self.source_files.add(real)
            else:
                self.source_dirs.append(real if real.endswith(os.sep) else real + os.sep)
        # Longest prefix first so nested source roots beat ancestor roots for subdir exclusions.
        self.source_dirs.sort(key=len, reverse=True)

        skip_exact = set(_ALWAYS_SKIP_DIRS)
        skip_globs: List[str] = []
        for pat in norecursedirs:
            if any(ch in pat for ch in "*?["):
                skip_globs.append(pat)
            elif pat:
                skip_exact.add(pat)
        self._skip_dir_exact = frozenset(skip_exact)
        self._skip_dir_globs = tuple(skip_globs)

        self.executed: Dict[str, Set[int]] = {}
        self._tracked_sets: Dict[str, Optional[Set[int]]] = {}
        self._local_codes: weakref.WeakSet[types.CodeType] = weakref.WeakSet()
        self._tool_id: Optional[int] = None
        self._using_monitoring = False
        self._active = False
        self._dir_ready = False
        self._flushed_once = False
        self._flushed_total = -1

    def start(self) -> None:
        if self._active:
            return
        self._active = True
        tracked_sets = self._tracked_sets
        executed = self.executed
        resolve = self._resolve_tracked_path

        if hasattr(sys, "monitoring"):
            mon = sys.monitoring
            tid = None
            for cand in (mon.COVERAGE_ID, 2, 3, 4, 5):
                try:
                    mon.use_tool_id(cand, "kyto_cov")
                    tid = cand
                    break
                except ValueError:
                    continue
            if tid is not None:
                self._tool_id = tid
                self._using_monitoring = True
                disable = mon.DISABLE
                line_event = mon.events.LINE
                set_local_events = mon.set_local_events
                add_local_code = self._local_codes.add

                def _on_py_start(code: types.CodeType, offset: int) -> Any:
                    fn = code.co_filename
                    s = tracked_sets.get(fn, _COV_CACHE_MISS)
                    if s is _COV_CACHE_MISS:
                        canon = resolve(fn)
                        if canon is None:
                            tracked_sets[fn] = None
                            return disable
                        s = executed.setdefault(canon, set())
                        tracked_sets[fn] = s
                    if s is not None:
                        add_local_code(code)
                        set_local_events(tid, code, line_event)
                    return disable

                def _on_line(code: types.CodeType, lineno: int) -> Any:
                    s = tracked_sets.get(code.co_filename)
                    if s is not None:
                        s.add(lineno)
                    return disable

                mon.register_callback(tid, mon.events.PY_START, _on_py_start)
                mon.register_callback(tid, mon.events.LINE, _on_line)
                mon.set_events(tid, mon.events.PY_START)
                mon.restart_events()
                return

        # Python 3.9-3.11 fallback via sys.settrace
        def _local_trace(frame: types.FrameType, event: str, arg: Any) -> Any:
            if event == "line":
                s = tracked_sets.get(frame.f_code.co_filename)
                if s is not None:
                    s.add(frame.f_lineno)
            return _local_trace

        def _global_trace(frame: types.FrameType, event: str, arg: Any) -> Any:
            if event == "call":
                fn = frame.f_code.co_filename
                s = tracked_sets.get(fn, _COV_CACHE_MISS)
                if s is _COV_CACHE_MISS:
                    canon = resolve(fn)
                    if canon is None:
                        tracked_sets[fn] = None
                        return None
                    s = executed.setdefault(canon, set())
                    tracked_sets[fn] = s
                if s is not None:
                    s.add(frame.f_lineno)
                    return _local_trace
            return None

        sys.settrace(_global_trace)

    def flush(self, force: bool = False) -> None:
        if not self.shard_path:
            return
        try:
            entries = list(self.executed.items())
            total = sum(len(v) for _, v in entries)
            if not force and self._flushed_once and total == self._flushed_total:
                return
            payload = {"files": {k: sorted(list(v)) for k, v in entries}}
            tmp_path = f"{self.shard_path}.tmp"
            if not self._dir_ready:
                shard_dir = os.path.dirname(self.shard_path)
                if shard_dir:
                    os.makedirs(shard_dir, exist_ok=True)
                self._dir_ready = True
            with open(tmp_path, "w", encoding="utf-8") as fh:
                json.dump(payload, fh, separators=(",", ":"))
            os.replace(tmp_path, self.shard_path)
            self._flushed_once = True
            self._flushed_total = total
        except Exception:
            pass

    def stop(self) -> None:
        if not self._active:
            return
        self._active = False
        if self._using_monitoring and self._tool_id is not None:
            mon = sys.monitoring
            tid = self._tool_id
            try:
                mon.set_events(tid, 0)
                try:
                    codes = list(self._local_codes)
                except RuntimeError:
                    codes = []
                for code in codes:
                    try:
                        mon.set_local_events(tid, code, 0)
                    except Exception:
                        pass
                self._local_codes.clear()
            except Exception:
                pass
            finally:
                for ev in (mon.events.PY_START, mon.events.LINE):
                    try:
                        mon.register_callback(tid, ev, None)
                    except Exception:
                        pass
                try:
                    mon.free_tool_id(tid)
                except Exception:
                    pass
                try:
                    mon.restart_events()
                except Exception:
                    pass
                self._tool_id = None
                self._using_monitoring = False
        else:
            sys.settrace(None)
        self.flush(force=True)

    def _realpath(self, filename: str) -> str:
        if os.name == "nt":
            return _strip_win_verbatim(os.path.realpath(_strip_win_verbatim(filename)))
        dirname, basename = os.path.split(filename)
        if not dirname or not os.path.isabs(dirname) or basename in ("", ".", ".."):
            return os.path.realpath(filename)
        dir_real = self._dir_realpath_cache.get(dirname)
        if dir_real is None:
            dir_real = os.path.realpath(dirname)
            self._dir_realpath_cache[dirname] = dir_real
        cand = os.path.join(dir_real, basename)
        if os.path.islink(cand):
            return os.path.realpath(cand)
        return cand

    def _resolve_tracked_path(self, filename: str) -> Optional[str]:
        if not filename or filename[0] == "<":
            return None
        real = self._realpath(filename)
        if real in _WORKER_FILES:
            return None

        # Explicit single-file source roots match unconditionally (mirrors collect.rs).
        if real in self.source_files:
            return real

        matched_dir: Optional[str] = None
        for d in self.source_dirs:
            if real.startswith(d):
                matched_dir = d
                break
        if matched_dir is None:
            return None

        sub = real[len(matched_dir):]
        sep = os.sep
        if sep in sub:
            skip_exact = self._skip_dir_exact
            skip_globs = self._skip_dir_globs
            for part in sub.split(sep)[:-1]:
                if part in skip_exact:
                    return None
                if skip_globs:
                    for pat in skip_globs:
                        if fnmatch.fnmatchcase(part, pat):
                            return None

        if self.omit_patterns or self.include_patterns:
            try:
                rel = os.path.relpath(real, self.rootdir).replace("\\", "/")
            except ValueError:
                rel = real.replace("\\", "/")
            real_posix = real.replace("\\", "/")
            if self.omit_patterns:
                for pat in self.omit_patterns:
                    if _glob_match(rel, pat) or _glob_match(real_posix, pat):
                        return None
            if self.include_patterns:
                if not any(
                    _glob_match(rel, pat) or _glob_match(real_posix, pat)
                    for pat in self.include_patterns
                ):
                    return None
        return real


def _strip_win_verbatim(path: str) -> str:
    if os.name == "nt":
        if path.startswith("\\\\?\\UNC\\"):
            return "\\\\" + path[8:]
        if path.startswith("\\\\?\\"):
            return path[4:]
    return path


def _glob_match(path: str, pat: str) -> bool:
    if fnmatch.fnmatchcase(path, pat):
        return True
    idx = pat.find("**/")
    if idx != -1:
        # Either match zero directories (drop `**/`) or one-or-more (keep `*/`).
        prefix, rest = pat[:idx], pat[idx + 3 :]
        return _glob_match(path, prefix + rest) or _glob_match(path, prefix + "*/" + rest)
    return False
