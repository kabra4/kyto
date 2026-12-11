"""Runner mixin: `sys.path` setup, custom option parsing and session init."""

from __future__ import annotations

import importlib.util
import os
import sys
import warnings
from typing import Any, Dict, List, Sequence

from kyto_worker.config import _KytoConfigObj, _Session
from kyto_worker.hooks import _HookManager
from kyto_worker.options import _Parser
from kyto_worker.outcomes import _KytoFallbackRequired, _KytoUsageError, _warning_cls
from kyto_worker.session_helpers import _apply_env_rules, _reseed_random
from kyto_worker.tmp_cache import _UserCache
from kyto_worker import tracebacks
from kyto_worker.tracebacks import _format_traceback


class _RunnerInitMixin:
    def _configure_sys_path(self, pythonpath: Sequence[str]) -> None:
        """Configure `sys.path` honoring `--import-mode=prepend|append|importlib` and `pythonpath`."""
        if self.import_mode == "prepend":
            if self.rootdir not in sys.path:
                sys.path.insert(0, self.rootdir)
        elif self.import_mode == "append":
            if self.rootdir not in sys.path:
                sys.path.append(self.rootdir)
        # In `importlib` mode, do NOT add `rootdir` to `sys.path`!

        # Explicit `pythonpath` ini/toml entries are always prepended (matching pytest's pythonpath plugin).
        for pp in reversed(pythonpath):
            abs_pp = pp if os.path.isabs(pp) else os.path.join(self.rootdir, pp)
            if abs_pp not in sys.path:
                sys.path.insert(0, abs_pp)

    def handle_parse_options(self, cmd: Dict[str, Any]) -> None:
        """Pre-discovery option parsing for custom `pytest_addoption` flags."""
        try:
            self.rootdir = cmd["rootdir"]
            self.import_mode = str(cmd.get("import_mode") or "prepend")
            self._configure_sys_path(cmd.get("pythonpath", []))

            if cmd.get("env_vars"):
                _apply_env_rules(cmd["env_vars"])

            self.user_cache = _UserCache(self.rootdir)
            self.parser = _Parser()
            self.hook_manager = _HookManager()
            self.config_obj = _KytoConfigObj(
                self.rootdir,
                self.user_cache,
                self.parser,
                self.hook_manager,
                ini_values=cmd.get("ini_values"),
                config_file=cmd.get("config_file"),
            )
            self._django_plugin = _make_django_plugin(
                self, cmd, bool(os.environ.get("PYTEST_DISABLE_PLUGIN_AUTOLOAD"))
            )
            if self._django_plugin is not None:
                self._django_plugin.seed_config(self.config_obj)
                self._django_plugin.initialize(self.config_obj, cmd.get("tokens") or [])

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
            self.import_mode = str(cmd.get("import_mode") or "prepend")
            self.capture = bool(cmd.get("capture", True))
            self.timeout_enabled = bool(cmd.get("timeout_enabled", False))
            self.batch_results = bool(cmd.get("batch_results", not self.timeout_enabled))
            self.tb_style = cmd.get("tb_style", "short")
            self.xfail_strict = bool(cmd.get("xfail_strict", False))
            self.worker_id = str(cmd.get("worker_id") or "master")
            os.environ["KYTO_WORKER_ID"] = self.worker_id
            self.xdist_disabled = bool(cmd.get("xdist_disabled", False))
            self.doctest_disabled = bool(cmd.get("doctest_disabled", False))
            self.doctest_modules = (not self.doctest_disabled) and bool(cmd.get("doctest_modules", False))
            self.doctest_glob = [] if self.doctest_disabled else list(cmd.get("doctest_glob") or [])
            self.doctest_report = str(cmd.get("doctest_report") or "udiff")
            self.doctest_ignore_import_errors = (not self.doctest_disabled) and bool(
                cmd.get("doctest_ignore_import_errors", False)
            )
            self.doctest_continue_on_failure = (not self.doctest_disabled) and bool(
                cmd.get("doctest_continue_on_failure", False)
            )
            raw_dt_flags = cmd.get("doctest_optionflags")
            self.doctest_optionflags = list(raw_dt_flags) if raw_dt_flags is not None else ["ELLIPSIS"]
            self.doctest_encoding = str(cmd.get("doctest_encoding") or "utf-8")
            self.override_ini = list(cmd.get("override_ini") or [])
            self.junitxml = cmd.get("junitxml")
            self.junit_prefix = cmd.get("junit_prefix")
            self.junit_family = str(cmd.get("junit_family") or "xunit2")
            self.junitxml_disabled = bool(cmd.get("junitxml_disabled", False))
            self._testsuite_properties = []
            self.is_xdist_worker = bool(cmd.get("is_xdist_worker", False)) and not self.xdist_disabled
            self.emit_logreports = bool(cmd.get("emit_logreports", False))
            self.worker_count = int(cmd.get("worker_count") or 0)
            uid = str(cmd.get("testrun_uid") or "")
            if not uid:
                import uuid

                uid = uuid.uuid4().hex
            self.testrun_uid = uid
            self.dist_mode = "no" if self.xdist_disabled else str(cmd.get("dist_mode") or "no")
            raw_np = cmd.get("numprocesses_opt")
            self.numprocesses_opt = int(raw_np) if raw_np is not None else None
            raw_mp = cmd.get("maxprocesses_opt")
            self.maxprocesses_opt = int(raw_mp) if raw_mp is not None else None
            if self.is_xdist_worker:
                os.environ["PYTEST_XDIST_WORKER"] = self.worker_id
                os.environ["PYTEST_XDIST_WORKER_COUNT"] = str(max(1, self.worker_count))
                os.environ["PYTEST_XDIST_TESTRUNUID"] = self.testrun_uid
            self._fallback_auto = bool(cmd.get("fallback_auto", False))
            self._suppressed_plugins = {
                p.strip().lower().replace("_", "-").replace(".", "-")
                for p in cmd.get("suppressed_plugins", [])
            }

            # Configure `pytest-asyncio` and `anyio` native runtime modes
            self.asyncio_disabled = bool(cmd.get("asyncio_disabled", False))
            self.anyio_disabled = bool(cmd.get("anyio_disabled", False))
            autoload_disabled = bool(os.environ.get("PYTEST_DISABLE_PLUGIN_AUTOLOAD"))
            explicit_asyncio_p = bool(cmd.get("asyncio_explicitly_enabled", False))
            explicit_anyio_p = bool(cmd.get("anyio_explicitly_enabled", False))
            self.pytest_asyncio_installed = (not self.asyncio_disabled) and (
                explicit_asyncio_p
                or (not autoload_disabled and importlib.util.find_spec("pytest_asyncio") is not None)
            )
            self.anyio_installed = (not self.anyio_disabled) and (
                explicit_anyio_p
                or (not autoload_disabled and importlib.util.find_spec("anyio") is not None)
            )
            self.explicit_asyncio_mode = cmd.get("asyncio_mode")
            self.explicit_anyio_mode = cmd.get("anyio_mode")
            self.asyncio_debug = bool(cmd.get("asyncio_debug", False))
            self.asyncio_default_fixture_loop_scope = cmd.get("asyncio_default_fixture_loop_scope")
            self.asyncio_default_test_loop_scope = cmd.get("asyncio_default_test_loop_scope") or "function"
            self.anyio_active_in_suite = bool(cmd.get("anyio_active_in_suite", False))

            if self.anyio_disabled:
                self.effective_anyio_mode = "disabled"
            elif self.explicit_anyio_mode is not None:
                self.effective_anyio_mode = self.explicit_anyio_mode
            else:
                self.effective_anyio_mode = "strict"

            if self.asyncio_disabled:
                self.effective_asyncio_mode = "disabled"
            elif self.explicit_asyncio_mode is not None:
                self.effective_asyncio_mode = self.explicit_asyncio_mode
            elif self.pytest_asyncio_installed:
                self.effective_asyncio_mode = "strict"
            elif self.explicit_anyio_mode is not None or self.anyio_active_in_suite:
                self.effective_asyncio_mode = "strict"
            else:
                self.effective_asyncio_mode = "auto"

            # Optional built-in plugins: import each module only when active for this run.
            self._django_plugin = _make_django_plugin(self, cmd, autoload_disabled)
            vcr_opts = cmd.get("vcr") or {}
            if vcr_opts.get("plugin"):
                from kyto_worker.vcr_plugin import make_plugin as make_vcr_plugin

                self._vcr_plugin = make_vcr_plugin(dict(vcr_opts))
            else:
                self._vcr_plugin = None
            mock_names = cmd.get("mock_plugins") or []
            if mock_names:
                from kyto_worker.mock_plugins import make_plugins as make_mock_plugins, marker_fixtures

                self._mock_plugins = make_mock_plugins(mock_names)
                self._marker_fixtures = marker_fixtures(self._mock_plugins)
            else:
                self._mock_plugins = []
                self._marker_fixtures = []
            socket_opts = cmd.get("socket")
            if socket_opts and socket_opts.get("active"):
                # Built-in pytest-socket rides along with the mocking plugins: same hooks,
                # fixtures and config seeding.
                from kyto_worker.socket_plugin import SocketPlugin

                self._mock_plugins = [*self._mock_plugins, SocketPlugin(dict(socket_opts))]
            hyp_opts = cmd.get("hypothesis")
            if hyp_opts and hyp_opts.get("active"):
                from kyto_worker.hypothesis_plugin import make_plugin as make_hypothesis_plugin

                self._hypothesis_plugin = make_hypothesis_plugin(hyp_opts, self)
            else:
                self._hypothesis_plugin = None

            # Build built-in fixtures once plugin disable flags (`-p no:asyncio`, `-p no:anyio`, etc.) are known.
            self.builtin_fixtures = self._make_builtin_fixtures()

            if cmd.get("k_expr") or cmd.get("m_expr"):
                from kyto_worker.filter_expr import _FilterExpr

                if cmd.get("k_expr"):
                    self.k_expr = _FilterExpr.parse(cmd["k_expr"])
                if cmd.get("m_expr"):
                    self.m_expr = _FilterExpr.parse(cmd["m_expr"])
            if cmd.get("lastfailed_only") is not None:
                self.lastfailed_set = set(cmd["lastfailed_only"])
            if cmd.get("testmon_deselect"):
                self.testmon_deselect = set(cmd["testmon_deselect"])
            if cmd.get("failed_first"):
                self.failed_first_rank = {nid: i for i, nid in enumerate(cmd["failed_first"])}
            self.deselect_prefixes = tuple(cmd.get("deselect") or ())
            self.stepwise_start = cmd.get("stepwise_start")
            self.shard_id = int(cmd.get("shard_id") or 0)
            self.num_shards = int(cmd.get("num_shards") or 0)
            self.strict_markers = bool(cmd.get("strict_markers", False))
            self.setup_show = bool(cmd.get("setup_show", False))
            self.fail_slow = cmd.get("fail_slow")
            self.fail_slow_setup = cmd.get("fail_slow_setup")
            tracebacks.SHOW_LOCALS = bool(cmd.get("showlocals", False))

            # Configure sys.path respecting `--import-mode` and explicit `pythonpath`
            self._configure_sys_path(cmd.get("pythonpath", []))

            # Runtime safety net for exotic sys.path layouts (Nix, Bazel, custom sitecustomize.py)
            if self._fallback_auto and not autoload_disabled:
                from kyto_worker.plugins import _scan_exotic_pytest11_plugins

                exotic_reason = _scan_exotic_pytest11_plugins(self._suppressed_plugins)
                if exotic_reason:
                    raise _KytoFallbackRequired(exotic_reason)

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
            self.random_order_bucket = cmd.get("random_order_bucket")
            self.random_order_seed = cmd.get("random_order_seed")

            # 3. Start built-in coverage tracer BEFORE importing conftest.py or test modules
            # so module-level defs/imports inside target packages are measured!
            # `--testmon` traces too, for the project's own files.
            cov_shard = cmd.get("cov_shard_path") if cmd.get("cov_enabled") else None
            testmon_shard = cmd.get("testmon_shard_path") or ""
            if cov_shard or testmon_shard:
                from kyto_worker.cov_tracer import _KytoCoverageTracer

                self.cov_tracer = _KytoCoverageTracer(
                    rootdir=self.rootdir,
                    source_roots=cmd.get("cov_source_roots", []),
                    omit_patterns=cmd.get("cov_omit", []),
                    shard_path=cov_shard or "",
                    norecursedirs=cmd.get("cov_norecursedirs", []),
                    include_patterns=cmd.get("cov_include", []),
                    contexts=bool(cmd.get("cov_contexts")),
                    testmon_path=testmon_shard,
                )
                if self.cov_tracer._per_context:
                    self._ctx_tracer = self.cov_tracer
                self.cov_tracer.start()

            self.user_cache = _UserCache(self.rootdir)
            self.parser = _Parser()
            self.hook_manager = _HookManager()
            self._register_builtin_filter_plugin()
            split_options = cmd.get("split") or {}
            self._split_active = bool(split_options.get("splits"))
            split_plugin = None
            if split_options.get("active"):
                from kyto_worker.split_plugin import SplitPlugin

                split_plugin = SplitPlugin(split_options, self)
                if self._split_active:
                    self.hook_manager.register_plugin(split_plugin, is_builtin=True)
            if self._django_plugin is not None:
                self.hook_manager.register_plugin(self._django_plugin, is_builtin=True)
            if self._vcr_plugin is not None:
                self.hook_manager.register_plugin(self._vcr_plugin, is_builtin=True)
            for mock_plugin in self._mock_plugins:
                self.hook_manager.register_plugin(mock_plugin, is_builtin=True)
            if self._hypothesis_plugin is not None:
                for hyp_plugin in self._hypothesis_plugin.hook_plugins():
                    self.hook_manager.register_plugin(hyp_plugin, is_builtin=True)
            self.config_obj = _KytoConfigObj(
                self.rootdir,
                self.user_cache,
                self.parser,
                self.hook_manager,
                ini_values=cmd.get("ini_values"),
                config_file=cmd.get("config_file"),
                raw_args=cmd.get("raw_args"),
            )
            self._seed_core_config_options()
            self._seed_async_config_options()
            self._seed_xdist_config_options(cmd.get("raw_args") or [])
            self._seed_doctest_config_options()
            if split_plugin is not None:
                split_plugin.seed_config(self.config_obj)
            self.session = _Session(self.config_obj)
            if self._vcr_plugin is not None:
                self._vcr_plugin.seed_config(self.config_obj)
            for mock_plugin in self._mock_plugins:
                mock_plugin.seed_config(self.config_obj)
            if self._hypothesis_plugin is not None:
                self._hypothesis_plugin.seed_config(self.config_obj)
            if self._django_plugin is not None:
                # pytest-django sets Django up before conftest.py files are imported.
                self._django_plugin.seed_config(self.config_obj)
                self._django_plugin.initialize(self.config_obj, cmd.get("raw_args") or [])
            self._extra_args = list(cmd.get("extra_args", []))
            self._config_filterwarnings = list(cmd.get("filterwarnings", []))
            self._cli_pythonwarnings = list(cmd.get("pythonwarnings", []))

            # 4. Load discovered conftest.py files (parent -> child) and run startup hooks:
            #    pytest_addoption -> option parsing -> pytest_configure -> warnings -> pytest_sessionstart
            initial_conftests = cmd.get("conftests", [])
            if initial_conftests:
                loaded_cfs = self._load_conftests(initial_conftests)
                if self._fallback_auto:
                    from kyto_worker.plugins import _check_mod_pytest_plugins

                    for cf_mod in loaded_cfs:
                        cf_file = getattr(cf_mod, "__file__", None) or "conftest.py"
                        try:
                            rel_cf = os.path.relpath(cf_file, self.rootdir).replace("\\", "/")
                        except Exception:
                            rel_cf = cf_file
                        pp_reason = _check_mod_pytest_plugins(
                            cf_mod, rel_cf, self._suppressed_plugins
                        )
                        if pp_reason:
                            raise _KytoFallbackRequired(pp_reason)
                    bad_hooks = self.hook_manager.find_unsupported_hooks()
                    if bad_hooks:
                        raise _KytoFallbackRequired(
                            f"conftest defines unsupported hook(s): {', '.join(bad_hooks)}"
                        )

            if self.hook_manager.has_hooks("pytest_addoption"):
                self.hook_manager.call_hook(
                    "pytest_addoption",
                    {"parser": self.parser, "pluginmanager": self.config_obj.pluginmanager},
                    lifo=False,
                )
                ns, _ = self.parser.parse_options(self._extra_args, strict_unknown=True)
                self.config_obj.set_parsed_options(ns)
                self._seed_core_config_options()
                self._seed_async_config_options()
                self._seed_xdist_config_options(cmd.get("raw_args") or [])
                self._seed_doctest_config_options()
                if split_plugin is not None:
                    split_plugin.seed_config(self.config_obj)
                if self._django_plugin is not None:
                    self._django_plugin.seed_config(self.config_obj)
                if self._vcr_plugin is not None:
                    self._vcr_plugin.seed_config(self.config_obj)
                for mock_plugin in self._mock_plugins:
                    mock_plugin.seed_config(self.config_obj)
                if self._hypothesis_plugin is not None:
                    self._hypothesis_plugin.seed_config(self.config_obj)
            elif self._extra_args:
                # Filter out non-flag positionals if any slipped through; reject unknown flags
                bad = [a for a in self._extra_args if a.startswith("-")]
                if bad:
                    raise _KytoUsageError(f"unrecognized arguments: {' '.join(bad)}")

            self._call_configure_node()
            self.hook_manager.call_hook(
                "pytest_configure",
                {"config": self.config_obj},
                lifo=False,
            )
            self._configured = True
            if self._django_plugin is not None:
                # Settings may be configured in a `pytest_configure` hook (`settings.configure()`).
                self._django_plugin.setup_django()

            # Check if pytest_configure dynamically registered plugins with unsupported hooks or hookspecs
            if self._fallback_auto:
                if self.config_obj.pluginmanager._added_hookspecs:
                    raise _KytoFallbackRequired(
                        "pluginmanager.add_hookspecs() registered custom pluggy hookspecs"
                    )
                bad_hooks = self.hook_manager.find_unsupported_hooks()
                if bad_hooks:
                    raise _KytoFallbackRequired(
                        f"registered plugin defines unsupported hook(s): {', '.join(bad_hooks)}"
                    )

            # Configure warning filters after pytest_configure (matching pytest's warnings plugin)
            self._current_warning_nodeid = "config"
            self._configure_warning_filters()
            if (
                not self.asyncio_disabled
                and not self.anyio_disabled
                and self.explicit_asyncio_mode == "auto"
                and self.explicit_anyio_mode == "auto"
            ):
                warnings.warn(
                    _warning_cls("PytestConfigWarning", UserWarning)(
                        "AnyIO auto mode has been enabled together with pytest-asyncio auto "
                        "mode. This may cause unexpected behavior."
                    ),
                    stacklevel=1,
                )

            # Configure interactive pdb/breakpoint() hook and live/captured logging
            self._configure_pdb_and_logging(cmd)

            self.hook_manager.call_hook(
                "pytest_sessionstart",
                {"session": self.session},
                lifo=False,
            )
            self._session_started = True

            self.send(
                {
                    "event": "init_ok",
                    "report_header": self._report_header_lines(),
                    "has_terminal_summary": self.hook_manager.has_hooks("pytest_terminal_summary"),
                    "has_logreport": self.hook_manager.has_hooks("pytest_runtest_logreport"),
                }
            )
        except _KytoFallbackRequired as exc:
            if self.cov_tracer is not None:
                try:
                    self.cov_tracer.stop()
                except Exception:
                    pass
                self.cov_tracer = None
                self._ctx_tracer = None
            self.send({"event": "fallback_required", "reason": str(exc)})
        except self.usage_error_types as exc:
            self.send({"event": "init_error", "message": str(exc), "usage_error": True})
        except BaseException as exc:
            msg, lr = _format_traceback(type(exc), exc, exc.__traceback__, self.tb_style, self.rootdir)
            self.send({"event": "init_error", "message": lr or msg, "usage_error": False})

    def _seed_core_config_options(self) -> None:
        """Expose built-in core options (`-o/--override-ini`, `--junitxml`, `--junitprefix`) on `config.option`."""
        assert self.config_obj is not None
        opt = self.config_obj.option
        if not hasattr(opt, "override_ini"):
            opt.override_ini = list(self.override_ini) if self.override_ini else None
        self.parser._opt_to_dest.setdefault("-o", "override_ini")
        self.parser._opt_to_dest.setdefault("--override-ini", "override_ini")
        self.parser._opt_to_dest.setdefault("override_ini", "override_ini")
        if not hasattr(opt, "tbstyle"):
            opt.tbstyle = self.tb_style
        self.parser._opt_to_dest.setdefault("--tb", "tbstyle")
        self.parser._opt_to_dest.setdefault("tbstyle", "tbstyle")
        if not self.junitxml_disabled:
            if not hasattr(opt, "xmlpath"):
                opt.xmlpath = self.junitxml
            if not hasattr(opt, "junitprefix"):
                opt.junitprefix = self.junit_prefix
            self.parser._opt_to_dest.setdefault("--junitxml", "xmlpath")
            self.parser._opt_to_dest.setdefault("--junit-xml", "xmlpath")
            self.parser._opt_to_dest.setdefault("xmlpath", "xmlpath")
            self.parser._opt_to_dest.setdefault("--junitprefix", "junitprefix")
            self.parser._opt_to_dest.setdefault("--junit-prefix", "junitprefix")
            self.parser._opt_to_dest.setdefault("junitprefix", "junitprefix")

    def _seed_async_config_options(self) -> None:
        """Expose built-in `pytest-asyncio` / `anyio` options on `config.option` and `pluginmanager`."""
        assert self.config_obj is not None
        opt = self.config_obj.option
        if not self.asyncio_disabled:
            if not hasattr(opt, "asyncio_mode"):
                opt.asyncio_mode = self.explicit_asyncio_mode
            if not hasattr(opt, "asyncio_debug"):
                opt.asyncio_debug = True if self.asyncio_debug else None
            self.parser._opt_to_dest.setdefault("--asyncio-mode", "asyncio_mode")
            self.parser._opt_to_dest.setdefault("asyncio_mode", "asyncio_mode")
            self.parser._opt_to_dest.setdefault("--asyncio-debug", "asyncio_debug")
            self.parser._opt_to_dest.setdefault("asyncio_debug", "asyncio_debug")
            if self.pytest_asyncio_installed or self.explicit_asyncio_mode is not None:
                self.config_obj.pluginmanager._plugins.setdefault("asyncio", object())
        if not self.anyio_disabled:
            if not hasattr(opt, "anyio_mode"):
                opt.anyio_mode = self.explicit_anyio_mode
            self.parser._opt_to_dest.setdefault("--anyio-mode", "anyio_mode")
            self.parser._opt_to_dest.setdefault("anyio_mode", "anyio_mode")
            if self.anyio_installed or self.explicit_anyio_mode is not None or self.anyio_active_in_suite:
                self.config_obj.pluginmanager._plugins.setdefault("anyio", object())

    def _seed_xdist_config_options(self, raw_args: Sequence[str]) -> None:
        """Expose built-in `pytest-xdist` options, `config.workerinput`, and plugin registration."""
        assert self.config_obj is not None
        if self.xdist_disabled:
            return
        opt = self.config_obj.option
        if not hasattr(opt, "dist"):
            opt.dist = self.dist_mode
        if not hasattr(opt, "numprocesses"):
            opt.numprocesses = self.numprocesses_opt
        if not hasattr(opt, "maxprocesses"):
            opt.maxprocesses = self.maxprocesses_opt
        self.parser._opt_to_dest.setdefault("--dist", "dist")
        self.parser._opt_to_dest.setdefault("dist", "dist")
        self.parser._opt_to_dest.setdefault("-n", "numprocesses")
        self.parser._opt_to_dest.setdefault("--numprocesses", "numprocesses")
        self.parser._opt_to_dest.setdefault("numprocesses", "numprocesses")
        self.parser._opt_to_dest.setdefault("--maxprocesses", "maxprocesses")
        self.parser._opt_to_dest.setdefault("maxprocesses", "maxprocesses")
        self.config_obj.pluginmanager._plugins.setdefault("xdist", object())
        if self.is_xdist_worker:
            self.config_obj.workerinput = {
                "workerid": self.worker_id,
                "workercount": max(1, self.worker_count),
                "testrunuid": self.testrun_uid,
                "mainargv": list(raw_args),
            }

    def _call_configure_node(self) -> None:
        """Run `pytest_configure_node` (xdist's controller hook) in each worker.

        Under pytest-xdist the controller calls it once per worker before that worker starts,
        and whatever it adds to `node.workerinput` reaches the worker's `config.workerinput`.
        kyto has no Python controller, so each worker calls it on itself, before its own
        `pytest_configure`, and keeps the `workerinput` the hook built.
        """
        if not self.is_xdist_worker or not self.hook_manager.has_hooks("pytest_configure_node"):
            return
        assert self.config_obj is not None
        workerinput = dict(getattr(self.config_obj, "workerinput", None) or {})
        node = _WorkerNode(self.config_obj, workerinput, str(self.worker_id))
        self.hook_manager.call_hook("pytest_configure_node", {"node": node}, lifo=False)
        self.config_obj.workerinput = node.workerinput

    def _seed_doctest_config_options(self) -> None:
        """Expose built-in `doctest` options, INI specs, and plugin registration."""
        assert self.config_obj is not None
        if self.doctest_disabled:
            return
        self.parser._ini_specs.setdefault("doctest_optionflags", ("args", ["ELLIPSIS"]))
        self.parser._ini_specs.setdefault("doctest_encoding", ("string", "utf-8"))
        opt = self.config_obj.option
        if not hasattr(opt, "doctestmodules"):
            opt.doctestmodules = self.doctest_modules
        if not hasattr(opt, "doctestreport"):
            opt.doctestreport = self.doctest_report
        if not hasattr(opt, "doctestglob"):
            opt.doctestglob = list(self.doctest_glob)
        if not hasattr(opt, "doctest_ignore_import_errors"):
            opt.doctest_ignore_import_errors = self.doctest_ignore_import_errors
        if not hasattr(opt, "doctest_continue_on_failure"):
            opt.doctest_continue_on_failure = self.doctest_continue_on_failure
        self.parser._opt_to_dest.setdefault("--doctest-modules", "doctestmodules")
        self.parser._opt_to_dest.setdefault("doctestmodules", "doctestmodules")
        self.parser._opt_to_dest.setdefault("--doctest-report", "doctestreport")
        self.parser._opt_to_dest.setdefault("doctestreport", "doctestreport")
        self.parser._opt_to_dest.setdefault("--doctest-glob", "doctestglob")
        self.parser._opt_to_dest.setdefault("doctestglob", "doctestglob")
        self.parser._opt_to_dest.setdefault(
            "--doctest-ignore-import-errors", "doctest_ignore_import_errors"
        )
        self.parser._opt_to_dest.setdefault(
            "doctest_ignore_import_errors", "doctest_ignore_import_errors"
        )
        self.parser._opt_to_dest.setdefault(
            "--doctest-continue-on-failure", "doctest_continue_on_failure"
        )
        self.parser._opt_to_dest.setdefault(
            "doctest_continue_on_failure", "doctest_continue_on_failure"
        )
        self.config_obj.pluginmanager._plugins.setdefault("doctest", object())

    def _report_header_lines(self) -> List[str]:
        """Lines from `pytest_report_header(config, start_path)`, shown under kyto's session header."""
        if not self.hook_manager.has_hooks("pytest_report_header"):
            return []
        import pathlib
        from kyto_worker.terminal import collapse_header_lines

        start_path = pathlib.Path(os.getcwd())
        results = self.hook_manager.call_hook(
            "pytest_report_header",
            {"config": self.config_obj, "start_path": start_path, "startdir": start_path},
        )
        return collapse_header_lines(results or [])


def _django_is_active(opts: Dict[str, Any], ini_values: Dict[str, Any], autoload_disabled: bool) -> bool:
    """Fast check for whether built-in `pytest-django` should be loaded for this run."""
    if opts.get("disabled"):
        return False
    if opts.get("explicitly_enabled") or opts.get("ds") or opts.get("dc"):
        return True
    if any(opts.get(k) for k in ("reuse_db", "create_db", "nomigrations", "liveserver", "fail_on_template_vars")):
        return True
    for key in ("DJANGO_SETTINGS_MODULE", "DJANGO_CONFIGURATION"):
        val = ini_values.get(key)
        if val not in (None, "", []):
            return True
    if autoload_disabled:
        return False
    try:
        return importlib.util.find_spec("pytest_django") is not None
    except (ImportError, ValueError):
        return False


def _make_django_plugin(runner: Any, cmd: Dict[str, Any], autoload_disabled: bool) -> Any:
    """The built-in `pytest-django` plugin, or `None` when it is off for this run."""
    opts = dict(cmd.get("django") or {})
    if not _django_is_active(opts, cmd.get("ini_values") or {}, autoload_disabled):
        return None
    from kyto_worker import django_shim
    from kyto_worker.django_plugin import DjangoPlugin

    django_shim.install()
    return DjangoPlugin(runner, opts)


class _WorkerNode:
    """The bits of an xdist `WorkerController` that `pytest_configure_node` hooks read."""

    def __init__(self, config: Any, workerinput: Dict[str, Any], worker_id: str) -> None:
        self.config = config
        self.workerinput = workerinput
        self.gateway = type("_Gateway", (), {"id": worker_id})()
