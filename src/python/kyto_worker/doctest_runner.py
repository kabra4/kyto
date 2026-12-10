"""Built-in pytest-compatible doctest discovery, execution, checking, and failure formatting."""

from __future__ import annotations

import bdb
import contextlib
import functools
import inspect
import os
import re
import sys
import traceback
import types
import warnings
from typing import Any, Callable, Dict, Generator, List, Optional, Sequence, Tuple

from kyto_worker.outcomes import _KytoSkipped
from kyto_worker.shim_types import _ShimApprox

DOCTEST_REPORT_CHOICE_NONE = "none"
DOCTEST_REPORT_CHOICE_CDIFF = "cdiff"
DOCTEST_REPORT_CHOICE_NDIFF = "ndiff"
DOCTEST_REPORT_CHOICE_UDIFF = "udiff"
DOCTEST_REPORT_CHOICE_ONLY_FIRST_FAILURE = "only_first_failure"

DOCTEST_REPORT_CHOICES = (
    DOCTEST_REPORT_CHOICE_NONE,
    DOCTEST_REPORT_CHOICE_CDIFF,
    DOCTEST_REPORT_CHOICE_NDIFF,
    DOCTEST_REPORT_CHOICE_UDIFF,
    DOCTEST_REPORT_CHOICE_ONLY_FIRST_FAILURE,
)

_RUNNER_CLASS: Any = None
_CHECKER_CLASS: Any = None


class _MultipleDoctestFailures(Exception):
    def __init__(self, failures: Sequence[Any]) -> None:
        super().__init__()
        self.failures = list(failures)


def _get_allow_unicode_flag() -> int:
    import doctest

    return doctest.register_optionflag("ALLOW_UNICODE")


def _get_allow_bytes_flag() -> int:
    import doctest

    return doctest.register_optionflag("ALLOW_BYTES")


def _get_number_flag() -> int:
    import doctest

    return doctest.register_optionflag("NUMBER")


def _get_flag_lookup() -> Dict[str, int]:
    import doctest

    return {
        "DONT_ACCEPT_TRUE_FOR_1": doctest.DONT_ACCEPT_TRUE_FOR_1,
        "DONT_ACCEPT_BLANKLINE": doctest.DONT_ACCEPT_BLANKLINE,
        "NORMALIZE_WHITESPACE": doctest.NORMALIZE_WHITESPACE,
        "ELLIPSIS": doctest.ELLIPSIS,
        "IGNORE_EXCEPTION_DETAIL": doctest.IGNORE_EXCEPTION_DETAIL,
        "COMPARISON_FLAGS": doctest.COMPARISON_FLAGS,
        "ALLOW_UNICODE": _get_allow_unicode_flag(),
        "ALLOW_BYTES": _get_allow_bytes_flag(),
        "NUMBER": _get_number_flag(),
    }


def resolve_optionflags(flag_names: Sequence[str]) -> int:
    """Resolve `doctest_optionflags` names to a bitmask and register pytest custom flags."""
    import doctest

    lookup = _get_flag_lookup()
    acc = 0
    for raw in flag_names:
        name = str(raw).strip()
        if not name:
            continue
        if name in lookup:
            acc |= lookup[name]
        elif name in doctest.OPTIONFLAGS_BY_NAME:
            acc |= doctest.OPTIONFLAGS_BY_NAME[name]
        else:
            raise KeyError(f"unknown doctest optionflag: {name!r}")
    return acc


def _get_report_choice(key: str) -> int:
    import doctest

    return {
        DOCTEST_REPORT_CHOICE_UDIFF: doctest.REPORT_UDIFF,
        DOCTEST_REPORT_CHOICE_CDIFF: doctest.REPORT_CDIFF,
        DOCTEST_REPORT_CHOICE_NDIFF: doctest.REPORT_NDIFF,
        DOCTEST_REPORT_CHOICE_ONLY_FIRST_FAILURE: doctest.REPORT_ONLY_FIRST_FAILURE,
        DOCTEST_REPORT_CHOICE_NONE: 0,
    }[key]


def _get_checker() -> Any:
    global _CHECKER_CLASS
    if _CHECKER_CLASS is None:
        import doctest

        class _LiteralsOutputChecker(doctest.OutputChecker):
            _unicode_literal_re = re.compile(r"(\W|^)[uU]([rR]?['\"])", re.UNICODE)
            _bytes_literal_re = re.compile(r"(\W|^)[bB]([rR]?['\"])", re.UNICODE)
            _number_re = re.compile(
                r"""
                (?P<number>
                  (?P<mantissa>
                    (?P<integer1> [+-]?\d*)\.(?P<fraction>\d+)
                    |
                    (?P<integer2> [+-]?\d+)\.
                  )
                  (?:
                    [Ee]
                    (?P<exponent1> [+-]?\d+)
                  )?
                  |
                  (?P<integer3> [+-]?\d+)
                  (?:
                    [Ee]
                    (?P<exponent2> [+-]?\d+)
                  )
                )
                """,
                re.VERBOSE,
            )

            def check_output(self, want: str, got: str, optionflags: int) -> bool:
                if super().check_output(want, got, optionflags):
                    return True

                allow_unicode = optionflags & _get_allow_unicode_flag()
                allow_bytes = optionflags & _get_allow_bytes_flag()
                allow_number = optionflags & _get_number_flag()

                if not allow_unicode and not allow_bytes and not allow_number:
                    return False

                if allow_unicode:
                    want = re.sub(self._unicode_literal_re, r"\1\2", want)
                    got = re.sub(self._unicode_literal_re, r"\1\2", got)

                if allow_bytes:
                    want = re.sub(self._bytes_literal_re, r"\1\2", want)
                    got = re.sub(self._bytes_literal_re, r"\1\2", got)

                if allow_number:
                    got = self._remove_unwanted_precision(want, got)

                return super().check_output(want, got, optionflags)

            def _remove_unwanted_precision(self, want: str, got: str) -> str:
                wants = list(self._number_re.finditer(want))
                gots = list(self._number_re.finditer(got))
                if len(wants) != len(gots):
                    return got
                offset = 0
                for w, g in zip(wants, gots):
                    fraction = w.group("fraction")
                    exponent = w.group("exponent1")
                    if exponent is None:
                        exponent = w.group("exponent2")
                    precision = 0 if fraction is None else len(fraction)
                    if exponent is not None:
                        precision -= int(exponent)
                    if float(w.group()) == _ShimApprox(float(g.group()), abs=10**-precision):
                        got = got[: g.start() + offset] + w.group() + got[g.end() + offset :]
                        offset += w.end() - w.start() - (g.end() - g.start())
                return got

        _CHECKER_CLASS = _LiteralsOutputChecker
    return _CHECKER_CLASS()


def _get_runner(
    optionflags: int,
    continue_on_failure: bool,
    outcome_types: Tuple[type, ...],
) -> Any:
    global _RUNNER_CLASS
    if _RUNNER_CLASS is None:
        import doctest

        class _KytoDoctestRunner(doctest.DebugRunner):
            def __init__(
                self,
                checker: Any = None,
                verbose: Optional[bool] = None,
                optionflags: int = 0,
                continue_on_failure: bool = False,
                outcome_types: Tuple[type, ...] = (),
            ) -> None:
                super().__init__(checker=checker, verbose=verbose, optionflags=optionflags)
                self.continue_on_failure = continue_on_failure
                self._outcome_types = outcome_types

            def report_failure(self, out: Any, test: Any, example: Any, got: str) -> None:
                failure = doctest.DocTestFailure(test, example, got)
                if self.continue_on_failure:
                    out.append(failure)
                else:
                    raise failure

            def report_unexpected_exception(
                self, out: Any, test: Any, example: Any, exc_info: Any
            ) -> None:
                exc = exc_info[1]
                otypes = self._outcome_types() if callable(self._outcome_types) else self._outcome_types
                if otypes and isinstance(exc, otypes):
                    raise exc
                if isinstance(exc, bdb.BdbQuit):
                    raise exc
                failure = doctest.UnexpectedException(test, example, exc_info)
                if self.continue_on_failure:
                    out.append(failure)
                else:
                    raise failure

        _RUNNER_CLASS = _KytoDoctestRunner

    return _RUNNER_CLASS(
        checker=_get_checker(),
        verbose=False,
        optionflags=optionflags,
        continue_on_failure=continue_on_failure,
        outcome_types=outcome_types,
    )


def _is_mocked(obj: object) -> bool:
    try:
        return getattr(obj, "pytest_mock_example_attribute_that_shouldnt_exist", None) is not None
    except Exception:
        return False


@contextlib.contextmanager
def _patch_unwrap_mock_aware() -> Generator[None, None, None]:
    real_unwrap = inspect.unwrap

    def _mock_aware_unwrap(
        func: Callable[..., Any], *, stop: Optional[Callable[[Any], Any]] = None
    ) -> Any:
        try:
            if stop is None or stop is _is_mocked:
                return real_unwrap(func, stop=_is_mocked)
            _stop = stop
            return real_unwrap(func, stop=lambda obj: _is_mocked(obj) or _stop(obj))
        except Exception as e:
            warnings.warn(
                f"Got {e!r} when unwrapping {func!r}. This is usually caused "
                "by a violation of Python's object protocol",
                UserWarning,
            )
            raise

    inspect.unwrap = _mock_aware_unwrap  # type: ignore[assignment]
    try:
        yield
    finally:
        inspect.unwrap = real_unwrap  # type: ignore[assignment]


def _make_finder() -> Any:
    import doctest

    class _MockAwareDocTestFinder(doctest.DocTestFinder):
        py_ver_info_minor = sys.version_info[:2]
        _is_find_lineno_broken = (
            py_ver_info_minor < (3, 11)
            or (py_ver_info_minor == (3, 11) and sys.version_info.micro < 9)
            or (py_ver_info_minor == (3, 12) and sys.version_info.micro < 3)
        )
        if _is_find_lineno_broken:

            def _find_lineno(self, obj: Any, source_lines: Any) -> Any:
                if isinstance(obj, property):
                    obj = getattr(obj, "fget", obj)
                if hasattr(obj, "__wrapped__"):
                    obj = inspect.unwrap(obj)
                return super()._find_lineno(obj, source_lines)

        if sys.version_info < (3, 13):

            def _from_module(self, module: Any, obj: Any) -> bool:
                if isinstance(obj, functools.cached_property):
                    obj = obj.func
                return super()._from_module(module, obj)

    return _MockAwareDocTestFinder()


def find_module_doctests(
    mod: types.ModuleType,
    flag_names: Sequence[str],
    continue_on_failure: bool,
    outcome_types: Tuple[type, ...],
) -> List[Tuple[Any, Any]]:
    """Collect non-empty doctests from an imported Python module."""
    optionflags = resolve_optionflags(flag_names)
    runner = _get_runner(optionflags, continue_on_failure, outcome_types)
    finder = _make_finder()
    results: List[Tuple[Any, Any]] = []
    with _patch_unwrap_mock_aware():
        for dtest in finder.find(mod, mod.__name__):
            if dtest.examples:
                results.append((dtest, runner))
    return results


def parse_textfile_doctest(
    abs_path: str,
    encoding: str,
    flag_names: Sequence[str],
    continue_on_failure: bool,
    outcome_types: Tuple[type, ...],
) -> Optional[Tuple[Any, Any]]:
    """Parse doctest examples from a text/rst/md file, returning `(dtest, runner)` or `None`."""
    import doctest

    with open(abs_path, "r", encoding=encoding) as fh:
        text = fh.read()
    name = os.path.basename(abs_path)
    globs: Dict[str, Any] = {"__name__": "__main__"}
    optionflags = resolve_optionflags(flag_names)
    runner = _get_runner(optionflags, continue_on_failure, outcome_types)
    parser = doctest.DocTestParser()
    dtest = parser.get_doctest(text, globs, name, abs_path, 0)
    if dtest.examples:
        return (dtest, runner)
    return None


def check_all_skipped(dtest: Any) -> None:
    """Raise `_KytoSkipped` if every example in `dtest` has the `+SKIP` option."""
    import doctest

    if dtest.examples and all(x.options.get(doctest.SKIP, False) for x in dtest.examples):
        raise _KytoSkipped("all tests skipped by +SKIP option")


def is_doctest_failure(exc: BaseException) -> bool:
    if isinstance(exc, _MultipleDoctestFailures):
        return True
    dt = sys.modules.get("doctest")
    if dt is None:
        return False
    return isinstance(exc, (dt.DocTestFailure, dt.UnexpectedException))


def format_doctest_failure(exc: BaseException, report_mode: str) -> Tuple[str, str]:
    """Format a doctest failure identically to pytest's `ReprFailDoctest`."""
    import doctest

    if isinstance(exc, _MultipleDoctestFailures):
        failures: Sequence[Any] = exc.failures
    elif isinstance(exc, (doctest.DocTestFailure, doctest.UnexpectedException)):
        failures = [exc]
    else:
        return f"{type(exc).__name__}: {exc}", str(exc)

    checker = _get_checker()
    report_choice = _get_report_choice(report_mode)
    out_lines: List[str] = []
    first_msg = ""

    for failure in failures:
        example = failure.example
        test = failure.test
        filename = test.filename
        if test.lineno is None:
            lineno: Optional[int] = None
        else:
            lineno = test.lineno + example.lineno + 1
        msg_kind = type(failure).__name__
        if not first_msg:
            if lineno is not None:
                first_msg = f"{filename}:{lineno}: {msg_kind}"
            else:
                first_msg = f"{filename}: {msg_kind}"

        if lineno is not None and test.docstring is not None:
            doc_lines = test.docstring.splitlines(False)
            numbered = [f"{i + test.lineno + 1:03d} {x}" for i, x in enumerate(doc_lines)]
            lines = numbered[max(example.lineno - 9, 0) : example.lineno + 1]
        else:
            lines = ["EXAMPLE LOCATION UNKNOWN, not showing all tests of that example"]
            indent = ">>>"
            for src_line in example.source.splitlines():
                lines.append(f"??? {indent} {src_line}")
                indent = "..."

        if isinstance(failure, doctest.DocTestFailure):
            diff = checker.output_difference(example, failure.got, report_choice)
            lines.extend(diff.split("\n"))
        else:
            exc_val = failure.exc_info[1]
            lines.append(f"UNEXPECTED EXCEPTION: {exc_val!r}")
            lines.extend(
                x.rstrip("\n") for x in traceback.format_exception(*failure.exc_info)
            )

        if lineno is not None:
            lines.append(f"{filename}:{lineno}: {msg_kind}")
        else:
            lines.append(f"{filename}: {msg_kind}")
        out_lines.extend(lines)

    return first_msg or "DocTestFailure", "\n".join(out_lines)
