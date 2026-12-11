"""Mark normalization/extraction and parametrize id formatting."""

from __future__ import annotations

import enum
import hashlib
import inspect
import re
import sys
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


def _format_param_id(val: Any, argname: str, idx: int, config: Any = None) -> str:
    """Auto-generated id for one parametrize value, as pytest's `IdMaker._idval` builds it."""
    if isinstance(val, (str, bytes)):
        if len(val) > _LONG_STR_LIMIT:
            strategy = _long_str_strategy(config)
            if strategy == "short":
                return f"{argname}{idx}"
            if strategy == "sha256":
                return hashlib.sha256(val.encode("utf-8") if isinstance(val, str) else val).hexdigest()
            if strategy == "disallow":
                raise ValueError(
                    f"parametrize value for '{argname}' at index {idx} is too long for an auto-generated "
                    f"ID ({len(val)} characters). Use pytest.param(..., id=...) or parametrize(..., ids=...) "
                    "to set an explicit ID, or change parametrize_long_str_id_strategy."
                )
        return _escape_id(val, config)
    out = _id_from_value(val, config)
    return out if out is not None else f"{argname}{idx}"


def _format_explicit_id(val: Any, config: Any = None) -> str:
    """An id given by `ids=[...]`, `pytest.param(id=...)` or an `ids=` callable."""
    out = _id_from_value(val, config)
    return out if out is not None else str(val)


def _id_from_callable(ids_fn: Any, val: Any, argname: str, idx: int, config: Any = None) -> str:
    """`ids=callable`: its result when usable, else the value-based id (pytest `_idval`)."""
    out = ids_fn(val)
    if out is not None:
        out = _id_from_value(out, config)
        if out is not None:
            return out
    return _format_param_id(val, argname, idx, config)


def _make_unique_ids(ids: List[str]) -> List[str]:
    """Suffix duplicate ids as pytest's `make_unique_parameterset_ids` does: `a0`, `a1`, `7_0`, `7_1`."""
    if len(ids) == len(set(ids)):
        return ids
    counts: dict = {}
    for i in ids:
        counts[i] = counts.get(i, 0) + 1
    taken = set(ids)
    next_suffix: dict = {}
    out = list(ids)
    for index, i in enumerate(ids):
        if counts[i] <= 1:
            continue
        sep = "_" if i and i[-1].isdigit() else ""
        n = next_suffix.get(i, 0)
        new = f"{i}{sep}{n}"
        while new in taken:
            n += 1
            new = f"{i}{sep}{n}"
        out[index] = new
        next_suffix[i] = n + 1
    return out


_LONG_STR_LIMIT = 100
_NON_PRINTABLE = {i: f"\\x{i:02x}" for i in range(128) if i not in range(32, 127)}
_NON_PRINTABLE.update({ord("\t"): "\\t", ord("\r"): "\\r", ord("\n"): "\\n"})
_PYTEST_HAS_LONG_STR_IDS: Optional[bool] = None


def _ascii_escaped(val: Any) -> str:
    if isinstance(val, bytes):
        ret = val.decode("ascii", "backslashreplace")
    else:
        ret = val.encode("unicode_escape").decode("ascii")
    return ret.translate(_NON_PRINTABLE)


def _getini(config: Any, name: str) -> Any:
    if config is None:
        return None
    try:
        return config.getini(name)
    except Exception:
        return None


def _escape_id(val: Any, config: Any) -> str:
    off = _getini(config, "disable_test_id_escaping_and_forfeit_all_rights_to_community_support")
    if isinstance(off, str):
        off = off.strip().lower() in ("1", "true", "yes", "on")
    if off:
        return val if isinstance(val, str) else val.decode("utf-8", "backslashreplace")
    return _ascii_escaped(val)


def _id_from_value(val: Any, config: Any) -> Optional[str]:
    """pytest `IdMaker._idval_from_value`: an id for supported value types, else `None`."""
    if isinstance(val, (str, bytes)):
        return _escape_id(val, config)
    if val is None or isinstance(val, (float, int, bool, complex)):
        return str(val)
    if isinstance(val, re.Pattern):
        return _ascii_escaped(val.pattern)
    if isinstance(val, enum.Enum):
        return str(val)
    name = getattr(val, "__name__", None)
    if isinstance(name, str):
        return name
    return None


def _long_str_strategy(config: Any) -> str:
    """pytest 9.2 replaced strings over 100 chars with `<argname><idx>`; older pytest kept them."""
    configured = _getini(config, "parametrize_long_str_id_strategy")
    if isinstance(configured, str) and configured.strip():
        return configured.strip()
    return "short" if _pytest_has_long_str_ids() else "legacy"


def _pytest_has_long_str_ids() -> bool:
    global _PYTEST_HAS_LONG_STR_IDS
    if _PYTEST_HAS_LONG_STR_IDS is None:
        mod = sys.modules.get("pytest")
        ver = str(getattr(mod, "__version__", "") or "") if mod is not None else ""
        if not ver:
            try:
                from importlib.metadata import version

                ver = version("pytest")
            except Exception:
                ver = ""
        m = re.match(r"(\d+)\.(\d+)", ver)
        # No real pytest (the kyto shim) follows the newest pytest.
        _PYTEST_HAS_LONG_STR_IDS = m is None or (int(m.group(1)), int(m.group(2))) >= (9, 2)
    return _PYTEST_HAS_LONG_STR_IDS
