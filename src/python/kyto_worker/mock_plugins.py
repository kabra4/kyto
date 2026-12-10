"""Built-in HTTP and time mocking plugins.

Each one follows the real plugin's fixtures, marks and hooks; the mocking library itself
(`responses`, `requests_mock`, `respx`, `time_machine`, `freezegun`) does the work, as with the
real plugin. The host passes the installed ones (`MOCK_PLUGINS` keys) in `mock_plugins`:

- `pytest-responses` 0.6: every test runs under `responses.start()` unless marked
  `withoutresponses`; `responses` fixture.
- `requests-mock` 1.12: `requests_mock` fixture, `requests_mock_case_sensitive` ini.
- `respx` 0.23: `respx_mock` fixture, configured by `@pytest.mark.respx(...)`.
- `time-machine` 3: `time_machine` fixture; `@pytest.mark.time_machine(...)` requests it.
- `pytest-freezer` 0.4 / `pytest-freezegun` 0.4: `freezer` fixture; `@pytest.mark.freeze_time(...)`
  requests it.
"""

from __future__ import annotations

from typing import TYPE_CHECKING, Any, Callable, Dict, Iterable, Iterator, List, Tuple

from kyto_worker.fixtures import _FixtureDef

if TYPE_CHECKING:
    from kyto_worker.config import _KytoConfigObj
    from kyto_worker.nodes import _FixtureRequest, _TestNode

# kyto's own modules time the test phases; frozen clocks must not reach them.
_FREEZEGUN_IGNORE = ["kyto_worker", "_pytest.terminal", "_pytest.runner"]


class _MockPlugin:
    """One plugin's markers, ini keys, fixtures and hooks. Registered as a built-in hook plugin."""

    name = ""
    markers: Tuple[str, ...] = ()
    # mark name -> fixture the mark requests (pytest's `item.fixturenames.insert(0, ...)`)
    marker_fixtures: Dict[str, str] = {}

    def seed_config(self, config: _KytoConfigObj) -> None:
        if not getattr(self, "_markers_added", False):
            for line in self.markers:
                config.addinivalue_line("markers", line)
            self._markers_added = True
        config.pluginmanager._plugins.setdefault(self.name, self)

    def make_fixtures(self) -> Dict[str, _FixtureDef]:
        return {}


class _ResponsesPlugin(_MockPlugin):
    name = "pytest-responses"
    markers = ("withoutresponses: Tests which need access to external domains.",)

    def pytest_runtest_setup(self, item: _TestNode) -> None:
        if not item.get_closest_marker("withoutresponses"):
            import responses as responses_

            responses_.start()

    def pytest_runtest_teardown(self, item: _TestNode) -> None:
        if not item.get_closest_marker("withoutresponses"):
            import responses as responses_

            try:
                responses_.stop()
                responses_.reset()
            except (AttributeError, RuntimeError):
                # patcher was already uninstalled (or not installed at all)
                pass

    def make_fixtures(self) -> Dict[str, _FixtureDef]:
        def responses() -> Iterator[Any]:
            import responses as responses_

            with responses_.RequestsMock() as rsps:
                yield rsps

        return _fixture_defs([responses])


class _RequestsMockPlugin(_MockPlugin):
    name = "requests_mock"

    def seed_config(self, config: _KytoConfigObj) -> None:
        super().seed_config(config)
        if "requests_mock_case_sensitive" not in config._parser._ini_specs:
            config._parser.addini(
                "requests_mock_case_sensitive",
                "Use case sensitive matching in requests_mock",
                type="bool",
                default=False,
            )

    def make_fixtures(self) -> Dict[str, _FixtureDef]:
        def requests_mock(request: _FixtureRequest) -> Iterator[Any]:
            """Mock out the requests component of your code with defined responses."""
            import requests_mock as rm_module

            case_sensitive = request.config.getini("requests_mock_case_sensitive")
            with rm_module.Mocker(case_sensitive=bool(case_sensitive)) as m:
                yield m

        return _fixture_defs([requests_mock])


class _RespxPlugin(_MockPlugin):
    name = "respx"
    markers = (
        "respx(assert_all_called=False, assert_all_mocked=False, base_url=...): "
        "configure the respx_mock fixture. "
        "See https://lundberg.github.io/respx/api.html#configuration",
    )

    def make_fixtures(self) -> Dict[str, _FixtureDef]:
        def respx_mock(request: _FixtureRequest) -> Iterator[Any]:
            import respx

            marker = request.node.get_closest_marker("respx")
            router = respx.mock if marker is None else respx.mock(**marker.kwargs)
            with router:
                yield router

        return _fixture_defs([respx_mock])


class _TimeMachinePlugin(_MockPlugin):
    name = "time_machine"
    markers = ("time_machine(...): set the time with time-machine",)
    marker_fixtures = {"time_machine": "time_machine"}

    def make_fixtures(self) -> Dict[str, _FixtureDef]:
        def time_machine(request: _FixtureRequest) -> Iterator[Any]:
            from time_machine import TimeMachineFixture

            fixture = TimeMachineFixture()
            marker = request.node.get_closest_marker("time_machine")
            if marker:
                fixture.move_to(*marker.args, **marker.kwargs)
            yield fixture
            fixture.stop()

        return _fixture_defs([time_machine])


class _FreezerPlugin(_MockPlugin):
    name = "freezer"
    markers = ("freeze_time(...): use freezegun to freeze time",)
    marker_fixtures = {"freeze_time": "freezer"}

    def seed_config(self, config: _KytoConfigObj) -> None:
        super().seed_config(config)
        import freezegun

        freezegun.configure(extend_ignore_list=list(_FREEZEGUN_IGNORE))

    def make_fixtures(self) -> Dict[str, _FixtureDef]:
        def freezer(request: _FixtureRequest) -> Iterator[Any]:
            """Freeze time by mocking the datetime module"""
            import freezegun

            marker = request.node.get_closest_marker("freeze_time")
            args = getattr(marker, "args", ())
            kwargs = getattr(marker, "kwargs", {})
            with freezegun.freeze_time(*args, **kwargs) as frozen_datetime_factory:
                yield frozen_datetime_factory

        return _fixture_defs([freezer])


class _FreezegunPlugin(_MockPlugin):
    name = "freezegun"
    markers = ("freeze_time(...): use freezegun to freeze time",)
    marker_fixtures = {"freeze_time": "freezer"}

    def make_fixtures(self) -> Dict[str, _FixtureDef]:
        def freezer(request: _FixtureRequest) -> Iterator[Any]:
            """Freeze time and make it available to the test"""
            from freezegun import freeze_time

            args: Any = []
            kwargs: Dict[str, Any] = {}
            ignore: List[str] = []
            marker = request.node.get_closest_marker("freeze_time")
            if marker:
                kwargs = dict(marker.kwargs)
                ignore = list(kwargs.pop("ignore", []))
                args = marker.args
            ignore.extend(_FREEZEGUN_IGNORE)
            freezer_ = freeze_time(*args, ignore=ignore, **kwargs)
            frozen_time = freezer_.start()
            yield frozen_time
            freezer_.stop()

        return _fixture_defs([freezer])


# Host key (normalized distribution name) -> plugin class. Keep in sync with `MOCK_PLUGINS` in
# `src/run/mod.rs`.
MOCK_PLUGINS: Dict[str, Callable[[], _MockPlugin]] = {
    "pytest-responses": _ResponsesPlugin,
    "requests-mock": _RequestsMockPlugin,
    "respx": _RespxPlugin,
    "time-machine": _TimeMachinePlugin,
    "pytest-freezer": _FreezerPlugin,
    "pytest-freezegun": _FreezegunPlugin,
}


def make_plugins(names: Iterable[str]) -> List[_MockPlugin]:
    """The built-in plugins for the host's active `names` (unknown names are ignored)."""
    return [MOCK_PLUGINS[n]() for n in names if n in MOCK_PLUGINS]


def marker_fixtures(plugins: Iterable[_MockPlugin]) -> List[Tuple[str, str]]:
    """(mark, fixture) pairs: a test with the mark requests the fixture before all others."""
    out: List[Tuple[str, str]] = []
    for p in plugins:
        out.extend(p.marker_fixtures.items())
    return out


def _fixture_defs(funcs: Iterable[Callable[..., Any]]) -> Dict[str, _FixtureDef]:
    return {
        f.__name__: _FixtureDef(f.__name__, f, scope="function", is_builtin=True) for f in funcs
    }
