"""`recwarn` fixture and `-W` / `filterwarnings` spec parsing."""

from __future__ import annotations

import importlib
import re
import sys
import warnings
from typing import List, Sequence, Tuple

from kyto_worker.outcomes import _KytoUsageError


class _RecWarn:
    def __init__(self) -> None:
        self._ctx = warnings.catch_warnings(record=True)
        self.list: List[warnings.WarningMessage] = self._ctx.__enter__()
        warnings.simplefilter("always")

    def __len__(self) -> int:
        return len(self.list)

    def __getitem__(self, idx: int) -> warnings.WarningMessage:
        return self.list[idx]

    def __iter__(self):
        return iter(self.list)

    def clear(self) -> None:
        self.list.clear()

    def pop(self, cls: type = Warning) -> warnings.WarningMessage:
        for i, w in enumerate(self.list):
            if issubclass(w.category, cls):
                return self.list.pop(i)
        raise AssertionError(f"{cls!r} not found in warning list")

    def finish(self) -> None:
        self._ctx.__exit__(None, None, None)


_WARNING_ACTIONS = ("default", "error", "ignore", "always", "module", "once")


def _resolve_warning_category(cat_name: str) -> type:
    if not cat_name:
        return Warning
    if "." not in cat_name:
        import builtins

        cand = getattr(builtins, cat_name, None)
        if cand is None:
            pt = sys.modules.get("pytest")
            if pt is None:
                try:
                    import pytest as pt  # type: ignore
                except ImportError:
                    pt = None
            if pt is not None:
                cand = getattr(pt, cat_name, None)
        if cand is None:
            raise _KytoUsageError(f"invalid warning category: {cat_name!r}")
    else:
        mod_name, attr = cat_name.rsplit(".", 1)
        try:
            mod = importlib.import_module(mod_name)
            cand = getattr(mod, attr)
        except Exception as exc:
            raise _KytoUsageError(f"invalid warning category {cat_name!r}: {exc}") from exc
    if not isinstance(cand, type) or not issubclass(cand, Warning):
        raise _KytoUsageError(f"invalid warning category: {cat_name!r} is not a Warning subclass")
    return cand


def _parse_warning_filter(arg: str) -> Tuple[str, str, type, str, int]:
    """Parse a pytest `filterwarnings` / `-W` filter specification into `(action, msg, cat, mod, lineno)`."""
    parts = arg.split(":")
    if len(parts) > 5:
        raise _KytoUsageError(f"too many fields in warning filter: {arg!r}")
    while len(parts) < 5:
        parts.append("")
    raw_action, raw_msg, raw_cat, raw_mod, raw_lineno = [p.strip() for p in parts]

    action_l = raw_action.lower()
    if action_l in _WARNING_ACTIONS:
        action = action_l
    else:
        matches = [a for a in _WARNING_ACTIONS if a.startswith(action_l) and action_l]
        if len(matches) == 1:
            action = matches[0]
        else:
            raise _KytoUsageError(f"invalid warning action {raw_action!r} in filter {arg!r}")

    if raw_msg:
        try:
            re.compile(raw_msg)
        except re.error as exc:
            raise _KytoUsageError(f"invalid regex in warning filter {arg!r}: {exc}") from exc

    category = _resolve_warning_category(raw_cat)

    module = raw_mod
    if module:
        if not module.endswith("$") and not module.endswith(r"\Z"):
            module = module + r"\Z"
        try:
            re.compile(module)
        except re.error as exc:
            raise _KytoUsageError(f"invalid module regex in warning filter {arg!r}: {exc}") from exc

    if raw_lineno:
        try:
            lineno = int(raw_lineno)
        except ValueError as exc:
            raise _KytoUsageError(f"invalid lineno {raw_lineno!r} in warning filter {arg!r}") from exc
        if lineno < 0:
            raise _KytoUsageError(f"lineno must be >= 0 in warning filter {arg!r}")
    else:
        lineno = 0

    return action, raw_msg, category, module, lineno


def _apply_parsed_warning_filters(filter_specs: Sequence[str]) -> None:
    for spec in filter_specs:
        s = spec.strip()
        if not s:
            continue
        action, msg, cat, mod, lineno = _parse_warning_filter(s)
        warnings.filterwarnings(action, message=msg, category=cat, module=mod, lineno=lineno)
