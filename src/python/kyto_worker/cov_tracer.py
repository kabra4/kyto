"""Line coverage tracer writing per-worker shards."""

from __future__ import annotations

import fnmatch
import json
import os
import sys
import types
from typing import Any, Dict, List, Optional, Sequence

from kyto_worker.state import _WORKER_FILES


_COV_CACHE_MISS = object()


class _KytoCoverageTracer:
    """
    Fast, zero-dependency line coverage tracer writing per-worker shards.
    Uses PEP 669 `sys.monitoring` with per-site `DISABLE` on Python 3.12+,
    falling back cleanly to `sys.settrace` on Python 3.9-3.11.
    """

    def __init__(
        self,
        rootdir: str,
        source_roots: Sequence[str],
        omit_patterns: Sequence[str],
        shard_path: str,
    ) -> None:
        self.rootdir = os.path.realpath(rootdir)
        self.shard_path = shard_path
        self.omit_patterns = list(omit_patterns)
        self.source_files: set = set()
        self.source_dirs: List[str] = []
        for s in source_roots:
            real = os.path.realpath(s)
            if os.path.isfile(real):
                self.source_files.add(real)
            else:
                self.source_dirs.append(real if real.endswith(os.sep) else real + os.sep)
        self.executed: Dict[str, set] = {}
        self._path_cache: Dict[str, Optional[str]] = {}
        self._tool_id: Optional[int] = None
        self._using_monitoring = False
        self._active = False

    def _resolve_tracked_path(self, filename: str) -> Optional[str]:
        if not filename or filename.startswith("<"):
            return None
        real = os.path.realpath(filename)
        if real in _WORKER_FILES:
            return None
        matched = real in self.source_files or any(real.startswith(d) for d in self.source_dirs)
        if not matched:
            return None
        if self.omit_patterns:
            try:
                rel = os.path.relpath(real, self.rootdir).replace("\\", "/")
            except ValueError:
                rel = real
            for pat in self.omit_patterns:
                if fnmatch.fnmatch(rel, pat) or fnmatch.fnmatch(real, pat):
                    return None
        return real

    def start(self) -> None:
        if self._active:
            return
        self._active = True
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
                path_cache = self._path_cache
                executed = self.executed
                resolve = self._resolve_tracked_path
                disable = mon.DISABLE

                def _on_line(code: types.CodeType, lineno: int) -> Any:
                    fn = code.co_filename
                    canon = path_cache.get(fn, _COV_CACHE_MISS)
                    if canon is _COV_CACHE_MISS:
                        canon = resolve(fn)
                        path_cache[fn] = canon  # type: ignore[assignment]
                    if canon is not None:
                        s = executed.get(canon)  # type: ignore[arg-type]
                        if s is None:
                            executed[canon] = {lineno}  # type: ignore[index]
                        else:
                            s.add(lineno)
                    return disable

                mon.register_callback(tid, mon.events.LINE, _on_line)
                mon.set_events(tid, mon.events.LINE)
                return

        # Python 3.9-3.11 fallback via sys.settrace
        path_cache = self._path_cache
        executed = self.executed
        resolve = self._resolve_tracked_path

        def _local_trace(frame: types.FrameType, event: str, arg: Any) -> Any:
            if event == "line":
                canon = path_cache.get(frame.f_code.co_filename)
                if canon is not None:
                    s = executed.get(canon)
                    if s is None:
                        executed[canon] = {frame.f_lineno}
                    else:
                        s.add(frame.f_lineno)
            return _local_trace

        def _global_trace(frame: types.FrameType, event: str, arg: Any) -> Any:
            if event == "call":
                fn = frame.f_code.co_filename
                canon = path_cache.get(fn, _COV_CACHE_MISS)
                if canon is _COV_CACHE_MISS:
                    canon = resolve(fn)
                    path_cache[fn] = canon  # type: ignore[assignment]
                if canon is not None:
                    s = executed.get(canon)  # type: ignore[arg-type]
                    if s is None:
                        executed[canon] = {frame.f_lineno}  # type: ignore[index]
                    else:
                        s.add(frame.f_lineno)
                    return _local_trace
            return None

        sys.settrace(_global_trace)

    def flush(self) -> None:
        if not self.shard_path:
            return
        payload = {"files": {k: sorted(v) for k, v in self.executed.items()}}
        tmp_path = f"{self.shard_path}.tmp"
        try:
            os.makedirs(os.path.dirname(self.shard_path), exist_ok=True)
            with open(tmp_path, "w", encoding="utf-8") as fh:
                json.dump(payload, fh, separators=(",", ":"))
            os.replace(tmp_path, self.shard_path)
        except Exception:
            pass

    def stop(self) -> None:
        if not self._active:
            return
        self._active = False
        if self._using_monitoring and self._tool_id is not None:
            mon = sys.monitoring
            try:
                mon.set_events(self._tool_id, 0)
                mon.register_callback(self._tool_id, mon.events.LINE, None)
                mon.free_tool_id(self._tool_id)
            except Exception:
                pass
            self._tool_id = None
            self._using_monitoring = False
        else:
            sys.settrace(None)
        self.flush()
