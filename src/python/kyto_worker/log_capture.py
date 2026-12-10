"""Log level parsing, `caplog` fixture and live-log handler."""

from __future__ import annotations

import contextlib
from typing import TYPE_CHECKING, Any, Dict, List, Optional, Tuple

from kyto_worker.outcomes import _KytoUsageError
from kyto_worker.state import _DEFAULT_LOG_DATE_FORMAT, _DEFAULT_LOG_FORMAT

if TYPE_CHECKING:
    import logging
    from kyto_worker.runner import _WorkerRunner


_LOG_LEVEL_MAP: Dict[str, int] = {
    "CRITICAL": 50,
    "FATAL": 50,
    "ERROR": 40,
    "WARN": 30,
    "WARNING": 30,
    "INFO": 20,
    "DEBUG": 10,
    "NOTSET": 0,
}


def _parse_log_level(raw: Optional[str]) -> Optional[int]:
    if raw is None:
        return None
    s = str(raw).strip()
    if not s:
        return None
    try:
        return int(s)
    except ValueError:
        pass
    upper = s.upper()
    if upper in _LOG_LEVEL_MAP:
        return _LOG_LEVEL_MAP[upper]
    raise _KytoUsageError(f"invalid log level: {raw!r}")


_FORMATTER_CACHE: Dict[Tuple[str, str], Any] = {}


def _get_cached_formatter(fmt: Optional[str], datefmt: Optional[str]) -> Any:
    import logging

    key = (fmt or _DEFAULT_LOG_FORMAT, datefmt or _DEFAULT_LOG_DATE_FORMAT)
    formatter = _FORMATTER_CACHE.get(key)
    if formatter is None:
        formatter = logging.Formatter(key[0], key[1])
        _FORMATTER_CACHE[key] = formatter
    return formatter


def _make_caplog_handler(fmt: Optional[str] = None, datefmt: Optional[str] = None) -> Any:
    import logging

    class _CapLogHandler(logging.Handler):
        def __init__(self, f: Optional[str] = None, df: Optional[str] = None) -> None:
            super().__init__()
            self.records: List[logging.LogRecord] = []
            self.setFormatter(_get_cached_formatter(f, df))

        def emit(self, record: logging.LogRecord) -> None:
            try:
                record.message = record.getMessage()
            except Exception:
                pass
            self.records.append(record)

    return _CapLogHandler(fmt, datefmt)


def _make_live_log_handler(
    runner: "_WorkerRunner",
    level: int,
    fmt: Optional[str] = None,
    datefmt: Optional[str] = None,
) -> Any:
    import logging

    class _LiveLogHandler(logging.Handler):
        """Streaming handler for `--log-cli-level` emitting `live_log` IPC events in real time."""

        def __init__(self) -> None:
            super().__init__(level=level)
            self._runner = runner
            self.setFormatter(_get_cached_formatter(fmt, datefmt))

        def emit(self, record: logging.LogRecord) -> None:
            try:
                line = self.format(record)
                self._runner.send(
                    {
                        "event": "live_log",
                        "nodeid": self._runner._current_log_nodeid,
                        "phase": self._runner._current_log_phase,
                        "line": line,
                    }
                )
            except Exception:
                pass

    return _LiveLogHandler()


class _CapLog:
    __slots__ = ("handler", "_saved_levels", "_root", "_attached", "_default_level", "_default_formatter")

    def __init__(
        self,
        level: Optional[int] = None,
        fmt: Optional[str] = None,
        datefmt: Optional[str] = None,
        attach: bool = True,
    ) -> None:
        import logging

        self.handler = _make_caplog_handler(fmt=fmt, datefmt=datefmt)
        self._default_formatter = self.handler.formatter
        self._saved_levels: Dict[Optional[str], int] = {}
        self._root = logging.getLogger()
        self._attached = False
        self._default_level = level
        if level is not None:
            self.handler.setLevel(level)
            self.set_level(level)
        if attach:
            self.attach()

    def attach(self) -> None:
        if self.handler not in self._root.handlers:
            self._root.addHandler(self.handler)
        self._attached = True

    def detach(self) -> None:
        if self._attached or self.handler in self._root.handlers:
            self._root.removeHandler(self.handler)
            self._attached = False
        self._restore_levels()

    def reset_for_test(self, level: Optional[int] = None) -> None:
        if self.handler.records:
            self.handler.records.clear()
        if self.handler.filters:
            self.handler.filters.clear()
        if self.handler.formatter is not self._default_formatter:
            self.handler.setFormatter(self._default_formatter)
        if self._saved_levels:
            self._restore_levels()
        target_level = level if level is not None else 0
        if self.handler.level != target_level:
            self.handler.level = target_level
        if level is not None:
            self.set_level(level)
        if self.handler not in self._root.handlers:
            self._root.addHandler(self.handler)
            self._attached = True

    def drain_and_reset(self) -> str:
        if self.handler.records:
            text = "\n".join(self.handler.format(r) for r in self.handler.records)
            self.handler.records.clear()
        else:
            text = ""
        if self.handler.filters:
            self.handler.filters.clear()
        if self.handler.formatter is not self._default_formatter:
            self.handler.setFormatter(self._default_formatter)
        if self._saved_levels:
            self._restore_levels()
        return text

    def _restore_levels(self) -> None:
        if not self._saved_levels:
            return
        import logging

        for name, lvl in self._saved_levels.items():
            logging.getLogger(name).setLevel(lvl)
        self._saved_levels.clear()

    @property
    def records(self) -> List[Any]:
        return self.handler.records

    @property
    def record_tuples(self) -> List[Tuple[str, int, str]]:
        return [(r.name, r.levelno, r.getMessage()) for r in self.records]

    @property
    def messages(self) -> List[str]:
        return [r.getMessage() for r in self.records]

    @property
    def text(self) -> str:
        if not self.handler.records:
            return ""
        return "\n".join(self.handler.format(r) for r in self.handler.records)

    def clear(self) -> None:
        self.handler.records.clear()

    def set_level(self, level: Any, logger: Optional[str] = None) -> None:
        import logging

        lg = logging.getLogger(logger)
        if logger not in self._saved_levels:
            self._saved_levels[logger] = lg.level
        lg.setLevel(level)

    @contextlib.contextmanager
    def at_level(self, level: Any, logger: Optional[str] = None):
        import logging

        lg = logging.getLogger(logger)
        prev = lg.level
        lg.setLevel(level)
        try:
            yield
        finally:
            lg.setLevel(prev)

    def finish(self) -> None:
        self.detach()
