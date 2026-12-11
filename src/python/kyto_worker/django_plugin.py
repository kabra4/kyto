"""Built-in `pytest-django`: settings setup, test databases, DB access blocking, marks and fixtures.

Ported from pytest-django (BSD-3-Clause, Copyright (c) pytest-django contributors) onto kyto's
fixture registry and hook manager. The public names (`DjangoDbBlocker`, `Settings`,
`LiveServer`, `django_settings_is_configured`, ...) back the `pytest_django` import shim.
"""

from __future__ import annotations

import contextlib
import inspect
import os
import pathlib
import sys
import warnings
from functools import partial, reduce
from typing import TYPE_CHECKING, Any, Callable, Dict, Iterable, List, Optional, Sequence, Set, Tuple

from kyto_worker.fixtures import _ActiveFixtureEntry, _FixtureDef
from kyto_worker.monkeypatch import _KytoMonkeyPatch

if TYPE_CHECKING:
    from kyto_worker.config import _KytoConfigObj
    from kyto_worker.nodes import _FixtureRequest, _TestNode

SETTINGS_MODULE_ENV = "DJANGO_SETTINGS_MODULE"
CONFIGURATION_ENV = "DJANGO_CONFIGURATION"
INVALID_TEMPLATE_VARS_ENV = "FAIL_INVALID_TEMPLATE_VARS"

# Plugin names that `-p no:<name>` uses to turn the built-in plugin off.
PLUGIN_NAMES = ("django", "pytest-django", "pytest_django")

# CLI dest -> default, exposed on `config.option` like pytest-django's `pytest_addoption`.
_OPTION_DEFAULTS: Dict[str, Any] = {
    "reuse_db": False,
    "create_db": False,
    "ds": None,
    "dc": None,
    "nomigrations": False,
    "liveserver": None,
    "itv": False,
}
_OPTION_FLAGS: Dict[str, str] = {
    "--reuse-db": "reuse_db",
    "--create-db": "create_db",
    "--ds": "ds",
    "--dc": "dc",
    "--nomigrations": "nomigrations",
    "--no-migrations": "nomigrations",
    "--migrations": "nomigrations",
    "--liveserver": "liveserver",
    "--fail-on-template-vars": "itv",
}
_INI_SPECS: Dict[str, Tuple[str, Any]] = {
    SETTINGS_MODULE_ENV: ("string", ""),
    CONFIGURATION_ENV: ("string", ""),
    "django_find_project": ("bool", True),
    "django_debug_mode": ("string", "False"),
    INVALID_TEMPLATE_VARS_ENV: ("bool", False),
}

_MARKERS = (
    "django_db(transaction=False, reset_sequences=False, databases=None, "
    "serialized_rollback=False): Mark the test as using the Django test database.  "
    "The *transaction* argument allows you to use real transactions in the test like "
    "Django's TransactionTestCase.  The *reset_sequences* argument resets database "
    "sequences before the test.  The *databases* argument sets which database aliases "
    "the test uses (by default, only 'default'). Use '__all__' for all databases.  "
    "The *serialized_rollback* argument enables rollback emulation for the test.",
    "urls(modstr): Use a different URLconf for this test, similar to the `urls` attribute "
    "of Django's `TestCase` objects.  *modstr* is a string specifying the module of a URL "
    'config, e.g. "my_app.test_urls".',
    "django_isolate_apps(*app_labels): isolate Django's app registry for this test.",
    "ignore_template_errors(): ignore errors from invalid template variables (if "
    "--fail-on-template-vars is used).",
)

PROJECT_FOUND = (
    "pytest-django found a Django project in %s "
    "(it contains manage.py) and added it to the Python path.\n"
    'If this is wrong, add "django_find_project = false" to '
    "pytest.ini and explicitly manage your Python path."
)
PROJECT_NOT_FOUND = (
    "pytest-django could not find a Django project "
    "(no manage.py file could be found). You must "
    "explicitly add your Django project to the Python path "
    "to have it picked up."
)
PROJECT_SCAN_DISABLED = (
    "pytest-django did not search for Django "
    "projects since it is disabled in the configuration "
    '("django_find_project = false")'
)


def django_settings_is_configured() -> bool:
    """Whether Django settings are configured (`DJANGO_SETTINGS_MODULE` or `settings.configure()`)."""
    if os.environ.get(SETTINGS_MODULE_ENV):
        return True
    django_conf: Any = sys.modules.get("django.conf")
    return bool(django_conf is not None and django_conf.settings.configured)


def skip_if_no_django() -> None:
    """Skip the current test when no Django settings are available."""
    if not django_settings_is_configured():
        import pytest

        pytest.skip("no Django settings")


def get_django_version() -> Tuple[Any, ...]:
    import django

    return tuple(django.VERSION)


def is_django_unittest(request_or_item: Any) -> bool:
    """Whether the request's / item's class is a Django `SimpleTestCase` subclass."""
    cls = getattr(request_or_item, "cls", None)
    return _is_django_test_class(cls)


def _is_django_test_class(cls: Optional[type]) -> bool:
    if cls is None or "django.test" not in sys.modules:
        return False
    from django.test import SimpleTestCase

    return isinstance(cls, type) and issubclass(cls, SimpleTestCase)


def plugin_is_active(opts: Dict[str, Any], ini_values: Dict[str, Any], autoload_disabled: bool) -> bool:
    """pytest-django runs when installed (autoload), loaded with `-p`, or configured via its flags / ini keys."""
    import importlib.util

    if opts.get("disabled"):
        return False
    if opts.get("explicitly_enabled") or opts.get("ds") or opts.get("dc"):
        return True
    if any(opts.get(k) for k in ("reuse_db", "create_db", "nomigrations", "liveserver", "fail_on_template_vars")):
        return True
    for key in (SETTINGS_MODULE_ENV, CONFIGURATION_ENV):
        val = ini_values.get(key)
        if val not in (None, "", []):
            return True
    if autoload_disabled:
        return False
    try:
        return importlib.util.find_spec("pytest_django") is not None
    except (ImportError, ValueError):
        return False


# ---------------------------------------------------------------------------------------------
# Database access blocking
# ---------------------------------------------------------------------------------------------


class _DatabaseBlockerContextManager:
    def __init__(self, db_blocker: "DjangoDbBlocker") -> None:
        self._db_blocker = db_blocker

    def __enter__(self) -> None:
        pass

    def __exit__(self, exc_type: Any, exc_value: Any, traceback: Any) -> None:
        self._db_blocker.restore()


class DjangoDbBlocker:
    """Manager for `django.db.backends.base.base.BaseDatabaseWrapper`; returned by `django_db_blocker`."""

    def __init__(self, *, _ispytest: bool = False) -> None:
        if not _ispytest:
            raise TypeError(
                "The DjangoDbBlocker constructor is private. "
                "use the django_db_blocker fixture instead."
            )
        self._history: List[Any] = []
        self._real_ensure_connection: Any = None
        self._on_external_unblock: Optional[Callable[[], None]] = None

    @property
    def _dj_db_wrapper(self) -> Any:
        from django.db.backends.base.base import BaseDatabaseWrapper

        # Save a reference to the real implementation the first time.
        if self._real_ensure_connection is None:
            self._real_ensure_connection = BaseDatabaseWrapper.ensure_connection
        return BaseDatabaseWrapper

    def _save_active_wrapper(self) -> None:
        self._history.append(self._dj_db_wrapper.ensure_connection)

    def _blocking_wrapper(*args: Any, **kwargs: Any) -> Any:
        __tracebackhide__ = True
        raise RuntimeError(
            "Database access not allowed, "
            'use the "django_db" mark, or the '
            '"db" or "transactional_db" fixtures to enable it.'
        )

    def unblock(self) -> _DatabaseBlockerContextManager:
        """Enable access to the Django database."""
        self._save_active_wrapper()
        self._dj_db_wrapper.ensure_connection = self._real_ensure_connection
        if self._on_external_unblock is not None:
            self._on_external_unblock()
        return _DatabaseBlockerContextManager(self)

    def _unblock_internal(self) -> _DatabaseBlockerContextManager:
        """Enable DB access for internal TestCase/django_db lifecycle without draining pooled txs."""
        self._save_active_wrapper()
        self._dj_db_wrapper.ensure_connection = self._real_ensure_connection
        return _DatabaseBlockerContextManager(self)

    def block(self) -> _DatabaseBlockerContextManager:
        """Disable access to the Django database."""
        self._save_active_wrapper()
        self._dj_db_wrapper.ensure_connection = self._blocking_wrapper
        return _DatabaseBlockerContextManager(self)

    def restore(self) -> None:
        """Undo a previous call to `block()` or `unblock()`."""
        self._dj_db_wrapper.ensure_connection = self._history.pop()

    @property
    def is_active(self) -> bool:
        """Whether a `block()` or `unblock()` is currently active."""
        return bool(self._history)


# ---------------------------------------------------------------------------------------------
# Fixture value types
# ---------------------------------------------------------------------------------------------


class Settings:
    """The type of the `settings` fixture: set / delete Django settings for one test."""

    def __init__(self, *, _is_pytest_django: bool = False) -> None:
        assert _is_pytest_django, "Settings should only be instantiated from the `settings` fixture"
        object.__setattr__(self, "_to_restore", [])

    def __delattr__(self, attr: str) -> None:
        from django.conf import settings
        from django.test import override_settings

        override = override_settings()
        override.enable()
        delattr(settings, attr)
        self._to_restore.append(override)

    def __setattr__(self, attr: str, value: Any) -> None:
        from django.test import override_settings

        override = override_settings(**{attr: value})
        override.enable()
        self._to_restore.append(override)

    def __getattr__(self, attr: str) -> Any:
        from django.conf import settings

        return getattr(settings, attr)

    def _finalize(self) -> None:
        for override in reversed(self._to_restore):
            override.disable()
        del self._to_restore[:]


SettingsWrapper = Settings


class DjangoAssertNumQueries:
    """The type of the `django_assert_num_queries` / `django_assert_max_num_queries` fixtures."""

    def __call__(self, num: int, connection: Any = None, info: Optional[str] = None, *, using: Optional[str] = None) -> Any:
        raise NotImplementedError


class DjangoCaptureOnCommitCallbacks:
    """The type of the `django_capture_on_commit_callbacks` fixture."""

    def __call__(self, *, using: str = "default", execute: bool = False) -> Any:
        raise NotImplementedError


class LiveServer:
    """The object returned by the `live_server` fixture."""

    def __init__(self, addr: str, *, start: bool = True) -> None:
        from django.conf import settings
        from django.db import connections
        from django.test.testcases import LiveServerThread
        from django.test.utils import modify_settings

        liveserver_kwargs: Dict[str, Any] = {}
        connections_override = {}
        for conn in connections.all():
            # In-memory sqlite connections are shared with the server thread.
            if conn.vendor == "sqlite" and conn.is_in_memory_db():
                connections_override[conn.alias] = conn
        liveserver_kwargs["connections_override"] = connections_override
        if "django.contrib.staticfiles" in settings.INSTALLED_APPS:
            from django.contrib.staticfiles.handlers import StaticFilesHandler

            liveserver_kwargs["static_handler"] = StaticFilesHandler
        else:
            from django.test.testcases import _StaticFilesHandler

            liveserver_kwargs["static_handler"] = _StaticFilesHandler
        try:
            host, port = addr.split(":")
        except ValueError:
            host = addr
        else:
            liveserver_kwargs["port"] = int(port)
        self.thread = LiveServerThread(host, **liveserver_kwargs)
        self._live_server_modified_settings = modify_settings(ALLOWED_HOSTS={"append": host})
        self.thread.daemon = True
        if start:
            self.start()

    def start(self) -> None:
        """Start the server."""
        for conn in self.thread.connections_override.values():
            conn.inc_thread_sharing()
        self.thread.start()
        self.thread.is_ready.wait()
        if self.thread.error:
            error = self.thread.error
            self.stop()
            raise error

    def stop(self) -> None:
        """Stop the server."""
        self.thread.terminate()
        for conn in self.thread.connections_override.values():
            conn.dec_thread_sharing()

    @property
    def url(self) -> str:
        return f"http://{self.thread.host}:{self.thread.port}"

    def __str__(self) -> str:
        return self.url

    def __add__(self, other: str) -> str:
        return f"{self}{other}"

    def __repr__(self) -> str:
        return f"<LiveServer listening at {self.url}>"


# ---------------------------------------------------------------------------------------------
# Marker validation
# ---------------------------------------------------------------------------------------------


def _django_db_signature(
    transaction: bool = False,
    reset_sequences: bool = False,
    databases: Any = None,
    serialized_rollback: bool = False,
    available_apps: Any = None,
) -> Tuple[bool, bool, Any, bool, Any]:
    return transaction, reset_sequences, databases, serialized_rollback, available_apps


def validate_django_db(marker: Any) -> Tuple[bool, bool, Any, bool, Any]:
    """`(transaction, reset_sequences, databases, serialized_rollback, available_apps)` of a `django_db` mark."""
    return _django_db_signature(*marker.args, **marker.kwargs)


def validate_urls(marker: Any) -> Any:
    def apifun(urls: Any) -> Any:
        return urls

    return apifun(*marker.args, **marker.kwargs)


def validate_django_isolate_apps(marker: Any) -> Tuple[str, ...]:
    def apifun(*app_labels: str) -> Tuple[str, ...]:
        if not app_labels:
            raise ValueError("@pytest.mark.django_isolate_apps requires at least one app label")
        return app_labels

    return apifun(*marker.args, **marker.kwargs)


# ---------------------------------------------------------------------------------------------
# The plugin
# ---------------------------------------------------------------------------------------------


def _tryfirst(fn: Callable[..., Any]) -> Callable[..., Any]:
    fn._kyto_hookimpl = {"tryfirst": True}  # type: ignore[attr-defined]
    return fn


class _DbState:
    """Test databases created by the built-in `django_db_setup` (extended lazily per test)."""

    def __init__(
        self,
        verbosity: int,
        setup_kwargs: Dict[str, Any],
        *,
        fast_db: bool = False,
        force_rebuild: bool = False,
        has_custom_setup: bool = False,
    ) -> None:
        self.verbosity = verbosity
        self.setup_kwargs = setup_kwargs
        self.fast_db = fast_db
        self.force_rebuild = force_rebuild
        self.has_custom_setup = has_custom_setup
        self.aliases: Set[str] = set()
        self.serialized: Set[str] = set()
        self.configs: List[Any] = []
        self.fast_entries: List[Any] = []
        self.ddl_dirty_aliases: Set[str] = set()


class DjangoPlugin:
    """Runtime state and hook implementations; registered on kyto's hook manager as a builtin."""

    def __init__(self, runner: Any, opts: Dict[str, Any]) -> None:
        self.runner = runner
        self.opts = dict(opts or {})
        self.fast_db = bool(self.opts.get("fast_db"))
        self.fast_pg = bool(self.opts.get("fast_pg"))
        self.fast_pg_socket_dir = str(self.opts.get("fast_pg_socket_dir") or "")
        self.blocker = DjangoDbBlocker(_ispytest=True)
        self.blocker._on_external_unblock = self._drain_idle_tx_pool
        self.report_header: List[str] = []
        self.db_state: Optional[_DbState] = None
        self._base_db_names: Dict[str, str] = {}
        self._tx_pool_installed: bool = False
        self._django_configured: bool = False
        self._sites_installed: Optional[bool] = None
        self._site_model: Any = None
        self._mail_mod: Any = None

    def _drain_idle_tx_pool(self) -> None:
        if self._tx_pool_installed:
            from kyto_worker.django_tx_pool import get_tx_pool

            get_tx_pool().drain_idle()

    def _drain_all_tx_pool(self) -> None:
        if self._tx_pool_installed:
            from kyto_worker.django_tx_pool import get_tx_pool

            get_tx_pool().drain_all()

    def _ensure_tx_pool_installed(self) -> None:
        if not self._tx_pool_installed:
            from kyto_worker.django_tx_pool import install_django_tx_pool

            install_django_tx_pool(self)
            self._tx_pool_installed = True

    def _refresh_sites_cache(self) -> None:
        from django.conf import settings as dj_settings

        installed = "django.contrib.sites" in dj_settings.INSTALLED_APPS
        self._sites_installed = installed
        if installed:
            from django.contrib.sites.models import Site

            self._site_model = Site
        else:
            self._site_model = None

    def _clear_site_cache_fast(self) -> None:
        if self._sites_installed is None:
            self._refresh_sites_cache()
        if self._sites_installed:
            self._site_model.objects.clear_cache()

    def _clear_mailbox_fast(self) -> None:
        mail = self._mail_mod
        if mail is None:
            from django.core import mail as dj_mail

            self._mail_mod = dj_mail
            mail = dj_mail
        outbox = getattr(mail, "outbox", None)
        if outbox:
            outbox.clear()

    def _snapshot_base_db_names(self) -> None:
        if self._base_db_names:
            return
        from django.conf import settings as dj_settings

        for alias, db_settings in dj_settings.DATABASES.items():
            test_name = (db_settings.get("TEST") or {}).get("NAME")
            name = test_name or db_settings.get("NAME") or ""
            self._base_db_names[alias] = str(name)

    def base_db_name(self, alias: str, conn: Any) -> str:
        if alias in self._base_db_names:
            return self._base_db_names[alias]
        sd = conn.settings_dict
        test_name = (sd.get("TEST") or {}).get("NAME")
        return str(test_name or sd.get("NAME") or "")

    # ---- Startup (pytest-django's `pytest_load_initial_conftests` + `pytest_configure`) ----

    def seed_config(self, config: _KytoConfigObj) -> None:
        """Expose pytest-django's options, ini keys and markers on `config`."""
        parser = self.runner.parser
        for name, spec in _INI_SPECS.items():
            parser._ini_specs.setdefault(name, spec)
        opt = config.option
        values = {
            "reuse_db": bool(self.opts.get("reuse_db")),
            "create_db": bool(self.opts.get("create_db")),
            "ds": self.opts.get("ds"),
            "dc": self.opts.get("dc"),
            "nomigrations": bool(self.opts.get("nomigrations")),
            "liveserver": self.opts.get("liveserver"),
            "itv": bool(self.opts.get("fail_on_template_vars")),
        }
        for dest, val in values.items():
            if not hasattr(opt, dest):
                setattr(opt, dest, val)
        if not hasattr(opt, "verbose"):
            opt.verbose = _verbosity_from_args(config.invocation_params.args)
        for flag, dest in _OPTION_FLAGS.items():
            parser._opt_to_dest.setdefault(flag, dest)
        for dest in _OPTION_DEFAULTS:
            parser._opt_to_dest.setdefault(dest, dest)
        if not getattr(self, "_markers_added", False):
            for line in _MARKERS:
                config.addinivalue_line("markers", line)
            self._markers_added = True
        config.pluginmanager._plugins.setdefault("django", self)

    def initialize(self, config: _KytoConfigObj, args: Sequence[str]) -> None:
        """Find the project, set `DJANGO_SETTINGS_MODULE` / `DJANGO_CONFIGURATION`, and set up Django."""
        self.report_header = []
        if _ini_bool(config.getini("django_find_project"), "django_find_project"):
            scan_outcome = _add_django_project_to_path(list(args))
        else:
            scan_outcome = PROJECT_SCAN_DISABLED

        if (
            self.opts.get("fail_on_template_vars")
            or _ini_bool(os.environ.get(INVALID_TEMPLATE_VARS_ENV), INVALID_TEMPLATE_VARS_ENV)
            or _ini_bool(config.getini(INVALID_TEMPLATE_VARS_ENV), INVALID_TEMPLATE_VARS_ENV)
        ):
            os.environ[INVALID_TEMPLATE_VARS_ENV] = "true"

        def _with_source(option: Optional[str], envname: str) -> Tuple[Optional[str], Optional[str]]:
            if option:
                return option, "option"
            if envname in os.environ:
                return os.environ[envname], "env"
            cfgval = config.getini(envname)
            if cfgval:
                return str(cfgval), "ini"
            return None, None

        ds, ds_source = _with_source(self.opts.get("ds"), SETTINGS_MODULE_ENV)
        dc, dc_source = _with_source(self.opts.get("dc"), CONFIGURATION_ENV)
        if ds:
            self.report_header.append(f"settings: {ds} (from {ds_source})")
            os.environ[SETTINGS_MODULE_ENV] = ds
            if dc:
                self.report_header.append(f"configuration: {dc} (from {dc_source})")
                os.environ[CONFIGURATION_ENV] = dc
                import configurations.importer  # type: ignore[import-not-found]

                configurations.importer.install()
            from django.conf import settings as dj_settings

            with _handle_import_error(scan_outcome):
                dj_settings.DATABASES  # noqa: B018 - force-load the settings module
            if self.fast_db or self.fast_pg_socket_dir:
                from kyto_worker.django_fast_pg import apply_fast_pg_database_settings

                apply_fast_pg_database_settings(self.opts, after_setup=False)
        self.setup_django()

    def setup_django(self) -> None:
        """Populate the app registry and block DB access (no-op until settings are configured)."""
        if "django" not in sys.modules:
            return
        import django.conf

        if not django.conf.settings.configured:
            return
        if self.fast_db or self.fast_pg_socket_dir:
            from kyto_worker.django_fast_pg import apply_fast_pg_database_settings

            apply_fast_pg_database_settings(self.opts, after_setup=False)
        import django.apps

        if not django.apps.apps.ready:
            django.setup()
        self._django_configured = True
        if self.fast_db or self.fast_pg_socket_dir:
            from kyto_worker.django_fast_pg import apply_fast_pg_database_settings

            apply_fast_pg_database_settings(self.opts, after_setup=True)
        self._refresh_sites_cache()
        self._ensure_tx_pool_installed()
        if not getattr(self, "_blocked", False):
            self.blocker.block()
            self._blocked = True
        if self.fast_db:
            from kyto_worker.django_dirty_flush import install_dirty_table_flush
            from kyto_worker.django_fast_pg import install_unlogged_tables_patch

            install_dirty_table_flush(self)
            install_unlogged_tables_patch()

    def pytest_unconfigure(self, config: Any) -> None:
        if getattr(self, "_blocked", False):
            while self.blocker.is_active:
                self.blocker.restore()
            self._blocked = False
        if self._tx_pool_installed:
            from kyto_worker.django_tx_pool import uninstall_django_tx_pool

            uninstall_django_tx_pool()
            self._tx_pool_installed = False
        if self.fast_db:
            from kyto_worker.django_dirty_flush import uninstall_dirty_table_flush
            from kyto_worker.django_fast_pg import uninstall_unlogged_tables_patch

            uninstall_dirty_table_flush()
            uninstall_unlogged_tables_patch()
        self._django_configured = False
        self._sites_installed = None
        self._site_model = None
        self._mail_mod = None

    # ---- Hooks ----

    def pytest_report_header(self, config: Any) -> Optional[List[str]]:
        header = list(self.report_header)
        if "django" in sys.modules:
            import django

            header.insert(0, f"version: {django.get_version()}")
        if self.fast_db and header:
            sh = self.opts.get("schema_hash")
            header.append(f"fast-db: {sh[:8]}" if sh else "fast-db: on")
        if self.fast_pg_socket_dir and header:
            header.append("fast-pg: unix")
        if header:
            return ["django: " + ", ".join(header)]
        return None

    @_tryfirst
    def pytest_collection_modifyitems(self, items: List[Any]) -> None:
        if not django_settings_is_configured():
            return
        _apply_django_test_tags(items)
        from django.test import TestCase, TransactionTestCase

        # Reorder like Django's runner: TestCase / `db` tests, then transactional ones, then the rest.
        def order(test: Any) -> int:
            test_cls = getattr(test, "cls", None)
            if test_cls and issubclass(test_cls, TransactionTestCase):
                uses_db = True
                transactional = not issubclass(test_cls, TestCase)
            else:
                marker_db = test.get_closest_marker("django_db")
                if marker_db:
                    transaction, reset_sequences, _, _, _ = validate_django_db(marker_db)
                    uses_db = True
                    transactional = transaction or reset_sequences
                else:
                    uses_db = False
                    transactional = False
                fixtures = getattr(test, "fixturenames", [])
                transactional = transactional or ("transactional_db" in fixtures or "live_server" in fixtures)
                uses_db = uses_db or "db" in fixtures
            if transactional:
                return 1
            if uses_db:
                return 0
            return 2

        items.sort(key=order)

    # ---- Django unittest classes (pytest-django's `_django_setup_unittest`) ----

    def setup_unittest_class(self, node: _TestNode) -> None:
        """Before `setUpClass`: create the test DBs and unblock DB access for the class's lifetime."""
        cls = node.cls
        if cls is None or not django_settings_is_configured() or not _is_django_test_class(cls):
            return
        cls_key = (node.abs_path, cls.__name__)
        runner = self.runner
        if runner._has_active_entry("class", cls_key, "__django_unittest__"):
            return
        entry = _ActiveFixtureEntry("__django_unittest__", "_django_setup_unittest", "class", cls_key, None, True)
        if cls.databases:
            runner.resolve_fixture("django_db_setup", node, requesting_scope="class")
            self.ensure_databases(node)
            self._ensure_tx_pool_installed()
            from django.test import TestCase

            if not issubclass(cls, TestCase):
                self._drain_all_tx_pool()
            self.blocker._unblock_internal()
            entry.finalizers.append(self.blocker.restore)
        # Added before `setUpClass`'s own entry, so it is torn down after `tearDownClass`.
        runner.scope_entries["class"].setdefault(cls_key, []).append(entry)

    # ---- Test databases ----

    def known_nodes(self, node: Optional[_TestNode]) -> List[Any]:
        """Every test this worker has collected so far (pytest-django reads `session.items`)."""
        runner = self.runner
        seen: Set[int] = set()
        out: List[Any] = []

        def add(items: Iterable[Any]) -> None:
            for it in items:
                if id(it) not in seen:
                    seen.add(id(it))
                    out.append(it)

        if runner.session is not None:
            add(runner.session.items or [])
        if runner._session_nodes_cache:
            add(runner._session_nodes_cache.values())
        for mod_map in runner._collected_modules_cache.values():
            add(mod_map.values())
        if node is not None:
            add([node])
        return out

    def ensure_databases(self, node: _TestNode) -> None:
        """Create test DBs (or serialize them) that `node` needs but session setup did not cover."""
        state = self.db_state
        if state is None:
            return
        needed, serialize = _get_databases_for_test(node)
        needed = set(needed)
        missing = needed - state.aliases
        to_serialize = (needed - state.serialized) if serialize else set()
        if not missing and not to_serialize:
            return
        if state.fast_db:
            from kyto_worker.django_fast_db import prepare_fast_db_aliases

            with self.blocker.unblock():
                prepare_fast_db_aliases(
                    self,
                    state,
                    needed,
                    to_serialize,
                    verbosity=state.verbosity,
                    force_rebuild=state.force_rebuild,
                    has_custom_setup=state.has_custom_setup,
                )
            return
        from django.db import connections

        with self.blocker.unblock():
            # Not `setup_databases()`: its dependency check needs `default` in the same call.
            for alias in sorted(missing):
                conn = connections[alias]
                mirror = conn.settings_dict.get("TEST", {}).get("MIRROR")
                if mirror:
                    conn.creation.set_as_test_mirror(connections[mirror].settings_dict)
                else:
                    old_name = conn.settings_dict["NAME"]
                    conn.creation.create_test_db(
                        verbosity=state.verbosity,
                        autoclobber=True,
                        keepdb=bool(state.setup_kwargs.get("keepdb")),
                    )
                    state.configs.append((conn, old_name, True))
                state.aliases.add(alias)
            for alias in sorted(to_serialize - state.serialized):
                conn = connections[alias]
                conn._test_serialized_contents = conn.creation.serialize_db_to_string()
                state.serialized.add(alias)

    # ---- Fixtures ----

    def make_fixtures(self) -> Dict[str, _FixtureDef]:
        plugin = self

        # Session-scoped setup

        def django_test_environment(request: _FixtureRequest):
            """Setup Django's test environment for the testing session."""
            if django_settings_is_configured():
                from django.test.utils import setup_test_environment, teardown_test_environment

                debug_ini = request.config.getini("django_debug_mode")
                if debug_ini == "keep":
                    debug = None
                else:
                    debug = _ini_bool(debug_ini, "django_debug_mode", False)
                setup_test_environment(debug=debug)
                yield
                teardown_test_environment()
            else:
                yield

        def django_db_blocker():
            """Block or unblock database access (`with django_db_blocker.unblock(): ...`)."""
            if not django_settings_is_configured():
                return None
            return plugin.blocker

        def django_db_modify_db_settings_tox_suffix():
            skip_if_no_django()
            plugin._snapshot_base_db_names()
            tox_environment = os.getenv("TOX_PARALLEL_ENV")
            if tox_environment:
                _set_suffix_to_test_databases(suffix=tox_environment)

        def django_db_modify_db_settings_xdist_suffix(request: _FixtureRequest):
            skip_if_no_django()
            plugin._snapshot_base_db_names()
            xdist_suffix = (getattr(request.config, "workerinput", None) or {}).get("workerid")
            if xdist_suffix:
                _set_suffix_to_test_databases(suffix=xdist_suffix)

        def django_db_modify_db_settings_parallel_suffix(
            django_db_modify_db_settings_tox_suffix, django_db_modify_db_settings_xdist_suffix
        ):
            skip_if_no_django()

        def django_db_modify_db_settings(django_db_modify_db_settings_parallel_suffix):
            """Modify db settings just before the databases are configured."""
            skip_if_no_django()

        def django_db_use_migrations(request: _FixtureRequest):
            """Return whether to use migrations to create the test databases."""
            return not request.config.getoption("nomigrations")

        def django_db_keepdb(request: _FixtureRequest):
            """Return whether to re-use an existing database and to keep it after the test run."""
            return bool(request.config.getoption("reuse_db"))

        def django_db_createdb(request: _FixtureRequest):
            """Return whether the database is to be re-created before running any tests."""
            return bool(request.config.getoption("create_db"))

        def django_db_setup(
            request: _FixtureRequest,
            django_test_environment,
            django_db_blocker,
            django_db_use_migrations,
            django_db_keepdb,
            django_db_createdb,
            django_db_modify_db_settings,
        ):
            """Top level fixture to ensure test databases are available."""
            from django.test.utils import setup_databases, teardown_databases

            setup_kwargs: Dict[str, Any] = {}
            if not django_db_use_migrations:
                _disable_migrations()
            if django_db_keepdb and not django_db_createdb:
                setup_kwargs["keepdb"] = True
            verbosity = int(getattr(request.config.option, "verbose", 0) or 0)
            if plugin.fast_db or plugin.fast_pg_socket_dir:
                from kyto_worker.django_fast_pg import apply_fast_pg_database_settings

                apply_fast_pg_database_settings(plugin.opts, after_setup=True)
            aliases, serialized_aliases = _get_databases_for_setup(plugin.known_nodes(request.node))
            if plugin.fast_db:
                from kyto_worker.django_dirty_flush import (
                    install_dirty_table_flush,
                    invalidate_metadata_cache,
                )
                from kyto_worker.django_fast_db import prepare_fast_db_aliases, teardown_fast_dbs
                from kyto_worker.django_fast_pg import install_unlogged_tables_patch

                install_dirty_table_flush(plugin)
                install_unlogged_tables_patch()
                plugin._snapshot_base_db_names()
                setup_kwargs["nomigrations"] = not django_db_use_migrations
                has_custom_setup = (
                    len(plugin.runner._current_fixture_map.get("django_db_setup", ())) > 1
                )
                state = _DbState(
                    verbosity,
                    setup_kwargs,
                    fast_db=True,
                    force_rebuild=bool(django_db_createdb),
                    has_custom_setup=has_custom_setup,
                )
                with django_db_blocker.unblock():
                    prepare_fast_db_aliases(
                        plugin,
                        state,
                        aliases,
                        serialized_aliases,
                        verbosity=verbosity,
                        force_rebuild=state.force_rebuild,
                        has_custom_setup=has_custom_setup,
                    )
                plugin.db_state = state
                yield
                plugin._drain_all_tx_pool()
                plugin.db_state = None
                invalidate_metadata_cache()
                with django_db_blocker.unblock():
                    try:
                        teardown_fast_dbs(state)
                    except Exception as exc:  # noqa: BLE001
                        warnings.warn(
                            _pytest_warning(
                                f"Error when trying to teardown fast test databases: {exc!r}"
                            ),
                            stacklevel=1,
                        )
                    if state.configs and not django_db_keepdb:
                        try:
                            teardown_databases(state.configs, verbosity=verbosity)
                        except Exception as exc:  # noqa: BLE001
                            warnings.warn(
                                _pytest_warning(
                                    f"Error when trying to teardown test databases: {exc!r}"
                                ),
                                stacklevel=1,
                            )
                return

            state = _DbState(verbosity, setup_kwargs)
            with django_db_blocker.unblock():
                state.configs.extend(
                    setup_databases(
                        verbosity=verbosity,
                        interactive=False,
                        aliases=aliases,
                        serialized_aliases=serialized_aliases,
                        **setup_kwargs,
                    )
                )
            state.aliases |= set(aliases)
            state.serialized |= set(serialized_aliases)
            plugin.db_state = state
            yield
            plugin._drain_all_tx_pool()
            plugin.db_state = None
            if not django_db_keepdb:
                with django_db_blocker.unblock():
                    try:
                        teardown_databases(state.configs, verbosity=verbosity)
                    except Exception as exc:  # noqa: BLE001
                        warnings.warn(
                            _pytest_warning(f"Error when trying to teardown test databases: {exc!r}"),
                            stacklevel=1,
                        )

        # Function-scoped database access

        def _django_db_helper(request: _FixtureRequest, django_db_setup, django_db_blocker):
            if is_django_unittest(request):
                yield
                return
            marker = request.node.get_closest_marker("django_db")
            if marker:
                transactional, reset_sequences, databases, serialized_rollback, available_apps = validate_django_db(marker)
            else:
                transactional, reset_sequences, databases, serialized_rollback, available_apps = (
                    False, False, None, False, None,
                )
            fixturenames = request.fixturenames
            transactional = (
                transactional
                or reset_sequences
                or ("transactional_db" in fixturenames or "live_server" in fixturenames)
            )
            reset_sequences = reset_sequences or ("django_db_reset_sequences" in fixturenames)
            serialized_rollback = serialized_rollback or ("django_db_serialized_rollback" in fixturenames)

            plugin.ensure_databases(request.node)
            plugin._ensure_tx_pool_installed()
            from django.db import connections
            from kyto_worker.django_tx_pool import get_tx_pool

            pool = get_tx_pool()
            if transactional:
                pool.drain_all()
                with django_db_blocker._unblock_internal():
                    entry = pool.get_cached_pytest_test_case(
                        transactional=True,
                        reset_sequences=reset_sequences,
                        serialized_rollback=serialized_rollback,
                        databases=databases,
                        available_apps=available_apps,
                    )
                    with entry.guard_disallowed_databases():
                        test_case = entry.instance
                        test_case._pre_setup()
                        try:
                            yield
                        finally:
                            test_case._post_teardown()
            else:
                with django_db_blocker._unblock_internal():
                    entry = pool.get_cached_pytest_test_case(
                        transactional=False,
                        reset_sequences=reset_sequences,
                        serialized_rollback=serialized_rollback,
                        databases=databases,
                        available_apps=available_apps,
                    )
                    if available_apps is not None or not entry.supports_transactions:
                        if available_apps is not None:
                            pool.drain_all()
                        with entry.guard_disallowed_databases():
                            test_case = entry.instance
                            test_case._pre_setup()
                            try:
                                yield
                            finally:
                                test_case._post_teardown()
                    else:
                        with entry.guard_disallowed_databases():
                            for db_name in entry.non_mirror_names:
                                qlog = connections[db_name].queries_log
                                if qlog:
                                    qlog.clear()
                            atomics = pool.enter_atomics(entry.all_db_names)
                            try:
                                yield
                            finally:
                                pool.rollback_atomics(
                                    entry.all_db_names,
                                    atomics,
                                    check_constraints=True,
                                )

        def db(_django_db_helper):
            """Require a django test database (each test runs in a transaction that is rolled back)."""

        def transactional_db(_django_db_helper):
            """Require a django test database with transaction support (tables are flushed after each test)."""

        def django_db_reset_sequences(_django_db_helper, transactional_db):
            """Require a transactional test database with sequence reset support."""

        def django_db_serialized_rollback(_django_db_helper, db):
            """Require a test database with serialized rollbacks."""

        # Per-test autouse (pytest-django's `_dj_autoclear_mailbox`, `_django_clear_site_cache`,
        # `_django_db_marker`, `_django_isolate_apps`, `_django_set_urlconf`, `_live_server_helper`
        # and `_template_string_if_invalid_marker`, in that order), merged into one fixture.

        def _django_autouse(request: _FixtureRequest):
            if not plugin._django_configured:
                if not django_settings_is_configured():
                    yield
                    return
                plugin._django_configured = True
            node = request.node
            plugin._clear_mailbox_fast()
            plugin._clear_site_cache_fast()
            if node.get_closest_marker("django_db"):
                request.getfixturevalue("_django_db_helper")
            if node.get_closest_marker("django_isolate_apps"):
                request.getfixturevalue("_django_isolate_apps")

            urls_marker = node.get_closest_marker("urls")
            original_urlconf: Any = None
            if urls_marker:
                import django.conf
                from django.urls import clear_url_caches, set_urlconf

                urls = validate_urls(urls_marker)
                original_urlconf = django.conf.settings.ROOT_URLCONF
                django.conf.settings.ROOT_URLCONF = urls
                clear_url_caches()
                set_urlconf(None)

            live_server = None
            if "live_server" in request.fixturenames:
                request.getfixturevalue("transactional_db")
                live_server = request.getfixturevalue("live_server")
                live_server._live_server_modified_settings.enable()

            if os.environ.get(INVALID_TEMPLATE_VARS_ENV, "false") == "true" and node.keywords.get(
                "ignore_template_errors", None
            ):
                from django.conf import settings as dj_settings

                if dj_settings.TEMPLATES:
                    mp = request.getfixturevalue("monkeypatch")
                    mp.setattr(dj_settings.TEMPLATES[0]["OPTIONS"]["string_if_invalid"], "fail", False)
            try:
                yield
            finally:
                if live_server is not None:
                    live_server._live_server_modified_settings.disable()
                if urls_marker:
                    import django.conf
                    from django.urls import clear_url_caches, set_urlconf

                    django.conf.settings.ROOT_URLCONF = original_urlconf
                    clear_url_caches()
                    set_urlconf(None)

        def _django_isolate_apps(request: _FixtureRequest):
            marker = request.node.get_closest_marker("django_isolate_apps")
            if not marker:
                yield None
                return
            skip_if_no_django()
            from django.test.utils import isolate_apps

            with isolate_apps(*validate_django_isolate_apps(marker)) as apps:
                yield apps

        def django_isolated_apps(_django_isolate_apps):
            """The isolated Apps registry for tests marked with `@pytest.mark.django_isolate_apps(...)`."""
            if _django_isolate_apps is None:
                import pytest

                raise pytest.UsageError(
                    "The django_isolated_apps fixture requires @pytest.mark.django_isolate_apps([...])."
                )
            return _django_isolate_apps

        def _fail_for_invalid_template_variable():
            """With `--fail-on-template-vars`, fail tests that render an undefined template variable."""
            mp = _KytoMonkeyPatch()
            try:
                if os.environ.get(INVALID_TEMPLATE_VARS_ENV, "false") == "true" and django_settings_is_configured():
                    from django.conf import settings as dj_settings

                    if dj_settings.TEMPLATES:
                        opts = dj_settings.TEMPLATES[0]["OPTIONS"]
                        mp.setitem(
                            opts,
                            "string_if_invalid",
                            _InvalidVarException(origin_value=opts.get("string_if_invalid", "")),
                        )
                yield
            finally:
                mp.undo()

        # Mail

        def _dj_autoclear_mailbox():
            plugin._clear_mailbox_fast()

        def django_mail_dnsname():
            """Return server dns name for using in email messages."""
            return "fake-tests.example.com"

        def django_mail_patch_dns(monkeypatch, django_mail_dnsname):
            """Patch the server dns name used in email messages."""
            from django.core import mail

            monkeypatch.setattr(mail.message, "DNS_NAME", django_mail_dnsname)

        def mailoutbox(django_mail_patch_dns, _dj_autoclear_mailbox):
            """A clean email outbox to which Django-generated emails are sent."""
            skip_if_no_django()
            from django.core import mail

            if hasattr(mail, "outbox"):
                return mail.outbox
            return []

        # Clients, users, settings

        def client():
            """A Django test client instance."""
            skip_if_no_django()
            from django.test import Client

            return Client()

        def async_client():
            """A Django test async client instance."""
            skip_if_no_django()
            from django.test import AsyncClient

            return AsyncClient()

        def django_user_model(db):
            """The class of Django's user model."""
            from django.contrib.auth import get_user_model

            return get_user_model()

        def django_username_field(django_user_model):
            """The fieldname for the username used with Django's user model."""
            return django_user_model.USERNAME_FIELD

        def admin_user(db, django_user_model, django_username_field):
            """A Django admin user ("admin" / "password"), created if missing."""
            user_model = django_user_model
            username_field = django_username_field
            username = "admin@example.com" if username_field == "email" else "admin"
            try:
                return user_model._default_manager.get_by_natural_key(username)
            except user_model.DoesNotExist:
                user_data: Dict[str, Any] = {}
                if "email" in user_model.REQUIRED_FIELDS:
                    user_data["email"] = "admin@example.com"
                user_data["password"] = "password"
                user_data[username_field] = username
                return user_model._default_manager.create_superuser(**user_data)

        def admin_client(db, admin_user):
            """A Django test client logged in as an admin user."""
            from django.test import Client

            c = Client()
            c.force_login(admin_user)
            return c

        def rf():
            """RequestFactory instance."""
            skip_if_no_django()
            from django.test import RequestFactory

            return RequestFactory()

        def async_rf():
            """AsyncRequestFactory instance."""
            skip_if_no_django()
            from django.test import AsyncRequestFactory

            return AsyncRequestFactory()

        def settings():
            """A Django settings object which restores changes after the testrun."""
            skip_if_no_django()
            wrapper = Settings(_is_pytest_django=True)
            yield wrapper
            wrapper._finalize()

        def live_server(request: _FixtureRequest):
            """Run a live Django server in the background during tests."""
            skip_if_no_django()
            addr = (
                request.config.getoption("liveserver")
                or os.getenv("DJANGO_LIVE_TEST_SERVER_ADDRESS")
                or "localhost"
            )
            server = LiveServer(addr)
            yield server
            server.stop()

        # Query counting / on_commit capture

        def django_assert_num_queries(pytestconfig):
            """Allows to check for an expected number of DB queries."""
            return partial(_assert_num_queries, pytestconfig)

        def django_assert_max_num_queries(pytestconfig):
            """Allows to check for an expected maximum number of DB queries."""
            return partial(_assert_num_queries, pytestconfig, exact=False)

        def django_capture_on_commit_callbacks():
            """Captures transaction.on_commit() callbacks for the given database connection."""
            from django.test import TestCase

            return TestCase.captureOnCommitCallbacks

        session_fixtures = (
            django_db_blocker,
            django_db_modify_db_settings_tox_suffix,
            django_db_modify_db_settings_xdist_suffix,
            django_db_modify_db_settings_parallel_suffix,
            django_db_modify_db_settings,
            django_db_use_migrations,
            django_db_keepdb,
            django_db_createdb,
            django_db_setup,
            live_server,
        )
        function_fixtures = (
            _django_db_helper,
            db,
            transactional_db,
            django_db_reset_sequences,
            django_db_serialized_rollback,
            _django_isolate_apps,
            django_isolated_apps,
            _dj_autoclear_mailbox,
            django_mail_dnsname,
            django_mail_patch_dns,
            mailoutbox,
            client,
            async_client,
            django_user_model,
            django_username_field,
            admin_user,
            admin_client,
            rf,
            async_rf,
            settings,
            django_assert_num_queries,
            django_assert_max_num_queries,
            django_capture_on_commit_callbacks,
        )
        out: Dict[str, _FixtureDef] = {}
        for fn in session_fixtures:
            out[fn.__name__] = _FixtureDef(fn.__name__, fn, scope="session", is_builtin=True)
        for fn in function_fixtures:
            out[fn.__name__] = _FixtureDef(fn.__name__, fn, scope="function", is_builtin=True)
        out["django_test_environment"] = _FixtureDef(
            "django_test_environment", django_test_environment, scope="session", autouse=True, is_builtin=True
        )
        out["_fail_for_invalid_template_variable"] = _FixtureDef(
            "_fail_for_invalid_template_variable",
            _fail_for_invalid_template_variable,
            scope="session",
            autouse=True,
            is_builtin=True,
        )
        out["_django_autouse"] = _FixtureDef(
            "_django_autouse", _django_autouse, scope="function", autouse=True, is_builtin=True
        )
        return out


# ---------------------------------------------------------------------------------------------
# Helpers
# ---------------------------------------------------------------------------------------------


def _ini_bool(x: Any, name: str, default: Optional[bool] = None) -> bool:
    if x is None or x == "":
        return bool(default)
    if isinstance(x, bool):
        return x
    possible_values = {"true": True, "false": False, "1": True, "0": False}
    try:
        return possible_values[str(x).lower()]
    except KeyError:
        possible = ", ".join(possible_values)
        raise ValueError(f"{x} is not a valid value for {name}. It must be one of {possible}.") from None


def _verbosity_from_args(args: Sequence[str]) -> int:
    level = 0
    for tok in args:
        if tok == "--":
            break
        if tok == "--verbose":
            level += 1
        elif tok == "--quiet":
            level -= 1
        elif tok.startswith("-") and not tok.startswith("--") and len(tok) > 1:
            flags = tok[1:]
            if set(flags) <= {"v"}:
                level += len(flags)
            elif set(flags) <= {"q"}:
                level -= len(flags)
    return level


@contextlib.contextmanager
def _handle_import_error(extra_message: str):
    # An invalid DJANGO_SETTINGS_MODULE raises ImportError on Django < 6.2 and
    # ImproperlyConfigured on newer versions; show the project-scan guidance for both.
    from django.core.exceptions import ImproperlyConfigured

    try:
        yield
    except (ImportError, ImproperlyConfigured) as e:
        django_msg = (e.args[0] + "\n\n") if e.args else ""
        raise ImportError(django_msg + extra_message) from None


def _add_django_project_to_path(args: List[str]) -> str:
    def is_django_project(path: pathlib.Path) -> bool:
        try:
            return path.is_dir() and (path / "manage.py").exists()
        except OSError:
            return False

    def arg_to_path(arg: str) -> pathlib.Path:
        return pathlib.Path(arg.split("::", 1)[0])

    path_args = [arg_to_path(str(a)) for a in args if not str(a).startswith("-")]
    cwd = pathlib.Path.cwd()
    if cwd not in path_args:
        path_args.append(cwd)
    for arg in path_args:
        if is_django_project(arg):
            sys.path.insert(0, str(arg.absolute()))
            return PROJECT_FOUND % arg
        for parent in arg.parents:
            if is_django_project(parent):
                sys.path.insert(0, str(parent.absolute()))
                return PROJECT_FOUND % parent
    return PROJECT_NOT_FOUND


def _apply_django_test_tags(items: List[Any]) -> None:
    """Turn Django `@tag(...)` on `SimpleTestCase` classes and methods into marks."""
    from django.test import SimpleTestCase

    import pytest

    for item in items:
        cls = getattr(item, "cls", None)
        if not (isinstance(cls, type) and issubclass(cls, SimpleTestCase)):
            continue
        tags = list(getattr(cls, "tags", ()) or ())
        tags += [t for t in (getattr(item.function, "tags", ()) or ()) if t not in tags]
        for tag in tags:
            if item.get_closest_marker(tag) is None:
                item.add_marker(getattr(pytest.mark, tag))


def _get_databases_for_test(test: Any) -> Tuple[Iterable[str], bool]:
    """The DB aliases a test needs, and whether they must be serialized."""
    from django.db import DEFAULT_DB_ALIAS, connections
    from django.test import TransactionTestCase

    test_cls = getattr(test, "cls", None)
    if test_cls and issubclass(test_cls, TransactionTestCase):
        serialized_rollback = getattr(test_cls, "serialized_rollback", False)
        databases = getattr(test_cls, "databases", None)
    else:
        fixtures = getattr(test, "fixturenames", ())
        marker_db = test.get_closest_marker("django_db")
        if marker_db:
            _, _, databases, serialized_rollback, _ = validate_django_db(marker_db)
        elif "db" in fixtures or "transactional_db" in fixtures or "live_server" in fixtures:
            serialized_rollback = "django_db_serialized_rollback" in fixtures
            databases = None
        else:
            return (), False
    if databases is None:
        return (DEFAULT_DB_ALIAS,), bool(serialized_rollback)
    if databases == "__all__":
        return tuple(connections), bool(serialized_rollback)
    return tuple(databases), bool(serialized_rollback)


def _get_databases_for_setup(items: Sequence[Any]) -> Tuple[Set[str], Set[str]]:
    aliases: Set[str] = set()
    serialized_aliases: Set[str] = set()
    for test in items:
        databases, serialized_rollback = _get_databases_for_test(test)
        aliases.update(databases)
        if serialized_rollback:
            serialized_aliases.update(databases)
    return aliases, serialized_aliases


def _disable_migrations() -> None:
    from django.conf import settings
    from django.core.management.commands import migrate

    class DisableMigrations:
        def __contains__(self, item: str) -> bool:
            return True

        def __getitem__(self, item: str) -> None:
            return None

    settings.MIGRATION_MODULES = DisableMigrations()

    class MigrateSilentCommand(migrate.Command):
        def handle(self, *args: Any, **kwargs: Any) -> Any:
            kwargs["verbosity"] = 0
            return super().handle(*args, **kwargs)

    migrate.Command = MigrateSilentCommand


def _set_suffix_to_test_databases(suffix: str) -> None:
    from django.conf import settings

    for db_settings in settings.DATABASES.values():
        test_name = db_settings.get("TEST", {}).get("NAME")
        if not test_name:
            if db_settings["ENGINE"] == "django.db.backends.sqlite3":
                continue
            test_name = f"test_{db_settings['NAME']}"
        if test_name == ":memory:":
            continue
        db_settings.setdefault("TEST", {})
        db_settings["TEST"]["NAME"] = f"{test_name}_{suffix}"


@contextlib.contextmanager
def _assert_num_queries(
    config: Any,
    num: int,
    exact: bool = True,
    connection: Any = None,
    info: Optional[str] = None,
    *,
    using: Optional[str] = None,
):
    from django.db import connection as default_conn, connections
    from django.test.utils import CaptureQueriesContext

    if connection and using:
        raise ValueError('The "connection" and "using" parameter cannot be used together')
    if connection is not None:
        conn = connection
    elif using is not None:
        conn = connections[using]
    else:
        conn = default_conn
    verbose = int(getattr(config.option, "verbose", 0) or 0) > 0
    with CaptureQueriesContext(conn) as context:
        yield context
        num_performed = len(context)
        failed = num != num_performed if exact else num_performed > num
        if failed:
            msg = f"Expected to perform {num} queries "
            if not exact:
                msg += "or less "
            verb = "was" if num_performed == 1 else "were"
            msg += f"but {num_performed} {verb} done"
            if info:
                msg += f"\n{info}"
            if verbose:
                sqls = (q["sql"] for q in context.captured_queries)
                msg += "\n\nQueries:\n========\n\n" + "\n\n".join(sqls)
            else:
                msg += " (add -v option to show queries)"
            import pytest

            pytest.fail(msg)


class _InvalidVarException:
    """`string_if_invalid` handler that fails the test on an undefined template variable."""

    def __init__(self, *, origin_value: str) -> None:
        self.fail = True
        self.origin_value = origin_value

    def __contains__(self, key: str) -> bool:
        return key == "%s"

    @staticmethod
    def _get_origin() -> Optional[str]:
        stack = inspect.stack()
        for frame_info in stack[2:]:
            if frame_info.function == "render":
                try:
                    origin = frame_info.frame.f_locals["self"].origin
                except (AttributeError, KeyError):
                    origin = None
                if origin is not None:
                    return origin
        from django.template import Template

        frameinfo = reduce(lambda x, y: y if y.function == "render" and "base.py" in y.filename else x, stack)
        template = frameinfo.frame.f_locals["self"]
        if isinstance(template, Template):
            return template.name
        return None

    def __mod__(self, var: str) -> str:
        origin = self._get_origin()
        msg = f"Undefined template variable '{var}' in '{origin}'" if origin else f"Undefined template variable '{var}'"
        if self.fail:
            import pytest

            pytest.fail(msg)
        return self.origin_value


def _pytest_warning(msg: str) -> Warning:
    try:
        import pytest

        return pytest.PytestWarning(msg)
    except Exception:  # noqa: BLE001
        return UserWarning(msg)
