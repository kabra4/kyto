"""Outcome exceptions (skip/fail/xfail/exit) and worker control exceptions."""

from __future__ import annotations

import sys


def _warning_cls(name: str, fallback: type) -> type:
    mod = sys.modules.get("pytest")
    if mod is None:
        try:
            import pytest as mod  # type: ignore
        except ImportError:
            mod = None
    if mod is not None:
        cand = getattr(mod, name, None)
        if isinstance(cand, type) and issubclass(cand, Warning):
            return cand
    return fallback


class _KytoOutcome(BaseException):
    def __init__(self, msg: str = "") -> None:
        super().__init__(msg)
        self.msg = msg


_MODULE_LEVEL_SKIP_ERROR = (
    "Using pytest.skip outside of a test will skip the entire module. "
    "If that's your intention, pass allow_module_level=True. "
    "If you want to skip a specific test or an entire class, "
    "use the @pytest.mark.skip or @pytest.mark.skipif decorators."
)


class _KytoSkipped(_KytoOutcome):
    def __init__(self, msg: str = "", allow_module_level: bool = False) -> None:
        super().__init__(msg)
        self.allow_module_level = bool(allow_module_level)


class _KytoFailed(_KytoOutcome):
    pass


class _KytoXFailed(_KytoOutcome):
    pass


class _KytoExit(_KytoOutcome):
    def __init__(self, msg: str = "", returncode: int | None = None) -> None:
        super().__init__(msg)
        self.returncode = returncode


class _KytoUsageError(Exception):
    pass


class _KytoFallbackRequired(Exception):
    pass
