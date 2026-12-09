"""Runner mixin: built-in fixture registry and builtin filter plugin."""

from __future__ import annotations

import pathlib
import sys
from typing import TYPE_CHECKING, Dict, List

from kyto_worker.capture import _CapFD, _CapSys
from kyto_worker.fixtures import _FixtureDef
from kyto_worker.log_capture import _CapLog
from kyto_worker.mocker import _MockerFixture
from kyto_worker.monkeypatch import _KytoMonkeyPatch
from kyto_worker.state import _REAL_STDERR, _REAL_STDOUT
from kyto_worker.subtests import _Subtests
from kyto_worker.tmp_cache import _LegacyTmpDir
from kyto_worker.warnings_util import _RecWarn

if TYPE_CHECKING:
    from kyto_worker.config import _KytoConfigObj, _Session
    from kyto_worker.nodes import _FixtureRequest, _TestNode


class _RunnerBuiltinFixturesMixin:
    def _make_builtin_fixtures(self) -> Dict[str, _FixtureDef]:
        def fx_tmp_path_factory():
            """Return a :class:`pytest.TempPathFactory` instance for the test session."""
            return self.tmp_path_factory

        def fx_tmp_path(request: _FixtureRequest):
            """Return a temporary directory (as :class:`pathlib.Path` object) which is unique to each test function invocation."""
            return self.tmp_path_factory.mktemp(request.node.name)

        def fx_tmpdir_factory():
            """Return a :class:`pytest.TempdirFactory` instance for the test session."""
            return self.tmp_path_factory

        def fx_tmpdir(tmp_path: pathlib.Path):
            """Return a temporary directory (as `legacy_path`_ object) which is unique to each test function invocation."""
            return _LegacyTmpDir(tmp_path)

        def fx_monkeypatch():
            """A convenient fixture for monkey-patching."""
            mp = _KytoMonkeyPatch()
            yield mp
            mp.undo()

        def fx_capsys():
            """Enable text capturing of writes to ``sys.stdout`` and ``sys.stderr``."""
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
            """Enable text capturing of writes to file descriptors ``1`` and ``2``."""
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
            """Access and control log capturing."""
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
            """Return a :class:`WarningsRecorder` instance that records all warnings emitted by test functions."""
            rw = _RecWarn()
            try:
                yield rw
            finally:
                rw.finish()

        def fx_cache():
            """Return a cache object that can persist state between testing sessions."""
            return self.user_cache

        def fx_mocker():
            """Return an object that has the same interface to the `mock` module, but takes care of automatically undoing all patches after each test."""
            m = _MockerFixture()
            try:
                yield m
            finally:
                m.stopall()

        def fx_subtests(request: _FixtureRequest):
            """Provides subtests functionality."""
            if self._active_subtests is not None:
                return self._active_subtests
            st = _Subtests(self, request.node)
            self._active_subtests = st
            return st

        def fx_pytestconfig():
            """Session-scoped fixture that returns the session's :class:`pytest.Config` object."""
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
                if runner.m_expr is None and runner.k_expr is None and not runner.deselect_prefixes:
                    _stepwise_skip(config, items)
                    return
                selected: List[_TestNode] = []
                deselected: List[_TestNode] = []
                for node in items:
                    if runner.deselect_prefixes and node.nodeid.startswith(runner.deselect_prefixes):
                        deselected.append(node)
                        continue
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
                _stepwise_skip(config, items)

        def _stepwise_skip(config: _KytoConfigObj, items: List[_TestNode]) -> None:
            """`--sw`: deselect the items that ran before the last failed test."""
            start = runner.stepwise_start
            if not start:
                return
            for idx, node in enumerate(items):
                if node.nodeid == start:
                    if idx:
                        config.hook.pytest_deselected(items=items[:idx])
                        del items[:idx]
                    return

        self.hook_manager.register_plugin(_BuiltinFilterPlugin(), is_builtin=True)
