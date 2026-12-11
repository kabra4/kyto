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
# `--testmon` without contexts: a project function called this often in one test stops
# reporting until the next test (which then pays one `restart_events`).
_HOT_CALLS = 32
_ALWAYS_SKIP_DIRS = frozenset(("site-packages", "dist-packages", "htmlcov", ".kyto_cache"))


class _PathFilter:
    """Which source files a tracer measures: source roots, skipped dirs, include / omit globs."""

    def __init__(
        self,
        realpath: Any,
        rootdir: str,
        source_roots: Sequence[str],
        omit_patterns: Sequence[str] = (),
        norecursedirs: Sequence[str] = (),
        include_patterns: Sequence[str] = (),
    ) -> None:
        self._realpath = realpath
        self.rootdir = rootdir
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
            real = realpath(s)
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

    def matches(self, real: str) -> bool:
        # Explicit single-file source roots match unconditionally (mirrors collect.rs).
        if real in self.source_files:
            return True

        matched_dir: Optional[str] = None
        for d in self.source_dirs:
            if real.startswith(d):
                matched_dir = d
                break
        if matched_dir is None:
            return False

        sub = real[len(matched_dir):]
        sep = os.sep
        if sep in sub:
            skip_exact = self._skip_dir_exact
            skip_globs = self._skip_dir_globs
            for part in sub.split(sep)[:-1]:
                if part in skip_exact:
                    return False
                if skip_globs:
                    for pat in skip_globs:
                        if fnmatch.fnmatchcase(part, pat):
                            return False

        if self.omit_patterns or self.include_patterns:
            try:
                rel = os.path.relpath(real, self.rootdir).replace("\\", "/")
            except ValueError:
                rel = real.replace("\\", "/")
            real_posix = real.replace("\\", "/")
            if self.omit_patterns:
                for pat in self.omit_patterns:
                    if _glob_match(rel, pat) or _glob_match(real_posix, pat):
                        return False
            if self.include_patterns:
                if not any(
                    _glob_match(rel, pat) or _glob_match(real_posix, pat)
                    for pat in self.include_patterns
                ):
                    return False
        return True


class _KytoCoverageTracer:
    """
    Fast, zero-dependency line coverage tracer writing per-worker shards.
    Uses PEP 669 `sys.monitoring` with global `PY_START` + per-code-object `LINE`
    events and per-site `DISABLE` on Python 3.12+ (avoiding all line callbacks and
    line instrumentation in stdlib, `site-packages`, and omitted directories),
    falling back cleanly to `sys.settrace` on Python 3.9-3.11.

    Two per-test modes switch on `switch_context` at each test phase:
    - `contexts` (`--cov-context=test`): the lines each `nodeid|setup|run|teardown`
      context ran, appended to `<shard>.ctx.jsonl`.
    - `testmon_path` (`--testmon`): the first line of every code object each test
      ran in the project's own files, appended to that file. Rust maps them to blocks.
    Both re-arm `DISABLE`d events (`restart_events`) at every switch, so each context
    sees its lines and functions once.
    """

    def __init__(
        self,
        rootdir: str,
        source_roots: Sequence[str],
        omit_patterns: Sequence[str],
        shard_path: str,
        norecursedirs: Sequence[str] = (),
        include_patterns: Sequence[str] = (),
        contexts: bool = False,
        testmon_path: str = "",
        testmon_roots: Sequence[str] = (),
    ) -> None:
        self._dir_realpath_cache: Dict[str, str] = {}
        self.rootdir = self._realpath(rootdir)
        self.shard_path = shard_path
        # `shard_path` empty: no line coverage (testmon alone).
        self.cov_filter: Optional[_PathFilter] = (
            _PathFilter(
                self._realpath,
                self.rootdir,
                source_roots,
                omit_patterns,
                norecursedirs,
                include_patterns,
            )
            if shard_path
            else None
        )
        self.contexts = bool(contexts and shard_path)
        self.testmon_path = testmon_path
        self.tm_filter: Optional[_PathFilter] = (
            _PathFilter(self._realpath, self.rootdir, testmon_roots or [self.rootdir], (), norecursedirs)
            if testmon_path
            else None
        )
        self._per_context = self.contexts or self.tm_filter is not None

        self.executed: Dict[str, Set[int]] = {}
        self._tracked_sets: Dict[str, Optional[Set[int]]] = {}
        # Per-context mode: filename -> (line set or None, canonical path, testmon-tracked) or None.
        self._entries: Dict[str, Any] = {}
        self._ctx_label: Optional[str] = None
        self._ctx_lines: Dict[str, Set[int]] = {}
        self._tm_nodeid: Optional[str] = None
        self._tm_codes: Dict[str, Set[int]] = {}
        self._pending_ctx: List[str] = []
        self._pending_tm: List[str] = []
        # Calls per project code object in the current test, and whether a hot one was
        # disabled (testmon without contexts: no `restart_events` per test otherwise).
        self._seen: Dict[types.CodeType, int] = {}
        self._need_restart: List[bool] = [False]
        self._local_codes: weakref.WeakSet[types.CodeType] = weakref.WeakSet()
        self._instrumented: Set[types.CodeType] = set()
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
        if self._per_context:
            self._start_per_context()
            return
        tracked_sets = self._tracked_sets
        executed = self.executed
        resolve = self._resolve_tracked_path

        tid = self._claim_tool_id()
        if tid is not None:
            mon = sys.monitoring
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

    def _start_per_context(self) -> None:
        entries = self._entries
        make_entry = self._make_entry
        ctx_lines = self._ctx_lines
        tm_codes = self._tm_codes
        contexts = self.contexts

        tid = self._claim_tool_id()
        if tid is not None:
            mon = sys.monitoring
            disable = mon.DISABLE
            line_event = mon.events.LINE
            set_local_events = mon.set_local_events
            instrumented = self._instrumented
            seen = self._seen
            need_restart = self._need_restart
            hot = _HOT_CALLS

            def _on_py_start(code: types.CodeType, offset: int) -> Any:
                # With contexts every switch restarts events, so everything disables at once.
                # Without, project code keeps reporting (a restart per test would cost more)
                # until it gets hot within one test.
                n = seen.get(code)
                if n is not None:
                    if n >= hot:
                        need_restart[0] = True
                        return disable
                    seen[code] = n + 1
                    return None
                fn = code.co_filename
                e = entries.get(fn, _COV_CACHE_MISS)
                if e is _COV_CACHE_MISS:
                    e = entries[fn] = make_entry(fn)
                if e is None:
                    return disable
                if e[0] is not None and code not in instrumented:
                    instrumented.add(code)
                    set_local_events(tid, code, line_event)
                if not e[2]:
                    return disable
                s = tm_codes.get(e[1])
                if s is None:
                    tm_codes[e[1]] = {code.co_firstlineno}
                else:
                    s.add(code.co_firstlineno)
                if contexts:
                    return disable
                seen[code] = 1
                return None

            def _on_line(code: types.CodeType, lineno: int) -> Any:
                e = entries.get(code.co_filename)
                if e is not None and e[0] is not None:
                    e[0].add(lineno)
                    if contexts:
                        s = ctx_lines.get(e[1])
                        if s is None:
                            ctx_lines[e[1]] = {lineno}
                        else:
                            s.add(lineno)
                return disable

            mon.register_callback(tid, mon.events.PY_START, _on_py_start)
            mon.register_callback(tid, mon.events.LINE, _on_line)
            mon.set_events(tid, mon.events.PY_START)
            mon.restart_events()
            return

        # Python 3.9-3.11 fallback via sys.settrace (no DISABLE: every event fires).
        def _local_trace(frame: types.FrameType, event: str, arg: Any) -> Any:
            if event == "line":
                e = entries.get(frame.f_code.co_filename)
                if e is not None:
                    lineno = frame.f_lineno
                    e[0].add(lineno)
                    if contexts:
                        s = ctx_lines.get(e[1])
                        if s is None:
                            ctx_lines[e[1]] = {lineno}
                        else:
                            s.add(lineno)
            return _local_trace

        def _global_trace(frame: types.FrameType, event: str, arg: Any) -> Any:
            if event == "call":
                code = frame.f_code
                fn = code.co_filename
                e = entries.get(fn, _COV_CACHE_MISS)
                if e is _COV_CACHE_MISS:
                    e = entries[fn] = make_entry(fn)
                if e is None:
                    return None
                if e[2]:
                    s = tm_codes.get(e[1])
                    if s is None:
                        tm_codes[e[1]] = {code.co_firstlineno}
                    else:
                        s.add(code.co_firstlineno)
                if e[0] is not None:
                    _local_trace(frame, "line", None)
                    return _local_trace
            return None

        sys.settrace(_global_trace)

    def switch_context(self, nodeid: Optional[str], phase: Optional[str] = None) -> None:
        """Start the context of `nodeid`'s `phase` (`setup` / `call` / `teardown`); `None`
        ends the test: what runs next (imports, module teardown) belongs to no test."""
        if not self._per_context:
            return
        changed = False
        if self.contexts:
            self._close_cov_context()
            if nodeid is None:
                self._ctx_label = ""
            else:
                self._ctx_label = f"{nodeid}|{'run' if phase == 'call' else phase}"
            changed = True
        if self.tm_filter is not None and nodeid != self._tm_nodeid:
            self._close_tm_context()
            self._tm_nodeid = nodeid
            changed = True
        if changed and self._using_monitoring:
            self._seen.clear()
            if self.contexts or self._need_restart[0]:
                self._need_restart[0] = False
                try:
                    sys.monitoring.restart_events()
                except Exception:
                    pass

    def _close_cov_context(self) -> None:
        lines = self._ctx_lines
        if lines:
            label = self._ctx_label if self._ctx_label is not None else ""
            self._pending_ctx.append(
                json.dumps(
                    {"c": label, "f": {k: sorted(v) for k, v in lines.items()}},
                    separators=(",", ":"),
                )
            )
            lines.clear()

    def _close_tm_context(self) -> None:
        codes = self._tm_codes
        nodeid = self._tm_nodeid
        if nodeid is not None:
            self._pending_tm.append(
                json.dumps(
                    {"t": nodeid, "f": {k: sorted(v) for k, v in codes.items()}},
                    separators=(",", ":"),
                )
            )
        # Code run outside any test (collection, module teardown) is nobody's dependency.
        codes.clear()

    def _make_entry(self, filename: str) -> Any:
        if not filename or filename[0] == "<":
            return None
        real = self._realpath(filename)
        if real in _WORKER_FILES:
            return None
        lines: Optional[Set[int]] = None
        if self.cov_filter is not None and self.cov_filter.matches(real):
            lines = self.executed.setdefault(real, set())
        tm = self.tm_filter is not None and self.tm_filter.matches(real)
        if lines is None and not tm:
            return None
        return (lines, real, tm)

    def _claim_tool_id(self) -> Optional[int]:
        if not hasattr(sys, "monitoring"):
            return None
        mon = sys.monitoring
        for cand in (mon.COVERAGE_ID, 2, 3, 4, 5):
            try:
                mon.use_tool_id(cand, "kyto_cov")
            except ValueError:
                continue
            self._tool_id = cand
            self._using_monitoring = True
            return cand
        return None

    def flush(self, force: bool = False) -> None:
        self._flush_pending()
        if not self.shard_path:
            return
        try:
            entries = list(self.executed.items())
            total = sum(len(v) for _, v in entries)
            if not force and self._flushed_once and total == self._flushed_total:
                return
            payload = {"files": {k: sorted(list(v)) for k, v in entries}}
            tmp_path = f"{self.shard_path}.tmp"
            self._ensure_dir(self.shard_path)
            with open(tmp_path, "w", encoding="utf-8") as fh:
                json.dump(payload, fh, separators=(",", ":"))
            os.replace(tmp_path, self.shard_path)
            self._flushed_once = True
            self._flushed_total = total
        except Exception:
            pass

    def _flush_pending(self) -> None:
        for pending, path in (
            (self._pending_ctx, f"{self.shard_path}.ctx.jsonl" if self.contexts else ""),
            (self._pending_tm, self.testmon_path),
        ):
            if not pending or not path:
                continue
            try:
                self._ensure_dir(path)
                with open(path, "a", encoding="utf-8") as fh:
                    fh.write("\n".join(pending))
                    fh.write("\n")
            except Exception:
                pass
            pending.clear()

    def _ensure_dir(self, path: str) -> None:
        if self._dir_ready:
            return
        shard_dir = os.path.dirname(path)
        if shard_dir:
            os.makedirs(shard_dir, exist_ok=True)
        self._dir_ready = True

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
                    codes = list(self._local_codes) + list(self._instrumented)
                except RuntimeError:
                    codes = list(self._instrumented)
                for code in codes:
                    try:
                        mon.set_local_events(tid, code, 0)
                    except Exception:
                        pass
                self._local_codes.clear()
                self._instrumented.clear()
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
        if self._per_context:
            if self.contexts:
                self._close_cov_context()
            if self.tm_filter is not None:
                self._close_tm_context()
                self._tm_nodeid = None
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
        if not filename or filename[0] == "<" or self.cov_filter is None:
            return None
        real = self._realpath(filename)
        if real in _WORKER_FILES:
            return None
        return real if self.cov_filter.matches(real) else None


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
