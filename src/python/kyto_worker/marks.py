"""Mark normalization/extraction and parametrize id formatting."""

from __future__ import annotations

import inspect
from typing import Any, Iterable, List, Optional

from kyto_worker.shim_types import _ShimMark, _ShimParameterSet

_MISSING = object()

# Markers known without config: pytest's own and those of plugins kyto implements.
# Keep in sync with `BUILTIN_MARKERS` in `src/run/mod.rs`.
_BUILTIN_MARKERS = frozenset(
    {
        "filterwarnings",
        "skip",
        "skipif",
        "xfail",
        "parametrize",
        "usefixtures",
        "tryfirst",
        "trylast",
        "timeout",
        "flaky",
        "no_cover",
        "asyncio",
        "anyio",
        "xdist_group",
        "fail_slow",
        "fail_slow_setup",
        "random_order",
    }
)


class Failed(Exception):
    """`--strict-markers`: a test uses a marker missing from the `markers` config option.
    Named like pytest's `Failed` so reports read the same."""

    pytrace = False


def _check_registered_marks(marks: Iterable[Any], config: Any) -> None:
    """Raise like pytest does under `--strict-markers` when a mark is not registered."""
    registered = None
    for m in marks:
        name = getattr(m, "name", None)
        if not name or name in _BUILTIN_MARKERS:
            continue
        if registered is None:
            registered = _registered_marker_names(config)
        if name not in registered:
            raise Failed(f"{name!r} not found in `markers` configuration option")


def _registered_marker_names(config: Any) -> set:
    try:
        lines = config.getini("markers") if config is not None else []
    except Exception:
        lines = []
    if isinstance(lines, str):
        lines = lines.splitlines()
    names = set()
    for line in lines or []:
        name = str(line).split(":", 1)[0].split("(", 1)[0].strip()
        if name:
            names.add(name)
    return names


def _normalize_mark(m: Any) -> Optional[Any]:
    # Unwrap MarkDecorator -> Mark
    if hasattr(m, "mark"):
        return m.mark
    if hasattr(m, "name") and hasattr(m, "args") and hasattr(m, "kwargs"):
        return m
    return None


def _extract_marks(obj: Any) -> List[Any]:
    try:
        raw = getattr(obj, "pytestmark", None)
    except Exception:
        return []
    out: List[Any] = []
    if raw is not None:
        if isinstance(raw, (list, tuple)):
            for m in raw:
                nm = _normalize_mark(m)
                if nm is not None:
                    out.append(nm)
        else:
            nm = _normalize_mark(raw)
            if nm is not None:
                out.append(nm)

    # Handle unittest decorators (`@unittest.skip`, `@unittest.skipIf`, `@unittest.expectedFailure`)
    if getattr(obj, "__unittest_skip__", False):
        reason = getattr(obj, "__unittest_skip_why__", "")
        out.append(_ShimMark("skip", (), {"reason": reason}))
    if getattr(obj, "__unittest_expecting_failure__", False):
        out.append(_ShimMark("xfail", (), {"reason": "unittest expectedFailure"}))
    return out


def _is_param_set(x: Any) -> bool:
    tx = type(x)
    if tx is _ShimParameterSet:
        return True
    if not issubclass(tx, tuple) or tx.__name__ != "ParameterSet":
        return False
    try:
        return (
            inspect.getattr_static(x, "values", _MISSING) is not _MISSING
            and inspect.getattr_static(x, "marks", _MISSING) is not _MISSING
            and inspect.getattr_static(x, "id", _MISSING) is not _MISSING
        )
    except Exception:
        return False


def _format_param_id(val: Any, argname: str, idx: int) -> str:
    if val is None or isinstance(val, (bool, int, float)):
        return str(val)
    if isinstance(val, str):
        return val
    if hasattr(val, "__name__") and isinstance(val.__name__, str):
        return val.__name__
    return f"{argname}{idx}"
