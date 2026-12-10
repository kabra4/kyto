"""Built-in `pytest-fail-slow`: fail passed setup/call phases that ran longer than a limit."""

from __future__ import annotations

import os
import platform
import re
import sys
import traceback
from typing import Any, Optional, Tuple, Union

from kyto_worker.outcomes import _KytoUsageError

_Duration = Union[int, float]

_TIME_UNITS = {
    "hour": 3600.0,
    "min": 60.0,
    "sec": 1.0,
    "ms": 0.001,
    "us": 0.000001,
}

_DURATION_UNIT_RE = re.compile(
    r"""
    (?<=[\d\s.])
    (?:
        (?P<hour>h(ours?)?)
        |(?P<min>m(in(ute)?s?)?)
        |(?P<sec>s(ec(ond)?s?)?)
        |(?P<ms>m(illi)?s(ec(ond)?s?)?|milli)
        |(?P<us>(μ|u|micro)s(ec(ond)?s?)?|micro)
    )\s*$
""",
    flags=re.I | re.X,
)


class Failed(Exception):
    """`enabled=` condition errors; named like pytest's `Failed` so reports read the same."""

    pytrace = False


class UsageError(_KytoUsageError):
    """A malformed mark; named like pytest's `UsageError` so reports read the same."""

    pytrace = False


def parse_duration(s: Union[str, _Duration]) -> _Duration:
    """The plugin's `parse_duration`: a number, or a string with an optional unit suffix."""
    if isinstance(s, (int, float)):
        return s
    m = _DURATION_UNIT_RE.search(s)
    if m:
        (unit,) = [k for k, v in m.groupdict().items() if v is not None]
        mul = _TIME_UNITS[unit.lower()]
        s = s[: m.start()]
    else:
        mul = 1.0
    return float(s) * mul


def resolve_limits(
    item: Any, call_limit: Optional[float], setup_limit: Optional[float]
) -> Tuple[Optional[_Duration], Optional[_Duration]]:
    """`(setup, call)` limits for an item: its closest mark wins over the CLI option."""
    return (
        _item_limit(item, "fail_slow_setup", setup_limit),
        _item_limit(item, "fail_slow", call_limit),
    )


def apply_to_report(rep: Any, call: Any, limits: Optional[Tuple[Any, Any]]) -> None:
    """Turn a passed setup/call report that ran past its limit into a failure, as the plugin does."""
    if limits is None or rep.outcome != "passed":
        return
    if rep.when == "setup":
        timeout, what = limits[0], "Setup"
    elif rep.when == "call":
        timeout, what = limits[1], "Test"
    else:
        return
    if timeout is not None and call.duration > timeout:
        rep.outcome = "failed"
        rep.longrepr = (
            f"{what} passed but took too long to run: Duration {call.duration}s > {timeout}s"
        )
        rep._message = rep.longrepr
        rep._reason = None


def _item_limit(item: Any, mark_name: str, option_value: Optional[float]) -> Optional[_Duration]:
    m = item.get_closest_marker(mark_name)
    if m is None:
        return option_value
    try:
        (duration,) = m.args
    except ValueError:
        raise UsageError(
            f"@pytest.mark.{mark_name}() takes exactly one positional argument"
        )
    enabled = m.kwargs.get("enabled", True)
    if isinstance(enabled, str):
        enabled = _evaluate_enabled(item, mark_name, enabled)
    if not enabled:
        return None
    return parse_duration(duration)


def _evaluate_enabled(item: Any, mark_name: str, condition: str) -> bool:
    ctx = {"os": os, "sys": sys, "platform": platform, "config": getattr(item, "config", None)}
    fn = getattr(item, "function", None)
    if fn is not None and hasattr(fn, "__globals__"):
        ctx.update(fn.__globals__)
    try:
        code = compile(condition, f"<{mark_name} enabled>", "eval")
        return bool(eval(code, ctx))
    except SyntaxError as exc:
        msglines = [
            f"Error evaluating {mark_name!r} condition",
            "    " + condition,
            "    " + " " * (exc.offset or 0) + "^",
            "SyntaxError: invalid syntax",
        ]
        raise Failed("\n".join(msglines))
    except Exception as exc:
        msglines = [
            f"Error evaluating {mark_name!r} condition",
            "    " + condition,
            *traceback.format_exception_only(type(exc), exc),
        ]
        raise Failed("\n".join(msglines))
