"""Fallback `pytest` shim module install and outcome class discovery."""

from __future__ import annotations

import importlib
import importlib.util
import sys
import types
from typing import Any, Callable, Iterable, Optional

from kyto_worker.assert_runtime import _kyto_register_assert_rewrite
from kyto_worker.outcomes import _KytoExit, _KytoFailed, _KytoOutcome, _KytoSkipped, _KytoUsageError, _KytoXFailed


def _install_pytest_shim_if_needed() -> Optional[str]:
    existing = sys.modules.get("pytest")
    if existing is not None:
        existing.register_assert_rewrite = _kyto_register_assert_rewrite  # type: ignore[assignment]
        return getattr(existing, "__version__", "unknown")
    # If real pytest is installed, defer importing it until user code actually imports `pytest`
    # (`_RewrittenMetaFinder` wires `register_assert_rewrite` and outcome classes on import).
    try:
        if importlib.util.find_spec("pytest") is not None:
            return None
    except (ImportError, ValueError):
        pass

    from kyto_worker.monkeypatch import _KytoMonkeyPatch
    from kyto_worker.shim_types import (
        _ExitCode,
        _ShimApprox,
        _ShimMarkGenerator,
        _ShimParameterSet,
        _ShimRaisesContext,
        _ShimWarnsContext,
        _Stash,
        _StashKey,
    )

    mod = types.ModuleType("pytest")

    def fixture(
        fixture_function: Optional[Callable[..., Any]] = None,
        *,
        scope: Any = "function",
        params: Optional[Iterable[Any]] = None,
        autouse: bool = False,
        ids: Any = None,
        name: Optional[str] = None,
    ) -> Any:
        def _wrap(fn: Callable[..., Any]) -> Callable[..., Any]:
            fn._kyto_fixture = {  # type: ignore[attr-defined]
                "scope": scope,
                "params": list(params) if params is not None else None,
                "autouse": autouse,
                "ids": ids,
                "name": name or fn.__name__,
            }
            return fn

        if fixture_function is not None and callable(fixture_function):
            return _wrap(fixture_function)
        return _wrap

    def param(*values: Any, marks: Any = (), id: Optional[str] = None) -> _ShimParameterSet:
        if not isinstance(marks, (list, tuple)):
            marks = (marks,)
        return _ShimParameterSet(values=values, marks=tuple(marks), id=id)

    def raises(expected_exception: Any, *args: Any, match: Optional[str] = None, **kwargs: Any) -> Any:
        if args:
            fn = args[0]
            with _ShimRaisesContext(expected_exception, match=match) as excinfo:
                fn(*args[1:], **kwargs)
            return excinfo
        return _ShimRaisesContext(expected_exception, match=match)

    def warns(expected_warning: Any = Warning, *args: Any, match: Optional[str] = None, **kwargs: Any) -> Any:
        if args:
            fn = args[0]
            with _ShimWarnsContext(expected_warning, match=match):
                return fn(*args[1:], **kwargs)
        return _ShimWarnsContext(expected_warning, match=match)

    def approx(expected: Any, rel: Optional[float] = None, abs: Optional[float] = None, nan_ok: bool = False) -> _ShimApprox:
        return _ShimApprox(expected, rel=rel, abs=abs, nan_ok=nan_ok)

    def skip(reason: str = "", allow_module_level: bool = False) -> None:
        raise _KytoSkipped(reason, allow_module_level=allow_module_level)

    def fail(reason: str = "", pytrace: bool = True) -> None:
        raise _KytoFailed(reason)

    def xfail(reason: str = "") -> None:
        raise _KytoXFailed(reason)

    def exit_fn(reason: str = "", returncode: Optional[int] = None) -> None:
        raise _KytoExit(reason, returncode=returncode)

    def importorskip(modname: str, minversion: Optional[str] = None, reason: Optional[str] = None) -> Any:
        try:
            return importlib.import_module(modname)
        except ImportError:
            raise _KytoSkipped(reason or f"could not import {modname!r}", allow_module_level=True)

    def hookimpl(
        function: Optional[Callable[..., Any]] = None,
        *,
        hookwrapper: bool = False,
        optionalhook: bool = False,
        tryfirst: bool = False,
        trylast: bool = False,
        specname: Optional[str] = None,
        wrapper: bool = False,
    ) -> Any:
        def _mark(fn: Callable[..., Any]) -> Callable[..., Any]:
            fn.pytest_impl = {  # type: ignore[attr-defined]
                "wrapper": bool(wrapper),
                "hookwrapper": bool(hookwrapper),
                "optionalhook": bool(optionalhook),
                "tryfirst": bool(tryfirst),
                "trylast": bool(trylast),
                "specname": specname,
            }
            return fn

        if function is not None and callable(function):
            return _mark(function)
        return _mark

    def hookspec(
        function: Optional[Callable[..., Any]] = None,
        *,
        firstresult: bool = False,
        historic: bool = False,
        warn_on_impl: Any = None,
        warn_on_impl_args: Any = None,
    ) -> Any:
        if function is not None and callable(function):
            return function
        return lambda fn: fn

    class PytestWarning(UserWarning):
        pass

    class PytestCollectionWarning(PytestWarning):
        pass

    class PytestConfigWarning(PytestWarning):
        pass

    class PytestDeprecationWarning(PytestWarning, DeprecationWarning):
        pass

    mod.__version__ = "kyto-shim-0.5"  # type: ignore[attr-defined]
    mod.fixture = fixture  # type: ignore[attr-defined]
    mod.mark = _ShimMarkGenerator()  # type: ignore[attr-defined]
    mod.param = param  # type: ignore[attr-defined]
    mod.raises = raises  # type: ignore[attr-defined]
    mod.warns = warns  # type: ignore[attr-defined]
    mod.approx = approx  # type: ignore[attr-defined]
    mod.skip = skip  # type: ignore[attr-defined]
    mod.fail = fail  # type: ignore[attr-defined]
    mod.xfail = xfail  # type: ignore[attr-defined]
    mod.exit = exit_fn  # type: ignore[attr-defined]
    mod.importorskip = importorskip  # type: ignore[attr-defined]
    mod.MonkeyPatch = _KytoMonkeyPatch  # type: ignore[attr-defined]
    mod.hookimpl = hookimpl  # type: ignore[attr-defined]
    mod.hookspec = hookspec  # type: ignore[attr-defined]
    mod.UsageError = _KytoUsageError  # type: ignore[attr-defined]
    mod.Stash = _Stash  # type: ignore[attr-defined]
    mod.StashKey = _StashKey  # type: ignore[attr-defined]
    mod.ExitCode = _ExitCode  # type: ignore[attr-defined]
    mod.register_assert_rewrite = _kyto_register_assert_rewrite  # type: ignore[attr-defined]
    mod.PytestWarning = PytestWarning  # type: ignore[attr-defined]
    mod.PytestCollectionWarning = PytestCollectionWarning  # type: ignore[attr-defined]
    mod.PytestConfigWarning = PytestConfigWarning  # type: ignore[attr-defined]
    mod.PytestDeprecationWarning = PytestDeprecationWarning  # type: ignore[attr-defined]

    sys.modules["pytest"] = mod
    # Expose `_pytest.outcomes.OutcomeException` so `anyio`'s asyncio TestRunner works even without pytest installed.
    if "_pytest" not in sys.modules:
        priv_pkg = types.ModuleType("_pytest")
        priv_out = types.ModuleType("_pytest.outcomes")
        priv_out.OutcomeException = _KytoOutcome  # type: ignore[attr-defined]
        priv_out.Exit = _KytoExit  # type: ignore[attr-defined]
        priv_out.Skipped = _KytoSkipped  # type: ignore[attr-defined]
        priv_out.Failed = _KytoFailed  # type: ignore[attr-defined]
        priv_out.XFailed = _KytoXFailed  # type: ignore[attr-defined]
        priv_pkg.outcomes = priv_out  # type: ignore[attr-defined]
        sys.modules["_pytest"] = priv_pkg
        sys.modules["_pytest.outcomes"] = priv_out
    return None


# Collect all outcome exception classes from already-loaded real pytest / unittest and kyto shim.
def _get_outcome_classes():
    skipped = [_KytoSkipped]
    failed = [_KytoFailed]
    xfailed = [_KytoXFailed]
    exited = [_KytoExit]
    usage_errors = [_KytoUsageError]
    ut_mod = sys.modules.get("unittest")
    if ut_mod is not None:
        skip_test = getattr(ut_mod, "SkipTest", None)
        if skip_test is not None:
            skipped.append(skip_test)
    po = sys.modules.get("_pytest.outcomes")
    if po is not None:
        for attr, bucket in (
            ("Skipped", skipped),
            ("Failed", failed),
            ("XFailed", xfailed),
            ("Exit", exited),
        ):
            cls = getattr(po, attr, None)
            if cls is not None and cls not in bucket:
                bucket.append(cls)
    pce = sys.modules.get("_pytest.config.exceptions")
    if pce is not None:
        ue = getattr(pce, "UsageError", None)
        if ue is not None and ue not in usage_errors:
            usage_errors.append(ue)
    return tuple(skipped), tuple(failed), tuple(xfailed), tuple(exited), tuple(usage_errors)
