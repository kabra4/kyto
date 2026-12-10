"""Built-in Hypothesis pytest plugin (`hypothesispytest` from the `hypothesis` distribution).

Follows `_hypothesis_pytestplugin` (hypothesis 6.x); Hypothesis itself runs the examples, as
with the real plugin:

- `--hypothesis-profile`, `--hypothesis-verbosity`, `--hypothesis-show-statistics`,
  `--hypothesis-seed`, `--hypothesis-explain` (parsed by the host);
- the `hypothesis` mark on every `@given` test, and the report header line;
- the function-scoped fixture health check, a separate database key per parametrized test;
- the `Hypothesis` report section, statistics (terminal summary and JUnit suite properties) and
  the `git apply` patch for failing examples;
- `@pytest.fixture` on a `@given` test is an error.

kyto's tracebacks show one failure, not an exception group, so Hypothesis reports only the last
distinct bug (as under pytest before 7.2).
"""

from __future__ import annotations

import base64
import importlib.util
import inspect
import json
import os
import sys
from typing import TYPE_CHECKING, Any, Dict, Iterator, List, Optional

if TYPE_CHECKING:
    from kyto_worker.config import _KytoConfigObj
    from kyto_worker.nodes import _TestNode

NAME = "hypothesispytest"
STATS_KEY = "_hypothesis_stats"
FAILING_EXAMPLES_KEY = "_hypothesis_failing_examples"
_MARKER = "hypothesis: Tests which use hypothesis."

# option flag -> (`config.option` dest, key in the host's options, default)
_OPTIONS = {
    "--hypothesis-profile": ("hypothesis_profile", "profile", None),
    "--hypothesis-verbosity": ("hypothesis_verbosity", "verbosity", None),
    "--hypothesis-show-statistics": ("hypothesis_show_statistics", "show_statistics", False),
    "--hypothesis-seed": ("hypothesis_seed", "seed", None),
    "--hypothesis-explain": ("hypothesis_explain", "explain", False),
}


def _hookwrapper(fn: Any) -> Any:
    fn._kyto_hookimpl = {"hookwrapper": True}
    return fn


class _StoringReporter:
    """Keeps Hypothesis' report lines for the `Hypothesis` section; prints them too under `-s`."""

    def __init__(self, capture: bool) -> None:
        from hypothesis.reporting import default

        self.report = default
        self.capture = capture
        self.results: list = []

    def __call__(self, msg: Any) -> None:
        if not self.capture:
            self.report(msg)
        if not isinstance(msg, str):
            msg = repr(msg)
        self.results.append(msg)


class HypothesisPlugin:
    """Registered as a built-in hook plugin when `hypothesis` is installed and not disabled."""

    def __init__(self, opts: Dict[str, Any], runner: Any) -> None:
        self.opts = opts
        self._runner = runner
        self._markers_added = False
        self._run_hooks_registered = False
        # As the real plugin does on load: restart Hypothesis' side-effect detection until the
        # session starts.
        import _hypothesis_globals

        if not os.environ.get("HYPOTHESIS_EXTEND_INITIALIZATION"):
            _hypothesis_globals.in_initialization += 1
            if "hypothesis" in sys.modules:
                from hypothesis.configuration import notice_initialization_restarted

                notice_initialization_restarted()
        _ban_fixture_on_given()

    def seed_config(self, config: _KytoConfigObj) -> None:
        """Expose the plugin's options through `config.getoption` / `config.option`."""
        opt = config.option
        parser = config._parser
        for flag, (dest, key, default) in _OPTIONS.items():
            if not hasattr(opt, dest):
                val = self.opts.get(key)
                setattr(opt, dest, default if val is None else val)
            parser._opt_to_dest.setdefault(flag, dest)
            parser._opt_to_dest.setdefault(flag.lstrip("-"), dest)
            parser._opt_to_dest.setdefault(dest, dest)
        if not self._markers_added:
            config.addinivalue_line("markers", _MARKER)
            self._markers_added = True
        config.pluginmanager._plugins.setdefault(NAME, self)

    def _any_option(self) -> bool:
        return any(self.opts.get(key) for _, key, _ in _OPTIONS.values())

    def pytest_report_header(self, config: _KytoConfigObj) -> Optional[str]:
        verbose = int(self.opts.get("verbose") or 0)
        if not (verbose >= 1 or "hypothesis" in sys.modules or self._any_option()):
            return None
        from hypothesis import Verbosity, settings

        if verbose < 1 and settings.default.verbosity < Verbosity.verbose:
            return None
        settings_str = settings.default.show_changed()
        if settings_str != "":
            settings_str = f" -> {settings_str}"
        return f"hypothesis profile {settings.get_current_profile_name()!r}{settings_str}"

    def pytest_configure(self, config: _KytoConfigObj) -> None:
        if not self._any_option():
            return
        from hypothesis import Phase, Verbosity, core, settings

        profile = self.opts.get("profile")
        if profile:
            settings.load_profile(profile)
        verbosity_name = self.opts.get("verbosity")
        if verbosity_name and verbosity_name != settings.default.verbosity.name:
            name = f"{settings.get_current_profile_name()}-with-{verbosity_name}-verbosity"
            settings.register_profile(name, verbosity=Verbosity[verbosity_name])
            settings.load_profile(name)
        if self.opts.get("explain") and Phase.explain not in settings.default.phases:
            name = f"{settings.get_current_profile_name()}-with-explain-phase"
            settings.register_profile(name, phases=(*settings.default.phases, Phase.explain))
            settings.load_profile(name)

        seed = self.opts.get("seed")
        if seed is not None:
            try:
                seed = int(seed)
            except ValueError:
                pass
            core.global_force_seed = seed

    def pytest_sessionstart(self, session: Any) -> None:
        import _hypothesis_globals

        _hypothesis_globals.in_initialization -= 1

    def hook_plugins(self) -> List[Any]:
        """Hook plugins to register at start: this one, plus the summary hook when it can print."""
        out: List[Any] = [self]
        if (
            self.opts.get("show_statistics")
            or importlib.util.find_spec("libcst") is not None
            or any(k.startswith("HYPOTHESIS_EXPERIMENTAL_OBSERVABILITY") for k in os.environ)
        ):
            out.append(_SummaryHook(self.opts))
        return out

    def pytest_collection_modifyitems(self, items: Any) -> None:
        if "hypothesis" not in sys.modules:
            return
        if not self._run_hooks_registered:
            # Per-test hooks only matter once test modules import Hypothesis; plain suites skip them.
            self._runner.hook_manager.register_plugin(_RunHooks(self._runner), is_builtin=True)
            self._run_hooks_registered = True
        from hypothesis import is_hypothesis_test

        has_hypothesis_tests = False
        for item in items:
            if item.is_doctest or item.function is None:
                continue
            if is_hypothesis_test(item.function):
                item.add_marker("hypothesis")
                has_hypothesis_tests = True
        if has_hypothesis_tests:
            # Collect local constants now, so the first test isn't charged for it.
            from hypothesis.internal.conjecture.providers import _get_local_constants

            _get_local_constants()



class _RunHooks:
    """Per-test hooks, registered once a test module imports Hypothesis."""

    def __init__(self, runner: Any) -> None:
        self._runner = runner

    @_hookwrapper
    def pytest_runtest_call(self, item: _TestNode) -> Iterator[None]:
        __tracebackhide__ = True
        fn = item.function
        if fn is None or item.is_doctest or "hypothesis" not in sys.modules:
            yield
            return

        from hypothesis import core, is_hypothesis_test

        core.pytest_shows_exceptiongroups = False
        core.running_under_pytest = True

        if not is_hypothesis_test(fn):
            _check_pointless_decorators(item, fn)
            yield
            return

        from hypothesis import HealthCheck, settings as Settings
        from hypothesis.internal.escalation import current_pytest_item
        from hypothesis.reporting import with_reporter
        from hypothesis.statistics import collector, describe_statistics

        settings = getattr(fn, "_hypothesis_internal_use_settings", Settings.default)
        if not set(settings.suppress_health_check).issuperset(
            {HealthCheck.function_scoped_fixture, HealthCheck.differing_executors}
        ):
            self._check_function_scoped_fixtures(item, fn, settings)

        if item.fixture_param_choices or item.get_closest_marker("parametrize") is not None:
            # No differing_executors false alarms; one database key per parametrized test.
            unwrapped = getattr(fn, "_hypothesis_internal_unwrapped_settings", settings)
            fn._hypothesis_internal_unwrapped_settings = unwrapped
            fn._hypothesis_internal_use_settings = Settings(
                parent=unwrapped,
                suppress_health_check={HealthCheck.differing_executors}
                | set(unwrapped.suppress_health_check),
            )
            fn.hypothesis.inner_test._hypothesis_internal_add_digest = item.nodeid.encode()

        store = _StoringReporter(capture=bool(getattr(self._runner, "capture", True)))

        def note_statistics(stats: Dict[str, Any]) -> None:
            stats["nodeid"] = item.nodeid
            item.hypothesis_statistics = describe_statistics(stats)

        with collector.with_value(note_statistics), with_reporter(store), current_pytest_item.with_value(item):
            yield

        if store.results:
            item.hypothesis_report_information = "\n".join(store.results)

    def _check_function_scoped_fixtures(self, item: _TestNode, fn: Any, settings: Any) -> None:
        """Hypothesis' `function_scoped_fixture` health check: fixtures aren't reset per example."""
        from hypothesis import HealthCheck
        from hypothesis.internal.healthcheck import fail_health_check

        try:
            argnames = list(inspect.signature(fn).parameters)
        except (TypeError, ValueError):
            return
        fixture_map = getattr(self._runner, "_current_fixture_map", None) or {}
        config = self._runner.config_obj
        for name in argnames:
            if name in item.callspec_params and name not in item.indirect_params:
                continue
            stack = fixture_map.get(name)
            if not stack or stack[-1].resolve_scope(config) != "function":
                continue
            fail_health_check(
                settings,
                f"{item.nodeid!r} uses a function-scoped fixture {name!r}."
                "\n\n"
                "Function-scoped fixtures are not reset between inputs "
                "generated by `@given(...)`, which is often surprising and "
                "can cause subtle test bugs."
                "\n\n"
                "If you were expecting the fixture to run separately "
                "for each generated input, then unfortunately you "
                "will need to find a different way to achieve your "
                "goal (for example, replacing the fixture with a similar "
                "context manager inside of the test)."
                "\n\n"
                "If you are confident that your test will work correctly "
                "even though the fixture is not reset between generated "
                "inputs, you can suppress this health check with "
                "@settings(suppress_health_check=[HealthCheck.function_scoped_fixture]). "
                "See "
                "https://hypothesis.readthedocs.io/en/latest/reference/api.html#hypothesis.HealthCheck "
                "for details.",
                HealthCheck.function_scoped_fixture,
            )

    @_hookwrapper
    def pytest_runtest_makereport(self, item: _TestNode, call: Any) -> Iterator[None]:
        outcome = yield
        report = outcome.get_result()
        if report is None:
            return
        info = getattr(item, "hypothesis_report_information", None)
        if info is not None:
            report.sections.append(("Hypothesis", info))
        if report.when != "teardown":
            return

        stats = getattr(item, "hypothesis_statistics", None)
        if stats:
            runner = self._runner
            if runner.junitxml and not runner.numprocesses_opt:
                runner._testsuite_properties.append(
                    (
                        "hypothesis-statistics-" + item.nodeid,
                        base64.b64encode(stats.encode()).decode(),
                    )
                )
            report.__dict__[STATS_KEY] = stats

        failing_examples = getattr(item, FAILING_EXAMPLES_KEY, None)
        if failing_examples:
            try:
                from hypothesis.extra._patching import FAIL_MSG, get_patch_for
            except ImportError:
                return
            triple = get_patch_for(item.function, [(x, FAIL_MSG) for x in failing_examples])
            if triple is not None:
                report.__dict__[FAILING_EXAMPLES_KEY] = json.dumps(triple)



class _SummaryHook:
    """`pytest_terminal_summary`: statistics, observability files and the failing-examples patch."""

    def __init__(self, opts: Dict[str, Any]) -> None:
        self.opts = opts

    def pytest_terminal_summary(self, terminalreporter: Any) -> None:
        failing_examples = []
        print_stats = bool(self.opts.get("show_statistics"))
        if print_stats:
            terminalreporter.section("Hypothesis Statistics")
        for reports in terminalreporter.stats.values():
            for report in reports:
                stats = report.__dict__.get(STATS_KEY)
                if stats and print_stats:
                    terminalreporter.write_line(stats + "\n\n")
                examples = report.__dict__.get(FAILING_EXAMPLES_KEY)
                if examples:
                    failing_examples.append(json.loads(examples))

        if "hypothesis" not in sys.modules:
            return
        from hypothesis.internal.observability import _WROTE_TO

        if _WROTE_TO:
            terminalreporter.section("Hypothesis")
            for fname in sorted(_WROTE_TO):
                terminalreporter.write_line(f"observations written to {fname}")

        if failing_examples:
            from hypothesis.extra._patching import gc_patches, make_patch, save_patch

            patch = make_patch(failing_examples)
            try:
                gc_patches()
                fname = save_patch(patch)
            except Exception:
                return
            if not _WROTE_TO:
                terminalreporter.section("Hypothesis")
            terminalreporter.write_line(f"`git apply {fname}` to add failing test cases to your code.")


def make_plugin(opts: Optional[Dict[str, Any]], runner: Any) -> Optional[HypothesisPlugin]:
    """The built-in plugin when the host found it active, else `None`."""
    if not opts or not opts.get("active"):
        return None
    return HypothesisPlugin(dict(opts), runner)


def _check_pointless_decorators(item: _TestNode, fn: Any) -> None:
    """Hypothesis decorators on a test without `@given` are a usage error, as in the real plugin."""
    __tracebackhide__ = True
    from hypothesis.errors import InvalidArgument

    if getattr(fn, "is_hypothesis_strategy_function", False):
        raise InvalidArgument(
            f"{item.nodeid} is a function that returns a Hypothesis strategy, "
            "but pytest has collected it as a test function.  This is useless "
            "as the function body will never be executed.  To define a test "
            "function, use @given instead of @composite."
        )
    message = "Using `@%s` on a test without `@given` is completely pointless."
    for name, attribute in [
        ("example", "hypothesis_explicit_examples"),
        ("seed", "_hypothesis_internal_use_seed"),
        ("settings", "_hypothesis_internal_settings_applied"),
        ("reproduce_example", "_hypothesis_internal_use_reproduce_failure"),
    ]:
        if hasattr(fn, attribute):
            raise InvalidArgument(message % (name,))


def _ban_fixture_on_given() -> None:
    """`@pytest.fixture` on a `@given` test raises, as the real plugin patches into pytest."""
    try:
        from _pytest import fixtures
    except ImportError:
        return
    marker_cls = fixtures.FixtureFunctionMarker
    if getattr(marker_cls.__call__, "_kyto_hypothesis_ban", False):
        return
    orig_call = marker_cls.__call__

    def _ban_given_call(self: Any, function: Any) -> Any:
        if "hypothesis" in sys.modules:
            from hypothesis import is_hypothesis_test

            if is_hypothesis_test(function):
                raise RuntimeError(
                    f"Can't apply @pytest.fixture() to {function.__name__} because "
                    "it is already decorated with @hypothesis.given()"
                )
        return orig_call(self, function)

    _ban_given_call._kyto_hypothesis_ban = True  # type: ignore[attr-defined]
    marker_cls.__call__ = _ban_given_call  # type: ignore[method-assign]
