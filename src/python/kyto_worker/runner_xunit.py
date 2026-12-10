"""xunit-style setup/teardown and `unittest.TestCase` support for the runner."""

from __future__ import annotations

import inspect
import sys
from typing import TYPE_CHECKING, Any, Callable, Dict, Optional, Tuple

from kyto_worker.fixtures import _ActiveFixtureEntry

if TYPE_CHECKING:
    from kyto_worker.nodes import _TestNode
    from kyto_worker.subtests import _Subtests


def _call_optional_arg_hook(fn: Callable[..., Any], arg: Any) -> Any:
    """Invoke an xunit hook passing `arg` iff it accepts a positional parameter."""
    try:
        pos_params = [
            p
            for p in inspect.signature(fn).parameters.values()
            if p.kind
            in (
                inspect.Parameter.POSITIONAL_ONLY,
                inspect.Parameter.POSITIONAL_OR_KEYWORD,
                inspect.Parameter.VAR_POSITIONAL,
            )
        ]
    except (ValueError, TypeError):
        pos_params = [1]  # type: ignore[list-item]
    if pos_params:
        return fn(arg)
    return fn()


def _call_class_xunit_hook(cls: type, attr_name: str) -> None:
    fn = getattr(cls, attr_name, None)
    if not callable(fn):
        return
    # Bound `@classmethod` already binds `cls` as `__self__`.
    if inspect.ismethod(fn) and getattr(fn, "__self__", None) is cls:
        fn()
        return
    _call_optional_arg_hook(fn, cls)


_UT_RESULT_CLS: Any = None


def _make_unittest_result() -> Any:
    global _UT_RESULT_CLS
    if _UT_RESULT_CLS is None:
        import unittest

        class _KytoUnittestResult(unittest.TestResult):
            """Bridges `unittest.TestCase.run` / `IsolatedAsyncioTestCase.run` into Kyto's outcome/traceback pipeline."""

            def __init__(self) -> None:
                super().__init__()
                self.first_error: Optional[Tuple[Any, Any, Any]] = None
                self.skip_reason: Optional[str] = None
                self.unexpected_success: bool = False

            def addError(self, test: Any, err: Any) -> None:
                if self.first_error is None:
                    self.first_error = err

            def addFailure(self, test: Any, err: Any) -> None:
                if self.first_error is None:
                    self.first_error = err

            def addSkip(self, test: Any, reason: str) -> None:
                if self.skip_reason is None:
                    self.skip_reason = reason

            def addExpectedFailure(self, test: Any, err: Any) -> None:
                if self.first_error is None:
                    self.first_error = err

            def addUnexpectedSuccess(self, test: Any) -> None:
                self.unexpected_success = True

        _UT_RESULT_CLS = _KytoUnittestResult
    return _UT_RESULT_CLS()


class _RunnerXunitMixin:
    def _has_active_entry(self, scope: str, scope_key: Any, fd_id: Any) -> bool:
        for e in self.scope_entries[scope].get(scope_key, []):
            if e.fd_id == fd_id:
                return True
        return False

    def _ensure_xunit_module_setup(self, node: _TestNode) -> None:
        mod_key = node.abs_path
        # Pytest xunit `setup_module` / `teardown_module`
        if not self._has_active_entry("module", mod_key, "__xunit_module__"):
            sm = getattr(node.module, "setup_module", None)
            tm = getattr(node.module, "teardown_module", None)
            if callable(sm) or callable(tm):
                if callable(sm):
                    _call_optional_arg_hook(sm, node.module)
                entry = _ActiveFixtureEntry("__xunit_module__", "setup_module", "module", mod_key, None, True)
                if callable(tm):
                    entry.finalizers.append(lambda f=tm, m=node.module: _call_optional_arg_hook(f, m))
                self.scope_entries["module"].setdefault(mod_key, []).append(entry)

        # Unittest module-level `setUpModule` / `tearDownModule`
        if node.is_unittest and not self._has_active_entry("module", mod_key, "__ut_module__"):
            sm_ut = getattr(node.module, "setUpModule", None)
            tm_ut = getattr(node.module, "tearDownModule", None)
            if callable(sm_ut) or callable(tm_ut):
                if callable(sm_ut):
                    sm_ut()
                entry = _ActiveFixtureEntry("__ut_module__", "setUpModule", "module", mod_key, None, True)
                if callable(tm_ut):
                    entry.finalizers.append(tm_ut)
                self.scope_entries["module"].setdefault(mod_key, []).append(entry)

    def _ensure_xunit_class_setup(self, node: _TestNode) -> None:
        cls = node.cls
        if cls is None:
            return
        cls_key = (node.abs_path, cls.__name__)
        if node.is_unittest:
            if not self._has_active_entry("class", cls_key, "__ut_class__"):
                try:
                    cls.setUpClass()
                except BaseException:
                    # Per stdlib unittest semantics, run class cleanups if setUpClass fails
                    if hasattr(cls, "doClassCleanups"):
                        cls.doClassCleanups()
                    raise
                entry = _ActiveFixtureEntry("__ut_class__", "setUpClass", "class", cls_key, None, True)

                def _ut_cls_teardown(c=cls) -> None:
                    try:
                        c.tearDownClass()
                    finally:
                        if hasattr(c, "doClassCleanups"):
                            c.doClassCleanups()

                entry.finalizers.append(_ut_cls_teardown)
                self.scope_entries["class"].setdefault(cls_key, []).append(entry)
        else:
            if not self._has_active_entry("class", cls_key, "__xunit_class__"):
                sc = getattr(cls, "setup_class", None)
                tc = getattr(cls, "teardown_class", None)
                if callable(sc) or callable(tc):
                    if callable(sc):
                        _call_class_xunit_hook(cls, "setup_class")
                    entry = _ActiveFixtureEntry("__xunit_class__", "setup_class", "class", cls_key, None, True)
                    if callable(tc):
                        entry.finalizers.append(lambda c=cls: _call_class_xunit_hook(c, "teardown_class"))
                    self.scope_entries["class"].setdefault(cls_key, []).append(entry)

    def _run_xunit_func_setup(self, node: _TestNode) -> None:
        if node.cls is not None:
            inst = node.get_class_instance()
            sm = getattr(inst, "setup_method", None)
            if callable(sm):
                _call_optional_arg_hook(sm, node.function)
            tm = getattr(inst, "teardown_method", None)
            if callable(tm):
                self.add_finalizer("function", node.nodeid, lambda t=tm, f=node.function: _call_optional_arg_hook(t, f))
        else:
            sf = getattr(node.module, "setup_function", None)
            if callable(sf):
                _call_optional_arg_hook(sf, node.function)
            tf = getattr(node.module, "teardown_function", None)
            if callable(tf):
                self.add_finalizer("function", node.nodeid, lambda t=tf, f=node.function: _call_optional_arg_hook(t, f))

    def _run_unittest_method(
        self,
        node: _TestNode,
        call_kwargs: Dict[str, Any],
        ut_class_setup_done: Dict[type, bool],
        subtests_obj: Optional[_Subtests] = None,
    ) -> None:
        import unittest

        cls = node.cls
        assert cls is not None
        method_name = node.originalname
        inst = node.get_class_instance()
        if subtests_obj is None:
            from kyto_worker.subtests import _Subtests

            subtests_obj = _Subtests(self, node)
            self._active_subtests = subtests_obj
        inst.subTest = subtests_obj.test  # type: ignore[method-assign]

        is_isolated_async = hasattr(unittest, "IsolatedAsyncioTestCase") and isinstance(
            inst, unittest.IsolatedAsyncioTestCase
        )

        # Plain unittest.TestCase with an `async def test_*` (non-IsolatedAsyncioTestCase):
        # keep native coroutine execution for backward compatibility.
        raw_method = getattr(inst, method_name)
        # Django test classes run async methods themselves (in `_setup_and_call`).
        is_django_cls = False
        if "django" in sys.modules:
            from kyto_worker.django_plugin import _is_django_test_class

            is_django_cls = _is_django_test_class(cls)
        if (
            not is_isolated_async
            and inspect.iscoroutinefunction(raw_method)
            and not is_django_cls
        ):
            inst.setUp()
            try:
                self._get_event_loop().run_until_complete(raw_method(**call_kwargs))
            finally:
                try:
                    inst.tearDown()
                finally:
                    inst.doCleanups()
            return

        # Support rare parametrized call_kwargs on unittest methods
        if call_kwargs:
            if inspect.iscoroutinefunction(raw_method):
                async def _bound_async_wrapper(orig=raw_method, kw=call_kwargs):
                    return await orig(**kw)

                setattr(inst, method_name, _bound_async_wrapper)
            else:
                def _bound_sync_wrapper(orig=raw_method, kw=call_kwargs):
                    return orig(**kw)

                setattr(inst, method_name, _bound_sync_wrapper)

        ut_res = _make_unittest_result()
        # `TestCase.__call__` (not `run`): Django's `SimpleTestCase.__call__` wraps the test in
        # `_pre_setup` / `_post_teardown` (per-test transactions, fixtures, settings).
        inst(ut_res)
        if ut_res.skip_reason is not None:
            raise unittest.SkipTest(ut_res.skip_reason)
        if ut_res.first_error is not None:
            _, exc_val, exc_tb = ut_res.first_error
            if exc_val is not None:
                raise exc_val.with_traceback(exc_tb)
