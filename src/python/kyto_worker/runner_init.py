"""Runner mixin: `sys.path` setup, custom option parsing and session init."""

from __future__ import annotations

import os
import pathlib
import sys
from typing import Any, Dict, List, Sequence

from kyto_worker.config import _KytoConfigObj, _Session
from kyto_worker.cov_tracer import _KytoCoverageTracer
from kyto_worker.filter_expr import _FilterExpr
from kyto_worker.hooks import _HookManager
from kyto_worker.options import _Parser
from kyto_worker.outcomes import _KytoFallbackRequired, _KytoUsageError
from kyto_worker.plugins import _check_mod_pytest_plugins, _norm_plugin_name, _scan_exotic_pytest11_plugins
from kyto_worker.session_helpers import _apply_env_rules, _reseed_random
from kyto_worker.terminal import collapse_header_lines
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
            self.tb_style = cmd.get("tb_style", "short")
            self.xfail_strict = bool(cmd.get("xfail_strict", False))
            self.worker_id = str(cmd.get("worker_id") or "master")
            os.environ["KYTO_WORKER_ID"] = self.worker_id
            self._fallback_auto = bool(cmd.get("fallback_auto", False))
            self._suppressed_plugins = {_norm_plugin_name(p) for p in cmd.get("suppressed_plugins", [])}

            if cmd.get("k_expr"):
                self.k_expr = _FilterExpr.parse(cmd["k_expr"])
            if cmd.get("m_expr"):
                self.m_expr = _FilterExpr.parse(cmd["m_expr"])
            if cmd.get("lastfailed_only") is not None:
                self.lastfailed_set = set(cmd["lastfailed_only"])
            if cmd.get("failed_first"):
                self.failed_first_rank = {nid: i for i, nid in enumerate(cmd["failed_first"])}
            self.deselect_prefixes = tuple(cmd.get("deselect") or ())
            self.stepwise_start = cmd.get("stepwise_start")
            self.strict_markers = bool(cmd.get("strict_markers", False))
            self.setup_show = bool(cmd.get("setup_show", False))
            tracebacks.SHOW_LOCALS = bool(cmd.get("showlocals", False))

            # Configure sys.path respecting `--import-mode` and explicit `pythonpath`
            self._configure_sys_path(cmd.get("pythonpath", []))

            # Runtime safety net for exotic sys.path layouts (Nix, Bazel, custom sitecustomize.py)
            if self._fallback_auto and not os.environ.get("PYTEST_DISABLE_PLUGIN_AUTOLOAD"):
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

            # 3. Start built-in coverage tracer BEFORE importing conftest.py or test modules
            # so module-level defs/imports inside target packages are measured!
            if cmd.get("cov_enabled") and cmd.get("cov_shard_path"):
                self.cov_tracer = _KytoCoverageTracer(
                    rootdir=self.rootdir,
                    source_roots=cmd.get("cov_source_roots", []),
                    omit_patterns=cmd.get("cov_omit", []),
                    shard_path=cmd["cov_shard_path"],
                )
                self.cov_tracer.start()

            self.user_cache = _UserCache(self.rootdir)
            self.parser = _Parser()
            self.hook_manager = _HookManager()
            self._register_builtin_filter_plugin()
            self.config_obj = _KytoConfigObj(
                self.rootdir,
                self.user_cache,
                self.parser,
                self.hook_manager,
                ini_values=cmd.get("ini_values"),
                config_file=cmd.get("config_file"),
                raw_args=cmd.get("raw_args"),
            )
            self.session = _Session(self.config_obj)
            self._extra_args = list(cmd.get("extra_args", []))
            self._config_filterwarnings = list(cmd.get("filterwarnings", []))
            self._cli_pythonwarnings = list(cmd.get("pythonwarnings", []))

            # 4. Load discovered conftest.py files (parent -> child) and run startup hooks:
            #    pytest_addoption -> option parsing -> pytest_configure -> warnings -> pytest_sessionstart
            initial_conftests = cmd.get("conftests", [])
            if initial_conftests:
                loaded_cfs = self._load_conftests(initial_conftests)
                if self._fallback_auto:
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
            elif self._extra_args:
                # Filter out non-flag positionals if any slipped through; reject unknown flags
                bad = [a for a in self._extra_args if a.startswith("-")]
                if bad:
                    raise _KytoUsageError(f"unrecognized arguments: {' '.join(bad)}")

            self.hook_manager.call_hook(
                "pytest_configure",
                {"config": self.config_obj},
                lifo=False,
            )
            self._configured = True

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
                }
            )
        except _KytoFallbackRequired as exc:
            if self.cov_tracer is not None:
                try:
                    self.cov_tracer.stop()
                except Exception:
                    pass
                self.cov_tracer = None
            self.send({"event": "fallback_required", "reason": str(exc)})
        except self.usage_error_types as exc:
            self.send({"event": "init_error", "message": str(exc), "usage_error": True})
        except BaseException as exc:
            msg, lr = _format_traceback(type(exc), exc, exc.__traceback__, self.tb_style, self.rootdir)
            self.send({"event": "init_error", "message": lr or msg, "usage_error": False})

    def _report_header_lines(self) -> List[str]:
        """Lines from `pytest_report_header(config, start_path)`, shown under kyto's session header."""
        if not self.hook_manager.has_hooks("pytest_report_header"):
            return []
        start_path = pathlib.Path(os.getcwd())
        results = self.hook_manager.call_hook(
            "pytest_report_header",
            {"config": self.config_obj, "start_path": start_path, "startdir": start_path},
        )
        return collapse_header_lines(results or [])
