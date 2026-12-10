"""The worker runner: state setup, composed from the `runner_*` mixins."""

from __future__ import annotations

import asyncio
import os
import pdb
import sys
import types
import warnings
from typing import TYPE_CHECKING, Any, Callable, Dict, List, Optional, Tuple

from kyto_worker import assert_runtime
from kyto_worker.assert_runtime import __kyto_rt__
from kyto_worker.async_runtime import _AnyioRunnerManager
from kyto_worker.django_plugin import DjangoPlugin
from kyto_worker.fixtures import SCOPE_ORDER, _ActiveFixtureEntry, _FixtureDef
from kyto_worker.hooks import _HookManager
from kyto_worker.loaders import _RewrittenMetaFinder
from kyto_worker.options import _Parser
from kyto_worker.runner_builtins import _RunnerBuiltinFixturesMixin
from kyto_worker.runner_collect import _RunnerCollectMixin
from kyto_worker.runner_commands import _RunnerCommandsMixin
from kyto_worker.runner_execute import _RunnerExecuteMixin
from kyto_worker.runner_fixtures import _RunnerFixturesMixin
from kyto_worker.runner_import import _RunnerImportMixin
from kyto_worker.runner_init import _RunnerInitMixin
from kyto_worker.runner_pdb import _RunnerPdbLoggingMixin
from kyto_worker.runner_warnings import _RunnerWarningsMixin
from kyto_worker.runner_xunit import _RunnerXunitMixin
from kyto_worker.shim import _get_outcome_classes
from kyto_worker.tmp_cache import _TmpPathFactory, _UserCache

if TYPE_CHECKING:
    from kyto_worker.capture import _CapFD, _CapSys
    from kyto_worker.config import _KytoConfigObj, _Session
    from kyto_worker.cov_tracer import _KytoCoverageTracer
    from kyto_worker.filter_expr import _FilterExpr
    from kyto_worker.log_capture import _CapLog, _LiveLogHandler
    from kyto_worker.subtests import _Subtests


class _WorkerRunner(
    _RunnerBuiltinFixturesMixin,
    _RunnerWarningsMixin,
    _RunnerPdbLoggingMixin,
    _RunnerInitMixin,
    _RunnerImportMixin,
    _RunnerFixturesMixin,
    _RunnerCollectMixin,
    _RunnerExecuteMixin,
    _RunnerXunitMixin,
    _RunnerCommandsMixin,
):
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
        # `--deselect`, `--sw`, `--strict-markers`, `--setup-show`
        self.deselect_prefixes: Tuple[str, ...] = ()
        self.stepwise_start: Optional[str] = None
        # pytest-shard (`num_shards == 0`: off); `shard_dropped` counts items removed this pass
        self.shard_id: int = 0
        self.num_shards: int = 0
        self.shard_dropped: int = 0
        self.strict_markers: bool = False
        self.setup_show: bool = False
        # Built-in `pytest-fail-slow`: `--fail-slow` / `--fail-slow-setup` in seconds
        self.fail_slow: Optional[float] = None
        self.fail_slow_setup: Optional[float] = None

        (
            self.skipped_types,
            self.failed_types,
            self.xfailed_types,
            self.exit_types,
            self.usage_error_types,
        ) = _get_outcome_classes()

        self.finder = _RewrittenMetaFinder()
        assert_runtime._ACTIVE_REWRITE_FINDER = self.finder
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
        self.random_order_bucket: Optional[str] = None
        self.random_order_seed: Optional[str] = None
        self.cov_tracer: Optional[_KytoCoverageTracer] = None
        self.worker_id: str = "master"
        self.is_xdist_worker: bool = False
        self.emit_logreports: bool = False
        self.worker_count: int = 0
        self.testrun_uid: str = ""
        self.dist_mode: str = "no"
        self.numprocesses_opt: Optional[int] = None
        self.maxprocesses_opt: Optional[int] = None
        self.xdist_disabled: bool = False
        self.doctest_modules: bool = False
        self.doctest_glob: List[str] = []
        self.doctest_report: str = "udiff"
        self.doctest_ignore_import_errors: bool = False
        self.doctest_continue_on_failure: bool = False
        self.doctest_optionflags: List[str] = ["ELLIPSIS"]
        self.doctest_encoding: str = "utf-8"
        self.doctest_disabled: bool = False
        self.override_ini: List[str] = []
        self.junitxml: Optional[str] = None
        self.junit_prefix: Optional[str] = None
        self.junit_family: str = "xunit2"
        self.junitxml_disabled: bool = False
        self._testsuite_properties: List[Tuple[str, str]] = []

        # Per-worker collection caches for scheduled `RunItems` execution
        self._collected_modules_cache: Dict[str, Dict[str, Any]] = {}
        self._session_nodes_cache: Optional[Dict[str, Any]] = None
        self._failed_modules_cache: set = set()

        # Warnings state
        self._config_filterwarnings: List[str] = []
        self._cli_pythonwarnings: List[str] = []
        self._current_warning_nodeid: str = "session"
        self._buffer_warnings: bool = False
        self._buffered_warnings: List[Dict[str, Any]] = []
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

        # Async plugin (`pytest-asyncio` & `anyio`) runtime state
        self.asyncio_disabled: bool = False
        self.anyio_disabled: bool = False
        self.pytest_asyncio_installed: bool = False
        self.anyio_installed: bool = False
        self.explicit_asyncio_mode: Optional[str] = None
        self.explicit_anyio_mode: Optional[str] = None
        self.effective_asyncio_mode: str = "auto"
        self.effective_anyio_mode: str = "strict"
        self.asyncio_debug: bool = False
        self.asyncio_default_fixture_loop_scope: Optional[str] = None
        self.asyncio_default_test_loop_scope: str = "function"
        self.anyio_active_in_suite: bool = False
        self._anyio_manager = _AnyioRunnerManager()

        # Built-in `pytest-django` plugin (set in `handle_init` when active)
        self._django_plugin: Optional[DjangoPlugin] = None
        # Built-in `pytest-recording` / `pytest-vcr` plugin (set in `handle_init` when active)
        self._vcr_plugin: Optional[Any] = None
        # Built-in HTTP / time mocking plugins (set in `handle_init` from the installed ones)
        self._mock_plugins: List[Any] = []
        # (mark, fixture): a test with the mark requests the fixture before all others
        self._marker_fixtures: List[Tuple[str, str]] = []
        # Built-in Hypothesis plugin (set in `handle_init` when `hypothesis` is installed)
        self._hypothesis_plugin: Optional[Any] = None

        # Built-in fixture registry
        self.builtin_fixtures = self._make_builtin_fixtures()
        self._current_fixture_map: Dict[str, List[_FixtureDef]] = {}
        self._current_autouse_tops: Optional[Tuple[_FixtureDef, ...]] = None
        self._resolving_stack: List[Tuple[str, int]] = []
        # Hot-loop per-worker caches (keyed by immutable identity / cache-size guards)
        self._realpath_cache: Dict[str, str] = {}
        self._fixture_map_cache: Dict[Tuple[Any, ...], Tuple[Dict[str, List[_FixtureDef]], Optional[Tuple[_FixtureDef, ...]]]] = {}
        self._conftest_ids_cache: Dict[Tuple[Any, ...], set] = {}
        self._argnames_cache: Dict[Tuple[Any, bool], Tuple[str, ...]] = {}

    def _get_event_loop(self) -> asyncio.AbstractEventLoop:
        if self._active_loop is None or self._active_loop.is_closed():
            self._active_loop = asyncio.new_event_loop()
            asyncio.set_event_loop(self._active_loop)
        return self._active_loop
