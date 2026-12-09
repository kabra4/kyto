"""Rich assertion runtime (`__kyto_rt__`) and `register_assert_rewrite` wiring."""

from __future__ import annotations

from typing import TYPE_CHECKING, Any, Callable, List, Optional, Tuple

from kyto_worker.assert_explain import _EAttr, _EBin, _EBool, _ECall, _EChain, _ECmp, _ESub, _EUnary, _EVal, _append_operand_explanation, _apply_binop, _apply_cmp, _apply_unary, _format_eq_diff, _raise_assertion, _raw_val, _safe_repr

if TYPE_CHECKING:
    from kyto_worker.loaders import _RewrittenMetaFinder


class _KytoAssertionRuntime:
    """Fast runtime helpers called by Rust-rewritten & `register_assert_rewrite` Python `assert` statements."""

    def __init__(self) -> None:
        self._runner: Optional[Any] = None

    def bind_runner(self, runner: Any) -> None:
        self._runner = runner

    def _call_assertrepr_compare(self, op: str, lhs: Any, rhs: Any) -> Optional[List[str]]:
        runner = self._runner
        if runner is None or runner.hook_manager is None or runner.config_obj is None:
            return None
        if not runner.hook_manager.has_hooks("pytest_assertrepr_compare"):
            return None
        try:
            results = runner.hook_manager.call_hook(
                "pytest_assertrepr_compare",
                {"config": runner.config_obj, "op": op, "left": lhs, "right": rhs},
                lifo=True,
                allowed_conftest_ids=runner._active_conftest_ids,
            )
            if isinstance(results, list):
                for res in results:
                    if isinstance(res, (list, tuple)) and len(res) > 0:
                        return [str(x) for x in res]
        except Exception as exc:
            return [
                f"{_safe_repr(lhs)} {op} {_safe_repr(rhs)}",
                f"(pytest_assertrepr_compare raised {type(exc).__name__}: {exc})",
            ]
        return None

    # ---- Lazy sub-expression builders ----

    @staticmethod
    def e_val(val: Any, lbl: str) -> _EVal:
        return _EVal(val, lbl)

    @staticmethod
    def e_attr(obj_e: Any, attr: str) -> _EAttr:
        __tracebackhide__ = True
        return _EAttr(getattr(_raw_val(obj_e), attr), obj_e, attr)

    @staticmethod
    def e_sub(obj_e: Any, key_e: Any) -> _ESub:
        __tracebackhide__ = True
        return _ESub(_raw_val(obj_e)[_raw_val(key_e)], obj_e, key_e)

    @staticmethod
    def e_call(
        fn_e: Any,
        args_e: Tuple[Any, ...],
        kwargs_e: List[Tuple[str, Any]],
        fn_lbl: str,
    ) -> _ECall:
        __tracebackhide__ = True
        fn = _raw_val(fn_e)
        args = tuple(_raw_val(a) for a in args_e)
        kwargs = {k: _raw_val(v) for k, v in kwargs_e}
        return _ECall(fn(*args, **kwargs), fn_e, args_e, kwargs_e, fn_lbl)

    @staticmethod
    def e_bin(lhs_e: Any, op: str, rhs_e: Any) -> _EBin:
        __tracebackhide__ = True
        return _EBin(_apply_binop(_raw_val(lhs_e), op, _raw_val(rhs_e)), lhs_e, op, rhs_e)

    @staticmethod
    def e_unary(op: str, op_e: Any) -> _EUnary:
        __tracebackhide__ = True
        return _EUnary(_apply_unary(op, _raw_val(op_e)), op, op_e)

    @staticmethod
    def e_cmp(lhs_e: Any, op: str, rhs_e: Any) -> _ECmp:
        __tracebackhide__ = True
        return _ECmp(_apply_cmp(_raw_val(lhs_e), op, _raw_val(rhs_e)), lhs_e, op, rhs_e)

    @staticmethod
    def e_chain(first_e: Any, steps: List[Tuple[str, Callable[[], Any]]]) -> _EChain:
        __tracebackhide__ = True
        prev = first_e
        parts: List[Tuple[Any, str, Any]] = []
        for op, rhs_fn in steps:
            rhs = rhs_fn()
            parts.append((prev, op, rhs))
            if not _apply_cmp(_raw_val(prev), op, _raw_val(rhs)):
                return _EChain(False, parts)
            prev = rhs
        return _EChain(True, parts)

    @staticmethod
    def e_boolop(op: str, thunks: List[Callable[[], Any]]) -> _EBool:
        __tracebackhide__ = True
        evaluated: List[Any] = []
        if op == "and":
            last_v: Any = True
            for thunk in thunks:
                item = thunk()
                evaluated.append(item)
                last_v = _raw_val(item)
                if not last_v:
                    return _EBool(last_v, op, evaluated)
            return _EBool(last_v, op, evaluated)
        last_v = False
        for thunk in thunks:
            item = thunk()
            evaluated.append(item)
            last_v = _raw_val(item)
            if last_v:
                return _EBool(last_v, op, evaluated)
        return _EBool(last_v, op, evaluated)

    # ---- Top-level assertion evaluators ----

    def assert_cmp(
        self,
        lhs: Any,
        op: str,
        rhs: Any,
        lhs_lbl: str,
        rhs_lbl: str,
        full_lbl: str,
        msg_fn: Optional[Callable[[], Any]] = None,
    ) -> None:
        __tracebackhide__ = True
        lv = _raw_val(lhs)
        rv = _raw_val(rhs)
        if _apply_cmp(lv, op, rv):
            return

        custom_lines = self._call_assertrepr_compare(op, lv, rv)
        if custom_lines:
            lines = [f"assert {custom_lines[0]}"]
            for extra in custom_lines[1:]:
                lines.append(f"  {extra}")
            _raise_assertion("\n".join(lines), msg_fn)

        lhs_r = _safe_repr(lv)
        rhs_r = _safe_repr(rv)
        lines = [f"assert {lhs_r} {op} {rhs_r}"]
        _append_operand_explanation(lines, lhs, lhs_lbl, "where")
        _append_operand_explanation(lines, rhs, rhs_lbl, "and  ")
        if op == "==":
            diff_lines = _format_eq_diff(lv, rv)
            lines.extend(diff_lines)
        _raise_assertion("\n".join(lines), msg_fn)

    def assert_chain(
        self,
        first: Any,
        steps: List[Tuple[str, Callable[[], Any], str]],
        first_lbl: str,
        full_lbl: str,
        msg_fn: Optional[Callable[[], Any]] = None,
    ) -> None:
        __tracebackhide__ = True
        prev = first
        prev_lbl = first_lbl
        for op, rhs_fn, rhs_lbl in steps:
            rhs = rhs_fn()
            lv = _raw_val(prev)
            rv = _raw_val(rhs)
            if not _apply_cmp(lv, op, rv):
                custom_lines = self._call_assertrepr_compare(op, lv, rv)
                if custom_lines:
                    lines = [f"assert {custom_lines[0]}"]
                    for extra in custom_lines[1:]:
                        lines.append(f"  {extra}")
                    _raise_assertion("\n".join(lines), msg_fn)
                lhs_r = _safe_repr(lv)
                rhs_r = _safe_repr(rv)
                lines = [
                    f"assert {lhs_r} {op} {rhs_r}",
                    f" +  in chained comparison: {full_lbl}",
                ]
                _append_operand_explanation(lines, prev, prev_lbl, "where")
                _append_operand_explanation(lines, rhs, rhs_lbl, "and  ")
                _raise_assertion("\n".join(lines), msg_fn)
            prev = rhs
            prev_lbl = rhs_lbl

    @staticmethod
    def assert_not(
        val: Any,
        val_lbl: str,
        full_lbl: str,
        msg_fn: Optional[Callable[[], Any]] = None,
    ) -> None:
        __tracebackhide__ = True
        rv = _raw_val(val)
        if not rv:
            return
        val_r = _safe_repr(rv)
        lines = [f"assert not {val_r}"]
        _append_operand_explanation(lines, val, val_lbl, "where")
        _raise_assertion("\n".join(lines), msg_fn)

    @staticmethod
    def assert_boolop(
        op: str,
        thunks: List[Callable[[], Any]],
        labels: List[str],
        full_lbl: str,
        msg_fn: Optional[Callable[[], Any]] = None,
    ) -> None:
        __tracebackhide__ = True
        if op == "and":
            for thunk, lbl in zip(thunks, labels):
                val = thunk()
                rv = _raw_val(val)
                if not rv:
                    lines = [f"assert ({full_lbl})"]
                    _append_operand_explanation(lines, val, lbl, "where")
                    _raise_assertion("\n".join(lines), msg_fn)
            return
        if op == "or":
            seen = []
            for thunk, lbl in zip(thunks, labels):
                val = thunk()
                if _raw_val(val):
                    return
                seen.append((val, lbl))
            lines = [f"assert ({full_lbl})"]
            for idx, (val, lbl) in enumerate(seen):
                prefix = "where" if idx == 0 else "and  "
                _append_operand_explanation(lines, val, lbl, prefix)
            _raise_assertion("\n".join(lines), msg_fn)

    @staticmethod
    def assert_call(
        func: Any,
        args: Tuple[Any, ...],
        kwargs_list: List[Tuple[str, Any]],
        func_lbl: str,
        arg_labels: List[str],
        full_lbl: str,
        msg_fn: Optional[Callable[[], Any]] = None,
    ) -> None:
        __tracebackhide__ = True
        fn = _raw_val(func)
        raw_args = tuple(_raw_val(a) for a in args)
        raw_kwargs = {k: _raw_val(v) for k, v in kwargs_list}
        res = fn(*raw_args, **raw_kwargs)
        if res:
            return
        ec = _ECall(res, func, args, kwargs_list, func_lbl)
        res_r = _safe_repr(res)
        call_rendered, nested = ec.render_origin()
        lines = [f"assert {res_r}", f" +  where {res_r} = {call_rendered}"]
        for ln in nested:
            lines.append(f" +    {ln}")
        _raise_assertion("\n".join(lines), msg_fn)

    @staticmethod
    def assert_truthy(
        val: Any,
        full_lbl: str,
        msg_fn: Optional[Callable[[], Any]] = None,
    ) -> None:
        __tracebackhide__ = True
        rv = _raw_val(val)
        if rv:
            return
        val_r = _safe_repr(rv)
        lines = [f"assert {val_r}"]
        _append_operand_explanation(lines, val, full_lbl, "where")
        _raise_assertion("\n".join(lines), msg_fn)


__kyto_rt__ = _KytoAssertionRuntime()
_ACTIVE_REWRITE_FINDER: Optional["_RewrittenMetaFinder"] = None


def _kyto_register_assert_rewrite(*names: str) -> None:
    """Register module/package names for pytest-compatible assertion rewriting on import."""
    for name in names:
        if not isinstance(name, str):
            raise TypeError(f"expected module names as *args, got {name!r}")
    if _ACTIVE_REWRITE_FINDER is not None:
        _ACTIVE_REWRITE_FINDER.register_module_names(*names)
