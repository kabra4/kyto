"""Runner mixin: IPC command handlers for collect/run/teardown."""

from __future__ import annotations

import inspect
import os
import sys
import warnings
from typing import TYPE_CHECKING, Any, Dict, List, Optional, Tuple

from kyto_worker.fixtures import _extract_fixture_def
from kyto_worker.nodes import _TestReport
from kyto_worker.outcomes import _MODULE_LEVEL_SKIP_ERROR
from kyto_worker.tracebacks import _format_traceback

if TYPE_CHECKING:
    from kyto_worker.nodes import _TestNode


class _RunnerCommandsMixin:
    # ---- Command Handlers ----

    @staticmethod
    def _is_module_level_skip_allowed(exc: BaseException) -> bool:
        return getattr(exc, "allow_module_level", True) is not False

    def handle_collect_module(self, cmd: Dict[str, Any]) -> None:
        rel_path = cmd["rel_path"]
        try:
            nodes, deselected = self._collect_module_nodes(
                rel_path=rel_path,
                abs_path=cmd["abs_path"],
                rewritten_source=cmd.get("rewritten_source"),
                conftests=cmd.get("conftests", []),
                allowed_base_nodeids=cmd.get("allowed_base_nodeids", []),
                node_selectors=cmd.get("node_selectors", []),
                apply_hooks=True,
                kind=cmd.get("kind", "python_test"),
            )
            self.send(
                {
                    "event": "collected",
                    "rel_path": rel_path,
                    "nodeids": [n.nodeid for n in nodes],
                    "deselected": deselected,
                    "error": None,
                }
            )
        except self.skipped_types as exc:
            if not self._is_module_level_skip_allowed(exc):
                self.send(
                    {
                        "event": "collected",
                        "rel_path": rel_path,
                        "nodeids": [],
                        "deselected": 0,
                        "error": _MODULE_LEVEL_SKIP_ERROR,
                    }
                )
            else:
                self.send(
                    {
                        "event": "collected",
                        "rel_path": rel_path,
                        "nodeids": [],
                        "deselected": 0,
                        "error": None,
                    }
                )
        except BaseException as exc:
            _, longrepr = _format_traceback(type(exc), exc, exc.__traceback__, self.tb_style, self.rootdir)
            self.send(
                {
                    "event": "collected",
                    "rel_path": rel_path,
                    "nodeids": [],
                    "deselected": 0,
                    "error": longrepr or f"{type(exc).__name__}: {exc}",
                }
            )

    def handle_collect_session(self, cmd: Dict[str, Any]) -> None:
        """Collect all modules together and run `pytest_collection_modifyitems` + `--randomly` once."""
        all_nodes: List[_TestNode] = []
        total_deselected = 0
        errors: List[Tuple[str, str]] = []

        for m in cmd.get("modules", []):
            rel_path = m["rel_path"]
            try:
                nodes, desel = self._collect_module_nodes(
                    rel_path=rel_path,
                    abs_path=m["abs_path"],
                    rewritten_source=m.get("rewritten_source"),
                    conftests=m.get("conftests", []),
                    allowed_base_nodeids=m.get("allowed_base_nodeids", []),
                    node_selectors=m.get("node_selectors", []),
                    apply_hooks=False,
                    kind=m.get("kind", "python_test"),
                )
                all_nodes.extend(nodes)
                total_deselected += desel
            except self.skipped_types as exc:
                if not self._is_module_level_skip_allowed(exc):
                    errors.append((rel_path, _MODULE_LEVEL_SKIP_ERROR))
            except BaseException as exc:
                _, lr = _format_traceback(type(exc), exc, exc.__traceback__, self.tb_style, self.rootdir)
                errors.append((rel_path, lr or f"{type(exc).__name__}: {exc}"))

        try:
            all_nodes, hook_desel = self._apply_collection_hooks(all_nodes)
            total_deselected += hook_desel
        except BaseException as exc:
            _, lr = _format_traceback(type(exc), exc, exc.__traceback__, self.tb_style, self.rootdir)
            errors.append(("pytest_collection_modifyitems", lr or f"{type(exc).__name__}: {exc}"))

        self.send(
            {
                "event": "session_collected",
                "nodeids": [n.nodeid for n in all_nodes],
                "deselected": total_deselected,
                "errors": errors,
            }
        )

    def handle_show_fixtures(self, cmd: Dict[str, Any]) -> None:
        """`--fixtures`: import every module and report the fixtures it can see."""
        errors: List[Tuple[str, str]] = []
        found: Dict[Tuple[str, str, str], Dict[str, Any]] = {}

        def add(fd: Any, baseid: str, builtin: bool = False) -> None:
            info = _fixture_info(fd, baseid, builtin, self.config_obj, self.rootdir)
            found.setdefault((info["name"], info["location"], baseid), info)

        for fd in self.builtin_fixtures.values():
            add(fd, "", builtin=True)
        for m in cmd.get("modules", []):
            rel_path = m["rel_path"]
            try:
                self._load_conftests(m.get("conftests", []))
                if m.get("kind") == "doctest_textfile":
                    continue
                mod = self._load_test_module(m["abs_path"], m.get("rewritten_source"))
            except self.skipped_types:
                continue
            except BaseException as exc:
                _, lr = _format_traceback(type(exc), exc, exc.__traceback__, self.tb_style, self.rootdir)
                errors.append((rel_path, lr or f"{type(exc).__name__}: {exc}"))
                continue
            for aname, obj in list(vars(mod).items()):
                fd = _extract_fixture_def(aname, obj, 100)
                if fd is not None:
                    add(fd, rel_path)
                elif inspect.isclass(obj) and getattr(obj, "__module__", None) == mod.__name__:
                    for cname, cobj in list(vars(obj).items()):
                        raw = cobj.__func__ if isinstance(cobj, (staticmethod, classmethod)) else cobj
                        cfd = _extract_fixture_def(cname, raw, 200)
                        if cfd is not None:
                            add(cfd, f"{rel_path}::{aname}")
        for real, fds in self.conftest_fixtures_cache.items():
            base = os.path.relpath(os.path.dirname(real), self.rootdir).replace("\\", "/")
            for fd in fds:
                add(fd, "" if base == "." else base)

        self.send({"event": "fixtures_listed", "fixtures": list(found.values()), "errors": errors})

    def _execute_node_list(
        self,
        nodes: List[_TestNode],
        skip_set: set,
        reruns: int,
        maxfail_rem: Optional[int],
        whole_session: bool,
    ) -> None:
        ut_class_setup_done: Dict[type, bool] = {}
        failures_seen = 0

        # Pre-filter skipped nodeids (e.g. already completed before a timeout respawn)
        runnable_nodes = [n for n in nodes if n.nodeid not in skip_set] if skip_set else nodes
        total = len(runnable_nodes)
        if not total:
            return

        if (
            self._persistent_caplog is not None
            or self._log_level is not None
            or self._log_cli_level is not None
            or "logging" in sys.modules
        ):
            self._ensure_persistent_caplog().attach()

        self._in_test_execution = True
        timeout_enabled = self.timeout_enabled
        try:
            for idx, node in enumerate(runnable_nodes):
                if maxfail_rem is not None and failures_seen >= maxfail_rem:
                    break
                if self._pdb_quit_requested:
                    break
                if self.session is not None and (self.session.shouldstop or self.session.shouldfail):
                    break

                next_node = runnable_nodes[idx + 1] if idx + 1 < total else None
                is_last = whole_session and (idx == total - 1)

                if timeout_enabled:
                    self.send({"event": "test_start", "nodeid": node.nodeid})
                if self.hook_manager._has_any_runtest_hook:
                    self._log_item_hook("pytest_runtest_logstart", node)

                if self._ctx_tracer is not None:
                    # Every test gets a record, also one skipped before its setup runs.
                    self._ctx_tracer.switch_context(node.nodeid, "setup")
                attempts = 0
                while True:
                    res, sub_recs = self._run_single_node(
                        node,
                        node._conftests,
                        ut_class_setup_done,
                        next_node=next_node,
                        is_last_in_session=is_last,
                    )
                    if res["outcome"] in ("failed", "error") and attempts < reruns:
                        attempts += 1
                        continue
                    res["reruns"] = attempts
                    break
                if self._ctx_tracer is not None:
                    self._ctx_tracer.switch_context(None)
                if self.hook_manager._has_any_runtest_hook:
                    self._log_item_hook("pytest_runtest_logfinish", node)

                if sub_recs:
                    for srec in sub_recs:
                        self.send(srec)
                if res["outcome"] in ("failed", "error"):
                    failures_seen += 1
                self._send_test_result(res)
        finally:
            self._in_test_execution = False
            self._flush_result_batch()
            if self._persistent_caplog is not None:
                self._persistent_caplog.detach()

    def handle_run_module(self, cmd: Dict[str, Any]) -> None:
        rel_path = cmd["rel_path"]
        reruns = int(cmd.get("reruns", 0))
        skip_set = set(cmd.get("skip_nodeids", []))
        maxfail_rem = cmd.get("maxfail_remaining")

        try:
            nodes, deselected = self._collect_module_nodes(
                rel_path=rel_path,
                abs_path=cmd["abs_path"],
                rewritten_source=cmd.get("rewritten_source"),
                conftests=cmd.get("conftests", []),
                allowed_base_nodeids=cmd.get("allowed_base_nodeids", []),
                node_selectors=cmd.get("node_selectors", []),
                apply_hooks=True,
                kind=cmd.get("kind", "python_test"),
            )
        except self.skipped_types as exc:
            if not self._is_module_level_skip_allowed(exc):
                err_msg = _MODULE_LEVEL_SKIP_ERROR
                self.send(
                    {
                        "event": "test_result",
                        "nodeid": rel_path,
                        "outcome": "error",
                        "duration_ms": 0.0,
                        "setup_duration_ms": 0.0,
                        "teardown_duration_ms": 0.0,
                        "phase": "collect",
                        "message": err_msg,
                        "longrepr": err_msg,
                        "stdout": "",
                        "stderr": "",
                        "reruns": 0,
                        "reason": None,
                        "is_subtest": False,
                        "subtest_context": None,
                        "subtest_passed_count": 0,
                    }
                )
                self.send({"event": "module_done", "rel_path": rel_path, "deselected": 0, "error": err_msg})
                return
            reason = getattr(exc, "msg", None) or str(exc) or "module skipped"
            self.send(
                {
                    "event": "test_result",
                    "nodeid": rel_path,
                    "outcome": "skipped",
                    "duration_ms": 0.0,
                    "setup_duration_ms": 0.0,
                    "teardown_duration_ms": 0.0,
                    "phase": "collect",
                    "message": reason,
                    "longrepr": "",
                    "stdout": "",
                    "stderr": "",
                    "reruns": 0,
                    "reason": reason,
                    "is_subtest": False,
                    "subtest_context": None,
                    "subtest_passed_count": 0,
                }
            )
            self.send({"event": "module_done", "rel_path": rel_path, "deselected": 0, "error": None})
            return
        except BaseException as exc:
            msg, longrepr = _format_traceback(type(exc), exc, exc.__traceback__, self.tb_style, self.rootdir)
            self.send(
                {
                    "event": "test_result",
                    "nodeid": rel_path,
                    "outcome": "error",
                    "duration_ms": 0.0,
                    "setup_duration_ms": 0.0,
                    "teardown_duration_ms": 0.0,
                    "phase": "collect",
                    "message": msg,
                    "longrepr": longrepr,
                    "stdout": "",
                    "stderr": "",
                    "reruns": 0,
                    "reason": None,
                    "is_subtest": False,
                    "subtest_context": None,
                    "subtest_passed_count": 0,
                }
            )
            self.send({"event": "module_done", "rel_path": rel_path, "deselected": 0, "error": msg})
            return

        self._execute_node_list(nodes, skip_set, reruns, maxfail_rem, whole_session=False)
        if self.cov_tracer is not None:
            self.cov_tracer.flush()
        self.send({"event": "module_done", "rel_path": rel_path, "deselected": deselected, "error": None})

    def handle_run_session(self, cmd: Dict[str, Any]) -> None:
        """Collect all modules, run `pytest_collection_modifyitems` + `--randomly` globally, then run all items."""
        reruns = int(cmd.get("reruns", 0))
        skip_set = set(cmd.get("skip_nodeids", []))
        maxfail_rem = cmd.get("maxfail_remaining")

        all_nodes: List[_TestNode] = []
        total_deselected = 0

        for m in cmd.get("modules", []):
            rel_path = m["rel_path"]
            try:
                nodes, desel = self._collect_module_nodes(
                    rel_path=rel_path,
                    abs_path=m["abs_path"],
                    rewritten_source=m.get("rewritten_source"),
                    conftests=m.get("conftests", []),
                    allowed_base_nodeids=m.get("allowed_base_nodeids", []),
                    node_selectors=m.get("node_selectors", []),
                    apply_hooks=False,
                    kind=m.get("kind", "python_test"),
                )
                all_nodes.extend(nodes)
                total_deselected += desel
            except self.skipped_types as exc:
                if not self._is_module_level_skip_allowed(exc):
                    err_msg = _MODULE_LEVEL_SKIP_ERROR
                    if rel_path not in skip_set:
                        self.send(
                            {
                                "event": "test_result",
                                "nodeid": rel_path,
                                "outcome": "error",
                                "duration_ms": 0.0,
                                "setup_duration_ms": 0.0,
                                "teardown_duration_ms": 0.0,
                                "phase": "collect",
                                "message": err_msg,
                                "longrepr": err_msg,
                                "stdout": "",
                                "stderr": "",
                                "reruns": 0,
                                "reason": None,
                                "is_subtest": False,
                                "subtest_context": None,
                                "subtest_passed_count": 0,
                            }
                        )
                    continue
                reason = getattr(exc, "msg", None) or str(exc) or "module skipped"
                if rel_path not in skip_set:
                    self.send(
                        {
                            "event": "test_result",
                            "nodeid": rel_path,
                            "outcome": "skipped",
                            "duration_ms": 0.0,
                            "setup_duration_ms": 0.0,
                            "teardown_duration_ms": 0.0,
                            "phase": "collect",
                            "message": reason,
                            "longrepr": "",
                            "stdout": "",
                            "stderr": "",
                            "reruns": 0,
                            "reason": reason,
                            "is_subtest": False,
                            "subtest_context": None,
                            "subtest_passed_count": 0,
                        }
                    )
            except BaseException as exc:
                msg, longrepr = _format_traceback(type(exc), exc, exc.__traceback__, self.tb_style, self.rootdir)
                if rel_path not in skip_set:
                    self.send(
                        {
                            "event": "test_result",
                            "nodeid": rel_path,
                            "outcome": "error",
                            "duration_ms": 0.0,
                            "setup_duration_ms": 0.0,
                            "teardown_duration_ms": 0.0,
                            "phase": "collect",
                            "message": msg,
                            "longrepr": longrepr,
                            "stdout": "",
                            "stderr": "",
                            "reruns": 0,
                            "reason": None,
                            "is_subtest": False,
                            "subtest_context": None,
                            "subtest_passed_count": 0,
                        }
                    )

        try:
            all_nodes, hook_desel = self._apply_collection_hooks(all_nodes)
            total_deselected += hook_desel
        except BaseException as exc:
            msg, longrepr = _format_traceback(type(exc), exc, exc.__traceback__, self.tb_style, self.rootdir)
            self.send(
                {
                    "event": "test_result",
                    "nodeid": "pytest_collection_modifyitems",
                    "outcome": "error",
                    "duration_ms": 0.0,
                    "setup_duration_ms": 0.0,
                    "teardown_duration_ms": 0.0,
                    "phase": "collect",
                    "message": msg,
                    "longrepr": longrepr,
                    "stdout": "",
                    "stderr": "",
                    "reruns": 0,
                    "reason": None,
                    "is_subtest": False,
                    "subtest_context": None,
                    "subtest_passed_count": 0,
                }
            )
            self.send({"event": "session_run_done", "deselected": total_deselected})
            return

        self._execute_node_list(all_nodes, skip_set, reruns, maxfail_rem, whole_session=True)
        if self.cov_tracer is not None:
            self.cov_tracer.flush()
        self.send({"event": "session_run_done", "deselected": total_deselected})

    def _collect_exception_record(self, rel_path: str, exc: BaseException) -> Dict[str, Any]:
        if isinstance(exc, self.skipped_types):
            if not self._is_module_level_skip_allowed(exc):
                err_msg = _MODULE_LEVEL_SKIP_ERROR
                return _collect_result_record(rel_path, "error", err_msg, err_msg, None)
            reason = getattr(exc, "msg", None) or str(exc) or "module skipped"
            return _collect_result_record(rel_path, "skipped", reason, "", reason)
        msg, longrepr = _format_traceback(type(exc), exc, exc.__traceback__, self.tb_style, self.rootdir)
        return _collect_result_record(rel_path, "error", msg, longrepr, None)

    def handle_collect_for_schedule(self, cmd: Dict[str, Any]) -> None:
        """Collect modules for the Rust xdist scheduler and keep nodes cached for `run_items`."""
        session_mode = bool(cmd.get("session_mode", False))
        modules = cmd.get("modules", [])
        errors: List[Dict[str, Any]] = []
        total_deselected = 0

        if session_mode:
            all_nodes: List[_TestNode] = []
            for m in modules:
                rel_path = m["rel_path"]
                try:
                    nodes, desel = self._collect_module_nodes(
                        rel_path=rel_path,
                        abs_path=m["abs_path"],
                        rewritten_source=m.get("rewritten_source"),
                        conftests=m.get("conftests", []),
                        allowed_base_nodeids=m.get("allowed_base_nodeids", []),
                        node_selectors=m.get("node_selectors", []),
                        apply_hooks=False,
                        kind=m.get("kind", "python_test"),
                    )
                    all_nodes.extend(nodes)
                    total_deselected += desel
                except BaseException as exc:
                    self._failed_modules_cache.add(rel_path)
                    errors.append(self._collect_exception_record(rel_path, exc))

            try:
                all_nodes, hook_desel = self._apply_collection_hooks(all_nodes)
                total_deselected += hook_desel
            except BaseException as exc:
                msg, longrepr = _format_traceback(type(exc), exc, exc.__traceback__, self.tb_style, self.rootdir)
                errors.append(_collect_result_record("pytest_collection_modifyitems", "error", msg, longrepr, None))
                all_nodes = []

            self._session_nodes_cache = {n.nodeid: n for n in all_nodes}
            items_info = [self._scheduled_item_info(n) for n in all_nodes]
        else:
            items_info = []
            for m in modules:
                rel_path = m["rel_path"]
                try:
                    nodes, desel = self._collect_module_nodes(
                        rel_path=rel_path,
                        abs_path=m["abs_path"],
                        rewritten_source=m.get("rewritten_source"),
                        conftests=m.get("conftests", []),
                        allowed_base_nodeids=m.get("allowed_base_nodeids", []),
                        node_selectors=m.get("node_selectors", []),
                        apply_hooks=True,
                        kind=m.get("kind", "python_test"),
                    )
                    self._collected_modules_cache[rel_path] = {n.nodeid: n for n in nodes}
                    if desel > 0:
                        self._modules_with_deselection.add(rel_path)
                    total_deselected += desel
                    for n in nodes:
                        items_info.append(self._scheduled_item_info(n))
                except BaseException as exc:
                    self._failed_modules_cache.add(rel_path)
                    errors.append(self._collect_exception_record(rel_path, exc))

        if self.cov_tracer is not None:
            self.cov_tracer.flush()
        self.send(
            {
                "event": "schedule_collected",
                "items": items_info,
                "deselected": total_deselected,
                "errors": errors,
            }
        )

    def handle_run_items(self, cmd: Dict[str, Any]) -> None:
        """Execute an ordered batch of scheduled nodeids, lazily collecting uncached modules."""
        session_mode = bool(cmd.get("session_mode", False))
        reruns = int(cmd.get("reruns", 0))
        skip_set = set(cmd.get("skip_nodeids", []))
        maxfail_rem = cmd.get("maxfail_remaining")
        requested_nodeids: List[str] = list(cmd.get("nodeids", []))
        module_deselected: List[Tuple[str, int]] = []

        if session_mode:
            if self._session_nodes_cache is None:
                all_nodes: List[_TestNode] = []
                for m in cmd.get("modules", []):
                    rel_path = m["rel_path"]
                    try:
                        nodes, _ = self._collect_module_nodes(
                            rel_path=rel_path,
                            abs_path=m["abs_path"],
                            rewritten_source=m.get("rewritten_source"),
                            conftests=m.get("conftests", []),
                            allowed_base_nodeids=m.get("allowed_base_nodeids", []),
                            node_selectors=m.get("node_selectors", []),
                            apply_hooks=False,
                            kind=m.get("kind", "python_test"),
                        )
                        all_nodes.extend(nodes)
                    except BaseException:
                        self._failed_modules_cache.add(rel_path)
                try:
                    all_nodes, _ = self._apply_collection_hooks(all_nodes)
                except BaseException:
                    all_nodes = []
                self._session_nodes_cache = {n.nodeid: n for n in all_nodes}

            nodes_to_run = [
                self._session_nodes_cache[nid]
                for nid in requested_nodeids
                if nid in self._session_nodes_cache
            ]
        else:
            for m in cmd.get("modules", []):
                rel_path = m["rel_path"]
                if rel_path in self._collected_modules_cache or rel_path in self._failed_modules_cache:
                    continue
                try:
                    nodes, desel = self._collect_module_nodes(
                        rel_path=rel_path,
                        abs_path=m["abs_path"],
                        rewritten_source=m.get("rewritten_source"),
                        conftests=m.get("conftests", []),
                        allowed_base_nodeids=m.get("allowed_base_nodeids", []),
                        node_selectors=m.get("node_selectors", []),
                        apply_hooks=True,
                        kind=m.get("kind", "python_test"),
                    )
                    self._collected_modules_cache[rel_path] = {n.nodeid: n for n in nodes}
                    if desel > 0:
                        self._modules_with_deselection.add(rel_path)
                        module_deselected.append((rel_path, desel))
                except BaseException as exc:
                    self._failed_modules_cache.add(rel_path)
                    rec = self._collect_exception_record(rel_path, exc)
                    rec["event"] = "test_result"
                    self.send(rec)

            nodes_to_run = []
            for nid in requested_nodeids:
                rel_path = nid.split("::", 1)[0]
                mod_map = self._collected_modules_cache.get(rel_path)
                if mod_map is not None and nid in mod_map:
                    nodes_to_run.append(mod_map[nid])
                else:
                    for cmap in self._collected_modules_cache.values():
                        if nid in cmap:
                            nodes_to_run.append(cmap[nid])
                            break
                    else:
                        if mod_map is not None and rel_path not in self._modules_with_deselection:
                            self.send(_missing_nodeid_record(nid))

        self._execute_node_list(nodes_to_run, skip_set, reruns, maxfail_rem, whole_session=False)
        if self.cov_tracer is not None:
            self.cov_tracer.flush()
        self.send(
            {
                "event": "items_done",
                "deselected": 0,
                "module_deselected": module_deselected,
            }
        )

    def handle_log_report(self, cmd: Dict[str, Any]) -> None:
        """Controller-side `pytest_runtest_logreport(report)` for reports streamed from workers."""
        data = (cmd or {}).get("report") or {}
        nodeid = str(data.get("nodeid") or "")
        raw_loc = data.get("location")
        if isinstance(raw_loc, (list, tuple)) and len(raw_loc) == 3:
            location = (str(raw_loc[0]), raw_loc[1], str(raw_loc[2]))
        else:
            location = (nodeid.split("::", 1)[0], None, nodeid)
        rep = _TestReport(
            nodeid=nodeid,
            location=location,
            keywords=dict(data.get("keywords") or {}),
            outcome=str(data.get("outcome") or "passed"),
            longrepr=data.get("longrepr") or "",
            when=str(data.get("when") or "call"),
            duration=float(data.get("duration") or 0.0),
            user_properties=[tuple(p) for p in (data.get("user_properties") or ())],
            sections=[(str(k), str(v)) for k, v in (data.get("sections") or ())],
            wasxfail=data.get("wasxfail"),
            capstdout=str(data.get("capstdout") or ""),
            capstderr=str(data.get("capstderr") or ""),
            caplog=str(data.get("caplog") or ""),
            message=str(data.get("message") or ""),
            reason=data.get("reason"),
        )
        for key, value in data.get("extras") or ():
            rep.__dict__[key] = value

        if self.session is not None and rep.failed and not hasattr(rep, "wasxfail"):
            self.session.testsfailed += 1

        if self.hook_manager.has_hooks("pytest_runtest_logreport"):
            try:
                self.hook_manager.call_hook(
                    "pytest_runtest_logreport",
                    {"report": rep},
                    allowed_conftest_ids=self._conftest_ids_for_nodeid(nodeid),
                )
            except Exception:
                import traceback

                traceback.print_exc(file=sys.__stderr__)
        self.send({"event": "log_report_done"})

    def handle_teardown_session(self, cmd: Optional[Dict[str, Any]] = None) -> None:
        cmd_dict = cmd or {}
        exitstatus = int(cmd_dict.get("exitstatus", 0))
        errors: List[Dict[str, Any]] = []
        for scope in ("class", "module", "package", "session"):
            keys = list(
                dict.fromkeys(
                    list(self.scope_finalizers[scope].keys())
                    + list(self.scope_entries[scope].keys())
                )
            )
            for k in keys:
                for sc, exc, tb in self._teardown_scope(scope, k):
                    msg, lr = _format_traceback(type(exc), exc, tb, self.tb_style, self.rootdir)
                    errors.append(
                        {
                            "event": "test_result",
                            "nodeid": f"{sc}::{k}",
                            "outcome": "error",
                            "duration_ms": 0.0,
                            "setup_duration_ms": 0.0,
                            "teardown_duration_ms": 0.0,
                            "phase": "teardown",
                            "message": msg,
                            "longrepr": lr,
                            "stdout": "",
                            "stderr": "",
                            "reruns": 0,
                            "reason": None,
                            "is_subtest": False,
                            "subtest_context": None,
                            "subtest_passed_count": 0,
                        }
                    )

        if errors and exitstatus == 0:
            exitstatus = 1

        need_exit_enum = (
            "pytest" in sys.modules
            or self.hook_manager.has_hooks("pytest_sessionfinish")
            or self.hook_manager.has_hooks("pytest_terminal_summary")
        )
        exit_code_val = _coerce_exit_code(exitstatus) if need_exit_enum else exitstatus
        session_exitstatus: Optional[int] = None

        # Run `pytest_sessionfinish(session, exitstatus)` then `pytest_unconfigure(config)`
        if self._session_started and self.session is not None:
            if cmd_dict.get("testscollected") is not None:
                self.session.testscollected = int(cmd_dict["testscollected"])
            if cmd_dict.get("testsfailed") is not None:
                self.session.testsfailed = int(cmd_dict["testsfailed"])
            self.session.exitstatus = exit_code_val
            try:
                self.hook_manager.call_hook(
                    "pytest_sessionfinish",
                    {"session": self.session, "exitstatus": exit_code_val},
                    lifo=True,
                )
            except self.exit_types as exc:
                rc = getattr(exc, "returncode", None)
                self.session.exitstatus = int(rc) if rc is not None else 2
                sys.stderr.write(f"{type(exc).__name__}: {exc}\n")
            except BaseException as exc:
                msg, lr = _format_traceback(type(exc), exc, exc.__traceback__, self.tb_style, self.rootdir)
                errors.append(
                    {
                        "event": "test_result",
                        "nodeid": "pytest_sessionfinish",
                        "outcome": "error",
                        "duration_ms": 0.0,
                        "setup_duration_ms": 0.0,
                        "teardown_duration_ms": 0.0,
                        "phase": "teardown",
                        "message": msg,
                        "longrepr": lr,
                        "stdout": "",
                        "stderr": "",
                        "reruns": 0,
                        "reason": None,
                        "is_subtest": False,
                        "subtest_context": None,
                        "subtest_passed_count": 0,
                    }
                )
            try:
                final_code = int(self.session.exitstatus)
            except (TypeError, ValueError):
                final_code = exitstatus
            if final_code != exitstatus:
                session_exitstatus = final_code
            self._session_started = False

        # `pytest_terminal_summary` runs after sessionfinish, before unconfigure (as in pytest).
        # The host sends final results only to the one worker it picked to run it.
        terminal_summary = ""
        summary_results = cmd_dict.get("summary_results")
        if summary_results is not None and self.hook_manager.has_hooks("pytest_terminal_summary"):
            from kyto_worker.terminal import _TerminalReporter, build_stats

            reporter = _TerminalReporter(self.config_obj, build_stats(summary_results))
            try:
                self.hook_manager.call_hook(
                    "pytest_terminal_summary",
                    {
                        "terminalreporter": reporter,
                        "exitstatus": exit_code_val,
                        "config": self.config_obj,
                    },
                    lifo=True,
                )
            except BaseException as exc:
                msg, lr = _format_traceback(type(exc), exc, exc.__traceback__, self.tb_style, self.rootdir)
                errors.append(_hook_error_record("pytest_terminal_summary", msg, lr))
            terminal_summary = reporter.getvalue()

        if self._configured and self.config_obj is not None:
            try:
                self.hook_manager.call_hook(
                    "pytest_unconfigure",
                    {"config": self.config_obj},
                    lifo=True,
                )
            except BaseException as exc:
                msg, lr = _format_traceback(type(exc), exc, exc.__traceback__, self.tb_style, self.rootdir)
                errors.append(
                    {
                        "event": "test_result",
                        "nodeid": "pytest_unconfigure",
                        "outcome": "error",
                        "duration_ms": 0.0,
                        "setup_duration_ms": 0.0,
                        "teardown_duration_ms": 0.0,
                        "phase": "teardown",
                        "message": msg,
                        "longrepr": lr,
                        "stdout": "",
                        "stderr": "",
                        "reruns": 0,
                        "reason": None,
                        "is_subtest": False,
                        "subtest_context": None,
                        "subtest_passed_count": 0,
                    }
                )
            self._configured = False

        if self._orig_showwarning is not None:
            warnings.showwarning = self._orig_showwarning
            self._orig_showwarning = None

        if self._orig_breakpointhook is not None:
            sys.breakpointhook = self._orig_breakpointhook
            self._orig_breakpointhook = None

        if self._persistent_caplog is not None:
            self._persistent_caplog.detach()
            self._persistent_caplog = None

        if self._live_log_handler is not None:
            import logging

            logging.getLogger().removeHandler(self._live_log_handler)
            self._live_log_handler = None
        if self._saved_root_log_level is not None:
            import logging

            logging.getLogger().setLevel(self._saved_root_log_level)
            self._saved_root_log_level = None

        if self.cov_tracer is not None:
            self.cov_tracer.stop()
            self.cov_tracer = None
        self._ctx_tracer = None

        if self._anyio_manager is not None:
            self._anyio_manager.close_all()
        if self._active_loop is not None and not self._active_loop.is_closed():
            self._active_loop.close()
        if self._tmp_path_factory is not None:
            self._tmp_path_factory.cleanup()
        done_payload: Dict[str, Any] = {
            "event": "session_done",
            "errors": errors,
            "terminal_summary": terminal_summary,
            "testsuite_properties": list(self._testsuite_properties),
        }
        if session_exitstatus is not None:
            done_payload["session_exitstatus"] = session_exitstatus
        self.send(done_payload)


def _coerce_exit_code(code: int) -> Any:
    """Return `pytest.ExitCode(code)` on Python 3.11+ (where `str(IntEnum)` is digits), else `int`."""
    if sys.version_info >= (3, 11):
        try:
            import pytest as _pt

            ec = getattr(_pt, "ExitCode", None)
            if ec is not None:
                return ec(code)
        except Exception:
            pass
    return code


def _fixture_info(fd: Any, baseid: str, builtin: bool, config: Any, rootdir: str) -> Dict[str, Any]:
    """One `--fixtures` entry; the location is `path:line` of the first decorator, as pytest shows."""
    func = fd.func
    try:
        func = inspect.unwrap(func)
    except Exception:
        pass
    location = ""
    if not builtin:
        try:
            path = inspect.getfile(func)
            try:
                path = os.path.relpath(path, rootdir)
            except ValueError:
                pass
            location = f"{path.replace(os.sep, '/')}:{func.__code__.co_firstlineno}"
        except Exception:
            location = ""
    try:
        scope = fd.resolve_scope(config)
    except Exception:
        scope = "function"
    return {
        "name": fd.name,
        "scope": scope,
        "location": location,
        "module": getattr(func, "__module__", None) or "",
        "baseid": baseid,
        "builtin": builtin,
        "doc": inspect.getdoc(func) or "",
    }


def _collect_result_record(
    nodeid: str,
    outcome: str,
    msg: str,
    longrepr: str,
    reason: Optional[str],
) -> Dict[str, Any]:
    return {
        "nodeid": nodeid,
        "outcome": outcome,
        "duration_ms": 0.0,
        "setup_duration_ms": 0.0,
        "teardown_duration_ms": 0.0,
        "phase": "collect",
        "message": msg,
        "longrepr": longrepr,
        "stdout": "",
        "stderr": "",
        "caplog": "",
        "reruns": 0,
        "reason": reason,
        "location": None,
        "is_subtest": False,
        "subtest_context": None,
        "subtest_passed_count": 0,
    }


def _hook_error_record(nodeid: str, msg: str, longrepr: str) -> Dict[str, Any]:
    return {
        "event": "test_result",
        "nodeid": nodeid,
        "outcome": "error",
        "duration_ms": 0.0,
        "setup_duration_ms": 0.0,
        "teardown_duration_ms": 0.0,
        "phase": "teardown",
        "message": msg,
        "longrepr": longrepr,
        "stdout": "",
        "stderr": "",
        "reruns": 0,
        "reason": None,
        "is_subtest": False,
        "subtest_context": None,
        "subtest_passed_count": 0,
    }


def _missing_nodeid_record(nodeid: str) -> Dict[str, Any]:
    """A scheduled test that runtime collection did not produce. Reported, never silently dropped."""
    msg = (
        f"kyto scheduled {nodeid} from static discovery, but importing the module did not produce it "
        "(static and runtime test ids disagree). Please report this as a kyto bug; `--no-cache` may help."
    )
    rec = _collect_result_record(nodeid, "error", msg, msg, None)
    rec["event"] = "test_result"
    return rec
