#!/usr/bin/env python3
"""
Amerim embedded Python worker runtime.
Communicates with the Rust coordinator over a Unix domain socket using newline-delimited JSON.
Zero external dependencies (stdlib only); interoperates seamlessly with installed pytest 7/8/9
and provides a built-in fallback pytest shim when pytest is not installed.
"""

from __future__ import annotations

import argparse
import asyncio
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

# Keep real stdio handles for uncaptured output or capfd.
_REAL_STDOUT = sys.stdout
_REAL_STDERR = sys.stderr

CaptureResult = namedtuple("CaptureResult", ["out", "err"])


# ---------------------------------------------------------------------------
# Rich Assertion Runtime (`__amerim_rt__`)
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


def _raise_assertion(detail: str, msg_fn: Optional[Callable[[], Any]]) -> None:
    __tracebackhide__ = True
    if msg_fn is not None:
        custom = msg_fn()
        raise AssertionError(f"{custom}\n{detail}")
    raise AssertionError(detail)


class _AmerimAssertionRuntime:
    """Fast runtime helpers called by Rust-rewritten Python `assert` statements."""

    @staticmethod
    def assert_cmp(
        lhs: Any,
        op: str,
        rhs: Any,
        lhs_lbl: str,
        rhs_lbl: str,
        full_lbl: str,
        msg_fn: Optional[Callable[[], Any]] = None,
    ) -> None:
        __tracebackhide__ = True
        if _apply_cmp(lhs, op, rhs):
            return
        lhs_r = _safe_repr(lhs)
        rhs_r = _safe_repr(rhs)
        lines = [f"assert {lhs_r} {op} {rhs_r}"]
        if lhs_lbl != lhs_r:
            lines.append(f" +  where {lhs_r} = {lhs_lbl}")
        if rhs_lbl != rhs_r:
            lines.append(f" +  and   {rhs_r} = {rhs_lbl}")
        if op == "==":
            diff_lines = _format_eq_diff(lhs, rhs)
            lines.extend(diff_lines)
        _raise_assertion("\n".join(lines), msg_fn)

    @staticmethod
    def assert_chain(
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
            if not _apply_cmp(prev, op, rhs):
                lhs_r = _safe_repr(prev)
                rhs_r = _safe_repr(rhs)
                lines = [
                    f"assert {lhs_r} {op} {rhs_r}",
                    f" +  in chained comparison: {full_lbl}",
                ]
                if prev_lbl != lhs_r:
                    lines.append(f" +  where {lhs_r} = {prev_lbl}")
                if rhs_lbl != rhs_r:
                    lines.append(f" +  and   {rhs_r} = {rhs_lbl}")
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
        if not val:
            return
        val_r = _safe_repr(val)
        lines = [f"assert not {val_r}"]
        if val_lbl != val_r:
            lines.append(f" +  where {val_r} = {val_lbl}")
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
                if not val:
                    val_r = _safe_repr(val)
                    lines = [f"assert ({full_lbl})", f" +  where {val_r} = {lbl}"]
                    _raise_assertion("\n".join(lines), msg_fn)
            return
        if op == "or":
            seen = []
            for thunk, lbl in zip(thunks, labels):
                val = thunk()
                if val:
                    return
                seen.append((val, lbl))
            lines = [f"assert ({full_lbl})"]
            for val, lbl in seen:
                lines.append(f" +  where {_safe_repr(val)} = {lbl}")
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
        kwargs = dict(kwargs_list)
        res = func(*args, **kwargs)
        if res:
            return
        res_r = _safe_repr(res)
        arg_reprs = [_safe_repr(a, 80) for a in args]
        kw_reprs = [f"{k}={_safe_repr(v, 80)}" for k, v in kwargs_list]
        call_rendered = f"{func_lbl}({', '.join(arg_reprs + kw_reprs)})"
        lines = [f"assert {res_r}", f" +  where {res_r} = {call_rendered}"]
        _raise_assertion("\n".join(lines), msg_fn)

    @staticmethod
    def assert_truthy(
        val: Any,
        full_lbl: str,
        msg_fn: Optional[Callable[[], Any]] = None,
    ) -> None:
        __tracebackhide__ = True
        if val:
            return
        val_r = _safe_repr(val)
        lines = [f"assert {val_r}"]
        if full_lbl != val_r:
            lines.append(f" +  where {val_r} = {full_lbl}")
        _raise_assertion("\n".join(lines), msg_fn)


__amerim_rt__ = _AmerimAssertionRuntime()


# ---------------------------------------------------------------------------
# Outcome Exceptions & Fallback `pytest` Shim (when pytest is not installed)
# ---------------------------------------------------------------------------

class _AmerimOutcome(BaseException):
    def __init__(self, msg: str = "") -> None:
        super().__init__(msg)
        self.msg = msg


class _AmerimSkipped(_AmerimOutcome):
    pass


class _AmerimFailed(_AmerimOutcome):
    pass


class _AmerimXFailed(_AmerimOutcome):
    pass


class _AmerimExit(_AmerimOutcome):
    pass


class _AmerimUsageError(Exception):
    pass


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


class _AmerimMonkeyPatch:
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

        return getattr(real_pytest, "__version__", "unknown")
    except ImportError:
        pass

    mod = types.ModuleType("pytest")

    def fixture(
        fixture_function: Optional[Callable[..., Any]] = None,
        *,
        scope: str = "function",
        params: Optional[Iterable[Any]] = None,
        autouse: bool = False,
        ids: Any = None,
        name: Optional[str] = None,
    ) -> Any:
        def _wrap(fn: Callable[..., Any]) -> Callable[..., Any]:
            fn._amerim_fixture = {  # type: ignore[attr-defined]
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
        raise _AmerimSkipped(reason)

    def fail(reason: str = "", pytrace: bool = True) -> None:
        raise _AmerimFailed(reason)

    def xfail(reason: str = "") -> None:
        raise _AmerimXFailed(reason)

    def exit_fn(reason: str = "", returncode: Optional[int] = None) -> None:
        raise _AmerimExit(reason)

    def importorskip(modname: str, minversion: Optional[str] = None, reason: Optional[str] = None) -> Any:
        try:
            return importlib.import_module(modname)
        except ImportError:
            raise _AmerimSkipped(reason or f"could not import {modname!r}")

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

    mod.__version__ = "amerim-shim-0.1"  # type: ignore[attr-defined]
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
    mod.MonkeyPatch = _AmerimMonkeyPatch  # type: ignore[attr-defined]
    mod.hookimpl = hookimpl  # type: ignore[attr-defined]
    mod.hookspec = hookspec  # type: ignore[attr-defined]
    mod.UsageError = _AmerimUsageError  # type: ignore[attr-defined]
    mod.Stash = _Stash  # type: ignore[attr-defined]
    mod.StashKey = _StashKey  # type: ignore[attr-defined]
    mod.ExitCode = _ExitCode  # type: ignore[attr-defined]

    sys.modules["pytest"] = mod
    return None


# Collect all outcome exception classes from both real pytest and amerim shim.
def _get_outcome_classes():
    skipped = [_AmerimSkipped, unittest.SkipTest]
    failed = [_AmerimFailed]
    xfailed = [_AmerimXFailed]
    exited = [_AmerimExit]
    usage_errors = [_AmerimUsageError]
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


class _CapLogHandler(logging.Handler):
    def __init__(self) -> None:
        super().__init__()
        self.records: List[logging.LogRecord] = []

    def emit(self, record: logging.LogRecord) -> None:
        self.records.append(record)


class _CapLog:
    def __init__(self) -> None:
        self.handler = _CapLogHandler()
        self._saved_levels: Dict[Optional[str], int] = {}
        self._root = logging.getLogger()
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
        self._base = pathlib.Path(tempfile.mkdtemp(prefix="amerim-")).resolve()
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
        self._path = pathlib.Path(rootdir) / ".amerim_cache" / "user_cache.json"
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


class _AmerimCoverageTracer:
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
                    mon.use_tool_id(cand, "amerim_cov")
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
# Pytest Introspection Helpers (pytest 7, 8, 9, and amerim shim)
# ---------------------------------------------------------------------------

SCOPE_ORDER = {"session": 0, "package": 1, "module": 2, "class": 3, "function": 4}


class _FixtureDef:
    __slots__ = ("name", "func", "scope", "autouse", "params", "ids", "is_builtin", "owner_order")

    def __init__(
        self,
        name: str,
        func: Callable[..., Any],
        scope: str = "function",
        autouse: bool = False,
        params: Optional[List[Any]] = None,
        ids: Any = None,
        is_builtin: bool = False,
        owner_order: int = 0,
    ) -> None:
        self.name = name
        self.func = func
        self.scope = scope if scope in SCOPE_ORDER else "function"
        self.autouse = autouse
        self.params = params
        self.ids = ids
        self.is_builtin = is_builtin
        self.owner_order = owner_order


def _extract_fixture_def(attr_name: str, obj: Any, owner_order: int) -> Optional[_FixtureDef]:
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
        if callable(scope):
            scope = "function"
        params = getattr(marker, "params", None)
        return _FixtureDef(
            name=getattr(marker, "name", None) or getattr(obj, "name", None) or attr_name,
            func=fn,
            scope=str(scope),
            autouse=bool(getattr(marker, "autouse", False)),
            params=list(params) if params is not None else None,
            ids=getattr(marker, "ids", None),
            owner_order=owner_order,
        )

    # pytest 7.x / early 8.x: _pytestfixturefunction attribute on function
    legacy = getattr(obj, "_pytestfixturefunction", None)
    if legacy is not None:
        scope = getattr(legacy, "scope", "function")
        if callable(scope):
            scope = "function"
        params = getattr(legacy, "params", None)
        return _FixtureDef(
            name=getattr(legacy, "name", None) or attr_name,
            func=obj,
            scope=str(scope),
            autouse=bool(getattr(legacy, "autouse", False)),
            params=list(params) if params is not None else None,
            ids=getattr(legacy, "ids", None),
            owner_order=owner_order,
        )

    # Amerim built-in shim
    shim = getattr(obj, "_amerim_fixture", None)
    if shim is not None:
        return _FixtureDef(
            name=shim.get("name") or attr_name,
            func=obj,
            scope=str(shim.get("scope", "function")),
            autouse=bool(shim.get("autouse", False)),
            params=shim.get("params"),
            ids=shim.get("ids"),
            owner_order=owner_order,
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
        raise _AmerimUsageError(message)

    def exit(self, status: int = 0, message: Optional[str] = None) -> None:  # type: ignore[override]
        raise _AmerimUsageError(message or f"argument parsing failed (status {status})")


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
        self._ap = _SilentArgParser(prog="amerim", add_help=False, conflict_handler="resolve")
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
        ap = _SilentArgParser(prog="amerim", add_help=False, conflict_handler="resolve")
        for opts, kw in self._registered_opts:
            ap.add_argument(*opts, **kw)
        ap.add_argument("__amerim_targets__", nargs="*")

        try:
            ns, unknown = ap.parse_known_intermixed_args(list(tokens))
        except TypeError:
            # Fallback if a custom option uses nargs='*'/'+' which intermixed doesn't allow
            ns, unknown = ap.parse_known_args(list(tokens))

        if strict_unknown and unknown:
            raise _AmerimUsageError(f"unrecognized arguments: {' '.join(unknown)}")

        targets = list(getattr(ns, "__amerim_targets__", []))
        if hasattr(ns, "__amerim_targets__"):
            delattr(ns, "__amerim_targets__")
        return ns, targets


class _InvocationParams:
    def __init__(self, args: Sequence[str], rootdir: str) -> None:
        self.args = tuple(args)
        self.dir = pathlib.Path(rootdir)


class _PluginManager:
    def __init__(self, hook_manager: "_HookManager") -> None:
        self._hooks = hook_manager
        self._plugins: Dict[str, Any] = {}

    def register(self, plugin: Any, name: Optional[str] = None) -> str:
        pname = name or getattr(plugin, "__name__", None) or f"plugin_{id(plugin)}"
        self._plugins[pname] = plugin
        self._hooks.register_plugin(plugin)
        return pname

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
        meta = getattr(fn, "_amerim_hookimpl", None)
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
    __slots__ = ("name", "fn", "hookwrapper", "wrapper", "tryfirst", "trylast", "order", "is_builtin")

    def __init__(
        self,
        name: str,
        fn: Callable[..., Any],
        meta: Dict[str, Any],
        order: int,
        is_builtin: bool = False,
    ) -> None:
        self.name = name
        self.fn = fn
        self.hookwrapper = meta["hookwrapper"]
        self.wrapper = meta["wrapper"]
        self.tryfirst = meta["tryfirst"]
        self.trylast = meta["trylast"]
        self.order = order
        self.is_builtin = is_builtin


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
    )

    def __init__(self) -> None:
        self._entries: Dict[str, List[_HookEntry]] = {}
        self._registered_ids: set = set()
        self._seq: int = 0
        self.deselected_items: List[Any] = []
        self.proxy = _HookCallerProxy(self)

    def register_plugin(self, plugin: Any, is_builtin: bool = False) -> None:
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
            entry = _HookEntry(hook_name, fn, meta, self._seq, is_builtin=is_builtin)
            self._entries.setdefault(hook_name, []).append(entry)

    def has_hooks(self, hook_name: str) -> bool:
        return bool(self._entries.get(hook_name))

    def _ordered_entries(self, hook_name: str, lifo: bool = True) -> List[_HookEntry]:
        entries = list(self._entries.get(hook_name, []))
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
    ) -> Any:
        if hook_name == "pytest_deselected":
            items = kwargs.get("items")
            if items:
                self.deselected_items.extend(items)

        ordered = self._ordered_entries(hook_name, lifo=lifo)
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


class _AmerimConfigObj:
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
                raise _AmerimSkipped(f"no {name!r} option found")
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

    def __init__(self, config: _AmerimConfigObj) -> None:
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
        fixture_param_choices: Dict[str, Tuple[int, Any]],
        is_unittest: bool,
        config: _AmerimConfigObj,
        session: Optional[_Session] = None,
        conftests: Optional[List[Dict[str, Any]]] = None,
        fixturenames: Optional[List[str]] = None,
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
        self.indirect_params = indirect_params
        self.fixture_param_choices = fixture_param_choices
        self.is_unittest = is_unittest
        self.config = config
        self.session = session
        self._conftests: List[Dict[str, Any]] = list(conftests or [])
        self.fixturenames: List[str] = list(fixturenames or [])
        self.user_properties: List[Tuple[str, Any]] = []
        self.stash = _Stash()

        try:
            _, lineno = inspect.getsourcelines(func)
        except Exception:
            lineno = None
        domain = f"{cls.__name__}.{name}" if cls is not None else name
        self.location: Tuple[str, Optional[int], str] = (rel_path, lineno, domain)

        merged_params = dict(callspec_params)
        merged_params.update(indirect_params)
        for k, (_, v) in fixture_param_choices.items():
            merged_params.setdefault(k, v)
        if merged_params:
            id_part = name[name.find("[") + 1 : -1] if "[" in name and name.endswith("]") else ""
            self.callspec = _CallSpec(merged_params, id_part)

        self.keywords: Dict[str, Any] = {m.name: m for m in self.own_markers}
        self.keywords[name] = 1
        if cls is not None:
            self.keywords[cls.__name__] = 1
        self.keywords[os.path.basename(rel_path)] = 1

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
    ) -> None:
        self._runner = runner
        self.node = node
        self.scope = scope
        self.fixturename = fixturename
        self._scope_key = scope_key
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
        self._runner.add_finalizer(self.scope, self._scope_key, finalizer)

    def getfixturevalue(self, argname: str) -> Any:
        return self._runner.resolve_fixture(argname, self.node, requesting_scope=self.scope)


# ---------------------------------------------------------------------------
# Metafunc (basic support for `pytest_generate_tests`)
# ---------------------------------------------------------------------------

class _Metafunc:
    def __init__(self, func: Callable[..., Any], fixturenames: List[str], module: types.ModuleType, cls: Optional[type], config: _AmerimConfigObj) -> None:
        self.function = func
        self.fixturenames = list(fixturenames)
        self.module = module
        self.cls = cls
        self.config = config
        self.calls: List[Tuple[List[str], List[Any], Any, Any]] = []

    def parametrize(self, argnames: Any, argvalues: Iterable[Any], indirect: Any = False, ids: Any = None, scope: Any = None) -> None:
        if isinstance(argnames, str):
            names = [a.strip() for a in argnames.split(",") if a.strip()]
        else:
            names = list(argnames)
        self.calls.append((names, list(argvalues), ids, indirect))


# ---------------------------------------------------------------------------
# Rewritten Source Import Hook
# ---------------------------------------------------------------------------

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
        module.__dict__["__amerim_rt__"] = __amerim_rt__
        code = compile(self.source, self.path, "exec")
        exec(code, module.__dict__)


class _RewrittenMetaFinder(importlib.abc.MetaPathFinder):
    def __init__(self) -> None:
        self.by_path: Dict[str, str] = {}

    def register(self, abs_path: str, rewritten_source: str) -> None:
        self.by_path[os.path.realpath(abs_path)] = rewritten_source

    def find_spec(self, fullname: str, path: Any, target: Any = None):
        spec = importlib.machinery.PathFinder.find_spec(fullname, path, target)
        if spec is None or not spec.origin:
            return None
        real = os.path.realpath(spec.origin)
        src = self.by_path.get(real)
        if src is not None:
            spec.loader = _RewrittenLoader(fullname, spec.origin, src)
            return spec
        return None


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

class _WorkerRunner:
    def __init__(self, send_fn: Callable[[Dict[str, Any]], None]) -> None:
        self.send = send_fn
        self.rootdir = os.getcwd()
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

        self.finder = _RewrittenMetaFinder()
        sys.meta_path.insert(0, self.finder)

        self.conftest_cache: Dict[str, types.ModuleType] = {}
        self.conftest_fixtures_cache: Dict[str, Dict[str, _FixtureDef]] = {}

        self.tmp_path_factory = _TmpPathFactory()
        self.user_cache: Optional[_UserCache] = None
        self.parser = _Parser()
        self.hook_manager = _HookManager()
        self.config_obj: Optional[_AmerimConfigObj] = None
        self.session: Optional[_Session] = None
        self._configured = False
        self._session_started = False
        self._extra_args: List[str] = []

        # Built-in plugin state
        self.randomly_seed: Optional[int] = None
        self.randomly_reorganize: bool = True
        self.randomly_reset_seed: bool = True
        self.cov_tracer: Optional[_AmerimCoverageTracer] = None
        self.worker_id: str = "master"

        # Active fixture instances & finalizers per scope:
        # scope -> { scope_key -> { (fixture_name, param_key): value } }
        self.scope_values: Dict[str, Dict[Any, Dict[Tuple[str, Any], Any]]] = {
            s: {} for s in SCOPE_ORDER
        }
        # scope -> { scope_key -> [finalizer_fn, ...] }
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
        self._active_subtests: Optional[_Subtests] = None
        self._active_loop: Optional[asyncio.AbstractEventLoop] = None

        # Built-in fixture registry
        self.builtin_fixtures = self._make_builtin_fixtures()
        self._current_fixture_map: Dict[str, _FixtureDef] = {}
        self._resolving_stack: List[str] = []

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
            mp = _AmerimMonkeyPatch()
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
            cl = _CapLog()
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
            def pytest_collection_modifyitems(self, session: _Session, config: _AmerimConfigObj, items: List[_TestNode]) -> None:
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

    def handle_parse_options(self, cmd: Dict[str, Any]) -> None:
        """Pre-discovery option parsing for custom `pytest_addoption` flags."""
        try:
            self.rootdir = cmd["rootdir"]
            if self.rootdir not in sys.path:
                sys.path.insert(0, self.rootdir)
            for pp in reversed(cmd.get("pythonpath", [])):
                abs_pp = pp if os.path.isabs(pp) else os.path.join(self.rootdir, pp)
                if abs_pp not in sys.path:
                    sys.path.insert(0, abs_pp)

            if cmd.get("env_vars"):
                _apply_env_rules(cmd["env_vars"])

            self.user_cache = _UserCache(self.rootdir)
            self.parser = _Parser()
            self.hook_manager = _HookManager()
            self.config_obj = _AmerimConfigObj(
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
            self.capture = bool(cmd.get("capture", True))
            self.tb_style = cmd.get("tb_style", "short")
            self.xfail_strict = bool(cmd.get("xfail_strict", False))
            self.worker_id = str(cmd.get("worker_id") or "master")
            os.environ["AMERIM_WORKER_ID"] = self.worker_id

            if cmd.get("k_expr"):
                self.k_expr = _FilterExpr.parse(cmd["k_expr"])
            if cmd.get("m_expr"):
                self.m_expr = _FilterExpr.parse(cmd["m_expr"])
            if cmd.get("lastfailed_only") is not None:
                self.lastfailed_set = set(cmd["lastfailed_only"])
            if cmd.get("failed_first"):
                self.failed_first_rank = {nid: i for i, nid in enumerate(cmd["failed_first"])}

            # Configure sys.path: pythonpath entries + rootdir
            if self.rootdir not in sys.path:
                sys.path.insert(0, self.rootdir)
            for pp in reversed(cmd.get("pythonpath", [])):
                abs_pp = pp if os.path.isabs(pp) else os.path.join(self.rootdir, pp)
                if abs_pp not in sys.path:
                    sys.path.insert(0, abs_pp)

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
                self.cov_tracer = _AmerimCoverageTracer(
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
            self.config_obj = _AmerimConfigObj(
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

            # 4. Load discovered conftest.py files (parent -> child) and run startup hooks:
            #    pytest_addoption -> option parsing -> pytest_configure -> pytest_sessionstart
            initial_conftests = cmd.get("conftests", [])
            if initial_conftests:
                self._load_conftests(initial_conftests)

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
                    raise _AmerimUsageError(f"unrecognized arguments: {' '.join(bad)}")

            self.hook_manager.call_hook(
                "pytest_configure",
                {"config": self.config_obj},
                lifo=False,
            )
            self._configured = True

            self.hook_manager.call_hook(
                "pytest_sessionstart",
                {"session": self.session},
                lifo=False,
            )
            self._session_started = True

            self.send({"event": "init_ok"})
        except self.usage_error_types as exc:
            self.send({"event": "init_error", "message": str(exc), "usage_error": True})
        except BaseException as exc:
            msg, lr = _format_traceback(type(exc), exc, exc.__traceback__, self.tb_style, self.rootdir)
            self.send({"event": "init_error", "message": lr or msg, "usage_error": False})

    # ---- Module & Conftest Loading ----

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

    def _exec_file_as_module(self, abs_path: str, rewritten_source: Optional[str], mod_name: str) -> types.ModuleType:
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
            parent_name = mod_name.rsplit(".", 1)[0]
            if parent_name not in sys.modules:
                try:
                    importlib.import_module(parent_name)
                except Exception:
                    pass

        mod = types.ModuleType(mod_name)
        mod.__file__ = abs_path
        mod.__package__ = mod_name.rsplit(".", 1)[0] if "." in mod_name else ""
        mod.__dict__["__amerim_rt__"] = __amerim_rt__
        sys.modules[mod_name] = mod

        code = compile(src, abs_path, "exec")
        exec(code, mod.__dict__)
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
            if parent_dir not in sys.path:
                sys.path.insert(0, parent_dir)
            safe_id = re.sub(r"[^A-Za-z0-9_]", "_", os.path.relpath(real, self.rootdir))
            mod_name = f"_amerim_conftest_{safe_id}"
            mod = self._exec_file_as_module(abs_p, cf.get("rewritten_source"), mod_name)
            self.conftest_cache[real] = mod
            fxs: Dict[str, _FixtureDef] = {}
            for aname, val in vars(mod).items():
                fd = _extract_fixture_def(aname, val, owner_order=10 + idx)
                if fd is not None:
                    fxs[fd.name] = fd
            self.conftest_fixtures_cache[real] = fxs
            self.hook_manager.register_plugin(mod)
            if self._configured and self.config_obj is not None:
                cfg_hook = getattr(mod, "pytest_configure", None)
                if callable(cfg_hook):
                    _call_hook_fn(cfg_hook, {"config": self.config_obj})
            mods.append(mod)
        return mods

    def _load_test_module(self, abs_path: str, rewritten_source: Optional[str]) -> types.ModuleType:
        mod_name, pkg_root = self._compute_module_name(abs_path)
        if not sys.path or sys.path[0] != pkg_root:
            try:
                sys.path.remove(pkg_root)
            except ValueError:
                pass
            sys.path.insert(0, pkg_root)
        # Ensure parent package resolves to pkg_root (avoid colliding with another editable pkg's `tests`)
        if "." in mod_name:
            top_pkg = mod_name.split(".", 1)[0]
            loaded_top = sys.modules.get(top_pkg)
            if loaded_top is not None:
                top_file = getattr(loaded_top, "__file__", None) or ""
                if top_file and not os.path.realpath(top_file).startswith(os.path.realpath(pkg_root)):
                    for k in [m for m in list(sys.modules) if m == top_pkg or m.startswith(top_pkg + ".")]:
                        sys.modules.pop(k, None)
        # Avoid colliding module names across different directories without __init__.py
        existing = sys.modules.get(mod_name)
        if existing is not None and getattr(existing, "__file__", None):
            if os.path.realpath(existing.__file__) != os.path.realpath(abs_path):
                safe = re.sub(r"[^A-Za-z0-9_]", "_", os.path.relpath(abs_path, self.rootdir))
                mod_name = f"_amerim_mod_{safe}"
        return self._exec_file_as_module(abs_path, rewritten_source, mod_name)

    def _collect_fixture_map(
        self,
        conftests: List[Dict[str, Any]],
        module: types.ModuleType,
        cls: Optional[type],
    ) -> Dict[str, _FixtureDef]:
        fmap: Dict[str, _FixtureDef] = dict(self.builtin_fixtures)
        for cf in conftests:
            real = os.path.realpath(cf["abs_path"])
            fmap.update(self.conftest_fixtures_cache.get(real, {}))
        for aname, val in vars(module).items():
            fd = _extract_fixture_def(aname, val, owner_order=100)
            if fd is not None:
                fmap[fd.name] = fd
        if cls is not None:
            for base in reversed(cls.__mro__):
                if base is object:
                    continue
                for aname, val in vars(base).items():
                    fd = _extract_fixture_def(aname, val, owner_order=200)
                    if fd is not None:
                        fmap[fd.name] = fd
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
        fmap: Dict[str, _FixtureDef],
        marks: Sequence[Any],
    ) -> List[str]:
        """Find all fixtures reachable from initial_names + usefixtures + autouse (topological-ish)."""
        needed: List[str] = []
        seen = set()

        # Include autouse fixtures
        queue: List[str] = []
        for fd in fmap.values():
            if fd.autouse:
                queue.append(fd.name)
        for m in marks:
            if m.name == "usefixtures":
                for arg in m.args:
                    queue.append(str(arg))
        queue.extend(initial_names)

        while queue:
            name = queue.pop(0)
            if name in seen or name == "request":
                continue
            seen.add(name)
            needed.append(name)
            fd = fmap.get(name)
            if fd is not None:
                for dep in self._get_func_argnames(fd.func, is_method=False):
                    if dep not in seen:
                        queue.append(dep)
        return needed

    def _expand_parametrize_layers(
        self,
        param_marks: List[Tuple[List[str], List[Any], Any, Any]],
    ) -> List[Tuple[Dict[str, Any], Dict[str, Any], List[Any], List[str]]]:
        """
        Expands a list of `(argnames, argvalues, ids, indirect)` layers into concrete cases:
        each case is `(direct_params, indirect_params, extra_marks, id_parts)`.
        """
        if not param_marks:
            return [({}, {}, [], [])]

        layer_options: List[List[Tuple[Dict[str, Any], Dict[str, Any], List[Any], str]]] = []
        for names, values, ids_spec, indirect in param_marks:
            opts = []
            if not values:
                skip_m = _ShimMark("skip", (), {"reason": f"got empty parameter set {names!r}"})
                empty_id = "-".join(f"{n}0" for n in names) or "empty"
                opts.append(({n: None for n in names}, {}, [skip_m], empty_id))
                layer_options.append(opts)
                continue
            # Resolve callable or sequence `ids=`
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

                # Determine ID string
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
                for n, v in zip(names, vals):
                    is_ind = (indirect is True) or (
                        isinstance(indirect, (list, tuple, set)) and n in indirect
                    )
                    if is_ind:
                        indirect_p[n] = v
                    else:
                        direct_p[n] = v
                opts.append((direct_p, indirect_p, extra_marks, cid))
            layer_options.append(opts)

        cases: List[Tuple[Dict[str, Any], Dict[str, Any], List[Any], List[str]]] = []
        for combo in itertools.product(*layer_options):
            d_all: Dict[str, Any] = {}
            i_all: Dict[str, Any] = {}
            m_all: List[Any] = []
            id_parts: List[str] = []
            for dp, ip, ms, cid in combo:
                d_all.update(dp)
                i_all.update(ip)
                m_all.extend(ms)
                id_parts.append(cid)
            cases.append((d_all, i_all, m_all, id_parts))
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
        cf_mods = self._load_conftests(conftests)
        mod = self._load_test_module(abs_path, rewritten_source)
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
            param_layers: List[Tuple[List[str], List[Any], Any, Any]] = []
            for mark_src in (cls_marks, fn_marks):
                for m in mark_src:
                    if m.name == "parametrize":
                        argnames = m.args[0] if len(m.args) > 0 else m.kwargs.get("argnames", "")
                        argvalues = m.args[1] if len(m.args) > 1 else m.kwargs.get("argvalues", [])
                        ids_spec = m.kwargs.get("ids")
                        indirect = m.kwargs.get("indirect", False)
                        if isinstance(argnames, str):
                            names = [a.strip() for a in argnames.split(",") if a.strip()]
                        else:
                            names = list(argnames)
                        param_layers.append((names, list(argvalues), ids_spec, indirect))

            # Invoke `pytest_generate_tests` hooks if any
            func_argnames = self._get_func_argnames(func_obj, is_method=(cls is not None))
            if generate_hooks:
                mf = _Metafunc(func_obj, func_argnames, mod, cls, self.config_obj)
                for hook in generate_hooks:
                    hook(mf)
                param_layers.extend(mf.calls)

            # Expand parametrize layers
            param_cases = self._expand_parametrize_layers(param_layers)

            # Check for parametrized fixtures reachable by this test!
            needed_fxs = self._collect_required_fixture_tree(func_argnames, fmap, all_marks)
            parametrized_fxs: List[_FixtureDef] = []
            for fx_name in needed_fxs:
                fd = fmap.get(fx_name)
                if fd is not None and fd.params is not None:
                    parametrized_fxs.append(fd)

            # Build fixture param combinations
            fx_param_combos: List[Tuple[Dict[str, Tuple[int, Any]], List[str], List[Any]]] = []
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
                        layer.append((fd.name, pidx, actual_val, pid, p_marks))
                    fx_layers.append(layer)
                for combo in itertools.product(*fx_layers):
                    choices = {}
                    ids_p = []
                    ms = []
                    for fname, pidx, aval, pid, pms in combo:
                        choices[fname] = (pidx, aval)
                        ids_p.append(pid)
                        ms.extend(pms)
                    fx_param_combos.append((choices, ids_p, ms))
            else:
                fx_param_combos.append(({}, [], []))

            # Combine parametrize cases x fixture param combos
            for direct_p, indirect_p, p_marks, p_id_parts in param_cases:
                for fx_choices, fx_id_parts, fx_marks in fx_param_combos:
                    # Merge indirect params into fixture_param_choices
                    merged_fx_choices = dict(fx_choices)
                    for k, v in indirect_p.items():
                        merged_fx_choices[k] = (-1, v)

                    all_id_parts = fx_id_parts + p_id_parts
                    if all_id_parts:
                        suffix = f"[{'-'.join(all_id_parts)}]"
                        full_nodeid = f"{base_nodeid}{suffix}"
                        item_name = f"{func_name}{suffix}"
                    else:
                        full_nodeid = base_nodeid
                        item_name = func_name

                    node_marks = list(all_marks) + p_marks + fx_marks
                    mark_names = [m.name for m in node_marks]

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
                        )
                    )

        if apply_hooks:
            nodes, hook_deselected = self._apply_collection_hooks(nodes)
            deselected += hook_deselected

        return nodes, deselected

    def _apply_collection_hooks(self, nodes: List[_TestNode]) -> Tuple[List[_TestNode], int]:
        """Run `pytest_collection_modifyitems` (including built-in -m/-k), `--randomly`, and `--ff`."""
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
            # Derive deterministic per-module seed when running single-module under `-n`,
            # or use global seed when shuffling across multiple modules.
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

    def _teardown_scope(self, scope: str, scope_key: Any) -> List[Tuple[str, BaseException, Any]]:
        errors: List[Tuple[str, BaseException, Any]] = []
        fins = self.scope_finalizers[scope].pop(scope_key, [])
        self.scope_values[scope].pop(scope_key, None)
        for fn in reversed(fins):
            try:
                res = fn()
                if inspect.isawaitable(res):
                    self._get_event_loop().run_until_complete(res)
            except BaseException as exc:
                errors.append((scope, exc, exc.__traceback__))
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
    ) -> Any:
        # Direct callspec param (non-indirect) is available to test functions and function-scoped fixtures
        if requesting_scope == "function" and name in node.callspec_params:
            return node.callspec_params[name]

        if name == "request":
            return _FixtureRequest(
                runner=self,
                node=node,
                scope=requesting_scope,
                fixturename=None,
                scope_key=self._scope_key_for(requesting_scope, node),
            )

        fd = self._current_fixture_map.get(name)
        if fd is None:
            raise LookupError(f"fixture '{name}' not found")

        # Validate scope compatibility (a wider-scoped fixture cannot depend on a narrower one)
        if SCOPE_ORDER[fd.scope] > SCOPE_ORDER[requesting_scope]:
            raise RuntimeError(
                f"ScopeMismatch: You tried to access the {fd.scope} scoped fixture {name} "
                f"with a {requesting_scope} scoped request object"
            )

        if name in self._resolving_stack:
            cycle = " -> ".join(self._resolving_stack + [name])
            raise RuntimeError(f"Recursive fixture dependency detected: {cycle}")

        scope_key = self._scope_key_for(fd.scope, node)
        param_choice = node.fixture_param_choices.get(name)
        # Include param index/identity in cache key so parametrized fixtures stay distinct
        if param_choice is not None:
            pidx, pval = param_choice
            cache_key = (name, pidx if pidx >= 0 else id(pval))
        else:
            cache_key = (name, None)

        bucket = self.scope_values[fd.scope].setdefault(scope_key, {})
        if cache_key in bucket:
            return bucket[cache_key]

        self._resolving_stack.append(name)
        try:
            # Resolve fixture's own dependencies
            is_method = (
                node.cls is not None
                and hasattr(node.cls, fd.func.__name__)
                and getattr(node.cls, fd.func.__name__, None) is not None
                and fd.owner_order >= 200
            )
            dep_names = self._get_func_argnames(fd.func, is_method=is_method)
            kwargs: Dict[str, Any] = {}
            for dep in dep_names:
                if dep == "request":
                    kwargs["request"] = _FixtureRequest(
                        runner=self,
                        node=node,
                        scope=fd.scope,
                        fixturename=name,
                        scope_key=scope_key,
                        param=param_choice[1] if param_choice is not None else None,
                        has_param=param_choice is not None,
                    )
                else:
                    kwargs[dep] = self.resolve_fixture(dep, node, requesting_scope=fd.scope)

            call_fn = fd.func
            if is_method and node.cls is not None:
                instance = node.cls()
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

                self.add_finalizer(fd.scope, scope_key, _fin_agen)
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

                self.add_finalizer(fd.scope, scope_key, _fin_gen)
            else:
                val = call_fn(**kwargs)

            bucket[cache_key] = val
            return val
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
        # 1. Check static skip / skipif markers before setup!
        skip_reason = self._check_skip_marks(node)
        if skip_reason is not None:
            now = time.perf_counter()
            skip_exc = _AmerimSkipped(skip_reason)
            s_call = _CallInfo("setup", _ShimExceptionInfo(_AmerimSkipped, skip_exc, None), now, now)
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
                    "reruns": 0,
                    "reason": rep_s._reason or skip_reason,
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
            xf_exc = _AmerimXFailed(xf_reason)
            s_call = _CallInfo("setup", _ShimExceptionInfo(_AmerimXFailed, xf_exc, None), now, now)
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
                    "reruns": 0,
                    "reason": xf_reason,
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

        # Start sys capture if enabled
        capsys_handle: Optional[_CapSys] = None
        if self.capture:
            capsys_handle = _CapSys()
            capsys_handle.start()
            self._active_capsys = capsys_handle

        subtests_obj = _Subtests(self, node)
        self._active_subtests = subtests_obj

        setup_ms = 0.0
        call_ms = 0.0
        teardown_ms = 0.0
        rep_setup: Optional[_TestReport] = None
        rep_call: Optional[_TestReport] = None
        rep_teardown: Optional[_TestReport] = None

        try:
            # ---- PHASE 1: SETUP ----
            if self.randomly_seed is not None and self.randomly_reset_seed:
                _reseed_random(self.randomly_seed)

            t_setup0 = time.perf_counter()
            setup_excinfo: Optional[_ShimExceptionInfo] = None
            call_kwargs: Dict[str, Any] = {}
            try:
                # Run autouse fixtures in scope order (session -> package -> module -> class -> function)
                autouse_fxs = sorted(
                    [fd for fd in self._current_fixture_map.values() if fd.autouse],
                    key=lambda fd: (SCOPE_ORDER[fd.scope], fd.owner_order),
                )
                for fd in autouse_fxs:
                    self.resolve_fixture(fd.name, node, requesting_scope="function")

                # Run `@pytest.mark.usefixtures(...)`
                for m in node.own_markers:
                    if m.name == "usefixtures":
                        for fx_name in m.args:
                            self.resolve_fixture(str(fx_name), node, requesting_scope="function")

                # Resolve test function arguments
                fn_argnames = self._get_func_argnames(node.function, is_method=(node.cls is not None))
                if not node.is_unittest:
                    for aname in fn_argnames:
                        call_kwargs[aname] = self.resolve_fixture(aname, node, requesting_scope="function")
                else:
                    for aname in fn_argnames:
                        if aname in node.callspec_params:
                            call_kwargs[aname] = node.callspec_params[aname]
            except BaseException as exc:
                if isinstance(exc, KeyboardInterrupt):
                    raise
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
                            inst = node.cls()
                            sm = getattr(inst, "setup_method", None)
                            if callable(sm):
                                try:
                                    sm_params = [
                                        p for p in inspect.signature(sm).parameters.values()
                                        if p.kind in (inspect.Parameter.POSITIONAL_ONLY, inspect.Parameter.POSITIONAL_OR_KEYWORD, inspect.Parameter.VAR_POSITIONAL)
                                    ]
                                except (ValueError, TypeError):
                                    sm_params = [1]  # type: ignore[list-item]
                                if sm_params:
                                    sm(node.function)
                                else:
                                    sm()
                            tm = getattr(inst, "teardown_method", None)
                            if callable(tm):
                                try:
                                    tm_params = [
                                        p for p in inspect.signature(tm).parameters.values()
                                        if p.kind in (inspect.Parameter.POSITIONAL_ONLY, inspect.Parameter.POSITIONAL_OR_KEYWORD, inspect.Parameter.VAR_POSITIONAL)
                                    ]
                                except (ValueError, TypeError):
                                    tm_params = [1]  # type: ignore[list-item]
                                if tm_params:
                                    self.add_finalizer("function", node.nodeid, lambda t=tm, f=node.function: t(f))
                                else:
                                    self.add_finalizer("function", node.nodeid, lambda t=tm: t())
                            target_fn = getattr(inst, node.function.__name__)
                        else:
                            target_fn = node.function

                        if inspect.iscoroutinefunction(target_fn):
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
            if self.randomly_seed is not None and self.randomly_reset_seed:
                _reseed_random(self.randomly_seed)

            t_td0 = time.perf_counter()
            td_errors = self._teardown_scope("function", node.nodeid)

            # In session mode, eagerly tear down scopes ending after this item so
            # session/module/class teardown runs before the final item's makereport:teardown
            # (matching pytest's exact lifecycle order!).
            if is_last_in_session:
                for sc_name in ("class", "module", "package", "session"):
                    for k in list(self.scope_finalizers[sc_name].keys()):
                        td_errors.extend(self._teardown_scope(sc_name, k))
                    self.active_scope_keys[sc_name] = "session" if sc_name == "session" else None
            elif next_node is not None:
                next_pkg = os.path.dirname(next_node.abs_path)
                next_cls = (next_node.abs_path, next_node.cls.__name__) if next_node.cls is not None else None
                td_errors.extend(self._transition_scopes(next_pkg, next_node.abs_path, next_cls))

            t_td1 = time.perf_counter()
            teardown_ms = (t_td1 - t_td0) * 1000.0

            td_excinfo: Optional[_ShimExceptionInfo] = None
            if td_errors:
                _, exc, tb = td_errors[0]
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

        # Combine setup / call / teardown reports into Amerim's TestResultRecord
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
            "reruns": 0,
            "reason": reason,
            "is_subtest": False,
            "subtest_context": None,
            "subtest_passed_count": subtests_obj.passed_count,
        }
        return parent_rec, subtests_obj.records

    def _run_unittest_method(
        self,
        node: _TestNode,
        call_kwargs: Dict[str, Any],
        ut_class_setup_done: Dict[type, bool],
        subtests_obj: Optional[_Subtests] = None,
    ) -> None:
        cls = node.cls
        assert cls is not None
        if cls not in ut_class_setup_done:
            cls.setUpClass()
            ut_class_setup_done[cls] = True
            self.add_finalizer("class", (node.abs_path, cls.__name__), cls.tearDownClass)

        inst = cls(methodName=node.function.__name__)
        if subtests_obj is not None:
            inst.subTest = subtests_obj.test  # type: ignore[method-assign]
        inst.setUp()
        try:
            method = getattr(inst, node.function.__name__)
            if inspect.iscoroutinefunction(method):
                self._get_event_loop().run_until_complete(method(**call_kwargs))
            else:
                method(**call_kwargs)
        finally:
            try:
                inst.tearDown()
            finally:
                inst.doCleanups()

    # ---- Command Handlers ----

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
            except self.skipped_types:
                pass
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
                    next_node=next_node if whole_session else None,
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
            keys = list(self.scope_finalizers[scope].keys())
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

    endpoint = sys.argv[1]
    auth_token = os.environ.get("AMERIM_IPC_TOKEN", "")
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
