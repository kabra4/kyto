"""Runner mixin: built-in fixture registry and builtin filter plugin."""

from __future__ import annotations

import socket
import sys
import warnings
from typing import TYPE_CHECKING, Any, Dict, List

from kyto_worker.fixtures import SCOPE_ORDER, _FixtureDef
from kyto_worker.outcomes import _warning_cls
from kyto_worker.state import _REAL_STDERR, _REAL_STDOUT

if TYPE_CHECKING:
    import pathlib
    from kyto_worker.config import _KytoConfigObj, _Session
    from kyto_worker.nodes import _FixtureRequest, _TestNode


_VALID_LOOP_SCOPES = tuple(SCOPE_ORDER.keys())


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
            from kyto_worker.tmp_cache import _LegacyTmpDir

            return _LegacyTmpDir(tmp_path)

        def fx_monkeypatch():
            """A convenient fixture for monkey-patching."""
            from kyto_worker.monkeypatch import _KytoMonkeyPatch

            mp = _KytoMonkeyPatch()
            yield mp
            mp.undo()

        def fx_capsys():
            """Enable text capturing of writes to ``sys.stdout`` and ``sys.stderr``."""
            if self._active_capsys is not None:
                yield self._active_capsys
                return
            from kyto_worker.capture import _CapSys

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
            from kyto_worker.capture import _CapFD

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
            cl = self._ensure_persistent_caplog()
            cl.reset_for_test(level=self._log_level)
            self._active_caplog = cl
            yield cl

        def fx_recwarn():
            """Return a :class:`WarningsRecorder` instance that records all warnings emitted by test functions."""
            from kyto_worker.warnings_util import _RecWarn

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
            from kyto_worker.mocker import _MockerFixture

            m = _MockerFixture()
            try:
                yield m
            finally:
                m.stopall()

        def fx_subtests(request: _FixtureRequest):
            """Provides subtests functionality."""
            if self._active_subtests is not None:
                return self._active_subtests
            from kyto_worker.subtests import _Subtests

            st = _Subtests(self, request.node)
            self._active_subtests = st
            return st

        def fx_pytestconfig():
            """Session-scoped fixture that returns the session's :class:`pytest.Config` object."""
            return self.config_obj

        builtins: Dict[str, _FixtureDef] = {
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

        if not getattr(self, "asyncio_disabled", False):
            def fx_event_loop_policy():
                """Return an instance of the policy used to create asyncio event loops."""
                from kyto_worker.async_runtime import _get_event_loop_policy

                return _get_event_loop_policy()

            builtins["event_loop_policy"] = _FixtureDef(
                "event_loop_policy", fx_event_loop_policy, scope="session", is_builtin=True
            )

            def _make_scoped_runner_fx(scope_name: str):
                def _scoped_runner(event_loop_policy):
                    """Scoped asyncio.Runner fixture for pytest-asyncio loop scopes."""
                    from kyto_worker.async_runtime import _scoped_asyncio_runner_ctx

                    with _scoped_asyncio_runner_ctx(event_loop_policy, self.asyncio_debug) as runner:
                        yield runner

                _scoped_runner.__name__ = f"_{scope_name}_scoped_runner"
                return _scoped_runner

            for sc in _VALID_LOOP_SCOPES:
                rname = f"_{sc}_scoped_runner"
                builtins[rname] = _FixtureDef(
                    rname, _make_scoped_runner_fx(sc), scope=sc, is_builtin=True
                )

            def fx_unused_tcp_port():
                """Return an unused localhost TCP port."""
                from kyto_worker.async_runtime import _unused_port

                return _unused_port(socket.SOCK_STREAM)

            def fx_unused_udp_port():
                """Return an unused localhost UDP port."""
                from kyto_worker.async_runtime import _unused_port

                return _unused_port(socket.SOCK_DGRAM)

            def fx_unused_tcp_port_factory():
                """A factory function producing different unused localhost TCP ports."""
                from kyto_worker.async_runtime import _make_unused_port_factory

                return _make_unused_port_factory(socket.SOCK_STREAM)

            def fx_unused_udp_port_factory():
                """A factory function producing different unused localhost UDP ports."""
                from kyto_worker.async_runtime import _make_unused_port_factory

                return _make_unused_port_factory(socket.SOCK_DGRAM)

            builtins["unused_tcp_port"] = _FixtureDef("unused_tcp_port", fx_unused_tcp_port, scope="function", is_builtin=True)
            builtins["unused_udp_port"] = _FixtureDef("unused_udp_port", fx_unused_udp_port, scope="function", is_builtin=True)
            builtins["unused_tcp_port_factory"] = _FixtureDef("unused_tcp_port_factory", fx_unused_tcp_port_factory, scope="session", is_builtin=True)
            builtins["unused_udp_port_factory"] = _FixtureDef("unused_udp_port_factory", fx_unused_udp_port_factory, scope="session", is_builtin=True)

        if not getattr(self, "anyio_disabled", False):
            def fx_anyio_backend(request: _FixtureRequest):
                """AnyIO async backend (default: available backends, module-scoped)."""
                return request.param

            def fx_anyio_backend_name(anyio_backend):
                """The name of the currently active AnyIO backend."""
                from kyto_worker.async_runtime import _extract_anyio_backend_and_options

                return _extract_anyio_backend_and_options(anyio_backend)[0]

            def fx_anyio_backend_options(anyio_backend):
                """The options dict for the currently active AnyIO backend."""
                from kyto_worker.async_runtime import _extract_anyio_backend_and_options

                return _extract_anyio_backend_and_options(anyio_backend)[1]

            def fx_free_tcp_port_factory():
                """Return a factory producing unbound TCP ports (AnyIO)."""
                from kyto_worker.async_runtime import _FreePortFactory

                return _FreePortFactory(socket.SOCK_STREAM)

            def fx_free_udp_port_factory():
                """Return a factory producing unbound UDP ports (AnyIO)."""
                from kyto_worker.async_runtime import _FreePortFactory

                return _FreePortFactory(socket.SOCK_DGRAM)

            def fx_free_tcp_port(free_tcp_port_factory):
                """Return an unbound TCP port (AnyIO)."""
                return free_tcp_port_factory()

            def fx_free_udp_port(free_udp_port_factory):
                """Return an unbound UDP port (AnyIO)."""
                return free_udp_port_factory()

            def _load_anyio_backends() -> List[Any]:
                from kyto_worker.async_runtime import _get_available_anyio_backends

                return list(_get_available_anyio_backends())

            builtins["anyio_backend"] = _FixtureDef(
                "anyio_backend",
                fx_anyio_backend,
                scope="module",
                params_loader=_load_anyio_backends,
                is_builtin=True,
            )
            builtins["anyio_backend_name"] = _FixtureDef("anyio_backend_name", fx_anyio_backend_name, scope="function", is_builtin=True)
            builtins["anyio_backend_options"] = _FixtureDef("anyio_backend_options", fx_anyio_backend_options, scope="function", is_builtin=True)
            builtins["free_tcp_port_factory"] = _FixtureDef("free_tcp_port_factory", fx_free_tcp_port_factory, scope="session", is_builtin=True)
            builtins["free_udp_port_factory"] = _FixtureDef("free_udp_port_factory", fx_free_udp_port_factory, scope="session", is_builtin=True)
            builtins["free_tcp_port"] = _FixtureDef("free_tcp_port", fx_free_tcp_port, scope="function", is_builtin=True)
            builtins["free_udp_port"] = _FixtureDef("free_udp_port", fx_free_udp_port, scope="function", is_builtin=True)

        if not getattr(self, "xdist_disabled", False):
            def fx_worker_id(request: _FixtureRequest):
                """Return the original responses of xdist's worker_id fixture ('master' or 'gw0', ...)."""
                wi = getattr(request.config, "workerinput", None)
                if isinstance(wi, dict) and "workerid" in wi:
                    return wi["workerid"]
                return "master"

            def fx_testrun_uid(request: _FixtureRequest):
                """Return the unique id of the current test run (shared across xdist workers)."""
                wi = getattr(request.config, "workerinput", None)
                if isinstance(wi, dict) and "testrunuid" in wi:
                    return wi["testrunuid"]
                return self.testrun_uid

            builtins["worker_id"] = _FixtureDef("worker_id", fx_worker_id, scope="session", is_builtin=True)
            builtins["testrun_uid"] = _FixtureDef("testrun_uid", fx_testrun_uid, scope="session", is_builtin=True)

        if not getattr(self, "doctest_disabled", False):
            def fx_doctest_namespace():
                """Fixture that returns a dict that will be injected into the namespace of doctests."""
                return {}

            builtins["doctest_namespace"] = _FixtureDef(
                "doctest_namespace", fx_doctest_namespace, scope="session", is_builtin=True
            )

        if not getattr(self, "junitxml_disabled", False):
            def _warn_incompat_xunit2(fixture_name: str) -> None:
                if self.junitxml and self.junit_family not in ("legacy", "xunit1"):
                    warnings.warn(
                        _warning_cls("PytestWarning", UserWarning)(
                            f"{fixture_name} is incompatible with junit_family "
                            f"'{self.junit_family}' (use 'legacy' or 'xunit1')"
                        ),
                        stacklevel=3,
                    )

            def fx_record_property(request: _FixtureRequest):
                """Add extra properties to the calling test for JUnit XML reports."""
                _warn_incompat_xunit2("record_property")

                def append_property(name: str, value: Any) -> None:
                    request.node.user_properties.append((name, value))

                return append_property

            def fx_record_xml_attribute(request: _FixtureRequest):
                """Add extra XML attributes to the calling test's `<testcase>` tag (legacy/xunit1)."""
                warnings.warn(
                    _warning_cls("PytestExperimentalApiWarning", UserWarning)(
                        "record_xml_attribute is an experimental feature"
                    ),
                    stacklevel=2,
                )
                _warn_incompat_xunit2("record_xml_attribute")

                def add_attr(name: str, value: Any) -> None:
                    if self.junitxml:
                        request.node._xml_attributes.append((str(name), str(value)))

                return add_attr

            def fx_record_testsuite_property():
                """Record a new `<property>` tag as a child of the root `<testsuite>`."""
                def record_func(name: str, value: Any) -> None:
                    if not isinstance(name, str):
                        raise TypeError(
                            f"name parameter needs to be a string, but {type(name).__name__} given"
                        )
                    if self.junitxml:
                        self._testsuite_properties.append((name, str(value)))

                return record_func

            builtins["record_property"] = _FixtureDef(
                "record_property", fx_record_property, scope="function", is_builtin=True
            )
            builtins["record_xml_attribute"] = _FixtureDef(
                "record_xml_attribute", fx_record_xml_attribute, scope="function", is_builtin=True
            )
            builtins["record_testsuite_property"] = _FixtureDef(
                "record_testsuite_property", fx_record_testsuite_property, scope="session", is_builtin=True
            )

        django_plugin = getattr(self, "_django_plugin", None)
        if django_plugin is not None:
            builtins.update(django_plugin.make_fixtures())

        vcr_plugin = getattr(self, "_vcr_plugin", None)
        if vcr_plugin is not None:
            builtins.update(vcr_plugin.make_fixtures())

        for mock_plugin in getattr(self, "_mock_plugins", None) or ():
            builtins.update(mock_plugin.make_fixtures())

        return builtins

    def _register_builtin_filter_plugin(self) -> None:
        runner = self

        class _BuiltinFilterPlugin:
            def pytest_collection_modifyitems(self, session: _Session, config: _KytoConfigObj, items: List[_TestNode]) -> None:
                # pytest-shard runs before pytest's own `-k` / `-m` / `--deselect` (pluggy calls
                # the later-registered plugin first) and does not report its items as deselected.
                if runner.num_shards > 1:
                    kept = [n for n in items if _shard_index(n.nodeid, runner.num_shards) == runner.shard_id]
                    runner.shard_dropped += len(items) - len(kept)
                    items[:] = kept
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


def _shard_index(nodeid: str, num_shards: int) -> int:
    """pytest-shard's `sha256hash(nodeid) % num_shards`."""
    import hashlib

    return int.from_bytes(hashlib.sha256(nodeid.encode()).digest(), "little") % num_shards
