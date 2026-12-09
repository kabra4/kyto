#!/usr/bin/env python3
"""
Kyto embedded Python worker runtime.
Communicates with the Rust coordinator over a Unix domain socket using newline-delimited JSON.
Zero external dependencies (stdlib only); interoperates seamlessly with installed pytest 7/8/9
and provides a built-in fallback pytest shim when pytest is not installed.
"""

from __future__ import annotations

import argparse
import ast
import asyncio
import bdb
import contextlib
import difflib
import fnmatch
import functools
import hashlib
import importlib
import importlib.abc
import importlib.machinery
import importlib.util
import inspect
import io
import itertools
import json
import linecache
import logging
import math
import os
import pathlib
import pdb
import random
import re
import shutil
import socket
import sys
import tempfile
import time
import traceback
import types
import unittest
import unittest.mock as _umock
import warnings
from collections import namedtuple
from typing import Any, Callable, Dict, Iterable, List, Optional, Sequence, Tuple

# Keep real stdio handles for uncaptured output, capfd, and interactive pdb/breakpoint().
_REAL_STDIN = sys.stdin
_REAL_STDOUT = sys.stdout
_REAL_STDERR = sys.stderr

_DEFAULT_LOG_FORMAT = "%(levelname)-8s %(name)s:%(filename)s:%(lineno)d %(message)s"
_DEFAULT_LOG_DATE_FORMAT = "%H:%M:%S"

CaptureResult = namedtuple("CaptureResult", ["out", "err"])


# ---------------------------------------------------------------------------
# Rich Assertion Runtime (`__kyto_rt__`)
# ---------------------------------------------------------------------------

def _safe_repr(obj: Any, max_len: int = 240) -> str:
    try:
        r = repr(obj)
    except Exception as exc:
        r = f"<unreprable {type(obj).__name__}: {exc}>"
    if len(r) > max_len:
        return r[: max_len - 3] + "..."
    return r


def _format_eq_diff(lhs: Any, rhs: Any) -> List[str]:
    lines: List[str] = []
    try:
        if isinstance(lhs, dict) and isinstance(rhs, dict):
            common_diff = [k for k in lhs if k in rhs and lhs[k] != rhs[k]]
            left_only = [k for k in lhs if k not in rhs]
            right_only = [k for k in rhs if k not in lhs]
            if common_diff:
                lines.append("Differing items:")
                for k in common_diff[:10]:
                    lines.append(f"  {k!r}: {_safe_repr(lhs[k], 120)} != {_safe_repr(rhs[k], 120)}")
            if left_only:
                lines.append("Left contains more items:")
                for k in left_only[:10]:
                    lines.append(f"  {k!r}: {_safe_repr(lhs[k], 120)}")
            if right_only:
                lines.append("Right contains more items:")
                for k in right_only[:10]:
                    lines.append(f"  {k!r}: {_safe_repr(rhs[k], 120)}")
        elif isinstance(lhs, (set, frozenset)) and isinstance(rhs, (set, frozenset)):
            extra_l = lhs - rhs
            extra_r = rhs - lhs
            if extra_l:
                lines.append("Extra items in the left set:")
                for item in list(extra_l)[:10]:
                    lines.append(f"  {_safe_repr(item, 120)}")
            if extra_r:
                lines.append("Extra items in the right set:")
                for item in list(extra_r)[:10]:
                    lines.append(f"  {_safe_repr(item, 120)}")
        elif isinstance(lhs, (list, tuple)) and isinstance(rhs, (list, tuple)) and type(lhs) is type(rhs):
            min_len = min(len(lhs), len(rhs))
            for i in range(min_len):
                if lhs[i] != rhs[i]:
                    lines.append(f"At index {i} diff: {_safe_repr(lhs[i], 120)} != {_safe_repr(rhs[i], 120)}")
                    break
            if len(lhs) > len(rhs):
                lines.append(f"Left contains {len(lhs) - len(rhs)} more item(s), first extra item: {_safe_repr(lhs[min_len], 120)}")
            elif len(rhs) > len(lhs):
                lines.append(f"Right contains {len(rhs) - len(lhs)} more item(s), first extra item: {_safe_repr(rhs[min_len], 120)}")
        elif isinstance(lhs, str) and isinstance(rhs, str):
            if "\n" in lhs or "\n" in rhs:
                diff = list(
                    difflib.unified_diff(
                        rhs.splitlines(keepends=False),
                        lhs.splitlines(keepends=False),
                        lineterm="",
                    )
                )
                for dl in diff[2:25]:
                    lines.append(dl)
            else:
                lines.append(f"- {rhs!r}")
                lines.append(f"+ {lhs!r}")
    except Exception:
        pass
    return lines


def _apply_cmp(lhs: Any, op: str, rhs: Any) -> bool:
    if op == "==":
        return bool(lhs == rhs)
    if op == "!=":
        return bool(lhs != rhs)
    if op == "<":
        return bool(lhs < rhs)
    if op == "<=":
        return bool(lhs <= rhs)
    if op == ">":
        return bool(lhs > rhs)
    if op == ">=":
        return bool(lhs >= rhs)
    if op == "is":
        return lhs is rhs
    if op == "is not":
        return lhs is not rhs
    if op == "in":
        return bool(lhs in rhs)
    if op == "not in":
        return bool(lhs not in rhs)
    raise ValueError(f"Unknown comparison operator: {op}")


def _apply_binop(lhs: Any, op: str, rhs: Any) -> Any:
    if op == "+":
        return lhs + rhs
    if op == "-":
        return lhs - rhs
    if op == "*":
        return lhs * rhs
    if op == "/":
        return lhs / rhs
    if op == "//":
        return lhs // rhs
    if op == "%":
        return lhs % rhs
    if op == "**":
        return lhs ** rhs
    if op == "<<":
        return lhs << rhs
    if op == ">>":
        return lhs >> rhs
    if op == "|":
        return lhs | rhs
    if op == "^":
        return lhs ^ rhs
    if op == "&":
        return lhs & rhs
    if op == "@":
        return lhs @ rhs
    raise ValueError(f"Unknown binary operator: {op}")


def _apply_unary(op: str, val: Any) -> Any:
    if op == "-":
        return -val
    if op == "+":
        return +val
    if op == "~":
        return ~val
    if op == "not":
        return not val
    raise ValueError(f"Unknown unary operator: {op}")


def _raise_assertion(detail: str, msg_fn: Optional[Callable[[], Any]]) -> None:
    __tracebackhide__ = True
    if msg_fn is not None:
        custom = msg_fn()
        raise AssertionError(f"{custom}\n{detail}")
    raise AssertionError(detail)


# ---- Lazy Sub-Expression Evaluation Tree (zero repr() cost on passing asserts!) ----

class _EBase:
    __slots__ = ("v",)
    compound: bool = True

    def __init__(self, v: Any) -> None:
        self.v = v

    def render_origin(self) -> Tuple[str, List[str]]:
        return _safe_repr(self.v), []


class _ELit(_EBase):
    __slots__ = ()
    compound: bool = False


class _EVal(_EBase):
    __slots__ = ("lbl",)
    compound: bool = False

    def __init__(self, v: Any, lbl: str) -> None:
        self.v = v
        self.lbl = lbl

    def render_origin(self) -> Tuple[str, List[str]]:
        return self.lbl, []


class _EAttr(_EBase):
    __slots__ = ("obj_e", "attr")

    def __init__(self, v: Any, obj_e: Any, attr: str) -> None:
        self.v = v
        self.obj_e = obj_e
        self.attr = attr

    def render_origin(self) -> Tuple[str, List[str]]:
        o = _unwrap_e(self.obj_e)
        o_r = _safe_repr(o.v, 80)
        sub_lines: List[str] = []
        if o.compound:
            orig, nested = o.render_origin()
            sub_lines.append(f"where {o_r} = {orig}")
            sub_lines.extend(f"  {ln}" for ln in nested)
        return f"{o_r}.{self.attr}", sub_lines


class _ESub(_EBase):
    __slots__ = ("obj_e", "key_e")

    def __init__(self, v: Any, obj_e: Any, key_e: Any) -> None:
        self.v = v
        self.obj_e = obj_e
        self.key_e = key_e

    def render_origin(self) -> Tuple[str, List[str]]:
        o = _unwrap_e(self.obj_e)
        k = _unwrap_e(self.key_e)
        o_r = _safe_repr(o.v, 80)
        k_r = _safe_repr(k.v, 60)
        sub_lines: List[str] = []
        for child, child_r in ((o, o_r), (k, k_r)):
            if child.compound:
                orig, nested = child.render_origin()
                sub_lines.append(f"where {child_r} = {orig}")
                sub_lines.extend(f"  {ln}" for ln in nested)
        return f"{o_r}[{k_r}]", sub_lines


class _ECall(_EBase):
    __slots__ = ("fn_e", "args_e", "kwargs_e", "fn_lbl")

    def __init__(
        self,
        v: Any,
        fn_e: Any,
        args_e: Tuple[Any, ...],
        kwargs_e: List[Tuple[str, Any]],
        fn_lbl: str,
    ) -> None:
        self.v = v
        self.fn_e = fn_e
        self.args_e = args_e
        self.kwargs_e = kwargs_e
        self.fn_lbl = fn_lbl

    def render_origin(self) -> Tuple[str, List[str]]:
        sub_lines: List[str] = []
        if isinstance(self.fn_e, _EAttr):
            fn_disp, fn_nested = self.fn_e.render_origin()
            sub_lines.extend(fn_nested)
        elif isinstance(self.fn_e, _EBase) and self.fn_e.compound:
            fn_disp, fn_nested = self.fn_e.render_origin()
            sub_lines.extend(fn_nested)
        else:
            fn_disp = self.fn_lbl

        rendered_args: List[str] = []
        for a in self.args_e:
            ae = _unwrap_e(a)
            ar = _safe_repr(ae.v, 80)
            rendered_args.append(ar)
            if ae.compound:
                orig, nested = ae.render_origin()
                sub_lines.append(f"where {ar} = {orig}")
                sub_lines.extend(f"  {ln}" for ln in nested)

        for k, v in self.kwargs_e:
            ve = _unwrap_e(v)
            vr = _safe_repr(ve.v, 80)
            rendered_args.append(f"{k}={vr}")
            if ve.compound:
                orig, nested = ve.render_origin()
                sub_lines.append(f"where {vr} = {orig}")
                sub_lines.extend(f"  {ln}" for ln in nested)

        return f"{fn_disp}({', '.join(rendered_args)})", sub_lines


class _EBin(_EBase):
    __slots__ = ("lhs_e", "op", "rhs_e")

    def __init__(self, v: Any, lhs_e: Any, op: str, rhs_e: Any) -> None:
        self.v = v
        self.lhs_e = lhs_e
        self.op = op
        self.rhs_e = rhs_e

    def render_origin(self) -> Tuple[str, List[str]]:
        l = _unwrap_e(self.lhs_e)
        r = _unwrap_e(self.rhs_e)
        l_r = _safe_repr(l.v, 80)
        r_r = _safe_repr(r.v, 80)
        sub_lines: List[str] = []
        for child, child_r in ((l, l_r), (r, r_r)):
            if child.compound:
                orig, nested = child.render_origin()
                sub_lines.append(f"where {child_r} = {orig}")
                sub_lines.extend(f"  {ln}" for ln in nested)
        return f"({l_r} {self.op} {r_r})", sub_lines


class _EUnary(_EBase):
    __slots__ = ("op", "op_e")

    def __init__(self, v: Any, op: str, op_e: Any) -> None:
        self.v = v
        self.op = op
        self.op_e = op_e

    def render_origin(self) -> Tuple[str, List[str]]:
        o = _unwrap_e(self.op_e)
        o_r = _safe_repr(o.v, 80)
        sub_lines: List[str] = []
        if o.compound:
            orig, nested = o.render_origin()
            sub_lines.append(f"where {o_r} = {orig}")
            sub_lines.extend(f"  {ln}" for ln in nested)
        disp = f"not {o_r}" if self.op == "not" else f"{self.op}{o_r}"
        return disp, sub_lines


class _ECmp(_EBase):
    __slots__ = ("lhs_e", "op", "rhs_e")

    def __init__(self, v: Any, lhs_e: Any, op: str, rhs_e: Any) -> None:
        self.v = v
        self.lhs_e = lhs_e
        self.op = op
        self.rhs_e = rhs_e

    def render_origin(self) -> Tuple[str, List[str]]:
        l = _unwrap_e(self.lhs_e)
        r = _unwrap_e(self.rhs_e)
        l_r = _safe_repr(l.v, 80)
        r_r = _safe_repr(r.v, 80)
        sub_lines: List[str] = []
        for child, child_r in ((l, l_r), (r, r_r)):
            if child.compound:
                orig, nested = child.render_origin()
                sub_lines.append(f"where {child_r} = {orig}")
                sub_lines.extend(f"  {ln}" for ln in nested)
        return f"({l_r} {self.op} {r_r})", sub_lines


class _EChain(_EBase):
    __slots__ = ("parts",)

    def __init__(self, v: Any, parts: List[Tuple[Any, str, Any]]) -> None:
        self.v = v
        self.parts = parts

    def render_origin(self) -> Tuple[str, List[str]]:
        if not self.parts:
            return _safe_repr(self.v), []
        lhs_e, op, rhs_e = self.parts[-1]
        return _ECmp(self.v, lhs_e, op, rhs_e).render_origin()


class _EBool(_EBase):
    __slots__ = ("op", "evaluated")

    def __init__(self, v: Any, op: str, evaluated: List[Any]) -> None:
        self.v = v
        self.op = op
        self.evaluated = evaluated

    def render_origin(self) -> Tuple[str, List[str]]:
        sub_lines: List[str] = []
        parts: List[str] = []
        for item in self.evaluated:
            e = _unwrap_e(item)
            er = _safe_repr(e.v, 80)
            parts.append(er)
            if e.compound:
                orig, nested = e.render_origin()
                sub_lines.append(f"where {er} = {orig}")
                sub_lines.extend(f"  {ln}" for ln in nested)
        return f"({f' {self.op} '.join(parts)})", sub_lines


def _unwrap_e(x: Any) -> _EBase:
    if isinstance(x, _EBase):
        return x
    return _ELit(x)


def _raw_val(x: Any) -> Any:
    return x.v if isinstance(x, _EBase) else x


def _append_operand_explanation(
    lines: List[str],
    operand: Any,
    fallback_lbl: str,
    prefix: str,
) -> None:
    if isinstance(operand, _EBase):
        val_r = _safe_repr(operand.v)
        if isinstance(operand, _ELit):
            return
        if isinstance(operand, _EVal):
            if operand.lbl != val_r:
                lines.append(f" +  {prefix} {val_r} = {operand.lbl}")
            return
        orig, nested = operand.render_origin()
        if orig != val_r:
            lines.append(f" +  {prefix} {val_r} = {orig}")
        for ln in nested:
            lines.append(f" +    {ln}")
    else:
        val_r = _safe_repr(operand)
        if fallback_lbl and fallback_lbl != val_r:
            lines.append(f" +  {prefix} {val_r} = {fallback_lbl}")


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


# ---------------------------------------------------------------------------
# Outcome Exceptions & Fallback `pytest` Shim (when pytest is not installed)
# ---------------------------------------------------------------------------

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
    pass


class _KytoUsageError(Exception):
    pass


class _KytoFallbackRequired(Exception):
    pass


_KYTO_BUILTIN_PLUGINS = frozenset({
    "pytest",
    "pytest-xdist", "xdist", "xdist-looponfail",
    "pytest-cov", "cov",
    "pytest-mock", "mock",
    "pytest-timeout", "timeout",
    "pytest-rerunfailures", "rerunfailures",
    "pytest-randomly", "randomly",
    "pytest-env", "env",
    "pytest-subtests", "subtests", "subtests-plugin",
    "cacheprovider", "capture", "logging", "junitxml", "warnings",
    "pythonpath", "monkeypatch", "tmpdir", "fixtures", "mark",
    "unittest", "skipping", "debugging", "assertion", "terminal",
    "faulthandler", "nose", "runner", "python", "main", "helpconfig",
    "reports", "recwarn",
})

_KYTO_DORMANT_PLUGINS = frozenset({
    "anyio",
    "asyncio", "pytest-asyncio",
    "faker",
    "hypothesis", "hypothesispytest",
    "typeguard",
    "jaxtyping",
    "respx",
    "responses",
    "time-machine",
    "freezegun", "pytest-freezegun",
    "pytest-httpx",
    "pytest-httpserver", "httpserver",
    "syrupy",
    "inline-snapshot",
    "benchmark", "pytest-benchmark",
    "playwright", "pytest-playwright",
})


def _norm_plugin_name(raw: str) -> str:
    return raw.strip().lower().replace("_", "-").replace(".", "-")


def _plugin_suppressed(ep_name: str, dist_name: str, suppressed: set) -> bool:
    if not suppressed:
        return False
    for raw in (ep_name, dist_name):
        n = _norm_plugin_name(raw)
        if not n:
            continue
        if n in suppressed:
            return True
        if n.startswith("pytest-") and n[len("pytest-"):] in suppressed:
            return True
        if f"pytest-{n}" in suppressed:
            return True
    return False


def _scan_exotic_pytest11_plugins(suppressed: set) -> Optional[str]:
    """Fast <1ms os.scandir safety net over real sys.path for eager third-party pytest11 plugins."""
    seen_dirs = set()
    for sp in sys.path:
        if not sp or not os.path.isdir(sp):
            continue
        try:
            real_sp = os.path.realpath(sp)
        except OSError:
            real_sp = sp
        if real_sp in seen_dirs:
            continue
        seen_dirs.add(real_sp)
        try:
            with os.scandir(sp) as it:
                for ent in it:
                    name = ent.name
                    if name.endswith(".dist-info"):
                        ep_file = os.path.join(ent.path, "entry_points.txt")
                        dist = _norm_plugin_name(name[:-len(".dist-info")].split("-", 1)[0])
                    elif name.endswith(".egg-info"):
                        ep_file = os.path.join(ent.path, "entry_points.txt")
                        dist = _norm_plugin_name(name[:-len(".egg-info")].split("-", 1)[0])
                    elif name.endswith(".egg") and ent.is_dir():
                        ep_file = os.path.join(ent.path, "EGG-INFO", "entry_points.txt")
                        dist = _norm_plugin_name(name[:-len(".egg")].split("-", 1)[0])
                    else:
                        continue
                    if not os.path.isfile(ep_file):
                        continue
                    try:
                        with open(ep_file, "r", encoding="utf-8", errors="ignore") as fh:
                            txt = fh.read()
                    except OSError:
                        continue
                    if "pytest11" not in txt:
                        continue
                    in_sec = False
                    for raw_line in txt.splitlines():
                        line = raw_line.strip()
                        if not line or line.startswith(("#", ";")):
                            continue
                        if line.startswith("[") and line.endswith("]"):
                            in_sec = line[1:-1].strip() == "pytest11"
                            continue
                        if not in_sec or "=" not in line:
                            continue
                        ep_name = line.split("=", 1)[0].strip()
                        if not ep_name:
                            continue
                        ep_norm = _norm_plugin_name(ep_name)
                        if _plugin_suppressed(ep_name, dist, suppressed):
                            continue
                        if ep_norm in _KYTO_BUILTIN_PLUGINS or dist in _KYTO_BUILTIN_PLUGINS:
                            continue
                        if ep_norm in _KYTO_DORMANT_PLUGINS or dist in _KYTO_DORMANT_PLUGINS:
                            continue
                        return f"unsupported pytest plugin installed: '{ep_name}' (from {dist})"
        except OSError:
            continue
    return None


def _check_mod_pytest_plugins(mod: types.ModuleType, label: str, suppressed: set) -> Optional[str]:
    raw = getattr(mod, "pytest_plugins", None)
    if not raw:
        return None
    if isinstance(raw, str):
        items = [raw]
    elif isinstance(raw, (list, tuple, set)):
        items = [str(x) for x in raw if x]
    else:
        return f"{label} declares dynamic pytest_plugins"
    unsupported = []
    for item in items:
        s = item.strip()
        if not s:
            continue
        if _plugin_suppressed(s, s, suppressed):
            continue
        if _norm_plugin_name(s) in _KYTO_BUILTIN_PLUGINS:
            continue
        unsupported.append(s)
    if unsupported:
        return f"{label} declares pytest_plugins ({', '.join(unsupported)})"
    return None


class _StashKey:
    """Minimal pytest.StashKey-compatible unique key."""
    pass


class _Stash:
    """Minimal pytest.Stash-compatible typed key-value store."""

    def __init__(self) -> None:
        self._storage: Dict[Any, Any] = {}

    def __setitem__(self, key: Any, value: Any) -> None:
        self._storage[key] = value

    def __getitem__(self, key: Any) -> Any:
        return self._storage[key]

    def get(self, key: Any, default: Any) -> Any:
        return self._storage.get(key, default)

    def setdefault(self, key: Any, default: Any) -> Any:
        return self._storage.setdefault(key, default)

    def __delitem__(self, key: Any) -> None:
        del self._storage[key]

    def __contains__(self, key: Any) -> bool:
        return key in self._storage

    def __len__(self) -> int:
        return len(self._storage)


class _ExitCode:
    OK = 0
    TESTS_FAILED = 1
    INTERRUPTED = 2
    INTERNAL_ERROR = 3
    USAGE_ERROR = 4
    NO_TESTS_COLLECTED = 5


class _ShimMark:
    def __init__(self, name: str, args: Tuple[Any, ...] = (), kwargs: Optional[Dict[str, Any]] = None) -> None:
        self.name = name
        self.args = args
        self.kwargs = kwargs or {}

    def __call__(self, *args: Any, **kwargs: Any) -> Any:
        # Used as `@pytest.mark.slow` directly on a function/class
        if len(args) == 1 and not kwargs and (inspect.isfunction(args[0]) or inspect.isclass(args[0])):
            obj = args[0]
            marks = list(getattr(obj, "pytestmark", []))
            marks.append(_ShimMark(self.name, self.args, self.kwargs))
            obj.pytestmark = marks
            return obj
        # Used with arguments `@pytest.mark.parametrize(...)` -> returns decorator
        mark_obj = _ShimMark(self.name, args, kwargs)

        def decorator(target: Any) -> Any:
            marks = list(getattr(target, "pytestmark", []))
            marks.append(mark_obj)
            target.pytestmark = marks
            return target

        decorator.mark = mark_obj  # type: ignore[attr-defined]
        decorator.name = self.name  # type: ignore[attr-defined]
        decorator.args = args  # type: ignore[attr-defined]
        decorator.kwargs = kwargs  # type: ignore[attr-defined]
        return decorator


class _ShimMarkGenerator:
    def __getattr__(self, name: str) -> _ShimMark:
        if name.startswith("_"):
            raise AttributeError(name)
        return _ShimMark(name)


class _ShimParameterSet:
    def __init__(self, values: Tuple[Any, ...], marks: Tuple[Any, ...] = (), id: Optional[str] = None) -> None:
        self.values = values
        self.marks = marks
        self.id = id


class _ShimExceptionInfo:
    def __init__(self, exc_type: Optional[type] = None, exc_val: Optional[BaseException] = None, exc_tb: Any = None) -> None:
        self.type: Optional[type] = exc_type
        self.value: Optional[BaseException] = exc_val
        self.tb: Any = exc_tb

    @property
    def typename(self) -> str:
        return self.type.__name__ if self.type is not None else ""

    def errisinstance(self, exc: Any) -> bool:
        return isinstance(self.value, exc)

    def match(self, regexp: str) -> bool:
        assert self.value is not None
        if not re.search(regexp, str(self.value)):
            raise AssertionError(
                f"Regex pattern did not match.\n Regex: {regexp!r}\n Input: {str(self.value)!r}"
            )
        return True


class _ShimRaisesContext:
    def __init__(self, expected: Any, match: Optional[str] = None) -> None:
        self.expected = expected
        self.match = match
        self.excinfo = _ShimExceptionInfo()

    def __enter__(self) -> _ShimExceptionInfo:
        return self.excinfo

    def __exit__(self, exc_type: Any, exc_val: Any, exc_tb: Any) -> bool:
        __tracebackhide__ = True
        if exc_type is None:
            raise AssertionError(f"DID NOT RAISE {self.expected}")
        if not issubclass(exc_type, self.expected):
            return False
        self.excinfo.type = exc_type
        self.excinfo.value = exc_val
        self.excinfo.tb = exc_tb
        if self.match is not None:
            self.excinfo.match(self.match)
        return True


class _ShimWarnsContext:
    def __init__(self, expected: Any = Warning, match: Optional[str] = None) -> None:
        self.expected = expected
        self.match = match
        self._ctx: Any = None
        self._records: List[warnings.WarningMessage] = []

    def __enter__(self) -> List[warnings.WarningMessage]:
        self._ctx = warnings.catch_warnings(record=True)
        self._records = self._ctx.__enter__()
        warnings.simplefilter("always")
        return self._records

    def __exit__(self, exc_type: Any, exc_val: Any, exc_tb: Any) -> bool:
        __tracebackhide__ = True
        self._ctx.__exit__(exc_type, exc_val, exc_tb)
        if exc_type is not None:
            return False
        if self.expected is None:
            if self._records:
                raise AssertionError(f"DID NOT EXPECT WARNING, got {self._records[0].message!r}")
            return False
        matched = [w for w in self._records if issubclass(w.category, self.expected)]
        if not matched:
            raise AssertionError(f"DID NOT WARN. No warnings of type {self.expected} were emitted.")
        if self.match is not None:
            if not any(re.search(self.match, str(w.message)) for w in matched):
                raise AssertionError(f"DID NOT WARN matching {self.match!r}")
        return False


class _ShimApprox:
    def __init__(self, expected: Any, rel: Optional[float] = None, abs: Optional[float] = None, nan_ok: bool = False) -> None:
        self.expected = expected
        self.rel = 1e-6 if rel is None else rel
        self.abs = 1e-12 if abs is None else abs
        self.nan_ok = nan_ok

    def _cmp_scalar(self, actual: Any, exp: Any) -> bool:
        if isinstance(actual, bool) or isinstance(exp, bool):
            return actual == exp
        if math.isnan(actual) and math.isnan(exp):
            return self.nan_ok
        if math.isinf(actual) or math.isinf(exp):
            return actual == exp
        tol = max(self.rel * builtins_abs(exp), self.abs)
        return builtins_abs(actual - exp) <= tol

    def __eq__(self, actual: Any) -> bool:
        try:
            if isinstance(self.expected, dict) and isinstance(actual, dict):
                if set(self.expected.keys()) != set(actual.keys()):
                    return False
                return all(self._cmp_scalar(actual[k], self.expected[k]) for k in self.expected)
            if isinstance(self.expected, (list, tuple)) and isinstance(actual, (list, tuple)):
                if len(self.expected) != len(actual):
                    return False
                return all(self._cmp_scalar(a, e) for a, e in zip(actual, self.expected))
            return self._cmp_scalar(actual, self.expected)
        except TypeError:
            return False

    def __repr__(self) -> str:
        return f"approx({self.expected!r})"


builtins_abs = abs


class _KytoMonkeyPatch:
    _NOTSET = object()

    def __init__(self) -> None:
        self._setattr: List[Tuple[Any, str, Any]] = []
        self._setitem: List[Tuple[Any, Any, Any]] = []
        self._cwd: Optional[str] = None
        self._savesyspath: Optional[List[str]] = None

    @classmethod
    @contextlib.contextmanager
    def context(cls):
        m = cls()
        try:
            yield m
        finally:
            m.undo()

    @staticmethod
    def _resolve_dotted(target: str) -> Tuple[Any, str]:
        """Resolve `'pkg.mod.Class.attr'` walking modules left-to-right, matching pytest MonkeyPatch."""
        parts = target.split(".")
        if len(parts) < 2:
            raise ValueError(f"must be absolute import path string, not {target!r}")
        # Find longest importable module prefix
        mod: Any = None
        split_idx = 0
        for i in range(len(parts) - 1, 0, -1):
            mod_name = ".".join(parts[:i])
            try:
                mod = importlib.import_module(mod_name)
                split_idx = i
                break
            except ImportError:
                continue
        if mod is None:
            # Re-raise original ImportError for the parent module
            mod = importlib.import_module(".".join(parts[:-1]))
            split_idx = len(parts) - 1
        obj = mod
        for attr in parts[split_idx:-1]:
            obj = getattr(obj, attr)
        return obj, parts[-1]

    def setattr(self, target: Any, name: Any, value: Any = _NOTSET, raising: bool = True) -> None:
        if value is self._NOTSET:
            if not isinstance(target, str):
                raise TypeError("use setattr(target, name, value) or setattr('pkg.mod.attr', value)")
            value = name
            target, name = self._resolve_dotted(target)
        oldval = getattr(target, name, self._NOTSET)
        if raising and oldval is self._NOTSET:
            raise AttributeError(f"{target!r} has no attribute {name!r}")
        self._setattr.append((target, name, oldval))
        setattr(target, name, value)

    def delattr(self, target: Any, name: Any = _NOTSET, raising: bool = True) -> None:
        if name is self._NOTSET:
            target, name = self._resolve_dotted(target)
        if not hasattr(target, name):
            if raising:
                raise AttributeError(name)
            return
        oldval = getattr(target, name)
        self._setattr.append((target, name, oldval))
        delattr(target, name)

    def setitem(self, dic: Any, name: Any, value: Any) -> None:
        oldval = dic.get(name, self._NOTSET)
        self._setitem.append((dic, name, oldval))
        dic[name] = value

    def delitem(self, dic: Any, name: Any, raising: bool = True) -> None:
        if name not in dic:
            if raising:
                raise KeyError(name)
            return
        self._setitem.append((dic, name, dic[name]))
        del dic[name]

    def setenv(self, name: str, value: str, prepend: Optional[str] = None) -> None:
        value = str(value)
        if prepend and name in os.environ:
            value = value + prepend + os.environ[name]
        self.setitem(os.environ, name, value)

    def delenv(self, name: str, raising: bool = True) -> None:
        self.delitem(os.environ, name, raising=raising)

    def syspath_prepend(self, path: Any) -> None:
        if self._savesyspath is None:
            self._savesyspath = list(sys.path)
        sys.path.insert(0, str(path))

    def chdir(self, path: Any) -> None:
        if self._cwd is None:
            self._cwd = os.getcwd()
        os.chdir(os.fspath(path))

    def undo(self) -> None:
        for obj, name, val in reversed(self._setattr):
            if val is self._NOTSET:
                try:
                    delattr(obj, name)
                except AttributeError:
                    pass
            else:
                setattr(obj, name, val)
        self._setattr.clear()
        for dic, name, val in reversed(self._setitem):
            if val is self._NOTSET:
                dic.pop(name, None)
            else:
                dic[name] = val
        self._setitem.clear()
        if self._savesyspath is not None:
            sys.path[:] = self._savesyspath
            self._savesyspath = None
        if self._cwd is not None:
            os.chdir(self._cwd)
            self._cwd = None


def _install_pytest_shim_if_needed() -> Optional[str]:
    try:
        import pytest as real_pytest  # type: ignore

        # Wire real pytest's `register_assert_rewrite` into Kyto's import finder!
        real_pytest.register_assert_rewrite = _kyto_register_assert_rewrite  # type: ignore[assignment]
        return getattr(real_pytest, "__version__", "unknown")
    except ImportError:
        pass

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
        raise _KytoExit(reason)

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

    sys.modules["pytest"] = mod
    return None


# Collect all outcome exception classes from both real pytest and kyto shim.
def _get_outcome_classes():
    skipped = [_KytoSkipped, unittest.SkipTest]
    failed = [_KytoFailed]
    xfailed = [_KytoXFailed]
    exited = [_KytoExit]
    usage_errors = [_KytoUsageError]
    try:
        from _pytest import outcomes as _po  # type: ignore

        skipped.append(_po.Skipped)
        failed.append(_po.Failed)
        xfailed.append(_po.XFailed)
        exited.append(_po.Exit)
    except Exception:
        pass
    try:
        from _pytest.config.exceptions import UsageError as _PytestUsageError  # type: ignore

        usage_errors.append(_PytestUsageError)
    except Exception:
        pass
    return tuple(skipped), tuple(failed), tuple(xfailed), tuple(exited), tuple(usage_errors)


# ---------------------------------------------------------------------------
# Filter Expressions (`-k` and `-m`) matching Rust `expr.rs`
# ---------------------------------------------------------------------------

class _FilterExpr:
    def __init__(self, kind: str, a: Any = None, b: Any = None) -> None:
        self.kind = kind
        self.a = a
        self.b = b

    @classmethod
    def parse(cls, text: str) -> "_FilterExpr":
        tokens = cls._tokenize(text)
        pos = [0]

        def peek() -> Optional[Tuple[str, str]]:
            return tokens[pos[0]] if pos[0] < len(tokens) else None

        def nxt() -> Tuple[str, str]:
            t = tokens[pos[0]]
            pos[0] += 1
            return t

        def parse_or() -> "_FilterExpr":
            left = parse_and()
            while peek() == ("OP", "or"):
                nxt()
                left = cls("or", left, parse_and())
            return left

        def parse_and() -> "_FilterExpr":
            left = parse_not()
            while peek() == ("OP", "and"):
                nxt()
                left = cls("and", left, parse_not())
            return left

        def parse_not() -> "_FilterExpr":
            if peek() == ("OP", "not"):
                nxt()
                return cls("not", parse_not())
            return parse_atom()

        def parse_atom() -> "_FilterExpr":
            tok = nxt()
            if tok[0] == "LP":
                e = parse_or()
                nxt()  # RP
                return e
            return cls("ident", tok[1])

        return parse_or()

    @staticmethod
    def _tokenize(text: str) -> List[Tuple[str, str]]:
        tokens: List[Tuple[str, str]] = []
        i = 0
        n = len(text)
        while i < n:
            ch = text[i]
            if ch.isspace():
                i += 1
            elif ch == "(":
                tokens.append(("LP", "("))
                i += 1
            elif ch == ")":
                tokens.append(("RP", ")"))
                i += 1
            elif ch in ("'", '"'):
                q = ch
                i += 1
                buf = []
                while i < n and text[i] != q:
                    if text[i] == "\\" and i + 1 < n:
                        i += 1
                    buf.append(text[i])
                    i += 1
                i += 1
                tokens.append(("IDENT", "".join(buf)))
            else:
                j = i
                while j < n and not text[j].isspace() and text[j] not in "()":
                    j += 1
                word = text[i:j]
                if word in ("and", "or", "not"):
                    tokens.append(("OP", word))
                else:
                    tokens.append(("IDENT", word))
                i = j
        return tokens

    def eval(self, matcher: Callable[[str], bool]) -> bool:
        if self.kind == "ident":
            return matcher(self.a)
        if self.kind == "not":
            return not self.a.eval(matcher)
        if self.kind == "and":
            return self.a.eval(matcher) and self.b.eval(matcher)
        if self.kind == "or":
            return self.a.eval(matcher) or self.b.eval(matcher)
        return False

    def eval_markers(self, markers: Sequence[str]) -> bool:
        mset = set(markers)
        return self.eval(lambda ident: ident in mset)

    def eval_keywords(self, haystack_lower: str, markers_lower: Sequence[str]) -> bool:
        def _match(ident: str) -> bool:
            needle = ident.lower()
            return needle in haystack_lower or any(needle in m for m in markers_lower)

        return self.eval(_match)


# ---------------------------------------------------------------------------
# Built-in Fixtures (capsys, capfd, caplog, recwarn, tmp_path, tmpdir, cache)
# ---------------------------------------------------------------------------

class _CapSys:
    def __init__(self) -> None:
        self._out = io.StringIO()
        self._err = io.StringIO()
        self._prev_out: Any = None
        self._prev_err: Any = None
        self._active = False

    def start(self) -> None:
        if not self._active:
            self._prev_out = sys.stdout
            self._prev_err = sys.stderr
            sys.stdout = self._out
            sys.stderr = self._err
            self._active = True

    def stop(self) -> CaptureResult:
        if self._active:
            sys.stdout = self._prev_out
            sys.stderr = self._prev_err
            self._active = False
        return CaptureResult(self._out.getvalue(), self._err.getvalue())

    def readouterr(self) -> CaptureResult:
        out = self._out.getvalue()
        err = self._err.getvalue()
        self._out.seek(0)
        self._out.truncate(0)
        self._err.seek(0)
        self._err.truncate(0)
        return CaptureResult(out, err)

    @contextlib.contextmanager
    def disabled(self):
        was_active = self._active
        if was_active:
            sys.stdout = self._prev_out
            sys.stderr = self._prev_err
            self._active = False
        try:
            yield
        finally:
            if was_active:
                sys.stdout = self._out
                sys.stderr = self._err
                self._active = True


class _CapFD:
    def __init__(self) -> None:
        self._saved_out_fd: Optional[int] = None
        self._saved_err_fd: Optional[int] = None
        self._tmp_out: Any = None
        self._tmp_err: Any = None
        self._active = False

    def start(self) -> None:
        if self._active:
            return
        sys.stdout.flush()
        sys.stderr.flush()
        self._saved_out_fd = os.dup(1)
        self._saved_err_fd = os.dup(2)
        self._tmp_out = tempfile.TemporaryFile(mode="w+b")
        self._tmp_err = tempfile.TemporaryFile(mode="w+b")
        os.dup2(self._tmp_out.fileno(), 1)
        os.dup2(self._tmp_err.fileno(), 2)
        self._active = True

    def readouterr(self) -> CaptureResult:
        sys.stdout.flush()
        sys.stderr.flush()
        if not self._active:
            return CaptureResult("", "")
        self._tmp_out.seek(0)
        out = self._tmp_out.read().decode("utf-8", errors="replace")
        self._tmp_out.seek(0)
        self._tmp_out.truncate(0)
        self._tmp_err.seek(0)
        err = self._tmp_err.read().decode("utf-8", errors="replace")
        self._tmp_err.seek(0)
        self._tmp_err.truncate(0)
        return CaptureResult(out, err)

    def stop(self) -> None:
        if not self._active:
            return
        sys.stdout.flush()
        sys.stderr.flush()
        if self._saved_out_fd is not None:
            os.dup2(self._saved_out_fd, 1)
            os.close(self._saved_out_fd)
            self._saved_out_fd = None
        if self._saved_err_fd is not None:
            os.dup2(self._saved_err_fd, 2)
            os.close(self._saved_err_fd)
            self._saved_err_fd = None
        if self._tmp_out is not None:
            self._tmp_out.close()
            self._tmp_out = None
        if self._tmp_err is not None:
            self._tmp_err.close()
            self._tmp_err = None
        self._active = False

    @contextlib.contextmanager
    def disabled(self):
        was_active = self._active
        if was_active:
            self.stop()
        try:
            yield
        finally:
            if was_active:
                self.start()


def _parse_log_level(raw: Optional[str]) -> Optional[int]:
    if raw is None:
        return None
    s = str(raw).strip()
    if not s:
        return None
    try:
        return int(s)
    except ValueError:
        pass
    upper = s.upper()
    mapping = {
        "CRITICAL": logging.CRITICAL,
        "FATAL": logging.FATAL,
        "ERROR": logging.ERROR,
        "WARN": logging.WARNING,
        "WARNING": logging.WARNING,
        "INFO": logging.INFO,
        "DEBUG": logging.DEBUG,
        "NOTSET": logging.NOTSET,
    }
    if upper in mapping:
        return mapping[upper]
    raise _KytoUsageError(f"invalid log level: {raw!r}")


class _CapLogHandler(logging.Handler):
    def __init__(self, fmt: Optional[str] = None, datefmt: Optional[str] = None) -> None:
        super().__init__()
        self.records: List[logging.LogRecord] = []
        self.setFormatter(
            logging.Formatter(fmt or _DEFAULT_LOG_FORMAT, datefmt or _DEFAULT_LOG_DATE_FORMAT)
        )

    def emit(self, record: logging.LogRecord) -> None:
        self.records.append(record)


class _LiveLogHandler(logging.Handler):
    """Streaming handler for `--log-cli-level` emitting `live_log` IPC events in real time."""

    def __init__(
        self,
        runner: "_WorkerRunner",
        level: int,
        fmt: Optional[str] = None,
        datefmt: Optional[str] = None,
    ) -> None:
        super().__init__(level=level)
        self._runner = runner
        self.setFormatter(
            logging.Formatter(fmt or _DEFAULT_LOG_FORMAT, datefmt or _DEFAULT_LOG_DATE_FORMAT)
        )

    def emit(self, record: logging.LogRecord) -> None:
        try:
            line = self.format(record)
            self._runner.send(
                {
                    "event": "live_log",
                    "nodeid": self._runner._current_log_nodeid,
                    "phase": self._runner._current_log_phase,
                    "line": line,
                }
            )
        except Exception:
            pass


class _CapLog:
    def __init__(
        self,
        level: Optional[int] = None,
        fmt: Optional[str] = None,
        datefmt: Optional[str] = None,
    ) -> None:
        self.handler = _CapLogHandler(fmt=fmt, datefmt=datefmt)
        self._saved_levels: Dict[Optional[str], int] = {}
        self._root = logging.getLogger()
        if level is not None:
            self.handler.setLevel(level)
            self.set_level(level)
        self._root.addHandler(self.handler)

    @property
    def records(self) -> List[logging.LogRecord]:
        return self.handler.records

    @property
    def record_tuples(self) -> List[Tuple[str, int, str]]:
        return [(r.name, r.levelno, r.getMessage()) for r in self.records]

    @property
    def messages(self) -> List[str]:
        return [r.getMessage() for r in self.records]

    @property
    def text(self) -> str:
        return "\n".join(self.handler.format(r) for r in self.records)

    def clear(self) -> None:
        self.handler.records.clear()

    def set_level(self, level: Any, logger: Optional[str] = None) -> None:
        lg = logging.getLogger(logger)
        if logger not in self._saved_levels:
            self._saved_levels[logger] = lg.level
        lg.setLevel(level)

    @contextlib.contextmanager
    def at_level(self, level: Any, logger: Optional[str] = None):
        lg = logging.getLogger(logger)
        prev = lg.level
        lg.setLevel(level)
        try:
            yield
        finally:
            lg.setLevel(prev)

    def finish(self) -> None:
        self._root.removeHandler(self.handler)
        for name, lvl in self._saved_levels.items():
            logging.getLogger(name).setLevel(lvl)
        self._saved_levels.clear()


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


class _TmpPathFactory:
    def __init__(self) -> None:
        self._base = pathlib.Path(tempfile.mkdtemp(prefix="kyto-")).resolve()
        self._counters: Dict[str, int] = {}

    def getbasetemp(self) -> pathlib.Path:
        return self._base

    def mktemp(self, basename: str, numbered: bool = True) -> pathlib.Path:
        safe = re.sub(r"[^A-Za-z0-9._-]+", "_", basename).strip("_") or "tmp"
        if numbered:
            n = self._counters.get(safe, 0)
            self._counters[safe] = n + 1
            p = self._base / f"{safe}{n}"
        else:
            p = self._base / safe
        p.mkdir(parents=True, exist_ok=True)
        return p

    def cleanup(self) -> None:
        shutil.rmtree(self._base, ignore_errors=True)


class _LegacyTmpDir:
    """Minimal py.path.local-compatible wrapper around pathlib.Path for legacy `tmpdir` fixture."""

    def __init__(self, path: pathlib.Path) -> None:
        self._path = path

    def __fspath__(self) -> str:
        return str(self._path)

    def __str__(self) -> str:
        return str(self._path)

    def __truediv__(self, other: str) -> "_LegacyTmpDir":
        return _LegacyTmpDir(self._path / other)

    def join(self, *parts: str) -> "_LegacyTmpDir":
        p = self._path
        for part in parts:
            p = p / part
        return _LegacyTmpDir(p)

    def mkdir(self, *parts: str) -> "_LegacyTmpDir":
        target = self.join(*parts) if parts else self
        target._path.mkdir(parents=True, exist_ok=True)
        return target

    def write(self, data: Any, mode: str = "w") -> None:
        self._path.parent.mkdir(parents=True, exist_ok=True)
        if isinstance(data, bytes):
            self._path.write_bytes(data)
        else:
            self._path.write_text(str(data))

    def read(self, mode: str = "r") -> Any:
        if "b" in mode:
            return self._path.read_bytes()
        return self._path.read_text()

    def open(self, mode: str = "r", ensure: bool = False, **kwargs: Any) -> Any:
        if ensure:
            self._path.parent.mkdir(parents=True, exist_ok=True)
        return open(self._path, mode, **kwargs)

    def ensure(self, *args: str, dir: bool = False) -> "_LegacyTmpDir":
        target = self.join(*args) if args else self
        if dir:
            target._path.mkdir(parents=True, exist_ok=True)
        else:
            target._path.parent.mkdir(parents=True, exist_ok=True)
            target._path.touch()
        return target

    def listdir(self) -> List["_LegacyTmpDir"]:
        return [_LegacyTmpDir(p) for p in self._path.iterdir()]

    def exists(self) -> bool:
        return self._path.exists()

    @property
    def basename(self) -> str:
        return self._path.name

    @property
    def dirname(self) -> str:
        return str(self._path.parent)

    @property
    def strpath(self) -> str:
        return str(self._path)


class _UserCache:
    def __init__(self, rootdir: str) -> None:
        self._path = pathlib.Path(rootdir) / ".kyto_cache" / "user_cache.json"
        self._data: Dict[str, Any] = {}
        if self._path.is_file():
            try:
                self._data = json.loads(self._path.read_text())
            except Exception:
                self._data = {}

    def get(self, key: str, default: Any) -> Any:
        return self._data.get(key, default)

    def set(self, key: str, value: Any) -> None:
        self._data[key] = value
        try:
            self._path.parent.mkdir(parents=True, exist_ok=True)
            self._path.write_text(json.dumps(self._data))
        except Exception:
            pass


# ---------------------------------------------------------------------------
# Built-in Plugins: mocker (pytest-mock), subtests (pytest-subtests),
# pytest-env, pytest-randomly, and PEP 669 / settrace Coverage Tracer
# ---------------------------------------------------------------------------

async def _async_noop(*args: Any, **kwargs: Any) -> None:
    return None


class _MockerPatcher:
    """Callable `mocker.patch` with `.object`, `.dict`, `.multiple`, and `.stopall`."""

    def __init__(self, mocker: "_MockerFixture") -> None:
        self._mocker = mocker

    def _start_and_track(self, patcher: Any) -> Any:
        mocked = patcher.start()
        self._mocker._patches.append((patcher, mocked))
        return mocked

    def __call__(
        self,
        target: str,
        new: Any = _umock.DEFAULT,
        spec: Any = None,
        create: bool = False,
        spec_set: Any = None,
        autospec: Any = None,
        new_callable: Any = None,
        **kwargs: Any,
    ) -> Any:
        p = _umock.patch(
            target,
            new=new,
            spec=spec,
            create=create,
            spec_set=spec_set,
            autospec=autospec,
            new_callable=new_callable,
            **kwargs,
        )
        return self._start_and_track(p)

    def object(
        self,
        target: Any,
        attribute: str,
        new: Any = _umock.DEFAULT,
        spec: Any = None,
        create: bool = False,
        spec_set: Any = None,
        autospec: Any = None,
        new_callable: Any = None,
        **kwargs: Any,
    ) -> Any:
        p = _umock.patch.object(
            target,
            attribute,
            new=new,
            spec=spec,
            create=create,
            spec_set=spec_set,
            autospec=autospec,
            new_callable=new_callable,
            **kwargs,
        )
        return self._start_and_track(p)

    def dict(
        self,
        in_dict: Any,
        values: Any = (),
        clear: bool = False,
        **kwargs: Any,
    ) -> Any:
        p = _umock.patch.dict(in_dict, values=values, clear=clear, **kwargs)
        return self._start_and_track(p)

    def multiple(
        self,
        target: Any,
        spec: Any = None,
        create: bool = False,
        spec_set: Any = None,
        autospec: Any = None,
        new_callable: Any = None,
        **kwargs: Any,
    ) -> Any:
        p = _umock.patch.multiple(
            target,
            spec=spec,
            create=create,
            spec_set=spec_set,
            autospec=autospec,
            new_callable=new_callable,
            **kwargs,
        )
        return self._start_and_track(p)

    def stopall(self) -> None:
        self._mocker.stopall()


class _MockerFixture:
    """Built-in `pytest-mock` compatible `mocker` fixture backed by `unittest.mock`."""

    Mock = _umock.Mock
    MagicMock = _umock.MagicMock
    AsyncMock = _umock.AsyncMock
    NonCallableMock = _umock.NonCallableMock
    NonCallableMagicMock = _umock.NonCallableMagicMock
    PropertyMock = _umock.PropertyMock
    ANY = _umock.ANY
    DEFAULT = _umock.DEFAULT
    call = _umock.call
    sentinel = _umock.sentinel
    mock_open = staticmethod(_umock.mock_open)
    create_autospec = staticmethod(_umock.create_autospec)
    seal = staticmethod(_umock.seal)

    def __init__(self) -> None:
        self._patches: List[Tuple[Any, Any]] = []
        self._mocks: List[Any] = []
        self.patch = _MockerPatcher(self)

    def spy(self, obj: Any, name: str) -> Any:
        original = getattr(obj, name)
        raw = inspect.getattr_static(obj, name, None)
        is_unbound_class_method = (
            inspect.isclass(obj)
            and not isinstance(raw, (staticmethod, classmethod))
            and inspect.isfunction(raw)
        )
        is_async = inspect.iscoroutinefunction(original) or (
            is_unbound_class_method and inspect.iscoroutinefunction(raw)
        )

        if is_async:
            spy_mock: Any = _umock.AsyncMock()
            spy_mock.spy_return = None
            spy_mock.spy_return_list = []
            spy_mock.spy_exception = None

            async def _async_side_effect(*args: Any, **kwargs: Any) -> Any:
                try:
                    res = await original(*args, **kwargs)
                except BaseException as exc:
                    spy_mock.spy_exception = exc
                    raise
                spy_mock.spy_return = res
                spy_mock.spy_return_list.append(res)
                return res

            spy_mock.side_effect = _async_side_effect
            if is_unbound_class_method:
                async def _cls_async_proxy(*args: Any, **kwargs: Any) -> Any:
                    return await spy_mock(*args, **kwargs)

                self.patch.object(obj, name, new=_cls_async_proxy)
            else:
                self.patch.object(obj, name, new=spy_mock)
        else:
            spy_mock = _umock.MagicMock()
            spy_mock.spy_return = None
            spy_mock.spy_return_list = []
            spy_mock.spy_exception = None

            def _sync_side_effect(*args: Any, **kwargs: Any) -> Any:
                try:
                    res = original(*args, **kwargs)
                except BaseException as exc:
                    spy_mock.spy_exception = exc
                    raise
                spy_mock.spy_return = res
                spy_mock.spy_return_list.append(res)
                return res

            spy_mock.side_effect = _sync_side_effect
            if is_unbound_class_method:
                def _cls_sync_proxy(*args: Any, **kwargs: Any) -> Any:
                    return spy_mock(*args, **kwargs)

                self.patch.object(obj, name, new=_cls_sync_proxy)
            else:
                self.patch.object(obj, name, new=spy_mock)

        self._mocks.append(spy_mock)
        return spy_mock

    def stub(self, name: Optional[str] = None) -> Any:
        def _stub(*args: Any, **kwargs: Any) -> Any:
            return None

        m = _umock.MagicMock(spec=_stub, name=name)
        self._mocks.append(m)
        return m

    def async_stub(self, name: Optional[str] = None) -> Any:
        m = _umock.AsyncMock(spec=_async_noop, name=name)
        self._mocks.append(m)
        return m

    def resetall(self, *, return_value: bool = False, side_effect: bool = False) -> None:
        seen = set()
        for _, m in self._patches:
            if id(m) not in seen and hasattr(m, "reset_mock"):
                seen.add(id(m))
                m.reset_mock(return_value=return_value, side_effect=side_effect)
        for m in self._mocks:
            if id(m) not in seen and hasattr(m, "reset_mock"):
                seen.add(id(m))
                m.reset_mock(return_value=return_value, side_effect=side_effect)

    def stop(self, mock: Any) -> None:
        for idx in range(len(self._patches) - 1, -1, -1):
            patcher, mocked = self._patches[idx]
            if mocked is mock:
                patcher.stop()
                self._patches.pop(idx)
                return
        raise ValueError(f"stop() argument is not a mock created by this mocker: {mock!r}")

    def stopall(self) -> None:
        for patcher, _ in reversed(self._patches):
            try:
                patcher.stop()
            except RuntimeError:
                pass
        self._patches.clear()
        self._mocks.clear()


_UT_SUBTEST_SENTINEL = getattr(unittest.case, "_subtest_msg_sentinel", object())


class _Subtests:
    """Built-in `pytest-subtests` & `unittest.TestCase.subTest` support."""

    def __init__(self, runner: "_WorkerRunner", node: "_TestNode") -> None:
        self._runner = runner
        self._node = node
        self.passed_count: int = 0
        self.failed_count: int = 0
        self.skipped_count: int = 0
        self.xfailed_count: int = 0
        self.records: List[Dict[str, Any]] = []

    @staticmethod
    def _format_context(msg: Any, params: Dict[str, Any]) -> str:
        parts: List[str] = []
        if msg is not None and msg is not _UT_SUBTEST_SENTINEL:
            parts.append(f"[{msg}]")
        if params:
            p_str = ", ".join(f"{k}={v!r}" for k, v in params.items())
            parts.append(f"({p_str})")
        return " ".join(parts) if parts else "(<subtest>)"

    @contextlib.contextmanager
    def test(self, msg: Any = None, **params: Any):
        ctx_label = self._format_context(msg, params)
        t0 = time.perf_counter()
        outcome = "passed"
        message = ""
        longrepr = ""
        reason: Optional[str] = None
        try:
            yield
        except self._runner.skipped_types as exc:
            outcome = "skipped"
            reason = getattr(exc, "msg", None) or str(exc) or "skipped"
            message = reason
            self.skipped_count += 1
        except self._runner.xfailed_types as exc:
            outcome = "xfailed"
            reason = getattr(exc, "msg", None) or str(exc) or "xfail"
            message = reason
            self.xfailed_count += 1
        except BaseException as exc:
            if isinstance(exc, (KeyboardInterrupt, SystemExit)):
                raise
            outcome = "failed"
            self.failed_count += 1
            message, longrepr = _format_traceback(
                type(exc), exc, exc.__traceback__, self._runner.tb_style, self._runner.rootdir
            )
        else:
            self.passed_count += 1

        dur_ms = (time.perf_counter() - t0) * 1000.0
        rec = {
            "event": "test_result",
            "nodeid": self._node.nodeid,
            "outcome": outcome,
            "duration_ms": dur_ms,
            "setup_duration_ms": 0.0,
            "teardown_duration_ms": 0.0,
            "phase": "call",
            "message": message,
            "longrepr": longrepr,
            "stdout": "",
            "stderr": "",
            "reruns": 0,
            "reason": reason,
            "is_subtest": True,
            "subtest_context": ctx_label,
            "subtest_passed_count": 0,
        }
        self.records.append(rec)


def _apply_env_rules(rules: Sequence[Dict[str, Any]]) -> None:
    """Apply `pytest-env` rules (`D:`, `R:`, `{VAR}` interpolation, `unset`)."""
    var_re = re.compile(r"\{([A-Za-z_][A-Za-z0-9_]*)\}")
    for rule in rules:
        key = str(rule.get("key", ""))
        if not key:
            continue
        if rule.get("unset"):
            os.environ.pop(key, None)
            continue
        if rule.get("skip_if_set") and key in os.environ:
            continue
        val = str(rule.get("value", ""))
        if rule.get("transform", True):
            val = var_re.sub(lambda m: os.environ.get(m.group(1), m.group(0)), val)
        os.environ[key] = val


def _randomly_shuffle_items(items: List["_TestNode"], seed: int) -> List["_TestNode"]:
    """
    Deterministic `pytest-randomly`-style hierarchical shuffling:
    preserves module and class grouping so scoped fixtures are not thrashed.
    """
    if len(items) <= 1:
        return list(items)
    rng = random.Random(seed)
    # Group by module preserving discovery order of distinct modules
    mod_order: List[str] = []
    by_mod: Dict[str, List["_TestNode"]] = {}
    for it in items:
        if it.rel_path not in by_mod:
            mod_order.append(it.rel_path)
            by_mod[it.rel_path] = []
        by_mod[it.rel_path].append(it)

    rng.shuffle(mod_order)
    out: List["_TestNode"] = []
    for mp in mod_order:
        mod_items = by_mod[mp]
        # Group by class within module (standalone functions form singleton groups)
        groups: List[List["_TestNode"]] = []
        cls_map: Dict[Any, List["_TestNode"]] = {}
        for it in mod_items:
            if it.cls is None:
                groups.append([it])
            else:
                if it.cls not in cls_map:
                    g: List["_TestNode"] = []
                    cls_map[it.cls] = g
                    groups.append(g)
                cls_map[it.cls].append(it)
        rng.shuffle(groups)
        for g in groups:
            if len(g) > 1:
                rng.shuffle(g)
            out.extend(g)
    return out


def _reseed_random(seed: int) -> None:
    """Reset Python stdlib `random` (and `numpy`/`faker` if already imported) to `seed`."""
    random.seed(seed)
    np_random = sys.modules.get("numpy.random")
    if np_random is not None and hasattr(np_random, "seed"):
        try:
            np_random.seed(seed % (2**32))
        except Exception:
            pass
    faker_mod = sys.modules.get("faker")
    if faker_mod is not None and hasattr(faker_mod, "Faker"):
        try:
            faker_mod.Faker.seed(seed)
        except Exception:
            pass


_COV_CACHE_MISS = object()


class _KytoCoverageTracer:
    """
    Fast, zero-dependency line coverage tracer writing per-worker shards.
    Uses PEP 669 `sys.monitoring` with per-site `DISABLE` on Python 3.12+,
    falling back cleanly to `sys.settrace` on Python 3.9-3.11.
    """

    def __init__(
        self,
        rootdir: str,
        source_roots: Sequence[str],
        omit_patterns: Sequence[str],
        shard_path: str,
    ) -> None:
        self.rootdir = os.path.realpath(rootdir)
        self.shard_path = shard_path
        self.omit_patterns = list(omit_patterns)
        self.source_files: set = set()
        self.source_dirs: List[str] = []
        for s in source_roots:
            real = os.path.realpath(s)
            if os.path.isfile(real):
                self.source_files.add(real)
            else:
                self.source_dirs.append(real if real.endswith(os.sep) else real + os.sep)
        self.executed: Dict[str, set] = {}
        self._path_cache: Dict[str, Optional[str]] = {}
        self._tool_id: Optional[int] = None
        self._using_monitoring = False
        self._active = False

    def _resolve_tracked_path(self, filename: str) -> Optional[str]:
        if not filename or filename.startswith("<"):
            return None
        real = os.path.realpath(filename)
        if real == _WORKER_FILE:
            return None
        matched = real in self.source_files or any(real.startswith(d) for d in self.source_dirs)
        if not matched:
            return None
        if self.omit_patterns:
            try:
                rel = os.path.relpath(real, self.rootdir).replace("\\", "/")
            except ValueError:
                rel = real
            for pat in self.omit_patterns:
                if fnmatch.fnmatch(rel, pat) or fnmatch.fnmatch(real, pat):
                    return None
        return real

    def start(self) -> None:
        if self._active:
            return
        self._active = True
        if hasattr(sys, "monitoring"):
            mon = sys.monitoring
            tid = None
            for cand in (mon.COVERAGE_ID, 2, 3, 4, 5):
                try:
                    mon.use_tool_id(cand, "kyto_cov")
                    tid = cand
                    break
                except ValueError:
                    continue
            if tid is not None:
                self._tool_id = tid
                self._using_monitoring = True
                path_cache = self._path_cache
                executed = self.executed
                resolve = self._resolve_tracked_path
                disable = mon.DISABLE

                def _on_line(code: types.CodeType, lineno: int) -> Any:
                    fn = code.co_filename
                    canon = path_cache.get(fn, _COV_CACHE_MISS)
                    if canon is _COV_CACHE_MISS:
                        canon = resolve(fn)
                        path_cache[fn] = canon  # type: ignore[assignment]
                    if canon is not None:
                        s = executed.get(canon)  # type: ignore[arg-type]
                        if s is None:
                            executed[canon] = {lineno}  # type: ignore[index]
                        else:
                            s.add(lineno)
                    return disable

                mon.register_callback(tid, mon.events.LINE, _on_line)
                mon.set_events(tid, mon.events.LINE)
                return

        # Python 3.9-3.11 fallback via sys.settrace
        path_cache = self._path_cache
        executed = self.executed
        resolve = self._resolve_tracked_path

        def _local_trace(frame: types.FrameType, event: str, arg: Any) -> Any:
            if event == "line":
                canon = path_cache.get(frame.f_code.co_filename)
                if canon is not None:
                    s = executed.get(canon)
                    if s is None:
                        executed[canon] = {frame.f_lineno}
                    else:
                        s.add(frame.f_lineno)
            return _local_trace

        def _global_trace(frame: types.FrameType, event: str, arg: Any) -> Any:
            if event == "call":
                fn = frame.f_code.co_filename
                canon = path_cache.get(fn, _COV_CACHE_MISS)
                if canon is _COV_CACHE_MISS:
                    canon = resolve(fn)
                    path_cache[fn] = canon  # type: ignore[assignment]
                if canon is not None:
                    s = executed.get(canon)  # type: ignore[arg-type]
                    if s is None:
                        executed[canon] = {frame.f_lineno}  # type: ignore[index]
                    else:
                        s.add(frame.f_lineno)
                    return _local_trace
            return None

        sys.settrace(_global_trace)

    def flush(self) -> None:
        if not self.shard_path:
            return
        payload = {"files": {k: sorted(v) for k, v in self.executed.items()}}
        tmp_path = f"{self.shard_path}.tmp"
        try:
            os.makedirs(os.path.dirname(self.shard_path), exist_ok=True)
            with open(tmp_path, "w", encoding="utf-8") as fh:
                json.dump(payload, fh, separators=(",", ":"))
            os.replace(tmp_path, self.shard_path)
        except Exception:
            pass

    def stop(self) -> None:
        if not self._active:
            return
        self._active = False
        if self._using_monitoring and self._tool_id is not None:
            mon = sys.monitoring
            try:
                mon.set_events(self._tool_id, 0)
                mon.register_callback(self._tool_id, mon.events.LINE, None)
                mon.free_tool_id(self._tool_id)
            except Exception:
                pass
            self._tool_id = None
            self._using_monitoring = False
        else:
            sys.settrace(None)
        self.flush()


# ---------------------------------------------------------------------------
# Pytest Introspection Helpers (pytest 7, 8, 9, and kyto shim)
# ---------------------------------------------------------------------------

SCOPE_ORDER = {"session": 0, "package": 1, "module": 2, "class": 3, "function": 4}
_SCOPED_GROUP_ORDER = ("class", "module", "package", "session")


def _canonical_param_key(pidx: int, pval: Any) -> Any:
    if pidx >= 0:
        return ("idx", pidx)
    try:
        hash(pval)
        return ("val", type(pval), pval)
    except TypeError:
        return ("id", id(pval))


class _FixtureDef:
    __slots__ = (
        "name",
        "func",
        "raw_scope",
        "_resolved_scope",
        "_resolved_config_id",
        "autouse",
        "params",
        "ids",
        "is_builtin",
        "owner_order",
        "is_method",
    )

    def __init__(
        self,
        name: str,
        func: Callable[..., Any],
        scope: Any = "function",
        autouse: bool = False,
        params: Optional[List[Any]] = None,
        ids: Any = None,
        is_builtin: bool = False,
        owner_order: int = 0,
        is_method: bool = False,
    ) -> None:
        self.name = name
        self.func = func
        self.raw_scope = scope
        self._resolved_scope: Optional[str] = scope if isinstance(scope, str) and scope in SCOPE_ORDER else None
        self._resolved_config_id: Optional[int] = None
        self.autouse = autouse
        self.params = params
        self.ids = ids
        self.is_builtin = is_builtin
        self.owner_order = owner_order
        self.is_method = is_method

    @property
    def scope(self) -> str:
        if self._resolved_scope is not None:
            return self._resolved_scope
        if isinstance(self.raw_scope, str) and self.raw_scope in SCOPE_ORDER:
            return self.raw_scope
        return "function"

    def resolve_scope(self, config: Optional[Any]) -> str:
        if isinstance(self.raw_scope, str):
            if self.raw_scope not in SCOPE_ORDER:
                raise ValueError(f"fixture '{self.name}' got unknown scope {self.raw_scope!r}")
            self._resolved_scope = self.raw_scope
            return self.raw_scope
        if callable(self.raw_scope):
            cfg_id = id(config) if config is not None else None
            if self._resolved_scope is not None and self._resolved_config_id == cfg_id:
                return self._resolved_scope
            res = self.raw_scope(fixture_name=self.name, config=config)
            if not isinstance(res, str) or res not in SCOPE_ORDER:
                raise ValueError(
                    f"fixture '{self.name}' dynamic scope callable returned invalid scope {res!r}"
                )
            self._resolved_scope = res
            self._resolved_config_id = cfg_id
            return res
        raise ValueError(f"fixture '{self.name}' got invalid scope {self.raw_scope!r}")


class _ActiveFixtureEntry:
    __slots__ = ("fd_id", "name", "scope", "scope_key", "param_key", "value", "finalizers", "deps")

    def __init__(
        self,
        fd_id: Any,
        name: str,
        scope: str,
        scope_key: Any,
        param_key: Any,
        value: Any,
        deps: Optional[set] = None,
    ) -> None:
        self.fd_id = fd_id
        self.name = name
        self.scope = scope
        self.scope_key = scope_key
        self.param_key = param_key
        self.value = value
        self.finalizers: List[Callable[[], Any]] = []
        self.deps: set = set(deps or ())


def _extract_fixture_def(
    attr_name: str,
    obj: Any,
    owner_order: int,
    is_method: bool = False,
) -> Optional[_FixtureDef]:
    # Guard proxy objects (e.g., werkzeug LocalProxy like flask.current_app / flask.g)
    # whose `__getattr__` raises RuntimeError outside an active context!
    try:
        marker = getattr(obj, "_fixture_function_marker", None)
    except Exception:
        return None
    # pytest 8.4+ / 9.x: FixtureFunctionDefinition
    if marker is not None:
        fn = getattr(obj, "_fixture_function", None)
        if fn is None and hasattr(obj, "_get_wrapped_function"):
            fn = obj._get_wrapped_function()
        if fn is None:
            return None
        scope = getattr(marker, "scope", "function")
        params = getattr(marker, "params", None)
        return _FixtureDef(
            name=getattr(marker, "name", None) or getattr(obj, "name", None) or attr_name,
            func=fn,
            scope=scope,
            autouse=bool(getattr(marker, "autouse", False)),
            params=list(params) if params is not None else None,
            ids=getattr(marker, "ids", None),
            owner_order=owner_order,
            is_method=is_method,
        )

    # pytest 7.x / early 8.x: _pytestfixturefunction attribute on function
    legacy = getattr(obj, "_pytestfixturefunction", None)
    if legacy is not None:
        scope = getattr(legacy, "scope", "function")
        params = getattr(legacy, "params", None)
        return _FixtureDef(
            name=getattr(legacy, "name", None) or attr_name,
            func=obj,
            scope=scope,
            autouse=bool(getattr(legacy, "autouse", False)),
            params=list(params) if params is not None else None,
            ids=getattr(legacy, "ids", None),
            owner_order=owner_order,
            is_method=is_method,
        )

    # Kyto built-in shim
    shim = getattr(obj, "_kyto_fixture", None)
    if shim is not None:
        return _FixtureDef(
            name=shim.get("name") or attr_name,
            func=obj,
            scope=shim.get("scope", "function"),
            autouse=bool(shim.get("autouse", False)),
            params=shim.get("params"),
            ids=shim.get("ids"),
            owner_order=owner_order,
            is_method=is_method,
        )

    return None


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


# ---------------------------------------------------------------------------
# Core Hook System (`pytest_addoption`, `pytest_configure`/`pytest_unconfigure`,
# `pytest_collection_modifyitems`, `pytest_sessionstart`/`pytest_sessionfinish`,
# `pytest_runtest_makereport`) & Request/Node/Session/Config Objects
# ---------------------------------------------------------------------------

_OPTION_NOTSET = object()


class _SilentArgParser(argparse.ArgumentParser):
    def error(self, message: str) -> None:  # type: ignore[override]
        raise _KytoUsageError(message)

    def exit(self, status: int = 0, message: Optional[str] = None) -> None:  # type: ignore[override]
        raise _KytoUsageError(message or f"argument parsing failed (status {status})")


class _OptionGroup:
    def __init__(self, parser: "_Parser", name: str, description: str = "") -> None:
        self._parser = parser
        self.name = name
        self.description = description

    def addoption(self, *opts: str, **attrs: Any) -> None:
        self._parser.addoption(*opts, **attrs)


class _Parser:
    """Pytest-compatible `Parser` passed to `pytest_addoption(parser)`."""

    _TYPE_ALIASES: Dict[str, Any] = {
        "string": str,
        "str": str,
        "int": int,
        "float": float,
        "bool": lambda s: str(s).strip().lower() in ("1", "true", "yes", "on"),
    }

    def __init__(self) -> None:
        self._ap = _SilentArgParser(prog="kyto", add_help=False, conflict_handler="resolve")
        self._groups: Dict[str, _OptionGroup] = {}
        self._opt_to_dest: Dict[str, str] = {}
        self._registered_opts: List[Tuple[Tuple[str, ...], Dict[str, Any]]] = []
        self._ini_specs: Dict[str, Tuple[str, Any]] = {}

    def getgroup(self, name: str, description: str = "", after: Optional[str] = None) -> _OptionGroup:
        if name not in self._groups:
            self._groups[name] = _OptionGroup(self, name, description)
        return self._groups[name]

    def addoption(self, *opts: str, **attrs: Any) -> None:
        kw = dict(attrs)
        t = kw.get("type")
        if isinstance(t, str) and t in self._TYPE_ALIASES:
            kw["type"] = self._TYPE_ALIASES[t]
        action = self._ap.add_argument(*opts, **kw)
        dest = action.dest
        self._registered_opts.append((opts, kw))
        self._opt_to_dest[dest] = dest
        self._opt_to_dest[dest.replace("_", "-")] = dest
        for opt in opts:
            self._opt_to_dest[opt] = dest
            stripped = opt.lstrip("-")
            if stripped:
                self._opt_to_dest[stripped] = dest
                self._opt_to_dest[stripped.replace("-", "_")] = dest

    def addini(
        self,
        name: str,
        help: str = "",
        type: Optional[str] = None,
        default: Any = _OPTION_NOTSET,
    ) -> None:
        ini_type = type or "string"
        if default is _OPTION_NOTSET:
            if ini_type in ("linelist", "args", "paths", "pathlist"):
                default = []
            elif ini_type == "bool":
                default = False
            elif ini_type == "int":
                default = 0
            elif ini_type == "float":
                default = 0.0
            else:
                default = ""
        self._ini_specs[name] = (ini_type, default)

    def parse_options(self, tokens: Sequence[str], strict_unknown: bool = True) -> Tuple[argparse.Namespace, List[str]]:
        """Parse CLI tokens using registered options, returning `(namespace, remaining_positionals)`."""
        ap = _SilentArgParser(prog="kyto", add_help=False, conflict_handler="resolve")
        for opts, kw in self._registered_opts:
            ap.add_argument(*opts, **kw)
        ap.add_argument("__kyto_targets__", nargs="*")

        try:
            ns, unknown = ap.parse_known_intermixed_args(list(tokens))
        except TypeError:
            # Fallback if a custom option uses nargs='*'/'+' which intermixed doesn't allow
            ns, unknown = ap.parse_known_args(list(tokens))

        if strict_unknown and unknown:
            raise _KytoUsageError(f"unrecognized arguments: {' '.join(unknown)}")

        targets = list(getattr(ns, "__kyto_targets__", []))
        if hasattr(ns, "__kyto_targets__"):
            delattr(ns, "__kyto_targets__")
        return ns, targets


class _InvocationParams:
    def __init__(self, args: Sequence[str], rootdir: str) -> None:
        self.args = tuple(args)
        self.dir = pathlib.Path(rootdir)


class _PluginManager:
    def __init__(self, hook_manager: "_HookManager") -> None:
        self._hooks = hook_manager
        self._plugins: Dict[str, Any] = {}
        self._added_hookspecs: bool = False

    def register(self, plugin: Any, name: Optional[str] = None) -> str:
        pname = name or getattr(plugin, "__name__", None) or f"plugin_{id(plugin)}"
        self._plugins[pname] = plugin
        self._hooks.register_plugin(plugin)
        return pname

    def add_hookspecs(self, module_or_class: Any) -> None:
        self._added_hookspecs = True

    def unregister(self, plugin: Any = None, name: Optional[str] = None) -> Any:
        if name and name in self._plugins:
            return self._plugins.pop(name)
        for k, v in list(self._plugins.items()):
            if v is plugin:
                return self._plugins.pop(k)
        return None

    def getplugin(self, name: str) -> Any:
        return self._plugins.get(name)

    def get_plugin(self, name: str) -> Any:
        return self.getplugin(name)

    def hasplugin(self, name: str) -> bool:
        return name in self._plugins

    def has_plugin(self, name: str) -> bool:
        return self.hasplugin(name)


class _HookOutcome:
    """Pluggy-compatible outcome object yielded to `@pytest.hookimpl(hookwrapper=True)` hooks."""

    def __init__(self, result: Any = None, excinfo: Optional[Tuple[Any, Any, Any]] = None) -> None:
        self._result = result
        self._excinfo = excinfo

    @property
    def excinfo(self) -> Optional[Tuple[Any, Any, Any]]:
        return self._excinfo

    def get_result(self) -> Any:
        if self._excinfo is not None:
            _, exc, tb = self._excinfo
            raise exc.with_traceback(tb)
        return self._result

    def force_result(self, result: Any) -> None:
        self._result = result
        self._excinfo = None

    def force_exception(self, exception: BaseException) -> None:
        self._result = None
        self._excinfo = (type(exception), exception, exception.__traceback__)


def _extract_hookimpl_meta(fn: Any) -> Dict[str, Any]:
    meta = getattr(fn, "pytest_impl", None)
    if meta is None:
        meta = getattr(fn, "_kyto_hookimpl", None)
    if isinstance(meta, dict):
        return {
            "hookwrapper": bool(meta.get("hookwrapper", False)),
            "wrapper": bool(meta.get("wrapper", False)),
            "tryfirst": bool(meta.get("tryfirst", False)),
            "trylast": bool(meta.get("trylast", False)),
            "specname": meta.get("specname"),
        }
    if meta is not None:
        return {
            "hookwrapper": bool(getattr(meta, "hookwrapper", False)),
            "wrapper": bool(getattr(meta, "wrapper", False)),
            "tryfirst": bool(getattr(meta, "tryfirst", False)),
            "trylast": bool(getattr(meta, "trylast", False)),
            "specname": getattr(meta, "specname", None),
        }
    return {
        "hookwrapper": False,
        "wrapper": False,
        "tryfirst": False,
        "trylast": False,
        "specname": None,
    }


def _call_hook_fn(fn: Callable[..., Any], kwargs: Dict[str, Any]) -> Any:
    try:
        sig = inspect.signature(fn)
    except (ValueError, TypeError):
        return fn(**kwargs)
    has_var_kw = any(p.kind == inspect.Parameter.VAR_KEYWORD for p in sig.parameters.values())
    if has_var_kw:
        return fn(**kwargs)
    accepted = {k: v for k, v in kwargs.items() if k in sig.parameters}
    return fn(**accepted)


class _HookEntry:
    __slots__ = (
        "name",
        "fn",
        "hookwrapper",
        "wrapper",
        "tryfirst",
        "trylast",
        "order",
        "is_builtin",
        "plugin_id",
        "is_conftest",
    )

    def __init__(
        self,
        name: str,
        fn: Callable[..., Any],
        meta: Dict[str, Any],
        order: int,
        is_builtin: bool = False,
        plugin_id: int = 0,
        is_conftest: bool = False,
    ) -> None:
        self.name = name
        self.fn = fn
        self.hookwrapper = meta["hookwrapper"]
        self.wrapper = meta["wrapper"]
        self.tryfirst = meta["tryfirst"]
        self.trylast = meta["trylast"]
        self.order = order
        self.is_builtin = is_builtin
        self.plugin_id = plugin_id
        self.is_conftest = is_conftest


class _HookCallerProxy:
    def __init__(self, manager: "_HookManager") -> None:
        self._manager = manager

    def __getattr__(self, hook_name: str) -> Callable[..., Any]:
        def _invoke(**kwargs: Any) -> Any:
            return self._manager.call_hook(hook_name, kwargs)

        return _invoke


class _HookManager:
    """Lightweight pluggy-compatible hook dispatcher supporting tryfirst/trylast/hookwrapper/wrapper."""

    SUPPORTED_HOOKS = (
        "pytest_addoption",
        "pytest_configure",
        "pytest_unconfigure",
        "pytest_sessionstart",
        "pytest_sessionfinish",
        "pytest_collection_modifyitems",
        "pytest_deselected",
        "pytest_runtest_makereport",
        "pytest_assertrepr_compare",
    )

    def __init__(self) -> None:
        self._entries: Dict[str, List[_HookEntry]] = {}
        self._registered_ids: set = set()
        self._seq: int = 0
        self.deselected_items: List[Any] = []
        self.proxy = _HookCallerProxy(self)

    def register_plugin(self, plugin: Any, is_builtin: bool = False, is_conftest: bool = False) -> None:
        pid = id(plugin)
        if pid in self._registered_ids:
            return
        self._registered_ids.add(pid)
        for attr_name in dir(plugin):
            try:
                fn = getattr(plugin, attr_name)
                is_impl = attr_name.startswith("pytest_") or (
                    callable(fn) and getattr(fn, "pytest_impl", None) is not None
                )
            except Exception:
                continue
            if not is_impl or not callable(fn):
                continue
            meta = _extract_hookimpl_meta(fn)
            hook_name = meta.get("specname") or attr_name
            if not hook_name.startswith("pytest_"):
                continue
            self._seq += 1
            entry = _HookEntry(
                hook_name,
                fn,
                meta,
                self._seq,
                is_builtin=is_builtin,
                plugin_id=pid,
                is_conftest=is_conftest,
            )
            self._entries.setdefault(hook_name, []).append(entry)

    def has_hooks(self, hook_name: str) -> bool:
        return bool(self._entries.get(hook_name))

    def find_unsupported_hooks(self) -> List[str]:
        supported = set(self.SUPPORTED_HOOKS) | {"pytest_generate_tests"}
        return sorted(h for h in self._entries.keys() if h not in supported)

    def _ordered_entries(
        self,
        hook_name: str,
        lifo: bool = True,
        allowed_conftest_ids: Optional[set] = None,
    ) -> List[_HookEntry]:
        entries = list(self._entries.get(hook_name, []))
        if allowed_conftest_ids is not None:
            entries = [
                e for e in entries if (not e.is_conftest or e.plugin_id in allowed_conftest_ids)
            ]
        # Priority buckets: tryfirst (0) -> normal user (1) -> normal builtin (2) -> trylast (3)
        def _key(e: _HookEntry) -> Tuple[int, int]:
            if e.tryfirst:
                bucket = 0
            elif e.trylast:
                bucket = 3
            elif e.is_builtin:
                bucket = 2
            else:
                bucket = 1
            ord_val = -e.order if lifo else e.order
            return (bucket, ord_val)

        entries.sort(key=_key)
        return entries

    def call_hook(
        self,
        hook_name: str,
        kwargs: Dict[str, Any],
        *,
        firstresult: bool = False,
        default_impl: Optional[Callable[..., Any]] = None,
        lifo: bool = True,
        allowed_conftest_ids: Optional[set] = None,
    ) -> Any:
        if hook_name == "pytest_deselected":
            items = kwargs.get("items")
            if items:
                self.deselected_items.extend(items)

        ordered = self._ordered_entries(
            hook_name, lifo=lifo, allowed_conftest_ids=allowed_conftest_ids
        )
        wrappers = [e for e in ordered if e.hookwrapper or e.wrapper]
        impls = [e for e in ordered if not e.hookwrapper and not e.wrapper]

        # Enter all wrapper generators before inner hooks
        started_wrappers: List[Tuple[_HookEntry, Any]] = []
        try:
            for w in wrappers:
                gen = _call_hook_fn(w.fn, kwargs)
                next(gen)
                started_wrappers.append((w, gen))

            result: Any = None if firstresult else []
            excinfo: Optional[Tuple[Any, Any, Any]] = None
            try:
                if firstresult:
                    for e in impls:
                        res = _call_hook_fn(e.fn, kwargs)
                        if res is not None:
                            result = res
                            break
                    if result is None and default_impl is not None:
                        result = default_impl(**kwargs)
                else:
                    for e in impls:
                        res = _call_hook_fn(e.fn, kwargs)
                        if res is not None:
                            result.append(res)
                    if default_impl is not None:
                        res = default_impl(**kwargs)
                        if res is not None:
                            result.append(res)
            except BaseException:
                excinfo = sys.exc_info()

            # Unwind wrappers in reverse order (LIFO), honoring both legacy hookwrapper & pytest 8+ wrapper
            for w, gen in reversed(started_wrappers):
                if w.hookwrapper:
                    outcome = _HookOutcome(result=result, excinfo=excinfo)
                    try:
                        gen.send(outcome)
                    except StopIteration:
                        pass
                    except BaseException:
                        excinfo = sys.exc_info()
                        result = None
                        continue
                    result = outcome._result
                    excinfo = outcome._excinfo
                else:
                    # New-style `@pytest.hookimpl(wrapper=True)`
                    try:
                        if excinfo is not None:
                            gen.throw(excinfo[0], excinfo[1], excinfo[2])
                        else:
                            gen.send(result)
                    except StopIteration as stop:
                        result = stop.value
                        excinfo = None
                    except BaseException:
                        excinfo = sys.exc_info()
                        result = None

            if excinfo is not None:
                _, exc, tb = excinfo
                raise exc.with_traceback(tb)
            return result
        finally:
            for _, gen in reversed(started_wrappers):
                try:
                    gen.close()
                except Exception:
                    pass


class _KytoConfigObj:
    def __init__(
        self,
        rootdir: str,
        cache: _UserCache,
        parser: _Parser,
        hook_manager: _HookManager,
        ini_values: Optional[Dict[str, Any]] = None,
        config_file: Optional[str] = None,
        raw_args: Optional[Sequence[str]] = None,
    ) -> None:
        self.rootpath = pathlib.Path(rootdir)
        self.rootdir = rootdir
        self.inipath = pathlib.Path(config_file) if config_file else None
        self.cache = cache
        self._parser = parser
        self._hook_manager = hook_manager
        self.hook = hook_manager.proxy
        self.pluginmanager = _PluginManager(hook_manager)
        self.stash = _Stash()
        self.option = argparse.Namespace()
        self._ini_values: Dict[str, Any] = dict(ini_values or {})
        self.invocation_params = _InvocationParams(raw_args or [], rootdir)
        self.args: List[str] = list(raw_args or [])

    def set_parsed_options(self, ns: argparse.Namespace) -> None:
        self.option = ns

    def getoption(self, name: str, default: Any = _OPTION_NOTSET, skip: bool = False) -> Any:
        dest = self._parser._opt_to_dest.get(name)
        if dest is None:
            norm = name.lstrip("-").replace("-", "_")
            dest = self._parser._opt_to_dest.get(norm, norm)
        if hasattr(self.option, dest):
            val = getattr(self.option, dest)
            if skip and not val:
                raise _KytoSkipped(f"no {name!r} option found")
            return val
        if default is not _OPTION_NOTSET:
            return default
        raise ValueError(f"no option named {name!r}")

    def addinivalue_line(self, name: str, line: str) -> None:
        cur = self._ini_values.get(name)
        if cur is None:
            self._ini_values[name] = [line]
        elif isinstance(cur, list):
            cur.append(line)
        elif isinstance(cur, str):
            self._ini_values[name] = [l for l in cur.splitlines() if l.strip()] + [line]
        else:
            self._ini_values[name] = [str(cur), line]

    def getini(self, name: str) -> Any:
        spec = self._parser._ini_specs.get(name)
        if name in self._ini_values:
            raw = self._ini_values[name]
            if spec is None:
                return raw
            ini_type, _ = spec
            return self._coerce_ini(raw, ini_type)
        if spec is not None:
            return spec[1]
        # Standard pytest built-in ini defaults
        if name in ("markers", "testpaths", "python_files", "python_classes", "python_functions", "norecursedirs", "pythonpath", "addopts", "filterwarnings", "env"):
            return []
        if name == "xfail_strict":
            return False
        raise ValueError(f"unknown configuration value: {name!r}")

    def _coerce_ini(self, raw: Any, ini_type: str) -> Any:
        if ini_type == "bool":
            if isinstance(raw, bool):
                return raw
            return str(raw).strip().lower() in ("1", "true", "yes", "on")
        if ini_type == "int":
            return int(raw)
        if ini_type == "float":
            return float(raw)
        if ini_type == "linelist":
            if isinstance(raw, list):
                return [str(x) for x in raw]
            return [l.strip() for l in str(raw).splitlines() if l.strip()]
        if ini_type == "args":
            if isinstance(raw, list):
                return [str(x) for x in raw]
            return str(raw).split()
        if ini_type == "paths":
            items = raw if isinstance(raw, list) else str(raw).split()
            return [self.rootpath / str(p) for p in items]
        if ini_type == "pathlist":
            items = raw if isinstance(raw, list) else str(raw).split()
            return [str(self.rootpath / str(p)) for p in items]
        # string
        if isinstance(raw, list):
            return "\n".join(str(x) for x in raw)
        return str(raw)


class _Session:
    """Pytest-compatible `Session` object passed to `pytest_sessionstart`, `pytest_collection_modifyitems`, `pytest_sessionfinish`."""

    def __init__(self, config: _KytoConfigObj) -> None:
        self.config = config
        self.items: List["_TestNode"] = []
        self.testscollected: int = 0
        self.testsfailed: int = 0
        self.exitstatus: int = 0
        self.shouldfail: Any = False
        self.shouldstop: Any = False
        self.stash = _Stash()


class _CallInfo:
    """Pytest-compatible `CallInfo` object passed to `pytest_runtest_makereport(item, call)`."""

    def __init__(
        self,
        when: str,
        excinfo: Optional[_ShimExceptionInfo],
        start: float,
        stop: float,
        result: Any = None,
    ) -> None:
        self.when = when
        self.excinfo = excinfo
        self.start = start
        self.stop = stop
        self.duration = max(0.0, stop - start)
        self.result = result


class _TestReport:
    """Pytest-compatible `TestReport` returned by `pytest_runtest_makereport(item, call)`."""

    def __init__(
        self,
        nodeid: str,
        location: Tuple[str, Optional[int], str],
        keywords: Dict[str, Any],
        outcome: str,
        longrepr: Any,
        when: str,
        duration: float = 0.0,
        user_properties: Optional[List[Tuple[str, Any]]] = None,
        sections: Optional[List[Tuple[str, str]]] = None,
        wasxfail: Optional[str] = None,
        capstdout: str = "",
        capstderr: str = "",
        caplog: str = "",
        message: str = "",
        reason: Optional[str] = None,
    ) -> None:
        self.nodeid = nodeid
        self.location = location
        self.keywords = dict(keywords)
        self.outcome = outcome  # "passed" | "failed" | "skipped"
        self.longrepr = longrepr
        self.when = when  # "setup" | "call" | "teardown"
        self.duration = duration
        self.user_properties = list(user_properties or [])
        self.sections = list(sections or [])
        if wasxfail is not None:
            self.wasxfail = wasxfail
        self.capstdout = capstdout
        self.capstderr = capstderr
        self.caplog = caplog
        self._message = message
        self._reason = reason

    @property
    def passed(self) -> bool:
        return self.outcome == "passed"

    @property
    def failed(self) -> bool:
        return self.outcome == "failed"

    @property
    def skipped(self) -> bool:
        return self.outcome == "skipped"

    @property
    def longreprtext(self) -> str:
        return "" if self.longrepr is None else str(self.longrepr)


class _CallSpec:
    def __init__(self, params: Dict[str, Any], id_str: str) -> None:
        self.params = dict(params)
        self.id = id_str


class _TestNode:
    def __init__(
        self,
        nodeid: str,
        name: str,
        rel_path: str,
        abs_path: str,
        module: types.ModuleType,
        cls: Optional[type],
        func: Callable[..., Any],
        marks: List[Any],
        callspec_params: Dict[str, Any],
        indirect_params: Dict[str, Any],
        fixture_param_choices: Dict[Any, Tuple[int, Any]],
        is_unittest: bool,
        config: _KytoConfigObj,
        session: Optional[_Session] = None,
        conftests: Optional[List[Dict[str, Any]]] = None,
        fixturenames: Optional[List[str]] = None,
        callspec_param_scopes: Optional[Dict[str, str]] = None,
        scoped_param_keys: Optional[Dict[str, List[Any]]] = None,
        active_param_keys: Optional[Dict[Any, Any]] = None,
    ) -> None:
        self.nodeid = nodeid
        self.name = name
        self.rel_path = rel_path
        self.abs_path = abs_path
        self.path = pathlib.Path(abs_path)
        self.fspath = str(abs_path)
        self.module = module
        self.cls = cls
        self.function = func
        self.own_markers = list(marks)
        self.callspec_params = callspec_params
        self.callspec_param_scopes: Dict[str, str] = dict(callspec_param_scopes or {})
        self.indirect_params = indirect_params
        self.fixture_param_choices = fixture_param_choices
        self.scoped_param_keys: Dict[str, List[Any]] = dict(scoped_param_keys or {})
        self.active_param_keys: Dict[Any, Any] = dict(active_param_keys or {})
        self.is_unittest = is_unittest
        self.config = config
        self.session = session
        self._conftests: List[Dict[str, Any]] = list(conftests or [])
        self.fixturenames: List[str] = list(fixturenames or [])
        self.user_properties: List[Tuple[str, Any]] = []
        self.stash = _Stash()
        self._instance: Any = None

        try:
            _, lineno = inspect.getsourcelines(func)
        except Exception:
            lineno = None
        domain = f"{cls.__name__}.{name}" if cls is not None else name
        self.location: Tuple[str, Optional[int], str] = (rel_path, lineno, domain)

        merged_params = dict(callspec_params)
        merged_params.update(indirect_params)
        for k, (_, v) in fixture_param_choices.items():
            if isinstance(k, str):
                merged_params.setdefault(k, v)
        if merged_params:
            id_part = name[name.find("[") + 1 : -1] if "[" in name and name.endswith("]") else ""
            self.callspec = _CallSpec(merged_params, id_part)

        self.keywords: Dict[str, Any] = {m.name: m for m in self.own_markers}
        self.keywords[name] = 1
        if cls is not None:
            self.keywords[cls.__name__] = 1
        self.keywords[os.path.basename(rel_path)] = 1

    def get_class_instance(self) -> Any:
        if self.cls is None:
            return None
        if self._instance is None:
            self._instance = self.cls()
        return self._instance

    def iter_markers(self, name: Optional[str] = None):
        for m in self.own_markers:
            if name is None or m.name == name:
                yield m

    def get_closest_marker(self, name: str) -> Optional[Any]:
        for m in reversed(self.own_markers):
            if m.name == name:
                return m
        return None

    def add_marker(self, marker: Any, append: bool = True) -> None:
        nm = _normalize_mark(marker)
        if nm is None and isinstance(marker, str):
            nm = _ShimMark(marker)
        if nm is not None:
            if append:
                self.own_markers.append(nm)
            else:
                self.own_markers.insert(0, nm)
            self.keywords[nm.name] = nm


class _FixtureRequest:
    def __init__(
        self,
        runner: "_WorkerRunner",
        node: _TestNode,
        scope: str,
        fixturename: Optional[str],
        scope_key: Any,
        param: Any = None,
        has_param: bool = False,
        fixture_stack_idx: Optional[int] = None,
        owner_entry: Optional[_ActiveFixtureEntry] = None,
    ) -> None:
        self._runner = runner
        self.node = node
        self.scope = scope
        self.fixturename = fixturename
        self._scope_key = scope_key
        self._fixture_stack_idx = fixture_stack_idx
        self._owner_entry = owner_entry
        if has_param:
            self.param = param
        self.config = node.config
        self.session = node.session
        self.module = node.module
        self.cls = node.cls
        self.function = node.function
        self.path = node.path
        self.fspath = node.fspath

    def addfinalizer(self, finalizer: Callable[[], Any]) -> None:
        if self._owner_entry is not None:
            self._owner_entry.finalizers.append(finalizer)
        else:
            self._runner.add_finalizer(self.scope, self._scope_key, finalizer)

    def getfixturevalue(self, argname: str) -> Any:
        max_idx: Optional[int] = None
        if argname == self.fixturename and self._fixture_stack_idx is not None:
            max_idx = self._fixture_stack_idx - 1
        return self._runner.resolve_fixture(
            argname,
            self.node,
            requesting_scope=self.scope,
            max_stack_idx=max_idx,
            requester_entry=self._owner_entry,
        )


# ---------------------------------------------------------------------------
# Metafunc (basic support for `pytest_generate_tests`)
# ---------------------------------------------------------------------------

class _Metafunc:
    def __init__(self, func: Callable[..., Any], fixturenames: List[str], module: types.ModuleType, cls: Optional[type], config: _KytoConfigObj) -> None:
        self.function = func
        self.fixturenames = list(fixturenames)
        self.module = module
        self.cls = cls
        self.config = config
        self.calls: List[Tuple[List[str], List[Any], Any, Any, Optional[str]]] = []

    def parametrize(self, argnames: Any, argvalues: Iterable[Any], indirect: Any = False, ids: Any = None, scope: Any = None) -> None:
        if isinstance(argnames, str):
            names = [a.strip() for a in argnames.split(",") if a.strip()]
        else:
            names = list(argnames)
        sc = str(scope) if scope is not None and str(scope) in SCOPE_ORDER else None
        self.calls.append((names, list(argvalues), ids, indirect, sc))


# ---------------------------------------------------------------------------
# Rewritten Source Import Hook & `pytest.register_assert_rewrite` AST Rewriter
# ---------------------------------------------------------------------------

_AST_CMP_OPS: Dict[type, str] = {
    ast.Eq: "==",
    ast.NotEq: "!=",
    ast.Lt: "<",
    ast.LtE: "<=",
    ast.Gt: ">",
    ast.GtE: ">=",
    ast.Is: "is",
    ast.IsNot: "is not",
    ast.In: "in",
    ast.NotIn: "not in",
}

_AST_BIN_OPS: Dict[type, str] = {
    ast.Add: "+",
    ast.Sub: "-",
    ast.Mult: "*",
    ast.MatMult: "@",
    ast.Div: "/",
    ast.Mod: "%",
    ast.Pow: "**",
    ast.LShift: "<<",
    ast.RShift: ">>",
    ast.BitOr: "|",
    ast.BitXor: "^",
    ast.BitAnd: "&",
    ast.FloorDiv: "//",
}

_AST_UNARY_OPS: Dict[type, str] = {
    ast.Invert: "~",
    ast.Not: "not",
    ast.UAdd: "+",
    ast.USub: "-",
}


def _ast_is_scope_sensitive(node: ast.AST) -> bool:
    for sub in ast.walk(node):
        if isinstance(sub, (ast.Await, ast.Yield, ast.YieldFrom, ast.NamedExpr)):
            return True
    return False


def _ast_contains_slice(node: ast.AST) -> bool:
    if isinstance(node, ast.Slice):
        return True
    if isinstance(node, ast.Tuple):
        return any(_ast_contains_slice(e) for e in node.elts)
    return False


def _ast_is_rewritable_call(call: ast.Call) -> bool:
    if any(isinstance(a, ast.Starred) for a in call.args):
        return False
    if any(kw.arg is None for kw in call.keywords):
        return False
    if isinstance(call.func, ast.Name) and call.func.id in ("super", "locals", "vars", "eval", "exec"):
        return False
    if isinstance(call.func, ast.Attribute) and isinstance(call.func.value, ast.Call):
        if isinstance(call.func.value.func, ast.Name) and call.func.value.func.id == "super":
            return False
    return True


def _ast_unparse_label(node: ast.AST) -> str:
    try:
        return " ".join(ast.unparse(node).split())
    except Exception:
        return ""


class _PythonAssertRewriter(ast.NodeTransformer):
    """Stdlib AST assertion rewriter for `pytest.register_assert_rewrite(...)` helper modules."""

    def _rt_call(self, method: str, args: List[ast.expr]) -> ast.Call:
        return ast.Call(
            func=ast.Attribute(
                value=ast.Name(id="__kyto_rt__", ctx=ast.Load()),
                attr=method,
                ctx=ast.Load(),
            ),
            args=args,
            keywords=[],
        )

    def _thunk(self, expr: ast.expr) -> ast.Lambda:
        return ast.Lambda(
            args=ast.arguments(posonlyargs=[], args=[], kwonlyargs=[], kw_defaults=[], defaults=[]),
            body=expr,
        )

    def _rewrite_subexpr(self, expr: ast.expr, depth: int = 0) -> ast.expr:
        if depth >= 6:
            return self._rt_call("e_val", [expr, ast.Constant(_ast_unparse_label(expr))])
        if isinstance(expr, ast.Constant):
            return expr
        if isinstance(expr, ast.Name):
            return self._rt_call("e_val", [expr, ast.Constant(expr.id)])
        if isinstance(expr, ast.Attribute):
            return self._rt_call("e_attr", [self._rewrite_subexpr(expr.value, depth + 1), ast.Constant(expr.attr)])
        if isinstance(expr, ast.Subscript) and not _ast_contains_slice(expr.slice):
            return self._rt_call(
                "e_sub",
                [self._rewrite_subexpr(expr.value, depth + 1), self._rewrite_subexpr(expr.slice, depth + 1)],
            )
        if isinstance(expr, ast.Call) and _ast_is_rewritable_call(expr):
            fn_node = expr.func if isinstance(expr.func, ast.Name) else self._rewrite_subexpr(expr.func, depth + 1)
            args_t = ast.Tuple(elts=[self._rewrite_subexpr(a, depth + 1) for a in expr.args], ctx=ast.Load())
            kws_l = ast.List(
                elts=[
                    ast.Tuple(elts=[ast.Constant(kw.arg or ""), self._rewrite_subexpr(kw.value, depth + 1)], ctx=ast.Load())
                    for kw in expr.keywords
                ],
                ctx=ast.Load(),
            )
            return self._rt_call("e_call", [fn_node, args_t, kws_l, ast.Constant(_ast_unparse_label(expr.func))])
        if isinstance(expr, ast.BinOp) and type(expr.op) in _AST_BIN_OPS:
            return self._rt_call(
                "e_bin",
                [
                    self._rewrite_subexpr(expr.left, depth + 1),
                    ast.Constant(_AST_BIN_OPS[type(expr.op)]),
                    self._rewrite_subexpr(expr.right, depth + 1),
                ],
            )
        if isinstance(expr, ast.UnaryOp) and type(expr.op) in _AST_UNARY_OPS:
            return self._rt_call(
                "e_unary",
                [ast.Constant(_AST_UNARY_OPS[type(expr.op)]), self._rewrite_subexpr(expr.operand, depth + 1)],
            )
        if isinstance(expr, ast.Compare) and len(expr.ops) == 1 and len(expr.comparators) == 1:
            op_s = _AST_CMP_OPS.get(type(expr.ops[0]))
            if op_s is not None:
                return self._rt_call(
                    "e_cmp",
                    [
                        self._rewrite_subexpr(expr.left, depth + 1),
                        ast.Constant(op_s),
                        self._rewrite_subexpr(expr.comparators[0], depth + 1),
                    ],
                )
        if isinstance(expr, ast.BoolOp) and not any(_ast_is_scope_sensitive(v) for v in expr.values):
            op_s = "and" if isinstance(expr.op, ast.And) else "or"
            thunks = ast.List(
                elts=[self._thunk(self._rewrite_subexpr(v, depth + 1)) for v in expr.values],
                ctx=ast.Load(),
            )
            return self._rt_call("e_boolop", [ast.Constant(op_s), thunks])
        return self._rt_call("e_val", [expr, ast.Constant(_ast_unparse_label(expr))])

    def visit_Assert(self, node: ast.Assert) -> ast.AST:
        if node.msg is not None and _ast_is_scope_sensitive(node.msg):
            return node
        msg_node: ast.expr = ast.Constant(None) if node.msg is None else self._thunk(node.msg)
        full_lbl = ast.Constant(_ast_unparse_label(node.test))
        test = node.test

        call_expr: ast.expr
        if isinstance(test, ast.Compare) and len(test.ops) == 1 and len(test.comparators) == 1:
            op_s = _AST_CMP_OPS.get(type(test.ops[0]), "==")
            call_expr = self._rt_call(
                "assert_cmp",
                [
                    self._rewrite_subexpr(test.left),
                    ast.Constant(op_s),
                    self._rewrite_subexpr(test.comparators[0]),
                    ast.Constant(_ast_unparse_label(test.left)),
                    ast.Constant(_ast_unparse_label(test.comparators[0])),
                    full_lbl,
                    msg_node,
                ],
            )
        elif (
            isinstance(test, ast.Compare)
            and len(test.ops) > 1
            and not any(_ast_is_scope_sensitive(c) for c in test.comparators)
        ):
            steps = ast.List(
                elts=[
                    ast.Tuple(
                        elts=[
                            ast.Constant(_AST_CMP_OPS.get(type(op), "==")),
                            self._thunk(self._rewrite_subexpr(c)),
                            ast.Constant(_ast_unparse_label(c)),
                        ],
                        ctx=ast.Load(),
                    )
                    for op, c in zip(test.ops, test.comparators)
                ],
                ctx=ast.Load(),
            )
            call_expr = self._rt_call(
                "assert_chain",
                [
                    self._rewrite_subexpr(test.left),
                    steps,
                    ast.Constant(_ast_unparse_label(test.left)),
                    full_lbl,
                    msg_node,
                ],
            )
        elif isinstance(test, ast.UnaryOp) and isinstance(test.op, ast.Not):
            call_expr = self._rt_call(
                "assert_not",
                [
                    self._rewrite_subexpr(test.operand),
                    ast.Constant(_ast_unparse_label(test.operand)),
                    full_lbl,
                    msg_node,
                ],
            )
        elif isinstance(test, ast.BoolOp) and not any(_ast_is_scope_sensitive(v) for v in test.values):
            op_s = "and" if isinstance(test.op, ast.And) else "or"
            thunks = ast.List(
                elts=[self._thunk(self._rewrite_subexpr(v)) for v in test.values],
                ctx=ast.Load(),
            )
            labels = ast.List(
                elts=[ast.Constant(_ast_unparse_label(v)) for v in test.values],
                ctx=ast.Load(),
            )
            call_expr = self._rt_call(
                "assert_boolop",
                [ast.Constant(op_s), thunks, labels, full_lbl, msg_node],
            )
        elif isinstance(test, ast.Call) and _ast_is_rewritable_call(test):
            fn_node = test.func if isinstance(test.func, ast.Name) else self._rewrite_subexpr(test.func)
            args_t = ast.Tuple(elts=[self._rewrite_subexpr(a) for a in test.args], ctx=ast.Load())
            kws_l = ast.List(
                elts=[
                    ast.Tuple(elts=[ast.Constant(kw.arg or ""), self._rewrite_subexpr(kw.value)], ctx=ast.Load())
                    for kw in test.keywords
                ],
                ctx=ast.Load(),
            )
            arg_lbls = ast.List(elts=[ast.Constant(_ast_unparse_label(a)) for a in test.args], ctx=ast.Load())
            call_expr = self._rt_call(
                "assert_call",
                [fn_node, args_t, kws_l, ast.Constant(_ast_unparse_label(test.func)), arg_lbls, full_lbl, msg_node],
            )
        else:
            call_expr = self._rt_call("assert_truthy", [self._rewrite_subexpr(test), full_lbl, msg_node])

        new_stmt = ast.Expr(value=call_expr)
        ast.copy_location(new_stmt, node)
        ast.fix_missing_locations(new_stmt)
        # Ensure all generated sub-nodes carry the original assert line number for exact tracebacks!
        for sub in ast.walk(new_stmt):
            if hasattr(sub, "lineno"):
                sub.lineno = node.lineno  # type: ignore[attr-defined]
        return new_stmt


def _rewrite_python_ast_asserts(source: str, filename: str) -> types.CodeType:
    tree = ast.parse(source, filename=filename)
    tree = _PythonAssertRewriter().visit(tree)
    ast.fix_missing_locations(tree)
    return compile(tree, filename, "exec", dont_inherit=True)


class _RewrittenLoader(importlib.abc.SourceLoader):
    def __init__(self, fullname: str, path: str, source: str) -> None:
        self.fullname = fullname
        self.path = path
        self.source = source

    def get_filename(self, fullname: str) -> str:
        return self.path

    def get_data(self, path: str) -> bytes:
        return self.source.encode("utf-8")

    def exec_module(self, module: types.ModuleType) -> None:
        module.__dict__["__kyto_rt__"] = __kyto_rt__
        code = compile(self.source, self.path, "exec", dont_inherit=True)
        exec(code, module.__dict__)


class _RewrittenASTLoader(importlib.abc.Loader):
    """Loader for helper modules registered via `pytest.register_assert_rewrite(...)`."""

    def __init__(self, fullname: str, path: str, code: types.CodeType, orig_lines: List[str]) -> None:
        self.fullname = fullname
        self.path = path
        self.code = code
        self.orig_lines = orig_lines

    def create_module(self, spec: Any) -> None:
        return None

    def exec_module(self, module: types.ModuleType) -> None:
        real = os.path.realpath(self.path)
        size = sum(len(l) for l in self.orig_lines)
        linecache.cache[self.path] = (size, None, self.orig_lines, self.path)
        if real != self.path:
            linecache.cache[real] = (size, None, self.orig_lines, real)
        module.__dict__["__kyto_rt__"] = __kyto_rt__
        exec(self.code, module.__dict__)


class _RewrittenMetaFinder(importlib.abc.MetaPathFinder):
    def __init__(self) -> None:
        self.by_path: Dict[str, str] = {}
        self.registered_modules: List[str] = []
        self._rewritten_modnames: set = set()
        self._in_find: bool = False

    def register(self, abs_path: str, rewritten_source: str) -> None:
        self.by_path[os.path.realpath(abs_path)] = rewritten_source

    def register_module_names(self, *names: str) -> None:
        for name in names:
            if name not in self.registered_modules:
                self.registered_modules.append(name)
            if name in sys.modules and name not in self._rewritten_modnames:
                warnings.warn(
                    f"Module already imported so cannot be rewritten: {name}",
                    UserWarning,
                    stacklevel=3,
                )

    def _matches_registered(self, fullname: str) -> bool:
        for reg in self.registered_modules:
            if fullname == reg or fullname.startswith(reg + "."):
                return True
        return False

    def find_spec(self, fullname: str, path: Any, target: Any = None):
        if self._in_find:
            return None
        self._in_find = True
        try:
            spec = importlib.machinery.PathFinder.find_spec(fullname, path, target)
            if spec is None or not spec.origin:
                return None
            real = os.path.realpath(spec.origin)
            src = self.by_path.get(real)
            if src is not None:
                self._rewritten_modnames.add(fullname)
                spec.loader = _RewrittenLoader(fullname, spec.origin, src)
                return spec
            if self._matches_registered(fullname) and spec.origin.endswith(".py") and os.path.isfile(real):
                try:
                    with open(real, "r", encoding="utf-8") as fh:
                        orig_src = fh.read()
                    orig_lines = orig_src.splitlines(keepends=True)
                    code = _rewrite_python_ast_asserts(orig_src, spec.origin)
                    self._rewritten_modnames.add(fullname)
                    spec.loader = _RewrittenASTLoader(fullname, spec.origin, code, orig_lines)
                    return spec
                except Exception:
                    return None
            return None
        finally:
            self._in_find = False


# ---------------------------------------------------------------------------
# Traceback Formatter
# ---------------------------------------------------------------------------

_WORKER_FILE = os.path.realpath(__file__)


def _format_traceback(exc_type: type, exc_val: BaseException, exc_tb: Any, style: str, rootdir: str) -> Tuple[str, str]:
    short_msg = f"{exc_type.__name__}: {exc_val}" if str(exc_val) else exc_type.__name__
    if style == "no":
        return short_msg, ""

    # Filter out worker internal frames and frames marked `__tracebackhide__ = True`.
    frames = []
    tb = exc_tb
    while tb is not None:
        frame = tb.tb_frame
        fname = os.path.realpath(frame.f_code.co_filename)
        hidden = frame.f_locals.get("__tracebackhide__", False)
        if fname != _WORKER_FILE and not hidden:
            frames.append((frame, tb.tb_lineno))
        tb = tb.tb_next

    if not frames and exc_tb is not None:
        # Fallback if everything was filtered
        tb = exc_tb
        while tb is not None:
            frames.append((tb.tb_frame, tb.tb_lineno))
            tb = tb.tb_next

    def rel_file(f: str) -> str:
        try:
            return os.path.relpath(f, rootdir)
        except ValueError:
            return f

    if style == "line":
        if frames:
            f, ln = frames[-1]
            first_line = str(exc_val).splitlines()[0] if str(exc_val) else ""
            detail = f"{exc_type.__name__}: {first_line}" if first_line else exc_type.__name__
            return short_msg, f"{rel_file(f.f_code.co_filename)}:{ln}: {detail}"
        return short_msg, short_msg

    lines: List[str] = []
    for idx, (frame, lineno) in enumerate(frames):
        raw_fn = frame.f_code.co_filename
        display_fn = rel_file(raw_fn)
        func_name = frame.f_code.co_name
        src_line = linecache.getline(raw_fn, lineno).rstrip("\n")

        if style == "long":
            lines.append(f"{display_fn}:{lineno}: in {func_name}")
            start_ln = max(1, lineno - 2)
            end_ln = lineno + 2
            for ln in range(start_ln, end_ln + 1):
                txt = linecache.getline(raw_fn, ln).rstrip("\n")
                if not txt and ln != lineno:
                    continue
                prefix = "> " if ln == lineno else "  "
                lines.append(f"{prefix}{txt}")
        else:
            # short style
            lines.append(f"{display_fn}:{lineno}: in {func_name}")
            if src_line.strip():
                lines.append(f"    {src_line.strip()}")

        if idx == len(frames) - 1:
            exc_lines = str(exc_val).splitlines()
            if exc_lines:
                lines.append(f"E   {exc_type.__name__}: {exc_lines[0]}")
                for extra in exc_lines[1:]:
                    lines.append(f"E   {extra}")
            else:
                lines.append(f"E   {exc_type.__name__}")

    return short_msg, "\n".join(lines)


# ---------------------------------------------------------------------------
# Worker Runner Engine
# ---------------------------------------------------------------------------

_WARNING_ACTIONS = ("default", "error", "ignore", "always", "module", "once")


def _resolve_warning_category(cat_name: str) -> type:
    if not cat_name:
        return Warning
    if "." not in cat_name:
        import builtins

        cand = getattr(builtins, cat_name, None)
        if cand is None:
            pt = sys.modules.get("pytest")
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


class _WorkerRunner:
    def __init__(self, send_fn: Callable[[Dict[str, Any]], None]) -> None:
        self.send = send_fn
        self.rootdir = os.getcwd()
        self.import_mode = "prepend"
        self.capture = True
        self.tb_style = "short"
        self.xfail_strict = False
        self.k_expr: Optional[_FilterExpr] = None
        self.m_expr: Optional[_FilterExpr] = None
        self.lastfailed_set: Optional[set] = None
        self.failed_first_rank: Dict[str, int] = {}

        (
            self.skipped_types,
            self.failed_types,
            self.xfailed_types,
            self.exit_types,
            self.usage_error_types,
        ) = _get_outcome_classes()

        global _ACTIVE_REWRITE_FINDER
        self.finder = _RewrittenMetaFinder()
        _ACTIVE_REWRITE_FINDER = self.finder
        sys.meta_path.insert(0, self.finder)
        __kyto_rt__.bind_runner(self)
        self._active_conftest_ids: Optional[set] = None

        self.conftest_cache: Dict[str, types.ModuleType] = {}
        self.conftest_fixtures_cache: Dict[str, List[_FixtureDef]] = {}

        self.tmp_path_factory = _TmpPathFactory()
        self.user_cache: Optional[_UserCache] = None
        self.parser = _Parser()
        self.hook_manager = _HookManager()
        self._fallback_auto: bool = False
        self._suppressed_plugins: set = set()
        self.config_obj: Optional[_KytoConfigObj] = None
        self.session: Optional[_Session] = None
        self._configured = False
        self._session_started = False
        self._extra_args: List[str] = []

        # Built-in plugin state
        self.randomly_seed: Optional[int] = None
        self.randomly_reorganize: bool = True
        self.randomly_reset_seed: bool = True
        self.cov_tracer: Optional[_KytoCoverageTracer] = None
        self.worker_id: str = "master"

        # Warnings state
        self._config_filterwarnings: List[str] = []
        self._cli_pythonwarnings: List[str] = []
        self._current_warning_nodeid: str = "session"
        self._orig_showwarning: Any = None
        self._base_warning_filters: List[Any] = list(warnings.filters)

        # Interactive debugger (`--pdb`, `--pdbcls`, `--trace`, `breakpoint()`) state
        self.pdb_enabled: bool = False
        self.trace_enabled: bool = False
        self._pdb_cls: type = pdb.Pdb
        self._pdb_quit_requested: bool = False
        self._orig_breakpointhook: Any = None

        # Logging (`--log-cli-level`, `--log-level`, per-test `caplog`) state
        self._log_cli_level: Optional[int] = None
        self._log_cli_format: Optional[str] = None
        self._log_cli_date_format: Optional[str] = None
        self._log_level: Optional[int] = None
        self._log_format: Optional[str] = None
        self._log_date_format: Optional[str] = None
        self._live_log_handler: Optional[_LiveLogHandler] = None
        self._saved_root_log_level: Optional[int] = None
        self._current_log_nodeid: str = "session"
        self._current_log_phase: str = "setup"

        # Active fixture entries & standalone scope finalizers per scope:
        # scope -> { scope_key -> [_ActiveFixtureEntry, ...] } (in creation order)
        self.scope_entries: Dict[str, Dict[Any, List[_ActiveFixtureEntry]]] = {
            s: {} for s in SCOPE_ORDER
        }
        # scope -> { scope_key -> [finalizer_fn, ...] } (standalone finalizers, e.g. xunit/request)
        self.scope_finalizers: Dict[str, Dict[Any, List[Callable[[], Any]]]] = {
            s: {} for s in SCOPE_ORDER
        }
        self.active_scope_keys: Dict[str, Any] = {
            "session": "session",
            "package": None,
            "module": None,
            "class": None,
            "function": None,
        }

        # Active per-test handles
        self._active_capsys: Optional[_CapSys] = None
        self._active_capfd: Optional[_CapFD] = None
        self._active_caplog: Optional[_CapLog] = None
        self._active_subtests: Optional[_Subtests] = None
        self._active_loop: Optional[asyncio.AbstractEventLoop] = None

        # Built-in fixture registry
        self.builtin_fixtures = self._make_builtin_fixtures()
        self._current_fixture_map: Dict[str, List[_FixtureDef]] = {}
        self._resolving_stack: List[Tuple[str, int]] = []

    def _get_event_loop(self) -> asyncio.AbstractEventLoop:
        if self._active_loop is None or self._active_loop.is_closed():
            self._active_loop = asyncio.new_event_loop()
            asyncio.set_event_loop(self._active_loop)
        return self._active_loop

    def _make_builtin_fixtures(self) -> Dict[str, _FixtureDef]:
        def fx_tmp_path_factory():
            return self.tmp_path_factory

        def fx_tmp_path(request: _FixtureRequest):
            return self.tmp_path_factory.mktemp(request.node.name)

        def fx_tmpdir_factory():
            return self.tmp_path_factory

        def fx_tmpdir(tmp_path: pathlib.Path):
            return _LegacyTmpDir(tmp_path)

        def fx_monkeypatch():
            mp = _KytoMonkeyPatch()
            yield mp
            mp.undo()

        def fx_capsys():
            if self._active_capsys is not None:
                yield self._active_capsys
                return
            cs = _CapSys()
            cs.start()
            self._active_capsys = cs
            try:
                yield cs
            finally:
                cs.stop()
                self._active_capsys = None

        def fx_capfd():
            # Pause sys capture if active so fd capture sees prints
            prev_cs = self._active_capsys
            if prev_cs is not None and prev_cs._active:
                sys.stdout = _REAL_STDOUT
                sys.stderr = _REAL_STDERR
            cf = _CapFD()
            cf.start()
            self._active_capfd = cf
            try:
                yield cf
            finally:
                cf.stop()
                self._active_capfd = None
                if prev_cs is not None and prev_cs._active:
                    sys.stdout = prev_cs._out
                    sys.stderr = prev_cs._err

        def fx_caplog():
            if self._active_caplog is not None:
                yield self._active_caplog
                return
            cl = _CapLog(
                level=self._log_level,
                fmt=self._log_format,
                datefmt=self._log_date_format,
            )
            try:
                yield cl
            finally:
                cl.finish()

        def fx_recwarn():
            rw = _RecWarn()
            try:
                yield rw
            finally:
                rw.finish()

        def fx_cache():
            return self.user_cache

        def fx_mocker():
            m = _MockerFixture()
            try:
                yield m
            finally:
                m.stopall()

        def fx_subtests(request: _FixtureRequest):
            if self._active_subtests is not None:
                return self._active_subtests
            st = _Subtests(self, request.node)
            self._active_subtests = st
            return st

        def fx_pytestconfig():
            return self.config_obj

        return {
            "tmp_path_factory": _FixtureDef("tmp_path_factory", fx_tmp_path_factory, scope="session", is_builtin=True),
            "tmp_path": _FixtureDef("tmp_path", fx_tmp_path, scope="function", is_builtin=True),
            "tmpdir_factory": _FixtureDef("tmpdir_factory", fx_tmpdir_factory, scope="session", is_builtin=True),
            "tmpdir": _FixtureDef("tmpdir", fx_tmpdir, scope="function", is_builtin=True),
            "monkeypatch": _FixtureDef("monkeypatch", fx_monkeypatch, scope="function", is_builtin=True),
            "capsys": _FixtureDef("capsys", fx_capsys, scope="function", is_builtin=True),
            "capfd": _FixtureDef("capfd", fx_capfd, scope="function", is_builtin=True),
            "caplog": _FixtureDef("caplog", fx_caplog, scope="function", is_builtin=True),
            "recwarn": _FixtureDef("recwarn", fx_recwarn, scope="function", is_builtin=True),
            "cache": _FixtureDef("cache", fx_cache, scope="session", is_builtin=True),
            "mocker": _FixtureDef("mocker", fx_mocker, scope="function", is_builtin=True),
            "class_mocker": _FixtureDef("class_mocker", fx_mocker, scope="class", is_builtin=True),
            "module_mocker": _FixtureDef("module_mocker", fx_mocker, scope="module", is_builtin=True),
            "package_mocker": _FixtureDef("package_mocker", fx_mocker, scope="package", is_builtin=True),
            "session_mocker": _FixtureDef("session_mocker", fx_mocker, scope="session", is_builtin=True),
            "subtests": _FixtureDef("subtests", fx_subtests, scope="function", is_builtin=True),
            "pytestconfig": _FixtureDef("pytestconfig", fx_pytestconfig, scope="session", is_builtin=True),
        }

    def _register_builtin_filter_plugin(self) -> None:
        runner = self

        class _BuiltinFilterPlugin:
            def pytest_collection_modifyitems(self, session: _Session, config: _KytoConfigObj, items: List[_TestNode]) -> None:
                if runner.m_expr is None and runner.k_expr is None:
                    return
                selected: List[_TestNode] = []
                deselected: List[_TestNode] = []
                for node in items:
                    mark_names = [m.name for m in node.own_markers]
                    if runner.m_expr is not None and not runner.m_expr.eval_markers(mark_names):
                        deselected.append(node)
                        continue
                    if runner.k_expr is not None:
                        kw_names = [k.lower() for k in node.keywords.keys()]
                        if not runner.k_expr.eval_keywords(node.nodeid.lower(), kw_names):
                            deselected.append(node)
                            continue
                    selected.append(node)
                if deselected:
                    config.hook.pytest_deselected(items=deselected)
                    items[:] = selected

        self.hook_manager.register_plugin(_BuiltinFilterPlugin(), is_builtin=True)

    def _showwarning_hook(
        self,
        message: Any,
        category: type,
        filename: str,
        lineno: int,
        file: Any = None,
        line: Optional[str] = None,
    ) -> None:
        # Respect explicit `file=` writes if someone explicitly calls warnings.showwarning(..., file=buf)
        if file is not None:
            if self._orig_showwarning is not None:
                self._orig_showwarning(message, category, filename, lineno, file=file, line=line)
            return
        src_line = line if line is not None else linecache.getline(filename, lineno)
        try:
            rel_fn = os.path.relpath(filename, self.rootdir)
        except ValueError:
            rel_fn = filename
        self.send(
            {
                "event": "warning",
                "nodeid": self._current_warning_nodeid,
                "filename": rel_fn,
                "lineno": int(lineno or 0),
                "category": getattr(category, "__name__", str(category)),
                "message": str(message),
                "source_line": src_line.strip() if src_line else "",
            }
        )

    def _configure_warning_filters(self) -> None:
        """Install pytest-compatible warning filter precedence: defaults -> config filterwarnings -> CLI -W."""
        warnings.filters[:] = list(self._base_warning_filters)
        # Match pytest: enable DeprecationWarning / PendingDeprecationWarning / ImportWarning / ResourceWarning by default
        warnings.simplefilter("default")

        # Gather config filterwarnings (including any added dynamically via `config.addinivalue_line`)
        cfg_filters: List[str] = list(self._config_filterwarnings)
        if self.config_obj is not None:
            raw_ini = self.config_obj._ini_values.get("filterwarnings")
            if isinstance(raw_ini, list):
                for item in raw_ini:
                    s = str(item).strip()
                    if s and s not in cfg_filters:
                        cfg_filters.append(s)
            elif isinstance(raw_ini, str):
                for line in raw_ini.splitlines():
                    s = line.strip()
                    if s and s not in cfg_filters:
                        cfg_filters.append(s)

        _apply_parsed_warning_filters(cfg_filters)
        _apply_parsed_warning_filters(self._cli_pythonwarnings)

        if self._orig_showwarning is None:
            self._orig_showwarning = warnings.showwarning
        warnings.showwarning = self._showwarning_hook

    def _make_pdb_instance(self) -> Any:
        runner = self
        base_cls = self._pdb_cls

        class _KytoPdb(base_cls):  # type: ignore[valid-type,misc]
            def interaction(self, frame: Any, tb: Any) -> Any:
                with runner._suspend_capture_for_pdb():
                    return super().interaction(frame, tb)

        try:
            return _KytoPdb(stdin=_REAL_STDIN, stdout=_REAL_STDOUT)
        except TypeError:
            return _KytoPdb()

    @contextlib.contextmanager
    def _suspend_capture_for_pdb(self):
        prev_cs = self._active_capsys
        prev_cf = self._active_capfd
        cs_was_active = prev_cs is not None and prev_cs._active
        cf_was_active = prev_cf is not None and prev_cf._active
        saved_stdin = sys.stdin
        saved_stdout = sys.stdout
        saved_stderr = sys.stderr

        if cf_was_active and prev_cf is not None:
            prev_cf.stop()
        if cs_was_active and prev_cs is not None:
            prev_cs._active = False
        sys.stdin = _REAL_STDIN
        sys.stdout = _REAL_STDOUT
        sys.stderr = _REAL_STDERR
        self.send({"event": "pdb_enter"})
        try:
            yield (_REAL_STDIN, _REAL_STDOUT)
        finally:
            try:
                _REAL_STDOUT.flush()
                _REAL_STDERR.flush()
            except Exception:
                pass
            self.send({"event": "pdb_exit"})
            sys.stdin = saved_stdin
            sys.stdout = saved_stdout
            sys.stderr = saved_stderr
            if cs_was_active and prev_cs is not None:
                prev_cs._active = True
                sys.stdout = prev_cs._out
                sys.stderr = prev_cs._err
            if cf_was_active and prev_cf is not None:
                prev_cf.start()

    def _breakpointhook(self, *args: Any, **kwargs: Any) -> None:
        dbg = self._make_pdb_instance()
        frame = sys._getframe().f_back
        dbg.set_trace(frame)

    def _enter_post_mortem(self, node: _TestNode, phase: str, exc: BaseException) -> None:
        msg, lr = _format_traceback(type(exc), exc, exc.__traceback__, self.tb_style, self.rootdir)
        with self._suspend_capture_for_pdb() as (_real_in, real_out):
            banner = f"\n>>>>>>>>>>>>>>>>>>> PDB post_mortem ({node.nodeid} [{phase}]) >>>>>>>>>>>>>>>>>>>\n"
            real_out.write(banner)
            if lr:
                real_out.write(lr + "\n")
            elif msg:
                real_out.write(msg + "\n")
            real_out.flush()
            try:
                dbg = self._pdb_cls(stdin=_REAL_STDIN, stdout=_REAL_STDOUT)
            except TypeError:
                dbg = self._pdb_cls()
            dbg.reset()
            try:
                dbg.interaction(None, exc.__traceback__)
            except bdb.BdbQuit:
                self._pdb_quit_requested = True
            if getattr(dbg, "quitting", False):
                self._pdb_quit_requested = True

    def _configure_pdb_and_logging(self, cmd: Dict[str, Any]) -> None:
        self.pdb_enabled = bool(cmd.get("pdb", False))
        self.trace_enabled = bool(cmd.get("trace", False))
        self._pdb_quit_requested = False

        pdbcls_spec = cmd.get("pdbcls")
        if pdbcls_spec:
            if ":" not in pdbcls_spec:
                raise _KytoUsageError(
                    f"--pdbcls must be formatted as modulename:classname, got {pdbcls_spec!r}"
                )
            mod_name, cls_name = pdbcls_spec.rsplit(":", 1)
            try:
                mod = importlib.import_module(mod_name)
                cls_obj = getattr(mod, cls_name)
            except Exception as exc:
                raise _KytoUsageError(f"failed to load --pdbcls {pdbcls_spec!r}: {exc}") from exc
            self._pdb_cls = cls_obj
        else:
            self._pdb_cls = pdb.Pdb

        if self._orig_breakpointhook is None:
            self._orig_breakpointhook = sys.breakpointhook
        sys.breakpointhook = self._breakpointhook

        # Configure live CLI logging (`--log-cli-level`) & captured logging (`--log-level`)
        self._log_cli_level = _parse_log_level(cmd.get("log_cli_level"))
        self._log_cli_format = cmd.get("log_cli_format")
        self._log_cli_date_format = cmd.get("log_cli_date_format")
        self._log_level = _parse_log_level(cmd.get("log_level"))
        self._log_format = cmd.get("log_format")
        self._log_date_format = cmd.get("log_date_format")

        if self._live_log_handler is not None:
            logging.getLogger().removeHandler(self._live_log_handler)
            self._live_log_handler = None
        if self._log_cli_level is not None:
            root_logger = logging.getLogger()
            if self._saved_root_log_level is None:
                self._saved_root_log_level = root_logger.level
            if root_logger.level == logging.NOTSET or root_logger.level > self._log_cli_level:
                root_logger.setLevel(self._log_cli_level)
            self._live_log_handler = _LiveLogHandler(
                self,
                level=self._log_cli_level,
                fmt=self._log_cli_format,
                datefmt=self._log_cli_date_format,
            )
            root_logger.addHandler(self._live_log_handler)

    def _configure_sys_path(self, pythonpath: Sequence[str]) -> None:
        """Configure `sys.path` honoring `--import-mode=prepend|append|importlib` and `pythonpath`."""
        if self.import_mode == "prepend":
            if self.rootdir not in sys.path:
                sys.path.insert(0, self.rootdir)
        elif self.import_mode == "append":
            if self.rootdir not in sys.path:
                sys.path.append(self.rootdir)
        # In `importlib` mode, do NOT add `rootdir` to `sys.path`!

        # Explicit `pythonpath` ini/toml entries are always prepended (matching pytest's pythonpath plugin).
        for pp in reversed(pythonpath):
            abs_pp = pp if os.path.isabs(pp) else os.path.join(self.rootdir, pp)
            if abs_pp not in sys.path:
                sys.path.insert(0, abs_pp)

    def handle_parse_options(self, cmd: Dict[str, Any]) -> None:
        """Pre-discovery option parsing for custom `pytest_addoption` flags."""
        try:
            self.rootdir = cmd["rootdir"]
            self.import_mode = str(cmd.get("import_mode") or "prepend")
            self._configure_sys_path(cmd.get("pythonpath", []))

            if cmd.get("env_vars"):
                _apply_env_rules(cmd["env_vars"])

            self.user_cache = _UserCache(self.rootdir)
            self.parser = _Parser()
            self.hook_manager = _HookManager()
            self.config_obj = _KytoConfigObj(
                self.rootdir,
                self.user_cache,
                self.parser,
                self.hook_manager,
                ini_values=cmd.get("ini_values"),
                config_file=cmd.get("config_file"),
            )

            self._load_conftests(cmd.get("conftests", []))
            self.hook_manager.call_hook(
                "pytest_addoption",
                {"parser": self.parser, "pluginmanager": self.config_obj.pluginmanager},
                lifo=False,
            )
            tokens = list(cmd.get("tokens", []))
            _, remaining_targets = self.parser.parse_options(tokens, strict_unknown=True)
            self.send(
                {
                    "event": "options_parsed",
                    "ok": True,
                    "error": None,
                    "consumed_args": tokens,
                    "remaining_targets": remaining_targets,
                }
            )
        except self.usage_error_types as exc:
            self.send(
                {
                    "event": "options_parsed",
                    "ok": False,
                    "error": str(exc),
                    "consumed_args": [],
                    "remaining_targets": [],
                }
            )
        except BaseException as exc:
            _, lr = _format_traceback(type(exc), exc, exc.__traceback__, self.tb_style, self.rootdir)
            self.send(
                {
                    "event": "options_parsed",
                    "ok": False,
                    "error": lr or f"{type(exc).__name__}: {exc}",
                    "consumed_args": [],
                    "remaining_targets": [],
                }
            )

    def handle_init(self, cmd: Dict[str, Any]) -> None:
        try:
            self.rootdir = cmd["rootdir"]
            self.import_mode = str(cmd.get("import_mode") or "prepend")
            self.capture = bool(cmd.get("capture", True))
            self.tb_style = cmd.get("tb_style", "short")
            self.xfail_strict = bool(cmd.get("xfail_strict", False))
            self.worker_id = str(cmd.get("worker_id") or "master")
            os.environ["KYTO_WORKER_ID"] = self.worker_id
            self._fallback_auto = bool(cmd.get("fallback_auto", False))
            self._suppressed_plugins = {_norm_plugin_name(p) for p in cmd.get("suppressed_plugins", [])}

            if cmd.get("k_expr"):
                self.k_expr = _FilterExpr.parse(cmd["k_expr"])
            if cmd.get("m_expr"):
                self.m_expr = _FilterExpr.parse(cmd["m_expr"])
            if cmd.get("lastfailed_only") is not None:
                self.lastfailed_set = set(cmd["lastfailed_only"])
            if cmd.get("failed_first"):
                self.failed_first_rank = {nid: i for i, nid in enumerate(cmd["failed_first"])}

            # Configure sys.path respecting `--import-mode` and explicit `pythonpath`
            self._configure_sys_path(cmd.get("pythonpath", []))

            # Runtime safety net for exotic sys.path layouts (Nix, Bazel, custom sitecustomize.py)
            if self._fallback_auto and not os.environ.get("PYTEST_DISABLE_PLUGIN_AUTOLOAD"):
                exotic_reason = _scan_exotic_pytest11_plugins(self._suppressed_plugins)
                if exotic_reason:
                    raise _KytoFallbackRequired(exotic_reason)

            # 1. Apply built-in `pytest-env` rules BEFORE importing conftest.py or tests!
            if cmd.get("env_vars"):
                _apply_env_rules(cmd["env_vars"])

            # 2. Configure `pytest-randomly`
            rseed = cmd.get("randomly_seed")
            self.randomly_seed = int(rseed) if rseed is not None else None
            self.randomly_reorganize = bool(cmd.get("randomly_reorganize", True))
            self.randomly_reset_seed = bool(cmd.get("randomly_reset_seed", True))
            if self.randomly_seed is not None and self.randomly_reset_seed:
                _reseed_random(self.randomly_seed)

            # 3. Start built-in coverage tracer BEFORE importing conftest.py or test modules
            # so module-level defs/imports inside target packages are measured!
            if cmd.get("cov_enabled") and cmd.get("cov_shard_path"):
                self.cov_tracer = _KytoCoverageTracer(
                    rootdir=self.rootdir,
                    source_roots=cmd.get("cov_source_roots", []),
                    omit_patterns=cmd.get("cov_omit", []),
                    shard_path=cmd["cov_shard_path"],
                )
                self.cov_tracer.start()

            self.user_cache = _UserCache(self.rootdir)
            self.parser = _Parser()
            self.hook_manager = _HookManager()
            self._register_builtin_filter_plugin()
            self.config_obj = _KytoConfigObj(
                self.rootdir,
                self.user_cache,
                self.parser,
                self.hook_manager,
                ini_values=cmd.get("ini_values"),
                config_file=cmd.get("config_file"),
                raw_args=cmd.get("raw_args"),
            )
            self.session = _Session(self.config_obj)
            self._extra_args = list(cmd.get("extra_args", []))
            self._config_filterwarnings = list(cmd.get("filterwarnings", []))
            self._cli_pythonwarnings = list(cmd.get("pythonwarnings", []))

            # 4. Load discovered conftest.py files (parent -> child) and run startup hooks:
            #    pytest_addoption -> option parsing -> pytest_configure -> warnings -> pytest_sessionstart
            initial_conftests = cmd.get("conftests", [])
            if initial_conftests:
                loaded_cfs = self._load_conftests(initial_conftests)
                if self._fallback_auto:
                    for cf_mod in loaded_cfs:
                        cf_file = getattr(cf_mod, "__file__", None) or "conftest.py"
                        try:
                            rel_cf = os.path.relpath(cf_file, self.rootdir).replace("\\", "/")
                        except Exception:
                            rel_cf = cf_file
                        pp_reason = _check_mod_pytest_plugins(
                            cf_mod, rel_cf, self._suppressed_plugins
                        )
                        if pp_reason:
                            raise _KytoFallbackRequired(pp_reason)
                    bad_hooks = self.hook_manager.find_unsupported_hooks()
                    if bad_hooks:
                        raise _KytoFallbackRequired(
                            f"conftest defines unsupported hook(s): {', '.join(bad_hooks)}"
                        )

            if self.hook_manager.has_hooks("pytest_addoption"):
                self.hook_manager.call_hook(
                    "pytest_addoption",
                    {"parser": self.parser, "pluginmanager": self.config_obj.pluginmanager},
                    lifo=False,
                )
                ns, _ = self.parser.parse_options(self._extra_args, strict_unknown=True)
                self.config_obj.set_parsed_options(ns)
            elif self._extra_args:
                # Filter out non-flag positionals if any slipped through; reject unknown flags
                bad = [a for a in self._extra_args if a.startswith("-")]
                if bad:
                    raise _KytoUsageError(f"unrecognized arguments: {' '.join(bad)}")

            self.hook_manager.call_hook(
                "pytest_configure",
                {"config": self.config_obj},
                lifo=False,
            )
            self._configured = True

            # Check if pytest_configure dynamically registered plugins with unsupported hooks or hookspecs
            if self._fallback_auto:
                if self.config_obj.pluginmanager._added_hookspecs:
                    raise _KytoFallbackRequired(
                        "pluginmanager.add_hookspecs() registered custom pluggy hookspecs"
                    )
                bad_hooks = self.hook_manager.find_unsupported_hooks()
                if bad_hooks:
                    raise _KytoFallbackRequired(
                        f"registered plugin defines unsupported hook(s): {', '.join(bad_hooks)}"
                    )

            # Configure warning filters after pytest_configure (matching pytest's warnings plugin)
            self._current_warning_nodeid = "config"
            self._configure_warning_filters()

            # Configure interactive pdb/breakpoint() hook and live/captured logging
            self._configure_pdb_and_logging(cmd)

            self.hook_manager.call_hook(
                "pytest_sessionstart",
                {"session": self.session},
                lifo=False,
            )
            self._session_started = True

            self.send({"event": "init_ok"})
        except _KytoFallbackRequired as exc:
            if self.cov_tracer is not None:
                try:
                    self.cov_tracer.stop()
                except Exception:
                    pass
                self.cov_tracer = None
            self.send({"event": "fallback_required", "reason": str(exc)})
        except self.usage_error_types as exc:
            self.send({"event": "init_error", "message": str(exc), "usage_error": True})
        except BaseException as exc:
            msg, lr = _format_traceback(type(exc), exc, exc.__traceback__, self.tb_style, self.rootdir)
            self.send({"event": "init_error", "message": lr or msg, "usage_error": False})

    # ---- Module & Conftest Loading (`prepend`, `append`, `importlib`) ----

    def _compute_module_name(self, abs_path: str) -> Tuple[str, str]:
        """Determine dotted module name respecting `__init__.py` packages, plus sys.path root."""
        p = pathlib.Path(abs_path).resolve()
        parts = [p.stem]
        cur = p.parent
        while (cur / "__init__.py").is_file():
            parts.append(cur.name)
            cur = cur.parent
        parts.reverse()
        return ".".join(parts), str(cur)

    @staticmethod
    def _sanitize_mod_part(part: str) -> str:
        s = re.sub(r"[^A-Za-z0-9_]", "_", part)
        if not s or s[0].isdigit():
            s = f"_{s}"
        return s

    def _compute_importlib_module_name(self, abs_path: str) -> Tuple[str, pathlib.Path]:
        """
        Compute a unique dotted module name for `--import-mode=importlib` without mutating `sys.path`.
        Prefers a matching `sys.path` root INSIDE `rootdir` (e.g., `pythonpath = ["src"]`) for
        PEP 420 namespace packages, otherwise computes relative to `rootdir`.
        Returns `(dotted_name, anchor_dir)`.
        """
        p = pathlib.Path(abs_path).resolve()
        root = pathlib.Path(self.rootdir).resolve()

        # Check explicit sys.path roots inside rootdir (longest matching prefix wins, e.g. `root/src`)
        best_base: Optional[pathlib.Path] = None
        for sp in sys.path:
            if not sp:
                continue
            try:
                sp_path = pathlib.Path(sp).resolve()
                # Only anchor to sys.path entries at or below rootdir (never parent dirs like /tmp!)
                sp_path.relative_to(root)
                p.relative_to(sp_path)
                if best_base is None or len(sp_path.parts) > len(best_base.parts):
                    best_base = sp_path
            except Exception:
                continue

        if best_base is None:
            try:
                p.relative_to(root)
                best_base = root
            except ValueError:
                mod_name, pkg_root = self._compute_module_name(abs_path)
                return mod_name, pathlib.Path(pkg_root)

        rel = p.relative_to(best_base).with_suffix("")
        parts = [self._sanitize_mod_part(part) for part in rel.parts]
        return ".".join(parts), best_base

    def _ensure_importlib_parents(self, mod_name: str, anchor_dir: pathlib.Path, file_path: pathlib.Path) -> None:
        """Create/load parent packages (both regular `__init__.py` and PEP 420 namespace packages) for `importlib` mode."""
        if "." not in mod_name:
            return
        parent_parts = mod_name.split(".")[:-1]
        # Walk directories corresponding to parent_parts relative to file_path.parent
        # Reconstruct exact directory chain from anchor_dir down to file_path.parent
        rel_dir_parts = file_path.parent.relative_to(anchor_dir).parts if file_path.parent != anchor_dir else ()
        cur_dir = anchor_dir
        cur_mod_name = ""
        for idx, part in enumerate(parent_parts):
            cur_mod_name = f"{cur_mod_name}.{part}" if cur_mod_name else part
            if idx < len(rel_dir_parts):
                cur_dir = cur_dir / rel_dir_parts[idx]
            if cur_mod_name in sys.modules:
                continue
            # Try standard import first if anchor is on sys.path (e.g. `src/` namespace package)
            init_py = cur_dir / "__init__.py"
            if init_py.is_file():
                pkg_mod = types.ModuleType(cur_mod_name)
                pkg_mod.__file__ = str(init_py)
                pkg_mod.__path__ = [str(cur_dir)]
                pkg_mod.__package__ = cur_mod_name
                pkg_mod.__spec__ = importlib.util.spec_from_file_location(
                    cur_mod_name,
                    str(init_py),
                    submodule_search_locations=[str(cur_dir)],
                )
                pkg_mod.__dict__["__kyto_rt__"] = __kyto_rt__
                sys.modules[cur_mod_name] = pkg_mod
                gp = None
                attr = ""
                if "." in cur_mod_name:
                    gp_name, attr = cur_mod_name.rsplit(".", 1)
                    gp = sys.modules.get(gp_name)
                    if gp is not None:
                        setattr(gp, attr, pkg_mod)
                src = init_py.read_text(encoding="utf-8")
                try:
                    exec(compile(src, str(init_py), "exec", dont_inherit=True), pkg_mod.__dict__)
                except BaseException:
                    if sys.modules.get(cur_mod_name) is pkg_mod:
                        sys.modules.pop(cur_mod_name, None)
                    if gp is not None and getattr(gp, attr, None) is pkg_mod:
                        try:
                            delattr(gp, attr)
                        except Exception:
                            pass
                    raise
            else:
                # PEP 420 namespace package (no `__init__.py`)
                ns_mod = types.ModuleType(cur_mod_name)
                ns_mod.__path__ = [str(cur_dir)]
                ns_mod.__package__ = cur_mod_name
                spec = importlib.machinery.ModuleSpec(cur_mod_name, None, is_package=True)
                spec.submodule_search_locations = [str(cur_dir)]
                ns_mod.__spec__ = spec
                sys.modules[cur_mod_name] = ns_mod
                if "." in cur_mod_name:
                    gp_name, attr = cur_mod_name.rsplit(".", 1)
                    gp = sys.modules.get(gp_name)
                    if gp is not None:
                        setattr(gp, attr, ns_mod)

    def _exec_file_as_module(
        self,
        abs_path: str,
        rewritten_source: Optional[str],
        mod_name: str,
        importlib_anchor: Optional[pathlib.Path] = None,
    ) -> types.ModuleType:
        real = os.path.realpath(abs_path)
        if rewritten_source is not None:
            src = rewritten_source
            self.finder.register(real, src)
        else:
            with open(real, "r", encoding="utf-8") as fh:
                src = fh.read()

        # Populate linecache with original source lines so tracebacks show clean user source!
        try:
            with open(real, "r", encoding="utf-8") as fh:
                orig_lines = fh.readlines()
            linecache.cache[abs_path] = (len(src), None, orig_lines, abs_path)
            if real != abs_path:
                linecache.cache[real] = (len(src), None, orig_lines, real)
        except Exception:
            pass

        # Ensure parent packages exist in sys.modules if dotted name
        if "." in mod_name:
            if importlib_anchor is not None:
                self._ensure_importlib_parents(mod_name, importlib_anchor, pathlib.Path(real))
            else:
                parent_name = mod_name.rsplit(".", 1)[0]
                if parent_name not in sys.modules:
                    try:
                        importlib.import_module(parent_name)
                    except Exception:
                        pass

        mod = types.ModuleType(mod_name)
        mod.__file__ = abs_path
        mod.__package__ = mod_name.rsplit(".", 1)[0] if "." in mod_name else ""
        spec = importlib.util.spec_from_file_location(mod_name, abs_path)
        if spec is not None:
            mod.__spec__ = spec
        mod.__dict__["__kyto_rt__"] = __kyto_rt__
        sys.modules[mod_name] = mod

        parent_mod = None
        attr_name = ""
        if "." in mod_name:
            parent_name, attr_name = mod_name.rsplit(".", 1)
            parent_mod = sys.modules.get(parent_name)
            if parent_mod is not None:
                try:
                    setattr(parent_mod, attr_name, mod)
                except Exception:
                    pass

        try:
            code = compile(src, abs_path, "exec", dont_inherit=True)
            if self.capture and self._active_capsys is None:
                imp_cap = _CapSys()
                imp_cap.start()
                self._active_capsys = imp_cap
                try:
                    exec(code, mod.__dict__)
                finally:
                    imp_cap.stop()
                    self._active_capsys = None
            else:
                exec(code, mod.__dict__)
        except BaseException:
            if sys.modules.get(mod_name) is mod:
                sys.modules.pop(mod_name, None)
            if parent_mod is not None and getattr(parent_mod, attr_name, None) is mod:
                try:
                    delattr(parent_mod, attr_name)
                except Exception:
                    pass
            raise
        return mod

    def _load_conftests(self, conftest_payloads: List[Dict[str, Any]]) -> List[types.ModuleType]:
        mods: List[types.ModuleType] = []
        for idx, cf in enumerate(conftest_payloads):
            abs_p = cf["abs_path"]
            real = os.path.realpath(abs_p)
            if real in self.conftest_cache:
                mods.append(self.conftest_cache[real])
                continue
            parent_dir = os.path.dirname(real)
            anchor: Optional[pathlib.Path] = None
            if self.import_mode == "importlib":
                mod_name, anchor = self._compute_importlib_module_name(abs_p)
                existing = sys.modules.get(mod_name)
                if existing is not None and os.path.realpath(getattr(existing, "__file__", "") or "") != real:
                    safe_id = re.sub(r"[^A-Za-z0-9_]", "_", os.path.relpath(real, self.rootdir))
                    mod_name = f"_kyto_conftest_{safe_id}"
                    anchor = None
            else:
                cand_name, pkg_root = self._compute_module_name(abs_p)
                if self.import_mode == "prepend":
                    if pkg_root not in sys.path:
                        sys.path.insert(0, pkg_root)
                    if parent_dir not in sys.path:
                        sys.path.insert(0, parent_dir)
                elif self.import_mode == "append":
                    if pkg_root not in sys.path:
                        sys.path.append(pkg_root)
                    if parent_dir not in sys.path:
                        sys.path.append(parent_dir)
                existing = sys.modules.get(cand_name)
                if existing is None or os.path.realpath(getattr(existing, "__file__", "") or "") == real:
                    mod_name = cand_name
                else:
                    safe_id = re.sub(r"[^A-Za-z0-9_]", "_", os.path.relpath(real, self.rootdir))
                    mod_name = f"_kyto_conftest_{safe_id}"

            mod = self._exec_file_as_module(
                abs_p, cf.get("rewritten_source"), mod_name, importlib_anchor=anchor
            )
            self.conftest_cache[real] = mod
            fxs: List[_FixtureDef] = []
            for aname, val in vars(mod).items():
                fd = _extract_fixture_def(aname, val, owner_order=10 + idx)
                if fd is not None:
                    fxs.append(fd)
            self.conftest_fixtures_cache[real] = fxs
            self.hook_manager.register_plugin(mod, is_conftest=True)
            if self._configured and self.config_obj is not None:
                cfg_hook = getattr(mod, "pytest_configure", None)
                if callable(cfg_hook):
                    _call_hook_fn(cfg_hook, {"config": self.config_obj})
            mods.append(mod)
        return mods

    def _load_test_module(self, abs_path: str, rewritten_source: Optional[str]) -> types.ModuleType:
        real = os.path.realpath(abs_path)
        if self.import_mode == "importlib":
            mod_name, anchor = self._compute_importlib_module_name(abs_path)
            existing = sys.modules.get(mod_name)
            if existing is not None and getattr(existing, "__file__", None):
                if os.path.realpath(existing.__file__) == real:
                    return existing
                safe = re.sub(r"[^A-Za-z0-9_]", "_", os.path.relpath(real, self.rootdir))
                mod_name = f"_kyto_mod_{safe}"
                anchor = None
            return self._exec_file_as_module(abs_path, rewritten_source, mod_name, importlib_anchor=anchor)

        mod_name, pkg_root = self._compute_module_name(abs_path)
        if self.import_mode == "prepend":
            if not sys.path or sys.path[0] != pkg_root:
                try:
                    sys.path.remove(pkg_root)
                except ValueError:
                    pass
                sys.path.insert(0, pkg_root)
        elif self.import_mode == "append":
            if pkg_root not in sys.path:
                sys.path.append(pkg_root)

        # Ensure parent package resolves to pkg_root (avoid colliding with another editable pkg's `tests`)
        if "." in mod_name and self.import_mode == "prepend":
            top_pkg = mod_name.split(".", 1)[0]
            loaded_top = sys.modules.get(top_pkg)
            if loaded_top is not None:
                top_file = getattr(loaded_top, "__file__", None) or ""
                if top_file and not os.path.realpath(top_file).startswith(os.path.realpath(pkg_root)):
                    for k in [m for m in list(sys.modules) if m == top_pkg or m.startswith(top_pkg + ".")]:
                        sys.modules.pop(k, None)

        # Match pytest's `prepend` / `append` ImportPathMismatchError when two non-package test files
        # inside the project share the same basename without `__init__.py`!
        existing = sys.modules.get(mod_name)
        if existing is not None and getattr(existing, "__file__", None):
            existing_real = os.path.realpath(existing.__file__)
            if existing_real == real:
                return existing
            root_real = os.path.realpath(self.rootdir)
            if existing_real.startswith(root_real) and real.startswith(root_real):
                raise ImportError(
                    f"import file mismatch:\n"
                    f"imported module {mod_name!r} has this __file__ attribute:\n"
                    f"  {existing.__file__}\n"
                    f"which is not the same as the test file we want to collect:\n"
                    f"  {abs_path}\n"
                    f"HINT: use --import-mode=importlib or add __init__.py to make packages distinct"
                )
            safe = re.sub(r"[^A-Za-z0-9_]", "_", os.path.relpath(abs_path, self.rootdir))
            mod_name = f"_kyto_mod_{safe}"
        return self._exec_file_as_module(abs_path, rewritten_source, mod_name)

    def _collect_fixture_map(
        self,
        conftests: List[Dict[str, Any]],
        module: types.ModuleType,
        cls: Optional[type],
    ) -> Dict[str, List[_FixtureDef]]:
        """Build per-fixture-name precedence stacks (lowest -> highest) supporting shadowing."""
        fmap: Dict[str, List[_FixtureDef]] = {
            name: [fd] for name, fd in self.builtin_fixtures.items()
        }

        def _push(fd: _FixtureDef) -> None:
            stack = fmap.setdefault(fd.name, [])
            if not stack or stack[-1].func is not fd.func or stack[-1].owner_order != fd.owner_order:
                stack.append(fd)

        for cf in conftests:
            real = os.path.realpath(cf["abs_path"])
            for fd in self.conftest_fixtures_cache.get(real, []):
                _push(fd)

        # Cache module/class _FixtureDef objects per (container, attr) so id(fd) stays stable
        # across collection and execution for scoped fixture caching & grouping!
        mod_fxs = getattr(module, "_kyto_cached_fixtures", None)
        if mod_fxs is None:
            mod_fxs = []
            for aname, val in vars(module).items():
                fd = _extract_fixture_def(aname, val, owner_order=100, is_method=False)
                if fd is not None:
                    mod_fxs.append(fd)
            try:
                setattr(module, "_kyto_cached_fixtures", mod_fxs)
            except Exception:
                pass
        for fd in mod_fxs:
            _push(fd)

        if cls is not None:
            for base_idx, base in enumerate(reversed(cls.__mro__)):
                if base is object:
                    continue
                cls_fxs = base.__dict__.get("_kyto_cached_fixtures")
                if cls_fxs is None:
                    cls_fxs = []
                    for aname, raw_val in base.__dict__.items():
                        if aname == "_kyto_cached_fixtures":
                            continue
                        is_meth = not isinstance(raw_val, (staticmethod, classmethod))
                        val = raw_val.__func__ if isinstance(raw_val, (staticmethod, classmethod)) else raw_val
                        fd = _extract_fixture_def(
                            aname, val, owner_order=200 + base_idx, is_method=is_meth
                        )
                        if fd is not None:
                            cls_fxs.append(fd)
                    try:
                        setattr(base, "_kyto_cached_fixtures", cls_fxs)
                    except Exception:
                        pass
                for fd in cls_fxs:
                    _push(fd)

        return fmap

    # ---- Test Item Expansion (parametrize, parametrized fixtures, generate_tests) ----

    def _get_func_argnames(self, func: Callable[..., Any], is_method: bool) -> List[str]:
        try:
            sig = inspect.signature(func)
        except (ValueError, TypeError):
            return []
        names = []
        for idx, (pname, p) in enumerate(sig.parameters.items()):
            if is_method and idx == 0 and pname in ("self", "cls"):
                continue
            if p.kind in (inspect.Parameter.VAR_POSITIONAL, inspect.Parameter.VAR_KEYWORD):
                continue
            names.append(pname)
        # Account for `@unittest.mock.patch(...)` decorators which inject positional mock args!
        patchings = getattr(func, "patchings", None)
        if patchings:
            num_injected = sum(
                1 for p in patchings if getattr(p, "new", _umock.DEFAULT) is _umock.DEFAULT
            )
            if num_injected > 0:
                names = names[num_injected:]
        return names

    def _collect_required_fixture_tree(
        self,
        initial_names: Sequence[str],
        fmap: Dict[str, List[_FixtureDef]],
        marks: Sequence[Any],
    ) -> Tuple[List[str], List[_FixtureDef]]:
        """
        Find all fixtures reachable from initial_names + usefixtures + autouse,
        following fixture shadowing chains (`def db(db):` -> parent `db`).
        Returns `(unique_fixture_names, reachable_fixture_defs)`.
        """
        needed_names: List[str] = []
        seen_names: set = set()
        reachable_defs: List[_FixtureDef] = []
        seen_slots: set = set()

        # Queue items are `(name, stack_idx_or_None)`
        queue: List[Tuple[str, Optional[int]]] = []
        for fname, stack in fmap.items():
            # In pytest, if any definition in the stack is autouse, the active override runs automatically.
            if any(fd.autouse for fd in stack):
                queue.append((fname, len(stack) - 1))
        for m in marks:
            if m.name == "usefixtures":
                for arg in m.args:
                    queue.append((str(arg), None))
        for nm in initial_names:
            queue.append((nm, None))

        while queue:
            name, explicit_idx = queue.pop(0)
            if name == "request":
                continue
            stack = fmap.get(name)
            if not stack:
                if name not in seen_names:
                    seen_names.add(name)
                    needed_names.append(name)
                continue
            idx = (len(stack) - 1) if explicit_idx is None else explicit_idx
            if idx < 0 or idx >= len(stack):
                continue
            slot = (name, idx)
            if slot in seen_slots:
                continue
            seen_slots.add(slot)
            if name not in seen_names:
                seen_names.add(name)
                needed_names.append(name)
            fd = stack[idx]
            reachable_defs.append(fd)
            for dep in self._get_func_argnames(fd.func, is_method=fd.is_method):
                if dep == name:
                    if idx > 0:
                        queue.append((dep, idx - 1))
                else:
                    queue.append((dep, None))
        return needed_names, reachable_defs

    def _expand_parametrize_layers(
        self,
        param_marks: List[Tuple[List[str], List[Any], Any, Any, Optional[str]]],
    ) -> List[Tuple[Dict[str, Any], Dict[str, Any], Dict[str, str], List[Any], List[str], List[Tuple[str, str, int]]]]:
        """
        Expands a list of `(argnames, argvalues, ids, indirect, scope)` layers into concrete cases:
        each case is `(direct_params, indirect_params, param_scopes, extra_marks, id_parts, scoped_direct_keys)`.
        """
        if not param_marks:
            return [({}, {}, {}, [], [], [])]

        layer_options: List[List[Tuple[Dict[str, Any], Dict[str, Any], Dict[str, str], List[Any], str, Optional[Tuple[str, str, int]]]]] = []
        for layer_idx, (names, values, ids_spec, indirect, layer_scope) in enumerate(param_marks):
            opts = []
            if not values:
                skip_m = _ShimMark("skip", (), {"reason": f"got empty parameter set {names!r}"})
                empty_id = "-".join(f"{n}0" for n in names) or "empty"
                opts.append(({n: None for n in names}, {}, {}, [skip_m], empty_id, None))
                layer_options.append(opts)
                continue
            explicit_ids: Optional[List[Optional[str]]] = None
            if ids_spec is not None and not callable(ids_spec):
                explicit_ids = list(ids_spec)

            for idx, item in enumerate(values):
                extra_marks: List[Any] = []
                item_id: Optional[str] = None
                if _is_param_set(item):
                    vals = tuple(item.values)
                    for pm in item.marks:
                        nm = _normalize_mark(pm)
                        if nm is not None:
                            extra_marks.append(nm)
                    item_id = item.id
                elif len(names) == 1:
                    vals = (item,)
                else:
                    vals = tuple(item)

                if len(vals) != len(names):
                    raise ValueError(
                        f"parametrize expected {len(names)} values for {names}, got {len(vals)}"
                    )

                if item_id is not None:
                    cid = str(item_id)
                elif explicit_ids is not None and idx < len(explicit_ids) and explicit_ids[idx] is not None:
                    cid = str(explicit_ids[idx])
                elif callable(ids_spec):
                    parts = []
                    for v in vals:
                        r = ids_spec(v)
                        parts.append(str(r) if r is not None else _format_param_id(v, "val", idx))
                    cid = "-".join(parts)
                else:
                    parts = [_format_param_id(v, n, idx) for n, v in zip(names, vals)]
                    cid = "-".join(parts)

                direct_p: Dict[str, Any] = {}
                indirect_p: Dict[str, Any] = {}
                p_scopes: Dict[str, str] = {}
                for n, v in zip(names, vals):
                    is_ind = (indirect is True) or (
                        isinstance(indirect, (list, tuple, set)) and n in indirect
                    )
                    if is_ind:
                        indirect_p[n] = v
                    else:
                        direct_p[n] = v
                    if layer_scope is not None:
                        p_scopes[n] = layer_scope

                scoped_key = None
                if layer_scope in ("session", "package", "module", "class"):
                    scoped_key = (layer_scope, f"param:{','.join(names)}:{layer_idx}", idx)
                opts.append((direct_p, indirect_p, p_scopes, extra_marks, cid, scoped_key))
            layer_options.append(opts)

        cases: List[Tuple[Dict[str, Any], Dict[str, Any], Dict[str, str], List[Any], List[str], List[Tuple[str, str, int]]]] = []
        for combo in itertools.product(*layer_options):
            d_all: Dict[str, Any] = {}
            i_all: Dict[str, Any] = {}
            s_all: Dict[str, str] = {}
            m_all: List[Any] = []
            id_parts: List[str] = []
            sk_all: List[Tuple[str, str, int]] = []
            for dp, ip, ps, ms, cid, sk in combo:
                d_all.update(dp)
                i_all.update(ip)
                s_all.update(ps)
                m_all.extend(ms)
                id_parts.append(cid)
                if sk is not None:
                    sk_all.append(sk)
            cases.append((d_all, i_all, s_all, m_all, id_parts, sk_all))
        return cases

    def _collect_module_nodes(
        self,
        rel_path: str,
        abs_path: str,
        rewritten_source: Optional[str],
        conftests: List[Dict[str, Any]],
        allowed_base_nodeids: List[str],
        node_selectors: List[str],
        apply_hooks: bool = True,
    ) -> Tuple[List[_TestNode], int]:
        prev_warn_nid = self._current_warning_nodeid
        self._current_warning_nodeid = rel_path
        try:
            cf_mods = self._load_conftests(conftests)
            mod = self._load_test_module(abs_path, rewritten_source)
        finally:
            self._current_warning_nodeid = prev_warn_nid
        mod_marks = _extract_marks(mod)

        generate_hooks = []
        for cfm in cf_mods:
            h = getattr(cfm, "pytest_generate_tests", None)
            if callable(h):
                generate_hooks.append(h)
        mh = getattr(mod, "pytest_generate_tests", None)
        if callable(mh):
            generate_hooks.append(mh)

        allowed_set = set(allowed_base_nodeids) if allowed_base_nodeids else None

        # Collect raw `(base_nodeid, cls, func_name, func_obj, is_unittest)` in module definition order.
        raw_targets: List[Tuple[str, Optional[type], str, Callable[..., Any], bool]] = []
        for aname, obj in vars(mod).items():
            if _extract_fixture_def(aname, obj, 0) is not None:
                continue
            if inspect.isfunction(obj) and getattr(obj, "__module__", None) == mod.__name__:
                base = f"{rel_path}::{aname}"
                if allowed_set is None or base in allowed_set:
                    if aname.startswith("test_") or (allowed_set is not None and base in allowed_set):
                        raw_targets.append((base, None, aname, obj, False))
            elif inspect.isclass(obj) and getattr(obj, "__module__", None) == mod.__name__:
                if getattr(obj, "__test__", True) is False:
                    continue
                is_ut = issubclass(obj, unittest.TestCase) and obj is not unittest.TestCase
                if not is_ut and "__init__" in vars(obj):
                    continue
                for mname, mobj in vars(obj).items():
                    if _extract_fixture_def(mname, mobj, 0) is not None:
                        continue
                    if inspect.isfunction(mobj):
                        base = f"{rel_path}::{aname}::{mname}"
                        if allowed_set is None:
                            if mname.startswith("test_") and (is_ut or aname.startswith("Test")):
                                raw_targets.append((base, obj, mname, mobj, is_ut))
                        elif base in allowed_set:
                            raw_targets.append((base, obj, mname, mobj, is_ut))

        # Preserve order matching allowed_base_nodeids when provided (handles inherited methods too!)
        if allowed_set is not None:
            found_bases = {r[0] for r in raw_targets}
            for base in allowed_base_nodeids:
                if base in found_bases:
                    continue
                parts = base.split("::")
                if len(parts) == 2:
                    fn = getattr(mod, parts[1], None)
                    if callable(fn):
                        raw_targets.append((base, None, parts[1], fn, False))
                elif len(parts) == 3:
                    cls = getattr(mod, parts[1], None)
                    if inspect.isclass(cls):
                        fn = getattr(cls, parts[2], None)
                        if callable(fn):
                            is_ut = issubclass(cls, unittest.TestCase)
                            raw_targets.append((base, cls, parts[2], fn, is_ut))
            order_map = {b: i for i, b in enumerate(allowed_base_nodeids)}
            raw_targets.sort(key=lambda r: order_map.get(r[0], 10**9))

        nodes: List[_TestNode] = []
        deselected = 0

        for base_nodeid, cls, func_name, func_obj, is_ut in raw_targets:
            fmap = self._collect_fixture_map(conftests, mod, cls)

            # Gather marks from module + class + function
            cls_marks = _extract_marks(cls) if cls is not None else []
            fn_marks = _extract_marks(func_obj)
            all_marks = list(mod_marks) + cls_marks + fn_marks

            # Extract `@pytest.mark.parametrize` layers in pytest's exact application order
            # (bottom decorator first, matching `pytestmark` order).
            param_layers: List[Tuple[List[str], List[Any], Any, Any, Optional[str]]] = []
            for mark_src in (cls_marks, fn_marks):
                for m in mark_src:
                    if m.name == "parametrize":
                        argnames = m.args[0] if len(m.args) > 0 else m.kwargs.get("argnames", "")
                        argvalues = m.args[1] if len(m.args) > 1 else m.kwargs.get("argvalues", [])
                        ids_spec = m.kwargs.get("ids")
                        indirect = m.kwargs.get("indirect", False)
                        raw_scope = m.kwargs.get("scope")
                        p_scope = str(raw_scope) if raw_scope is not None and str(raw_scope) in SCOPE_ORDER else None
                        if isinstance(argnames, str):
                            names = [a.strip() for a in argnames.split(",") if a.strip()]
                        else:
                            names = list(argnames)
                        param_layers.append((names, list(argvalues), ids_spec, indirect, p_scope))

            # Invoke `pytest_generate_tests` hooks if any
            func_argnames = self._get_func_argnames(func_obj, is_method=(cls is not None))
            if generate_hooks:
                mf = _Metafunc(func_obj, func_argnames, mod, cls, self.config_obj)
                for hook in generate_hooks:
                    hook(mf)
                param_layers.extend(mf.calls)

            # Expand parametrize layers
            param_cases = self._expand_parametrize_layers(param_layers)

            # Check for parametrized fixtures reachable by this test (following shadowing chains)!
            # Order stably by scope (session -> package -> module -> class -> function) matching pytest!
            needed_fxs, reachable_defs = self._collect_required_fixture_tree(func_argnames, fmap, all_marks)
            parametrized_fxs: List[_FixtureDef] = [
                fd for fd in reachable_defs if fd.params is not None
            ]
            parametrized_fxs.sort(key=lambda fd: SCOPE_ORDER[fd.resolve_scope(self.config_obj)])

            # Build fixture param combinations keyed by `_FixtureDef` id (supporting shadowed param fixtures!)
            fx_param_combos: List[Tuple[Dict[Any, Tuple[int, Any]], List[Tuple[_FixtureDef, int, Any]], List[str], List[Any]]] = []
            if parametrized_fxs:
                fx_layers = []
                for fd in parametrized_fxs:
                    layer = []
                    for pidx, pval in enumerate(fd.params or []):
                        p_marks: List[Any] = []
                        if _is_param_set(pval):
                            actual_val = pval.values[0] if len(pval.values) == 1 else pval.values
                            pid = pval.id if pval.id is not None else _format_param_id(actual_val, fd.name, pidx)
                            for pm in pval.marks:
                                nm = _normalize_mark(pm)
                                if nm is not None:
                                    p_marks.append(nm)
                        else:
                            actual_val = pval
                            if fd.ids is not None and not callable(fd.ids) and pidx < len(fd.ids):
                                pid = str(fd.ids[pidx])
                            elif callable(fd.ids):
                                pid = str(fd.ids(actual_val))
                            else:
                                pid = _format_param_id(actual_val, fd.name, pidx)
                        layer.append((fd, pidx, actual_val, pid, p_marks))
                    fx_layers.append(layer)
                for combo in itertools.product(*fx_layers):
                    choices: Dict[Any, Tuple[int, Any]] = {}
                    fd_choices: List[Tuple[_FixtureDef, int, Any]] = []
                    ids_p = []
                    ms = []
                    for fd, pidx, aval, pid, pms in combo:
                        choices[id(fd)] = (pidx, aval)
                        choices.setdefault(fd.name, (pidx, aval))
                        fd_choices.append((fd, pidx, aval))
                        ids_p.append(pid)
                        ms.extend(pms)
                    fx_param_combos.append((choices, fd_choices, ids_p, ms))
            else:
                fx_param_combos.append(({}, [], [], []))

            # Combine parametrize cases x fixture param combos
            for direct_p, indirect_p, p_scopes, p_marks, p_id_parts, scoped_direct_keys in param_cases:
                for fx_choices, fd_choices, fx_id_parts, fx_marks in fx_param_combos:
                    merged_fx_choices = dict(fx_choices)
                    for k, v in indirect_p.items():
                        merged_fx_choices[k] = (-1, v)
                        stack_k = fmap.get(k)
                        if stack_k:
                            merged_fx_choices[id(stack_k[-1])] = (-1, v)

                    all_id_parts = fx_id_parts + p_id_parts
                    if all_id_parts:
                        suffix = f"[{'-'.join(all_id_parts)}]"
                        full_nodeid = f"{base_nodeid}{suffix}"
                        item_name = f"{func_name}{suffix}"
                    else:
                        full_nodeid = base_nodeid
                        item_name = func_name

                    node_marks = list(all_marks) + p_marks + fx_marks

                    # Apply explicit node_selectors (e.g. `test_add[1-2]` or `TestA::test_b`)
                    if node_selectors:
                        node_tail = full_nodeid.split("::", 1)[1] if "::" in full_nodeid else item_name
                        matched_sel = False
                        for sel in node_selectors:
                            if node_tail == sel or node_tail.startswith(sel + "[") or (cls is not None and sel == cls.__name__):
                                matched_sel = True
                                break
                        if not matched_sel:
                            deselected += 1
                            continue

                    # Apply --lf exact nodeid filter
                    if self.lastfailed_set is not None and full_nodeid not in self.lastfailed_set:
                        deselected += 1
                        continue

                    # Build scoped parameter grouping keys for `session`/`package`/`module`/`class`
                    scoped_keys: Dict[str, List[Any]] = {}
                    active_pkeys: Dict[Any, Any] = {}
                    for fd, pidx, aval in fd_choices:
                        sc = fd.resolve_scope(self.config_obj)
                        pkey = _canonical_param_key(pidx, aval)
                        active_pkeys[id(fd)] = pkey
                        if sc in _SCOPED_GROUP_ORDER:
                            skey = self._scope_key_from_parts(sc, abs_path, cls)
                            scoped_keys.setdefault(sc, []).append((id(fd), skey, pkey))
                    for k, v in indirect_p.items():
                        stack_k = fmap.get(k)
                        if stack_k:
                            top_fd = stack_k[-1]
                            sc = p_scopes.get(k) or top_fd.resolve_scope(self.config_obj)
                            pkey = _canonical_param_key(-1, v)
                            active_pkeys[id(top_fd)] = pkey
                            if sc in _SCOPED_GROUP_ORDER:
                                skey = self._scope_key_from_parts(sc, abs_path, cls)
                                scoped_keys.setdefault(sc, []).append((id(top_fd), skey, pkey))
                    for sc, layer_id, idx_val in scoped_direct_keys:
                        skey = self._scope_key_from_parts(sc, abs_path, cls)
                        scoped_keys.setdefault(sc, []).append((layer_id, skey, ("idx", idx_val)))

                    nodes.append(
                        _TestNode(
                            nodeid=full_nodeid,
                            name=item_name,
                            rel_path=rel_path,
                            abs_path=abs_path,
                            module=mod,
                            cls=cls,
                            func=func_obj,
                            marks=node_marks,
                            callspec_params=direct_p,
                            indirect_params=indirect_p,
                            fixture_param_choices=merged_fx_choices,
                            is_unittest=is_ut,
                            config=self.config_obj,
                            session=self.session,
                            conftests=conftests,
                            fixturenames=needed_fxs,
                            callspec_param_scopes=p_scopes,
                            scoped_param_keys=scoped_keys,
                            active_param_keys=active_pkeys,
                        )
                    )

        if apply_hooks:
            nodes, hook_deselected = self._apply_collection_hooks(nodes)
            deselected += hook_deselected

        return nodes, deselected

    def _scope_key_from_parts(self, scope: str, abs_path: str, cls: Optional[type]) -> Any:
        if scope == "session":
            return "session"
        if scope == "package":
            return os.path.dirname(abs_path)
        if scope == "module":
            return abs_path
        if scope == "class":
            return (abs_path, cls.__name__) if cls is not None else (abs_path, None)
        return abs_path

    def _reorder_items_by_fixture_scope(self, nodes: List[_TestNode]) -> List[_TestNode]:
        """
        Group items by higher-scoped parametrized fixtures (`class` -> `module` -> `package` -> `session`)
        so each scoped fixture parameter value is set up and torn down at most once, matching pytest.
        """
        if len(nodes) <= 1:
            return nodes
        if not any(n.scoped_param_keys for n in nodes):
            return nodes

        items = list(nodes)
        for scope in _SCOPED_GROUP_ORDER:
            # Check if any item has keys at this scope
            if not any(n.scoped_param_keys.get(scope) for n in items):
                continue

            # Collect distinct fixture/param slots at this scope in reverse discovery order
            # so the outermost/earliest fixture takes top priority within the scope.
            slot_ids: List[Any] = []
            seen_slots: set = set()
            for n in items:
                for fx_id, _skey, _pkey in n.scoped_param_keys.get(scope, []):
                    if fx_id not in seen_slots:
                        seen_slots.add(fx_id)
                        slot_ids.append(fx_id)

            for target_fx in reversed(slot_ids):
                by_key: Dict[Any, List[int]] = {}
                item_key: List[Optional[Any]] = [None] * len(items)
                for idx, n in enumerate(items):
                    matched_k = None
                    for fx_id, skey, pkey in n.scoped_param_keys.get(scope, []):
                        if fx_id == target_fx:
                            matched_k = (fx_id, skey, pkey)
                            break
                    item_key[idx] = matched_k
                    if matched_k is not None:
                        by_key.setdefault(matched_k, []).append(idx)

                placed: set = set()
                new_items: List[_TestNode] = []
                for idx in range(len(items)):
                    if idx in placed:
                        continue
                    k = item_key[idx]
                    if k is None:
                        placed.add(idx)
                        new_items.append(items[idx])
                        continue
                    for j in by_key[k]:
                        if j not in placed:
                            placed.add(j)
                            new_items.append(items[j])
                items = new_items

        return items

    def _apply_collection_hooks(self, nodes: List[_TestNode]) -> Tuple[List[_TestNode], int]:
        """Run scoped fixture grouping, `pytest_collection_modifyitems` (including -m/-k), `--randomly`, and `--ff`."""
        nodes = self._reorder_items_by_fixture_scope(nodes)
        self.hook_manager.deselected_items.clear()
        initial_count = len(nodes)
        if self.session is not None:
            self.session.items = nodes

        self.hook_manager.call_hook(
            "pytest_collection_modifyitems",
            {
                "session": self.session,
                "config": self.config_obj,
                "items": nodes,
            },
            lifo=True,
        )

        removed = max(0, initial_count - len(nodes))
        deselected = max(removed, len(self.hook_manager.deselected_items))

        # Apply `pytest-randomly` reorganization if enabled
        if self.randomly_seed is not None and self.randomly_reorganize:
            if nodes and len({n.rel_path for n in nodes}) == 1:
                h = hashlib.sha256(f"{self.randomly_seed}:{nodes[0].rel_path}".encode("utf-8")).digest()
                mod_seed = int.from_bytes(h[:8], "little")
                nodes = _randomly_shuffle_items(nodes, mod_seed)
            else:
                nodes = _randomly_shuffle_items(nodes, self.randomly_seed)

        # Apply --ff ordering (last-failed items always run first)
        if self.failed_first_rank:
            nodes.sort(
                key=lambda n: (
                    0 if n.nodeid in self.failed_first_rank else 1,
                    self.failed_first_rank.get(n.nodeid, 0),
                )
            )

        if self.session is not None:
            self.session.items = nodes
            self.session.testscollected = len(nodes)

        return nodes, deselected

    # ---- Fixture Resolution & Scope Teardown ----

    def add_finalizer(self, scope: str, scope_key: Any, fn: Callable[[], Any]) -> None:
        self.scope_finalizers[scope].setdefault(scope_key, []).append(fn)

    def _run_finalizer_list(self, scope: str, fins: List[Callable[[], Any]]) -> List[Tuple[str, BaseException, Any]]:
        errors: List[Tuple[str, BaseException, Any]] = []
        for fn in reversed(fins):
            try:
                res = fn()
                if inspect.isawaitable(res):
                    self._get_event_loop().run_until_complete(res)
            except BaseException as exc:
                errors.append((scope, exc, exc.__traceback__))
        return errors

    def _teardown_scope(self, scope: str, scope_key: Any) -> List[Tuple[str, BaseException, Any]]:
        errors: List[Tuple[str, BaseException, Any]] = []
        # First tear down standalone finalizers registered after entries (LIFO), then entries in reverse creation order
        fins = self.scope_finalizers[scope].pop(scope_key, [])
        errors.extend(self._run_finalizer_list(scope, fins))
        entries = self.scope_entries[scope].pop(scope_key, [])
        for entry in reversed(entries):
            errors.extend(self._run_finalizer_list(scope, entry.finalizers))
            entry.finalizers.clear()
        return errors

    def _teardown_entry_and_dependents(
        self,
        target_scope: str,
        target_scope_key: Any,
        target_fd_id: Any,
    ) -> List[Tuple[str, BaseException, Any]]:
        """Tear down a specific active fixture entry and all active entries transitively depending on it (LIFO)."""
        target_id = (target_scope, target_scope_key, target_fd_id)
        to_remove: set = {target_id}

        # Fixed-point closure across all scopes to find transitive dependents
        changed = True
        while changed:
            changed = False
            for sc in ("function", "class", "module", "package", "session"):
                for skey, entries in self.scope_entries[sc].items():
                    for e in entries:
                        eid = (sc, skey, e.fd_id)
                        if eid not in to_remove and (e.deps & to_remove):
                            to_remove.add(eid)
                            changed = True

        errors: List[Tuple[str, BaseException, Any]] = []
        # Tear down narrowest scope -> widest scope, reverse creation order within each scope
        for sc in ("function", "class", "module", "package", "session"):
            for skey in list(self.scope_entries[sc].keys()):
                entries = self.scope_entries[sc].get(skey, [])
                kept: List[_ActiveFixtureEntry] = []
                doomed: List[_ActiveFixtureEntry] = []
                for e in entries:
                    if (sc, skey, e.fd_id) in to_remove:
                        doomed.append(e)
                    else:
                        kept.append(e)
                if doomed:
                    if kept:
                        self.scope_entries[sc][skey] = kept
                    else:
                        self.scope_entries[sc].pop(skey, None)
                    for e in reversed(doomed):
                        errors.extend(self._run_finalizer_list(sc, e.finalizers))
                        e.finalizers.clear()
        return errors

    def _teardown_stale_param_fixtures(self, next_node: _TestNode) -> List[Tuple[str, BaseException, Any]]:
        """Tear down active higher-scoped parametrized fixtures whose parameter is not reused by `next_node`."""
        errors: List[Tuple[str, BaseException, Any]] = []
        for sc in ("class", "module", "package", "session"):
            for skey in list(self.scope_entries[sc].keys()):
                entries = list(self.scope_entries[sc].get(skey, []))
                for e in reversed(entries):
                    if e.param_key is None:
                        continue
                    if next_node.active_param_keys.get(e.fd_id) != e.param_key:
                        errors.extend(self._teardown_entry_and_dependents(sc, skey, e.fd_id))
        return errors

    def _transition_scopes(self, new_pkg: str, new_mod: str, new_cls: Optional[Tuple[str, str]]) -> List[Tuple[str, BaseException, Any]]:
        errors: List[Tuple[str, BaseException, Any]] = []
        if self.active_scope_keys["class"] is not None and self.active_scope_keys["class"] != new_cls:
            errors.extend(self._teardown_scope("class", self.active_scope_keys["class"]))
        if self.active_scope_keys["module"] is not None and self.active_scope_keys["module"] != new_mod:
            errors.extend(self._teardown_scope("module", self.active_scope_keys["module"]))
        if self.active_scope_keys["package"] is not None and self.active_scope_keys["package"] != new_pkg:
            errors.extend(self._teardown_scope("package", self.active_scope_keys["package"]))
        self.active_scope_keys["package"] = new_pkg
        self.active_scope_keys["module"] = new_mod
        self.active_scope_keys["class"] = new_cls
        return errors

    def _scope_key_for(self, scope: str, node: _TestNode) -> Any:
        if scope == "session":
            return "session"
        if scope == "package":
            return os.path.dirname(node.abs_path)
        if scope == "module":
            return node.abs_path
        if scope == "class":
            return (node.abs_path, node.cls.__name__) if node.cls is not None else (node.abs_path, None)
        return node.nodeid

    def resolve_fixture(
        self,
        name: str,
        node: _TestNode,
        requesting_scope: str = "function",
        max_stack_idx: Optional[int] = None,
        requester_entry: Optional[_ActiveFixtureEntry] = None,
    ) -> Any:
        # Direct callspec param (non-indirect) is available at its declared scope (default: function) or narrower
        if max_stack_idx is None and name in node.callspec_params:
            param_scope = node.callspec_param_scopes.get(name, "function")
            if SCOPE_ORDER[param_scope] <= SCOPE_ORDER[requesting_scope]:
                return node.callspec_params[name]

        if name == "request":
            return _FixtureRequest(
                runner=self,
                node=node,
                scope=requesting_scope,
                fixturename=None,
                scope_key=self._scope_key_for(requesting_scope, node),
                owner_entry=requester_entry,
            )

        stack = self._current_fixture_map.get(name)
        if not stack:
            raise LookupError(f"fixture '{name}' not found")

        idx = (len(stack) - 1) if max_stack_idx is None else max_stack_idx
        if idx < 0:
            cycle = " -> ".join([n for n, _ in self._resolving_stack] + [name])
            raise RuntimeError(f"Recursive fixture dependency detected: {cycle}")
        fd = stack[idx]

        # Resolve dynamic callable scope (`scope=callable`) against config
        fd_scope = fd.resolve_scope(self.config_obj)

        # Validate scope compatibility (a wider-scoped fixture cannot depend on a narrower one)
        if SCOPE_ORDER[fd_scope] > SCOPE_ORDER[requesting_scope]:
            raise RuntimeError(
                f"ScopeMismatch: You tried to access the {fd_scope} scoped fixture {name} "
                f"with a {requesting_scope} scoped request object"
            )

        slot = (name, idx)
        if slot in self._resolving_stack:
            cycle = " -> ".join([n for n, _ in self._resolving_stack] + [name])
            raise RuntimeError(f"Recursive fixture dependency detected: {cycle}")

        scope_key = self._scope_key_for(fd_scope, node)
        # Match fixture param by exact FixtureDef identity first, falling back to indirect name on top override
        param_choice = node.fixture_param_choices.get(id(fd))
        if param_choice is None and idx == len(stack) - 1 and name in node.indirect_params:
            param_choice = (-1, node.indirect_params[name])
        if param_choice is not None:
            pidx, pval = param_choice
            param_key = _canonical_param_key(pidx, pval)
        else:
            param_key = None

        fd_id = id(fd)
        entries = self.scope_entries[fd_scope].setdefault(scope_key, [])
        existing_entry: Optional[_ActiveFixtureEntry] = None
        for e in entries:
            if e.fd_id == fd_id:
                existing_entry = e
                break

        if existing_entry is not None:
            if existing_entry.param_key == param_key:
                if requester_entry is not None:
                    requester_entry.deps.add((fd_scope, scope_key, fd_id))
                return existing_entry.value
            # Active parametrized fixture has a different parameter -> tear it down cleanly first!
            self._teardown_entry_and_dependents(fd_scope, scope_key, fd_id)
            entries = self.scope_entries[fd_scope].setdefault(scope_key, [])

        # Pre-create entry so `request.addfinalizer` and dependency tracking bind directly to it
        entry = _ActiveFixtureEntry(
            fd_id=fd_id,
            name=name,
            scope=fd_scope,
            scope_key=scope_key,
            param_key=param_key,
            value=None,
        )

        self._resolving_stack.append(slot)
        try:
            dep_names = self._get_func_argnames(fd.func, is_method=fd.is_method)
            kwargs: Dict[str, Any] = {}
            for dep in dep_names:
                if dep == "request":
                    kwargs["request"] = _FixtureRequest(
                        runner=self,
                        node=node,
                        scope=fd_scope,
                        fixturename=name,
                        scope_key=scope_key,
                        param=param_choice[1] if param_choice is not None else None,
                        has_param=param_choice is not None,
                        fixture_stack_idx=idx,
                        owner_entry=entry,
                    )
                elif dep == name:
                    # Fixture shadowing (`def db(db):`): resolve parent fixture one level down the stack!
                    kwargs[dep] = self.resolve_fixture(
                        dep,
                        node,
                        requesting_scope=fd_scope,
                        max_stack_idx=idx - 1,
                        requester_entry=entry,
                    )
                else:
                    kwargs[dep] = self.resolve_fixture(
                        dep,
                        node,
                        requesting_scope=fd_scope,
                        max_stack_idx=None,
                        requester_entry=entry,
                    )

            call_fn = fd.func
            if fd.is_method and node.cls is not None:
                instance = node.get_class_instance() if fd_scope == "function" else node.cls()
                call_fn = functools.partial(fd.func, instance)

            # Execute fixture: async gen, async func, sync gen (yield), or plain sync func
            if inspect.isasyncgenfunction(fd.func):
                agen = call_fn(**kwargs)
                loop = self._get_event_loop()
                val = loop.run_until_complete(agen.__anext__())

                async def _fin_agen(ag=agen):
                    try:
                        await ag.__anext__()
                    except StopAsyncIteration:
                        pass
                    finally:
                        await ag.aclose()

                entry.finalizers.append(_fin_agen)
            elif inspect.iscoroutinefunction(fd.func):
                val = self._get_event_loop().run_until_complete(call_fn(**kwargs))
            elif inspect.isgeneratorfunction(fd.func):
                gen = call_fn(**kwargs)
                val = next(gen)

                def _fin_gen(g=gen):
                    try:
                        next(g)
                    except StopIteration:
                        pass
                    finally:
                        g.close()

                entry.finalizers.append(_fin_gen)
            else:
                val = call_fn(**kwargs)

            entry.value = val
            self.scope_entries[fd_scope].setdefault(scope_key, []).append(entry)
            if requester_entry is not None:
                requester_entry.deps.add((fd_scope, scope_key, fd_id))
            return val
        except BaseException:
            # If setup failed AFTER registering finalizers via `request.addfinalizer`, run them in teardown!
            if entry.finalizers:
                self.scope_entries[fd_scope].setdefault(scope_key, []).append(entry)
            raise
        finally:
            self._resolving_stack.pop()

    # ---- Marker Evaluation (skip, skipif, xfail) ----

    def _check_skip_marks(self, node: _TestNode) -> Optional[str]:
        for m in node.own_markers:
            if m.name == "skip":
                reason = m.kwargs.get("reason")
                if reason is None and m.args:
                    reason = str(m.args[0])
                return reason or "unconditional skip"
            if m.name == "skipif":
                cond = m.args[0] if m.args else m.kwargs.get("condition", False)
                if isinstance(cond, str):
                    cond = bool(eval(cond, vars(node.module)))
                if cond:
                    reason = m.kwargs.get("reason")
                    if reason is None and len(m.args) > 1:
                        reason = str(m.args[1])
                    return reason or f"condition: {m.args[0] if m.args else ''}"
        return None

    def _get_xfail_mark(self, node: _TestNode) -> Optional[Dict[str, Any]]:
        for m in reversed(node.own_markers):
            if m.name == "xfail":
                cond = m.args[0] if m.args else m.kwargs.get("condition", True)
                if isinstance(cond, str):
                    cond = bool(eval(cond, vars(node.module)))
                if not cond:
                    continue
                reason = m.kwargs.get("reason")
                if reason is None and len(m.args) > 1:
                    reason = str(m.args[1])
                return {
                    "reason": reason or "",
                    "strict": bool(m.kwargs.get("strict", self.xfail_strict)),
                    "run": bool(m.kwargs.get("run", True)),
                    "raises": m.kwargs.get("raises", None),
                }
        return None

    # ---- Report Building (`pytest_runtest_makereport`) ----

    def _default_make_report(
        self,
        item: _TestNode,
        call: _CallInfo,
        xfail_info: Optional[Dict[str, Any]] = None,
        capstdout: str = "",
        capstderr: str = "",
        subtest_fail_msg: Optional[str] = None,
    ) -> _TestReport:
        when = call.when
        excinfo = call.excinfo
        outcome = "passed"
        longrepr: Any = ""
        message = ""
        reason: Optional[str] = None
        wasxfail: Optional[str] = None

        if excinfo is None:
            if subtest_fail_msg is not None and when == "call":
                outcome = "failed"
                message = subtest_fail_msg
                longrepr = subtest_fail_msg
            elif xfail_info is not None and when == "call":
                if xfail_info["strict"]:
                    outcome = "failed"
                    reason = xfail_info["reason"]
                    message = f"[XPASS(strict)] {reason}" if reason else "[XPASS(strict)]"
                    longrepr = message
                else:
                    outcome = "passed"
                    reason = xfail_info["reason"]
                    wasxfail = reason or "xpassed"
        else:
            exc = excinfo.value
            assert exc is not None
            if isinstance(exc, self.skipped_types):
                outcome = "skipped"
                reason = getattr(exc, "msg", None) or str(exc) or "skipped"
                message = reason
                longrepr = reason
            elif isinstance(exc, self.xfailed_types):
                outcome = "skipped"
                reason = getattr(exc, "msg", None) or str(exc) or "xfail"
                message = reason
                wasxfail = reason
                longrepr = reason
            elif isinstance(exc, self.exit_types):
                outcome = "failed"
                message = f"Exit: {exc}"
                longrepr = message
            elif xfail_info is not None and when == "call":
                expected_raises = xfail_info["raises"]
                if expected_raises is None or isinstance(exc, expected_raises):
                    outcome = "skipped"
                    reason = xfail_info["reason"] or str(exc) or "xfail"
                    message = reason
                    wasxfail = reason
                    longrepr = reason
                else:
                    outcome = "failed"
                    message, longrepr = _format_traceback(
                        type(exc), exc, exc.__traceback__, self.tb_style, self.rootdir
                    )
            else:
                outcome = "failed"
                message, longrepr = _format_traceback(
                    type(exc), exc, exc.__traceback__, self.tb_style, self.rootdir
                )

        return _TestReport(
            nodeid=item.nodeid,
            location=item.location,
            keywords=item.keywords,
            outcome=outcome,
            longrepr=longrepr,
            when=when,
            duration=call.duration,
            user_properties=item.user_properties,
            wasxfail=wasxfail,
            capstdout=capstdout,
            capstderr=capstderr,
            message=message,
            reason=reason,
        )

    def _invoke_makereport(
        self,
        item: _TestNode,
        call: _CallInfo,
        xfail_info: Optional[Dict[str, Any]] = None,
        capstdout: str = "",
        capstderr: str = "",
        subtest_fail_msg: Optional[str] = None,
    ) -> _TestReport:
        def _default(item: _TestNode = item, call: _CallInfo = call) -> _TestReport:
            return self._default_make_report(
                item,
                call,
                xfail_info=xfail_info,
                capstdout=capstdout,
                capstderr=capstderr,
                subtest_fail_msg=subtest_fail_msg,
            )

        if not self.hook_manager.has_hooks("pytest_runtest_makereport"):
            return _default()

        rep = self.hook_manager.call_hook(
            "pytest_runtest_makereport",
            {"item": item, "call": call},
            firstresult=True,
            default_impl=_default,
            lifo=True,
        )
        return rep if rep is not None else _default()

    # ---- Execute a Single Test Item ----

    def _run_single_node(
        self,
        node: _TestNode,
        conftests: List[Dict[str, Any]],
        ut_class_setup_done: Dict[type, bool],
        next_node: Optional[_TestNode] = None,
        is_last_in_session: bool = False,
    ) -> Tuple[Dict[str, Any], List[Dict[str, Any]]]:
        node_loc = (
            f"{node.rel_path}:{node.location[1]}"
            if node.location[1] is not None
            else node.nodeid
        )

        # 1. Check static skip / skipif markers before setup!
        skip_reason = self._check_skip_marks(node)
        if skip_reason is not None:
            now = time.perf_counter()
            skip_exc = _KytoSkipped(skip_reason)
            s_call = _CallInfo("setup", _ShimExceptionInfo(_KytoSkipped, skip_exc, None), now, now)
            rep_s = self._invoke_makereport(node, s_call)
            t_call = _CallInfo("teardown", None, now, now)
            self._invoke_makereport(node, t_call)
            return (
                {
                    "event": "test_result",
                    "nodeid": node.nodeid,
                    "outcome": "skipped" if rep_s.skipped else ("passed" if rep_s.passed else "error"),
                    "duration_ms": 0.0,
                    "setup_duration_ms": 0.0,
                    "teardown_duration_ms": 0.0,
                    "phase": "setup",
                    "message": rep_s._message or skip_reason,
                    "longrepr": "" if rep_s.skipped else rep_s.longreprtext,
                    "stdout": "",
                    "stderr": "",
                    "caplog": "",
                    "reruns": 0,
                    "reason": rep_s._reason or skip_reason,
                    "location": node_loc,
                    "is_subtest": False,
                    "subtest_context": None,
                    "subtest_passed_count": 0,
                },
                [],
            )

        xfail_info = self._get_xfail_mark(node)
        if xfail_info is not None and not xfail_info["run"]:
            now = time.perf_counter()
            xf_reason = xfail_info["reason"] or "[NOTRUN]"
            xf_exc = _KytoXFailed(xf_reason)
            s_call = _CallInfo("setup", _ShimExceptionInfo(_KytoXFailed, xf_exc, None), now, now)
            self._invoke_makereport(node, s_call, xfail_info=xfail_info)
            t_call = _CallInfo("teardown", None, now, now)
            self._invoke_makereport(node, t_call)
            return (
                {
                    "event": "test_result",
                    "nodeid": node.nodeid,
                    "outcome": "xfailed",
                    "duration_ms": 0.0,
                    "setup_duration_ms": 0.0,
                    "teardown_duration_ms": 0.0,
                    "phase": "setup",
                    "message": xf_reason,
                    "longrepr": "",
                    "stdout": "",
                    "stderr": "",
                    "caplog": "",
                    "reruns": 0,
                    "reason": xf_reason,
                    "location": node_loc,
                    "is_subtest": False,
                    "subtest_context": None,
                    "subtest_passed_count": 0,
                },
                [],
            )

        # Scope transition (tears down old class/module/package fixtures if changed)
        pkg_key = os.path.dirname(node.abs_path)
        cls_key = (node.abs_path, node.cls.__name__) if node.cls is not None else None
        self._transition_scopes(pkg_key, node.abs_path, cls_key)
        self.active_scope_keys["function"] = node.nodeid

        self._current_fixture_map = self._collect_fixture_map(conftests, node.module, node.cls)

        node._instance = None
        prev_active_cfs = self._active_conftest_ids
        self._active_conftest_ids = {
            id(self.conftest_cache[os.path.realpath(cf["abs_path"])])
            for cf in conftests
            if os.path.realpath(cf["abs_path"]) in self.conftest_cache
        }

        # Start sys capture & per-test log capture
        capsys_handle: Optional[_CapSys] = None
        if self.capture:
            capsys_handle = _CapSys()
            capsys_handle.start()
            self._active_capsys = capsys_handle

        caplog_handle = _CapLog(
            level=self._log_level,
            fmt=self._log_format,
            datefmt=self._log_date_format,
        )
        self._active_caplog = caplog_handle

        subtests_obj = _Subtests(self, node)
        self._active_subtests = subtests_obj

        setup_ms = 0.0
        call_ms = 0.0
        teardown_ms = 0.0
        rep_setup: Optional[_TestReport] = None
        rep_call: Optional[_TestReport] = None
        rep_teardown: Optional[_TestReport] = None

        prev_warn_nodeid = self._current_warning_nodeid
        self._current_warning_nodeid = node.nodeid
        prev_log_nodeid = self._current_log_nodeid
        self._current_log_nodeid = node.nodeid
        warn_ctx = warnings.catch_warnings()
        warn_ctx.__enter__()
        warnings.showwarning = self._showwarning_hook

        try:
            # ---- PHASE 1: SETUP ----
            self._current_log_phase = "setup"
            if self.randomly_seed is not None and self.randomly_reset_seed:
                _reseed_random(self.randomly_seed)

            t_setup0 = time.perf_counter()
            setup_excinfo: Optional[_ShimExceptionInfo] = None
            call_kwargs: Dict[str, Any] = {}
            try:
                # 0. Apply `@pytest.mark.filterwarnings(...)` marks (module -> class -> function -> param)
                mark_filters: List[str] = []
                for m in node.own_markers:
                    if m.name == "filterwarnings":
                        for arg in m.args:
                            mark_filters.append(str(arg))
                if mark_filters:
                    _apply_parsed_warning_filters(mark_filters)

                # 1. Run module/class xunit hooks & unittest class/module hooks in proper scope order
                self._ensure_xunit_module_setup(node)
                if node.cls is not None:
                    self._ensure_xunit_class_setup(node)

                # 2. Run autouse fixtures in scope order (session -> package -> module -> class -> function)
                autouse_tops: List[_FixtureDef] = []
                for stack in self._current_fixture_map.values():
                    if any(fd.autouse for fd in stack):
                        autouse_tops.append(stack[-1])
                autouse_tops.sort(
                    key=lambda fd: (SCOPE_ORDER[fd.resolve_scope(self.config_obj)], fd.owner_order),
                )
                for fd in autouse_tops:
                    self.resolve_fixture(fd.name, node, requesting_scope="function")

                # 3. Run `@pytest.mark.usefixtures(...)`
                for m in node.own_markers:
                    if m.name == "usefixtures":
                        for fx_name in m.args:
                            self.resolve_fixture(str(fx_name), node, requesting_scope="function")

                # 4. Resolve test function arguments
                fn_argnames = self._get_func_argnames(node.function, is_method=(node.cls is not None))
                if not node.is_unittest:
                    for aname in fn_argnames:
                        call_kwargs[aname] = self.resolve_fixture(aname, node, requesting_scope="function")
                else:
                    for aname in fn_argnames:
                        if aname in node.callspec_params:
                            call_kwargs[aname] = node.callspec_params[aname]

                # 5. Run function/method xunit setup hooks (in SETUP phase so errors report as setup ERROR!)
                if not node.is_unittest:
                    self._run_xunit_func_setup(node)
            except BaseException as exc:
                if isinstance(exc, KeyboardInterrupt):
                    raise
                if isinstance(exc, bdb.BdbQuit):
                    self._pdb_quit_requested = True
                elif self.pdb_enabled and not isinstance(exc, self.skipped_types + self.xfailed_types):
                    self._enter_post_mortem(node, "setup", exc)
                setup_excinfo = _ShimExceptionInfo(type(exc), exc, exc.__traceback__)

            t_setup1 = time.perf_counter()
            setup_ms = (t_setup1 - t_setup0) * 1000.0
            setup_call = _CallInfo("setup", setup_excinfo, t_setup0, t_setup1)
            rep_setup = self._invoke_makereport(
                node,
                setup_call,
                xfail_info=xfail_info,
                capstdout=capsys_handle._out.getvalue() if capsys_handle else "",
                capstderr=capsys_handle._err.getvalue() if capsys_handle else "",
            )

            # ---- PHASE 2: CALL (only if setup passed) ----
            if rep_setup.passed:
                self._current_log_phase = "call"
                if self.randomly_seed is not None and self.randomly_reset_seed:
                    _reseed_random(self.randomly_seed)

                t_call0 = time.perf_counter()
                call_excinfo: Optional[_ShimExceptionInfo] = None
                call_result: Any = None
                try:
                    if node.is_unittest and node.cls is not None:
                        self._run_unittest_method(node, call_kwargs, ut_class_setup_done, subtests_obj)
                    else:
                        if node.cls is not None:
                            inst = node.get_class_instance()
                            target_fn = getattr(inst, node.function.__name__)
                        else:
                            target_fn = node.function

                        if self.trace_enabled and not inspect.iscoroutinefunction(target_fn):
                            dbg = self._make_pdb_instance()
                            call_result = dbg.runcall(target_fn, **call_kwargs)
                        elif inspect.iscoroutinefunction(target_fn):
                            call_result = self._get_event_loop().run_until_complete(target_fn(**call_kwargs))
                        else:
                            res = target_fn(**call_kwargs)
                            if inspect.isawaitable(res):
                                call_result = self._get_event_loop().run_until_complete(res)
                            else:
                                call_result = res
                except BaseException as exc:
                    if isinstance(exc, KeyboardInterrupt):
                        raise
                    if isinstance(exc, bdb.BdbQuit):
                        self._pdb_quit_requested = True
                    elif self.pdb_enabled and not isinstance(exc, self.skipped_types + self.xfailed_types):
                        expected_xfail = xfail_info is not None and (
                            xfail_info["raises"] is None or isinstance(exc, xfail_info["raises"])
                        )
                        if not expected_xfail:
                            self._enter_post_mortem(node, "call", exc)
                    call_excinfo = _ShimExceptionInfo(type(exc), exc, exc.__traceback__)

                t_call1 = time.perf_counter()
                call_ms = (t_call1 - t_call0) * 1000.0
                subtest_fail_msg = None
                if call_excinfo is None and subtests_obj.failed_count > 0:
                    n_sf = subtests_obj.failed_count
                    subtest_fail_msg = f"contains {n_sf} failed subtest{'s' if n_sf != 1 else ''}"
                call_info = _CallInfo("call", call_excinfo, t_call0, t_call1, result=call_result)
                # Invoking makereport BEFORE teardown lets fixtures read `request.node.rep_call`!
                rep_call = self._invoke_makereport(
                    node,
                    call_info,
                    xfail_info=xfail_info,
                    capstdout=capsys_handle._out.getvalue() if capsys_handle else "",
                    capstderr=capsys_handle._err.getvalue() if capsys_handle else "",
                    subtest_fail_msg=subtest_fail_msg,
                )
        finally:
            # ---- PHASE 3: TEARDOWN ----
            self._current_log_phase = "teardown"
            if self.randomly_seed is not None and self.randomly_reset_seed:
                _reseed_random(self.randomly_seed)

            t_td0 = time.perf_counter()
            td_errors = self._teardown_scope("function", node.nodeid)

            # In session mode, eagerly tear down scopes ending after this item so
            # session/module/class teardown runs before the final item's makereport:teardown
            # (matching pytest's exact lifecycle order!).
            if is_last_in_session:
                for sc_name in ("class", "module", "package", "session"):
                    all_keys = list(
                        dict.fromkeys(
                            list(self.scope_finalizers[sc_name].keys())
                            + list(self.scope_entries[sc_name].keys())
                        )
                    )
                    for k in all_keys:
                        td_errors.extend(self._teardown_scope(sc_name, k))
                    self.active_scope_keys[sc_name] = "session" if sc_name == "session" else None
            elif next_node is not None:
                td_errors.extend(self._teardown_stale_param_fixtures(next_node))
                next_pkg = os.path.dirname(next_node.abs_path)
                next_cls = (next_node.abs_path, next_node.cls.__name__) if next_node.cls is not None else None
                td_errors.extend(self._transition_scopes(next_pkg, next_node.abs_path, next_cls))

            t_td1 = time.perf_counter()
            teardown_ms = (t_td1 - t_td0) * 1000.0

            td_excinfo: Optional[_ShimExceptionInfo] = None
            if td_errors:
                _, exc, tb = td_errors[0]
                if self.pdb_enabled and not isinstance(exc, (bdb.BdbQuit, KeyboardInterrupt)):
                    self._enter_post_mortem(node, "teardown", exc)
                td_excinfo = _ShimExceptionInfo(type(exc), exc, tb)

            td_call = _CallInfo("teardown", td_excinfo, t_td0, t_td1)
            rep_teardown = self._invoke_makereport(
                node,
                td_call,
                xfail_info=None,
                capstdout=capsys_handle._out.getvalue() if capsys_handle else "",
                capstderr=capsys_handle._err.getvalue() if capsys_handle else "",
            )

            self._active_subtests = None
            captured_out = ""
            captured_err = ""
            if capsys_handle is not None:
                cap = capsys_handle.stop()
                captured_out = cap.out
                captured_err = cap.err
                self._active_capsys = None

            captured_log = caplog_handle.text
            caplog_handle.finish()
            self._active_caplog = None

            warn_ctx.__exit__(None, None, None)
            self._current_warning_nodeid = prev_warn_nodeid
            self._current_log_nodeid = prev_log_nodeid
            self._active_conftest_ids = prev_active_cfs

        # Combine setup / call / teardown reports into Kyto's TestResultRecord
        outcome = "passed"
        phase = "call"
        message = ""
        longrepr = ""
        reason: Optional[str] = None

        if rep_setup is not None and not rep_setup.passed:
            phase = "setup"
            if rep_setup.skipped:
                if getattr(rep_setup, "wasxfail", None) is not None:
                    outcome = "xfailed"
                else:
                    outcome = "skipped"
                reason = rep_setup._reason or rep_setup._message or rep_setup.longreprtext or "skipped"
                message = reason
                longrepr = ""
            else:
                outcome = "error"
                message = rep_setup._message or rep_setup.longreprtext.splitlines()[0] if rep_setup.longreprtext else "setup error"
                longrepr = rep_setup.longreprtext
        elif rep_call is not None:
            phase = "call"
            wasxfail = getattr(rep_call, "wasxfail", None)
            if rep_call.passed:
                if wasxfail is not None:
                    outcome = "xpassed"
                    reason = rep_call._reason if rep_call._reason is not None else wasxfail
                else:
                    outcome = "passed"
            elif rep_call.skipped:
                if wasxfail is not None:
                    outcome = "xfailed"
                    reason = rep_call._reason or wasxfail
                else:
                    outcome = "skipped"
                    reason = rep_call._reason or rep_call._message or rep_call.longreprtext or "skipped"
                message = reason or ""
                longrepr = ""
            else:
                outcome = "failed"
                message = rep_call._message or (rep_call.longreprtext.splitlines()[0] if rep_call.longreprtext else "failed")
                longrepr = rep_call.longreprtext

        if rep_teardown is not None and rep_teardown.failed and outcome == "passed":
            phase = "teardown"
            outcome = "error"
            message = rep_teardown._message or (rep_teardown.longreprtext.splitlines()[0] if rep_teardown.longreprtext else "teardown error")
            longrepr = rep_teardown.longreprtext

        if self.session is not None and outcome in ("failed", "error"):
            self.session.testsfailed += 1

        parent_rec = {
            "event": "test_result",
            "nodeid": node.nodeid,
            "outcome": outcome,
            "duration_ms": call_ms,
            "setup_duration_ms": setup_ms,
            "teardown_duration_ms": teardown_ms,
            "phase": phase,
            "message": message,
            "longrepr": longrepr,
            "stdout": captured_out,
            "stderr": captured_err,
            "caplog": captured_log,
            "reruns": 0,
            "reason": reason,
            "location": node_loc,
            "is_subtest": False,
            "subtest_context": None,
            "subtest_passed_count": subtests_obj.passed_count,
        }
        return parent_rec, subtests_obj.records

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
        cls = node.cls
        assert cls is not None
        method_name = node.function.__name__
        inst = cls(methodName=method_name)
        if subtests_obj is not None:
            inst.subTest = subtests_obj.test  # type: ignore[method-assign]

        is_isolated_async = hasattr(unittest, "IsolatedAsyncioTestCase") and isinstance(
            inst, unittest.IsolatedAsyncioTestCase
        )

        # Plain unittest.TestCase with an `async def test_*` (non-IsolatedAsyncioTestCase):
        # keep native coroutine execution for backward compatibility.
        raw_method = getattr(inst, method_name)
        if not is_isolated_async and inspect.iscoroutinefunction(raw_method):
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

        ut_res = _KytoUnittestResult()
        inst.run(ut_res)
        if ut_res.skip_reason is not None:
            raise unittest.SkipTest(ut_res.skip_reason)
        if ut_res.first_error is not None:
            _, exc_val, exc_tb = ut_res.first_error
            if exc_val is not None:
                raise exc_val.with_traceback(exc_tb)

    # ---- Command Handlers ----

    @staticmethod
    def _is_module_level_skip_allowed(exc: BaseException) -> bool:
        return getattr(exc, "allow_module_level", True) is not False

    def handle_collect_module(self, cmd: Dict[str, Any]) -> None:
        rel_path = cmd["rel_path"]
        try:
            nodes, deselected = self._collect_module_nodes(
                rel_path=rel_path,
                abs_path=cmd["abs_path"],
                rewritten_source=cmd.get("rewritten_source"),
                conftests=cmd.get("conftests", []),
                allowed_base_nodeids=cmd.get("allowed_base_nodeids", []),
                node_selectors=cmd.get("node_selectors", []),
                apply_hooks=True,
            )
            self.send(
                {
                    "event": "collected",
                    "rel_path": rel_path,
                    "nodeids": [n.nodeid for n in nodes],
                    "deselected": deselected,
                    "error": None,
                }
            )
        except self.skipped_types as exc:
            if not self._is_module_level_skip_allowed(exc):
                self.send(
                    {
                        "event": "collected",
                        "rel_path": rel_path,
                        "nodeids": [],
                        "deselected": 0,
                        "error": _MODULE_LEVEL_SKIP_ERROR,
                    }
                )
            else:
                self.send(
                    {
                        "event": "collected",
                        "rel_path": rel_path,
                        "nodeids": [],
                        "deselected": 0,
                        "error": None,
                    }
                )
        except BaseException as exc:
            _, longrepr = _format_traceback(type(exc), exc, exc.__traceback__, self.tb_style, self.rootdir)
            self.send(
                {
                    "event": "collected",
                    "rel_path": rel_path,
                    "nodeids": [],
                    "deselected": 0,
                    "error": longrepr or f"{type(exc).__name__}: {exc}",
                }
            )

    def handle_collect_session(self, cmd: Dict[str, Any]) -> None:
        """Collect all modules together and run `pytest_collection_modifyitems` + `--randomly` once."""
        all_nodes: List[_TestNode] = []
        total_deselected = 0
        errors: List[Tuple[str, str]] = []

        for m in cmd.get("modules", []):
            rel_path = m["rel_path"]
            try:
                nodes, desel = self._collect_module_nodes(
                    rel_path=rel_path,
                    abs_path=m["abs_path"],
                    rewritten_source=m.get("rewritten_source"),
                    conftests=m.get("conftests", []),
                    allowed_base_nodeids=m.get("allowed_base_nodeids", []),
                    node_selectors=m.get("node_selectors", []),
                    apply_hooks=False,
                )
                all_nodes.extend(nodes)
                total_deselected += desel
            except self.skipped_types as exc:
                if not self._is_module_level_skip_allowed(exc):
                    errors.append((rel_path, _MODULE_LEVEL_SKIP_ERROR))
            except BaseException as exc:
                _, lr = _format_traceback(type(exc), exc, exc.__traceback__, self.tb_style, self.rootdir)
                errors.append((rel_path, lr or f"{type(exc).__name__}: {exc}"))

        try:
            all_nodes, hook_desel = self._apply_collection_hooks(all_nodes)
            total_deselected += hook_desel
        except BaseException as exc:
            _, lr = _format_traceback(type(exc), exc, exc.__traceback__, self.tb_style, self.rootdir)
            errors.append(("pytest_collection_modifyitems", lr or f"{type(exc).__name__}: {exc}"))

        self.send(
            {
                "event": "session_collected",
                "nodeids": [n.nodeid for n in all_nodes],
                "deselected": total_deselected,
                "errors": errors,
            }
        )

    def _execute_node_list(
        self,
        nodes: List[_TestNode],
        skip_set: set,
        reruns: int,
        maxfail_rem: Optional[int],
        whole_session: bool,
    ) -> None:
        ut_class_setup_done: Dict[type, bool] = {}
        failures_seen = 0

        # Pre-filter skipped nodeids (e.g. already completed before a timeout respawn)
        runnable_nodes = [n for n in nodes if n.nodeid not in skip_set]
        total = len(runnable_nodes)

        for idx, node in enumerate(runnable_nodes):
            if maxfail_rem is not None and failures_seen >= maxfail_rem:
                break
            if self._pdb_quit_requested:
                break
            if self.session is not None and (self.session.shouldstop or self.session.shouldfail):
                break

            next_node = runnable_nodes[idx + 1] if idx + 1 < total else None
            is_last = whole_session and (idx == total - 1)

            self.send({"event": "test_start", "nodeid": node.nodeid})

            attempts = 0
            while True:
                res, sub_recs = self._run_single_node(
                    node,
                    node._conftests,
                    ut_class_setup_done,
                    next_node=next_node,
                    is_last_in_session=is_last,
                )
                if res["outcome"] in ("failed", "error") and attempts < reruns:
                    attempts += 1
                    continue
                res["reruns"] = attempts
                break

            for srec in sub_recs:
                self.send(srec)
            if res["outcome"] in ("failed", "error"):
                failures_seen += 1
            self.send(res)

    def handle_run_module(self, cmd: Dict[str, Any]) -> None:
        rel_path = cmd["rel_path"]
        reruns = int(cmd.get("reruns", 0))
        skip_set = set(cmd.get("skip_nodeids", []))
        maxfail_rem = cmd.get("maxfail_remaining")

        try:
            nodes, deselected = self._collect_module_nodes(
                rel_path=rel_path,
                abs_path=cmd["abs_path"],
                rewritten_source=cmd.get("rewritten_source"),
                conftests=cmd.get("conftests", []),
                allowed_base_nodeids=cmd.get("allowed_base_nodeids", []),
                node_selectors=cmd.get("node_selectors", []),
                apply_hooks=True,
            )
        except self.skipped_types as exc:
            if not self._is_module_level_skip_allowed(exc):
                err_msg = _MODULE_LEVEL_SKIP_ERROR
                self.send(
                    {
                        "event": "test_result",
                        "nodeid": rel_path,
                        "outcome": "error",
                        "duration_ms": 0.0,
                        "setup_duration_ms": 0.0,
                        "teardown_duration_ms": 0.0,
                        "phase": "collect",
                        "message": err_msg,
                        "longrepr": err_msg,
                        "stdout": "",
                        "stderr": "",
                        "reruns": 0,
                        "reason": None,
                        "is_subtest": False,
                        "subtest_context": None,
                        "subtest_passed_count": 0,
                    }
                )
                self.send({"event": "module_done", "rel_path": rel_path, "deselected": 0, "error": err_msg})
                return
            reason = getattr(exc, "msg", None) or str(exc) or "module skipped"
            self.send(
                {
                    "event": "test_result",
                    "nodeid": rel_path,
                    "outcome": "skipped",
                    "duration_ms": 0.0,
                    "setup_duration_ms": 0.0,
                    "teardown_duration_ms": 0.0,
                    "phase": "collect",
                    "message": reason,
                    "longrepr": "",
                    "stdout": "",
                    "stderr": "",
                    "reruns": 0,
                    "reason": reason,
                    "is_subtest": False,
                    "subtest_context": None,
                    "subtest_passed_count": 0,
                }
            )
            self.send({"event": "module_done", "rel_path": rel_path, "deselected": 0, "error": None})
            return
        except BaseException as exc:
            msg, longrepr = _format_traceback(type(exc), exc, exc.__traceback__, self.tb_style, self.rootdir)
            self.send(
                {
                    "event": "test_result",
                    "nodeid": rel_path,
                    "outcome": "error",
                    "duration_ms": 0.0,
                    "setup_duration_ms": 0.0,
                    "teardown_duration_ms": 0.0,
                    "phase": "collect",
                    "message": msg,
                    "longrepr": longrepr,
                    "stdout": "",
                    "stderr": "",
                    "reruns": 0,
                    "reason": None,
                    "is_subtest": False,
                    "subtest_context": None,
                    "subtest_passed_count": 0,
                }
            )
            self.send({"event": "module_done", "rel_path": rel_path, "deselected": 0, "error": msg})
            return

        self._execute_node_list(nodes, skip_set, reruns, maxfail_rem, whole_session=False)
        if self.cov_tracer is not None:
            self.cov_tracer.flush()
        self.send({"event": "module_done", "rel_path": rel_path, "deselected": deselected, "error": None})

    def handle_run_session(self, cmd: Dict[str, Any]) -> None:
        """Collect all modules, run `pytest_collection_modifyitems` + `--randomly` globally, then run all items."""
        reruns = int(cmd.get("reruns", 0))
        skip_set = set(cmd.get("skip_nodeids", []))
        maxfail_rem = cmd.get("maxfail_remaining")

        all_nodes: List[_TestNode] = []
        total_deselected = 0

        for m in cmd.get("modules", []):
            rel_path = m["rel_path"]
            try:
                nodes, desel = self._collect_module_nodes(
                    rel_path=rel_path,
                    abs_path=m["abs_path"],
                    rewritten_source=m.get("rewritten_source"),
                    conftests=m.get("conftests", []),
                    allowed_base_nodeids=m.get("allowed_base_nodeids", []),
                    node_selectors=m.get("node_selectors", []),
                    apply_hooks=False,
                )
                all_nodes.extend(nodes)
                total_deselected += desel
            except self.skipped_types as exc:
                if not self._is_module_level_skip_allowed(exc):
                    err_msg = _MODULE_LEVEL_SKIP_ERROR
                    if rel_path not in skip_set:
                        self.send(
                            {
                                "event": "test_result",
                                "nodeid": rel_path,
                                "outcome": "error",
                                "duration_ms": 0.0,
                                "setup_duration_ms": 0.0,
                                "teardown_duration_ms": 0.0,
                                "phase": "collect",
                                "message": err_msg,
                                "longrepr": err_msg,
                                "stdout": "",
                                "stderr": "",
                                "reruns": 0,
                                "reason": None,
                                "is_subtest": False,
                                "subtest_context": None,
                                "subtest_passed_count": 0,
                            }
                        )
                    continue
                reason = getattr(exc, "msg", None) or str(exc) or "module skipped"
                if rel_path not in skip_set:
                    self.send(
                        {
                            "event": "test_result",
                            "nodeid": rel_path,
                            "outcome": "skipped",
                            "duration_ms": 0.0,
                            "setup_duration_ms": 0.0,
                            "teardown_duration_ms": 0.0,
                            "phase": "collect",
                            "message": reason,
                            "longrepr": "",
                            "stdout": "",
                            "stderr": "",
                            "reruns": 0,
                            "reason": reason,
                            "is_subtest": False,
                            "subtest_context": None,
                            "subtest_passed_count": 0,
                        }
                    )
            except BaseException as exc:
                msg, longrepr = _format_traceback(type(exc), exc, exc.__traceback__, self.tb_style, self.rootdir)
                if rel_path not in skip_set:
                    self.send(
                        {
                            "event": "test_result",
                            "nodeid": rel_path,
                            "outcome": "error",
                            "duration_ms": 0.0,
                            "setup_duration_ms": 0.0,
                            "teardown_duration_ms": 0.0,
                            "phase": "collect",
                            "message": msg,
                            "longrepr": longrepr,
                            "stdout": "",
                            "stderr": "",
                            "reruns": 0,
                            "reason": None,
                            "is_subtest": False,
                            "subtest_context": None,
                            "subtest_passed_count": 0,
                        }
                    )

        try:
            all_nodes, hook_desel = self._apply_collection_hooks(all_nodes)
            total_deselected += hook_desel
        except BaseException as exc:
            msg, longrepr = _format_traceback(type(exc), exc, exc.__traceback__, self.tb_style, self.rootdir)
            self.send(
                {
                    "event": "test_result",
                    "nodeid": "pytest_collection_modifyitems",
                    "outcome": "error",
                    "duration_ms": 0.0,
                    "setup_duration_ms": 0.0,
                    "teardown_duration_ms": 0.0,
                    "phase": "collect",
                    "message": msg,
                    "longrepr": longrepr,
                    "stdout": "",
                    "stderr": "",
                    "reruns": 0,
                    "reason": None,
                    "is_subtest": False,
                    "subtest_context": None,
                    "subtest_passed_count": 0,
                }
            )
            self.send({"event": "session_run_done", "deselected": total_deselected})
            return

        self._execute_node_list(all_nodes, skip_set, reruns, maxfail_rem, whole_session=True)
        if self.cov_tracer is not None:
            self.cov_tracer.flush()
        self.send({"event": "session_run_done", "deselected": total_deselected})

    def handle_teardown_session(self, cmd: Optional[Dict[str, Any]] = None) -> None:
        exitstatus = int((cmd or {}).get("exitstatus", 0))
        errors: List[Dict[str, Any]] = []
        for scope in ("class", "module", "package", "session"):
            keys = list(
                dict.fromkeys(
                    list(self.scope_finalizers[scope].keys())
                    + list(self.scope_entries[scope].keys())
                )
            )
            for k in keys:
                for sc, exc, tb in self._teardown_scope(scope, k):
                    msg, lr = _format_traceback(type(exc), exc, tb, self.tb_style, self.rootdir)
                    errors.append(
                        {
                            "event": "test_result",
                            "nodeid": f"{sc}::{k}",
                            "outcome": "error",
                            "duration_ms": 0.0,
                            "setup_duration_ms": 0.0,
                            "teardown_duration_ms": 0.0,
                            "phase": "teardown",
                            "message": msg,
                            "longrepr": lr,
                            "stdout": "",
                            "stderr": "",
                            "reruns": 0,
                            "reason": None,
                            "is_subtest": False,
                            "subtest_context": None,
                            "subtest_passed_count": 0,
                        }
                    )

        # Run `pytest_sessionfinish(session, exitstatus)` then `pytest_unconfigure(config)`
        if self._session_started and self.session is not None:
            self.session.exitstatus = exitstatus
            try:
                self.hook_manager.call_hook(
                    "pytest_sessionfinish",
                    {"session": self.session, "exitstatus": exitstatus},
                    lifo=True,
                )
            except BaseException as exc:
                msg, lr = _format_traceback(type(exc), exc, exc.__traceback__, self.tb_style, self.rootdir)
                errors.append(
                    {
                        "event": "test_result",
                        "nodeid": "pytest_sessionfinish",
                        "outcome": "error",
                        "duration_ms": 0.0,
                        "setup_duration_ms": 0.0,
                        "teardown_duration_ms": 0.0,
                        "phase": "teardown",
                        "message": msg,
                        "longrepr": lr,
                        "stdout": "",
                        "stderr": "",
                        "reruns": 0,
                        "reason": None,
                        "is_subtest": False,
                        "subtest_context": None,
                        "subtest_passed_count": 0,
                    }
                )
            self._session_started = False

        if self._configured and self.config_obj is not None:
            try:
                self.hook_manager.call_hook(
                    "pytest_unconfigure",
                    {"config": self.config_obj},
                    lifo=True,
                )
            except BaseException as exc:
                msg, lr = _format_traceback(type(exc), exc, exc.__traceback__, self.tb_style, self.rootdir)
                errors.append(
                    {
                        "event": "test_result",
                        "nodeid": "pytest_unconfigure",
                        "outcome": "error",
                        "duration_ms": 0.0,
                        "setup_duration_ms": 0.0,
                        "teardown_duration_ms": 0.0,
                        "phase": "teardown",
                        "message": msg,
                        "longrepr": lr,
                        "stdout": "",
                        "stderr": "",
                        "reruns": 0,
                        "reason": None,
                        "is_subtest": False,
                        "subtest_context": None,
                        "subtest_passed_count": 0,
                    }
                )
            self._configured = False

        if self._orig_showwarning is not None:
            warnings.showwarning = self._orig_showwarning
            self._orig_showwarning = None

        if self._orig_breakpointhook is not None:
            sys.breakpointhook = self._orig_breakpointhook
            self._orig_breakpointhook = None

        if self._live_log_handler is not None:
            logging.getLogger().removeHandler(self._live_log_handler)
            self._live_log_handler = None
        if self._saved_root_log_level is not None:
            logging.getLogger().setLevel(self._saved_root_log_level)
            self._saved_root_log_level = None

        if self.cov_tracer is not None:
            self.cov_tracer.stop()
            self.cov_tracer = None

        if self._active_loop is not None and not self._active_loop.is_closed():
            self._active_loop.close()
        self.tmp_path_factory.cleanup()
        self.send({"event": "session_done", "errors": errors})


# ---------------------------------------------------------------------------
# Entrypoint: Connect to Rust Coordinator (Unix socket or loopback TCP)
# ---------------------------------------------------------------------------

def _connect_ipc(endpoint: str) -> socket.socket:
    if endpoint.startswith("tcp://"):
        host_port = endpoint[len("tcp://"):]
        host, port_str = host_port.rsplit(":", 1)
        sock = socket.socket(socket.AF_INET, socket.SOCK_STREAM)
        sock.setsockopt(socket.IPPROTO_TCP, socket.TCP_NODELAY, 1)
        sock.connect((host, int(port_str)))
        return sock
    sock_path = endpoint[len("unix://"):] if endpoint.startswith("unix://") else endpoint
    sock = socket.socket(socket.AF_UNIX, socket.SOCK_STREAM)
    sock.connect(sock_path)
    return sock


def main() -> None:
    if len(sys.argv) < 2:
        sys.stderr.write("usage: worker.py <ipc_endpoint>\n")
        sys.exit(2)

    # Remove the temp directory where the embedded worker script was materialized from sys.path
    # so `/tmp` never pollutes module imports or `--import-mode=importlib` module naming!
    worker_dir = os.path.realpath(os.path.dirname(_WORKER_FILE))
    sys.path[:] = [p for p in sys.path if not p or os.path.realpath(p) != worker_dir]

    endpoint = sys.argv[1]
    auth_token = os.environ.get("KYTO_IPC_TOKEN", "")
    pytest_ver = _install_pytest_shim_if_needed()

    sock = _connect_ipc(endpoint)
    rfile = sock.makefile("r", encoding="utf-8", buffering=65536)
    wfile = sock.makefile("w", encoding="utf-8", buffering=65536)

    def send(payload: Dict[str, Any]) -> None:
        wfile.write(json.dumps(payload, separators=(",", ":")) + "\n")
        wfile.flush()

    runner = _WorkerRunner(send)

    send(
        {
            "event": "ready",
            "python_version": f"{sys.version_info.major}.{sys.version_info.minor}.{sys.version_info.micro}",
            "pytest_version": pytest_ver,
            "auth_token": auth_token,
        }
    )

    try:
        for line in rfile:
            line = line.strip()
            if not line:
                continue
            cmd = json.loads(line)
            kind = cmd.get("cmd")
            if kind == "parse_options":
                runner.handle_parse_options(cmd)
            elif kind == "init":
                runner.handle_init(cmd)
            elif kind == "collect_module":
                runner.handle_collect_module(cmd)
            elif kind == "collect_session":
                runner.handle_collect_session(cmd)
            elif kind == "run_module":
                runner.handle_run_module(cmd)
            elif kind == "run_session":
                runner.handle_run_session(cmd)
            elif kind == "teardown_session":
                runner.handle_teardown_session(cmd)
            elif kind == "shutdown":
                break
    except KeyboardInterrupt:
        # Parent coordinator handles SIGINT, reporting, and clean exit code 2.
        pass
    finally:
        if runner.cov_tracer is not None:
            runner.cov_tracer.stop()
        try:
            rfile.close()
            wfile.close()
            sock.close()
        except Exception:
            pass


if __name__ == "__main__":
    main()
