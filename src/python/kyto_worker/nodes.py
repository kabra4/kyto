"""Test nodes, reports, call info, fixture request and metafunc."""

from __future__ import annotations

import inspect
import os
import types
from typing import TYPE_CHECKING, Any, Callable, Dict, Iterable, List, Optional, Tuple

from kyto_worker.fixtures import SCOPE_ORDER, _ActiveFixtureEntry
from kyto_worker.marks import _normalize_mark
from kyto_worker.shim_types import _ShimExceptionInfo, _ShimMark, _Stash

if TYPE_CHECKING:
    import pathlib
    from kyto_worker.config import _KytoConfigObj, _Session
    from kyto_worker.runner import _WorkerRunner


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

    @property
    def fspath(self) -> str:
        return self.location[0]

    @property
    def head_line(self) -> str:
        return self.location[2]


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
        module: Optional[types.ModuleType],
        cls: Optional[type],
        func: Optional[Callable[..., Any]],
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
        is_asyncio_item: bool = False,
        is_doctest: bool = False,
        doctest_obj: Any = None,
        doctest_runner: Any = None,
        originalname: Optional[str] = None,
    ) -> None:
        self.nodeid = nodeid
        self.name = name
        self.originalname = (
            originalname
            if originalname is not None
            else (name.split("[", 1)[0] if "[" in name else name)
        )
        self.rel_path = rel_path
        self.abs_path = abs_path
        self.pkg_dir = os.path.dirname(abs_path)
        self._path: Optional[pathlib.Path] = None
        self.fspath = str(abs_path)
        self.module = module
        self.cls = cls
        self.function = func
        self.own_markers = list(marks)
        self.callspec_params = callspec_params
        self.callspec_param_scopes: Dict[str, str] = dict(callspec_param_scopes) if callspec_param_scopes else {}
        self.indirect_params = indirect_params
        self.fixture_param_choices = fixture_param_choices
        self.scoped_param_keys: Dict[str, List[Any]] = dict(scoped_param_keys) if scoped_param_keys else {}
        self.active_param_keys: Dict[Any, Any] = dict(active_param_keys) if active_param_keys else {}
        self.is_unittest = is_unittest
        self.is_doctest = bool(is_doctest)
        self._doctest_obj = doctest_obj
        self._doctest_runner = doctest_runner
        self._doctest_orig_globs: Dict[str, Any] = (
            dict(doctest_obj.globs) if doctest_obj is not None else {}
        )
        self._is_asyncio_item = bool(is_asyncio_item)
        self.config = config
        self.session = session
        self._conftests: List[Dict[str, Any]] = list(conftests) if conftests else []
        self.fixturenames: List[str] = list(fixturenames) if fixturenames else []
        self.user_properties: List[Tuple[str, Any]] = []
        self._xml_attributes: List[Tuple[str, str]] = []
        self.stash = _Stash()
        self._instance: Any = None

        if self.is_doctest and doctest_obj is not None:
            lineno = doctest_obj.lineno
            domain = f"[doctest] {name}"
        else:
            lineno = None
            if func is not None:
                target = func
                if hasattr(func, "__wrapped__"):
                    try:
                        target = inspect.unwrap(func)
                    except Exception:
                        target = func
                code = getattr(target, "__code__", None)
                if code is not None:
                    raw_lineno = code.co_firstlineno
                    lineno = raw_lineno - 1 if raw_lineno > 0 else raw_lineno
                else:
                    try:
                        _, raw_lineno = inspect.getsourcelines(target)
                        lineno = raw_lineno - 1 if raw_lineno is not None and raw_lineno > 0 else raw_lineno
                    except Exception:
                        lineno = None
            domain = f"{cls.__name__}.{name}" if cls is not None else name
        self.location: Tuple[str, Optional[int], str] = (rel_path, lineno, domain)

        if callspec_params or indirect_params or fixture_param_choices:
            merged_params = dict(callspec_params)
            if indirect_params:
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

    @property
    def path(self) -> pathlib.Path:
        if self._path is None:
            import pathlib

            self._path = pathlib.Path(self.abs_path)
        return self._path

    def repr_failure(self, excinfo: Any, style: Optional[str] = None) -> str:
        """The failure text for `excinfo` (any object with `type`, `value`, `tb`), as in reports."""
        from kyto_worker.tracebacks import _format_traceback

        style = style or self.config.getoption("tbstyle", "short") or "short"
        _, text = _format_traceback(excinfo.type, excinfo.value, excinfo.tb, style, self.config.rootdir)
        return text

    def get_class_instance(self) -> Any:
        if self.cls is None:
            return None
        if self._instance is None:
            if self.is_unittest:
                self._instance = self.cls(methodName=self.originalname)
            else:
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
            # `own_markers` is stored furthest -> closest (`get_closest_marker` scans reversed).
            # In pytest, `append=True` has lower precedence than existing closer marks and
            # `append=False` prepends with highest precedence (closest to the item).
            if append:
                self.own_markers.insert(0, nm)
            else:
                self.own_markers.append(nm)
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

    @property
    def fixturenames(self) -> List[str]:
        """Names of all active fixtures in this request (the test's fixture closure)."""
        return list(self.node.fixturenames)

    @property
    def keywords(self) -> Dict[str, Any]:
        return self.node.keywords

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
