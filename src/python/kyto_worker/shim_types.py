"""Data types backing the fallback `pytest` shim (marks, stash, raises, warns, approx)."""

from __future__ import annotations

import enum
import inspect
import math
import re
import warnings
from typing import Any, Dict, List, Optional, Tuple


class _StashKey:
    """Minimal pytest.StashKey-compatible unique key."""

    def __class_getitem__(cls, item: Any) -> Any:
        # `pytest.StashKey[T]()`, as plugins write it.
        return cls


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


class _ExitCode(enum.IntEnum):
    OK = 0
    TESTS_FAILED = 1
    INTERRUPTED = 2
    INTERNAL_ERROR = 3
    USAGE_ERROR = 4
    NO_TESTS_COLLECTED = 5

    def __str__(self) -> str:
        return str(int(self))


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
