"""Text-only `TerminalReporter` for `pytest_terminal_summary` and `pytest_report_header` output.

kyto prints the terminal itself (in Rust), so hooks write into a buffer that is sent back.
"""

from __future__ import annotations

import io
from typing import Any, Dict, List, Optional

from kyto_worker.nodes import _TestReport

WIDTH = 80


class _TerminalWriter:
    def __init__(self, buf: io.StringIO) -> None:
        self._buf = buf
        self.fullwidth = WIDTH
        self.hasmarkup = False
        self.code_highlight = False

    @property
    def width_of_current_line(self) -> int:
        text = self._buf.getvalue()
        return len(text) - (text.rfind("\n") + 1)

    def write(self, msg: str, *, flush: bool = False, **markup: Any) -> None:
        self._buf.write(str(msg))

    def line(self, s: str = "", **markup: Any) -> None:
        self.write(s)
        self.write("\n")

    def sep(self, sepchar: str, title: Optional[str] = None, fullwidth: Optional[int] = None, **markup: Any) -> None:
        self.line(_sep_line(sepchar, title, fullwidth or self.fullwidth))

    def markup(self, text: str, **markup: Any) -> str:
        return text

    def flush(self) -> None:
        pass


class _TerminalReporter:
    """The subset of pytest's `TerminalReporter` that conftest summary hooks use."""

    def __init__(self, config: Any, stats: Optional[Dict[str, List[Any]]] = None) -> None:
        self.config = config
        self.stats: Dict[str, List[Any]] = stats or {}
        self._buf = io.StringIO()
        self._tw = _TerminalWriter(self._buf)
        try:
            self.verbosity = int(getattr(config.option, "verbose", 0) or 0)
        except Exception:
            self.verbosity = 0
        self.showheader = self.verbosity >= 0
        self.showfspath = self.verbosity >= 0
        self.showlongtestinfo = self.verbosity > 0
        self.reportchars = ""

    @property
    def writer(self) -> _TerminalWriter:
        return self._tw

    def getvalue(self) -> str:
        return self._buf.getvalue()

    def ensure_newline(self) -> None:
        if self._tw.width_of_current_line:
            self._tw.line()

    def write(self, content: str, *, flush: bool = False, **markup: Any) -> None:
        self._tw.write(content)

    def write_line(self, line: Any, **markup: Any) -> None:
        if not isinstance(line, str):
            line = str(line, errors="replace")
        self.ensure_newline()
        self._tw.line(line)

    def line(self, msg: str, **kw: Any) -> None:
        self._tw.line(msg)

    def rewrite(self, line: str, **markup: Any) -> None:
        self._tw.write("\r" + line)

    def write_sep(self, sep: str, title: Optional[str] = None, fullwidth: Optional[int] = None, **markup: Any) -> None:
        self.ensure_newline()
        self._tw.sep(sep, title, fullwidth)

    def section(self, title: str, sep: str = "=", **kw: Any) -> None:
        self._tw.sep(sep, title, **kw)

    def getreports(self, name: str) -> List[Any]:
        return list(self.stats.get(name, []))

    def summary_stats(self) -> None:
        pass


def build_stats(records: List[Dict[str, Any]]) -> Dict[str, List[Any]]:
    """`terminalreporter.stats` from kyto's final results (one report per test, as pytest keeps)."""
    stats: Dict[str, List[Any]] = {}
    for r in records:
        kind = r.get("outcome", "passed")
        when = r.get("phase") or "call"
        outcome = {"error": "failed", "xfailed": "skipped", "xpassed": "passed"}.get(kind, kind)
        rep = _TestReport(
            nodeid=r.get("nodeid", ""),
            location=(r.get("nodeid", "").split("::")[0], None, r.get("nodeid", "")),
            keywords={},
            outcome=outcome,
            longrepr=r.get("longrepr") or "",
            when=when,
            duration=float(r.get("duration_ms") or 0.0) / 1000.0,
            wasxfail=(r.get("reason") or "") if kind in ("xfailed", "xpassed") else None,
            message=r.get("message") or "",
            reason=r.get("reason"),
            sections=[tuple(s) for s in r.get("sections") or ()],
        )
        for key, value in r.get("report_extras") or ():
            rep.__dict__[key] = value
        stats.setdefault(kind, []).append(rep)
    return stats


def collapse_header_lines(results: List[Any]) -> List[str]:
    """pytest reverses `pytest_report_header` results (last registered first) and flattens lists."""
    lines: List[str] = []
    for res in reversed(results):
        if isinstance(res, str):
            lines.append(res)
        else:
            lines.extend(str(x) for x in res)
    return lines


def _sep_line(sepchar: str, title: Optional[str], fullwidth: int) -> str:
    # Same layout as pytest's `TerminalWriter.sep`.
    if title is not None:
        n = max((fullwidth - len(title) - 2) // (2 * len(sepchar)), 1)
        fill = sepchar * n
        line = f"{fill} {title} {fill}"
    else:
        line = sepchar * (fullwidth // len(sepchar))
    if len(line) + len(sepchar.rstrip()) <= fullwidth:
        line += sepchar.rstrip()
    return line
