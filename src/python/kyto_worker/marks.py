"""Mark normalization/extraction and parametrize id formatting."""

from __future__ import annotations

from typing import Any, List, Optional

from kyto_worker.shim_types import _ShimMark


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
    return hasattr(x, "values") and hasattr(x, "marks") and hasattr(x, "id")


def _format_param_id(val: Any, argname: str, idx: int) -> str:
    if val is None or isinstance(val, (bool, int, float)):
        return str(val)
    if isinstance(val, str):
        return val
    if hasattr(val, "__name__") and isinstance(val.__name__, str):
        return val.__name__
    return f"{argname}{idx}"
