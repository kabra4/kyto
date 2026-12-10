"""Log level parsing, `caplog` fixture and live-log handler."""

from __future__ import annotations

import contextlib
import logging
from typing import TYPE_CHECKING, Any, Dict, List, Optional, Tuple

from kyto_worker.outcomes import _KytoUsageError
from kyto_worker.state import _DEFAULT_LOG_DATE_FORMAT, _DEFAULT_LOG_FORMAT

if TYPE_CHECKING:
    from kyto_worker.runner import _WorkerRunner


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
    mapping = {
        "CRITICAL": logging.CRITICAL,
        "FATAL": logging.FATAL,
        "ERROR": logging.ERROR,
        "WARN": logging.WARNING,
        "WARNING": logging.WARNING,
        "INFO": logging.INFO,
        "DEBUG": logging.DEBUG,
        "NOTSET": logging.NOTSET,
    }
    if upper in mapping:
        return mapping[upper]
    raise _KytoUsageError(f"invalid log level: {raw!r}")


_FORMATTER_CACHE: Dict[Tuple[str, str], logging.Formatter] = {}


def _get_cached_formatter(fmt: Optional[str], datefmt: Optional[str]) -> logging.Formatter:
    key = (fmt or _DEFAULT_LOG_FORMAT, datefmt or _DEFAULT_LOG_DATE_FORMAT)
    formatter = _FORMATTER_CACHE.get(key)
    if formatter is None:
        formatter = logging.Formatter(key[0], key[1])
        _FORMATTER_CACHE[key] = formatter
    return formatter


class _CapLogHandler(logging.Handler):
    def __init__(self, fmt: Optional[str] = None, datefmt: Optional[str] = None) -> None:
        super().__init__()
        self.records: List[logging.LogRecord] = []
        self.setFormatter(_get_cached_formatter(fmt, datefmt))

    def emit(self, record: logging.LogRecord) -> None:
        try:
            record.message = record.getMessage()
        except Exception:
            pass
        self.records.append(record)


class _LiveLogHandler(logging.Handler):
    """Streaming handler for `--log-cli-level` emitting `live_log` IPC events in real time."""

    def __init__(
        self,
        runner: "_WorkerRunner",
        level: int,
        fmt: Optional[str] = None,
        datefmt: Optional[str] = None,
    ) -> None:
        super().__init__(level=level)
        self._runner = runner
        self.setFormatter(
            logging.Formatter(fmt or _DEFAULT_LOG_FORMAT, datefmt or _DEFAULT_LOG_DATE_FORMAT)
        )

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


class _CapLog:
    def __init__(
        self,
        level: Optional[int] = None,
        fmt: Optional[str] = None,
        datefmt: Optional[str] = None,
    ) -> None:
        self.handler = _CapLogHandler(fmt=fmt, datefmt=datefmt)
        self._saved_levels: Dict[Optional[str], int] = {}
        self._root = logging.getLogger()
        if level is not None:
            self.handler.setLevel(level)
            self.set_level(level)
        self._root.addHandler(self.handler)

    @property
    def records(self) -> List[logging.LogRecord]:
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
        lg = logging.getLogger(logger)
        if logger not in self._saved_levels:
            self._saved_levels[logger] = lg.level
        lg.setLevel(level)

    @contextlib.contextmanager
    def at_level(self, level: Any, logger: Optional[str] = None):
        lg = logging.getLogger(logger)
        prev = lg.level
        lg.setLevel(level)
        try:
            yield
        finally:
            lg.setLevel(prev)

    def finish(self) -> None:
        self._root.removeHandler(self.handler)
        for name, lvl in self._saved_levels.items():
            logging.getLogger(name).setLevel(lvl)
        self._saved_levels.clear()
