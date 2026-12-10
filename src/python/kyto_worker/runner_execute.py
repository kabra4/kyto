"""Runner mixin: skip/xfail marks, reports and single test execution."""

from __future__ import annotations

import bdb
import contextvars
import inspect
import os
import sys
import time
import traceback
import warnings
from typing import Any, Dict, List, Optional, Tuple

from kyto_worker.async_runtime import (
    AsyncFailed,
    UNSUPPORTED_ASYNC_TEST_MSG,
    _check_anyio_exception_group,
    _extract_anyio_backend_and_options,
    _parse_asyncio_marker,
    _warning_cls,
)
from kyto_worker.capture import _CapSys
from kyto_worker.doctest_runner import (
    _MultipleDoctestFailures,
    check_all_skipped,
    format_doctest_failure,
    is_doctest_failure,
)
from kyto_worker.fail_slow import apply_to_report as apply_fail_slow
from kyto_worker.fail_slow import resolve_limits as resolve_fail_slow_limits
from kyto_worker.fixtures import SCOPE_ORDER, _FixtureDef
from kyto_worker.log_capture import _CapLog
from kyto_worker.nodes import _CallInfo, _TestNode, _TestReport
from kyto_worker.outcomes import _KytoSkipped, _KytoXFailed
from kyto_worker.session_helpers import _reseed_random
from kyto_worker.shim_types import _ShimExceptionInfo
from kyto_worker.subtests import _Subtests
from kyto_worker.tracebacks import _format_traceback
from kyto_worker.warnings_util import _apply_parsed_warning_filters


class _RunnerExecuteMixin:
    # ---- Marker Evaluation (skip, skipif, xfail) ----

    def _check_skip_marks(self, node: _TestNode) -> Optional[str]:
        for m in node.own_markers:
            if m.name == "skip":
                reason = m.kwargs.get("reason")
                if reason is None and m.args:
                    reason = str(m.args[0])
                return reason or "unconditional skip"
            if m.name == "skipif":
                cond = m.args[0] if m.args else m.kwargs.get("condition", False)
                if isinstance(cond, str):
                    cond = bool(eval(cond, vars(node.module) if node.module is not None else {}))
                if cond:
                    reason = m.kwargs.get("reason")
                    if reason is None and len(m.args) > 1:
                        reason = str(m.args[1])
                    return reason or f"condition: {m.args[0] if m.args else ''}"
        return None

    def _get_xfail_mark(self, node: _TestNode) -> Optional[Dict[str, Any]]:
        for m in reversed(node.own_markers):
            if m.name == "xfail":
                cond = m.args[0] if m.args else m.kwargs.get("condition", True)
                if isinstance(cond, str):
                    cond = bool(eval(cond, vars(node.module) if node.module is not None else {}))
                if not cond:
                    continue
                reason = m.kwargs.get("reason")
                if reason is None and len(m.args) > 1:
                    reason = str(m.args[1])
                return {
                    "reason": reason or "",
                    "strict": bool(m.kwargs.get("strict", self.xfail_strict)),
                    "run": bool(m.kwargs.get("run", True)),
                    "raises": m.kwargs.get("raises", None),
                }
        return None

    # ---- Report Building (`pytest_runtest_makereport`) ----

    def _default_make_report(
        self,
        item: _TestNode,
        call: _CallInfo,
        xfail_info: Optional[Dict[str, Any]] = None,
        capstdout: str = "",
        capstderr: str = "",
        caplog: str = "",
        subtest_fail_msg: Optional[str] = None,
    ) -> _TestReport:
        when = call.when
        excinfo = call.excinfo
        outcome = "passed"
        longrepr: Any = ""
        message = ""
        reason: Optional[str] = None
        wasxfail: Optional[str] = None

        if excinfo is None:
            if subtest_fail_msg is not None and when == "call":
                outcome = "failed"
                message = subtest_fail_msg
                longrepr = subtest_fail_msg
            elif xfail_info is not None and when == "call":
                if xfail_info["strict"]:
                    outcome = "failed"
                    reason = xfail_info["reason"]
                    message = f"[XPASS(strict)] {reason}" if reason else "[XPASS(strict)]"
                    longrepr = message
                else:
                    outcome = "passed"
                    reason = xfail_info["reason"]
                    wasxfail = reason or "xpassed"
        else:
            exc = excinfo.value
            assert exc is not None
            if isinstance(exc, self.skipped_types):
                outcome = "skipped"
                reason = getattr(exc, "msg", None) or str(exc) or "skipped"
                message = reason
                longrepr = reason
            elif isinstance(exc, self.xfailed_types):
                outcome = "skipped"
                reason = getattr(exc, "msg", None) or str(exc) or "xfail"
                message = reason
                wasxfail = reason
                longrepr = reason
            elif isinstance(exc, self.exit_types):
                outcome = "failed"
                message = f"Exit: {exc}"
                longrepr = message
            elif xfail_info is not None and when == "call":
                expected_raises = xfail_info["raises"]
                if expected_raises is None or isinstance(exc, expected_raises):
                    outcome = "skipped"
                    reason = xfail_info["reason"] or str(exc) or "xfail"
                    message = reason
                    wasxfail = reason
                    longrepr = reason
                else:
                    outcome = "failed"
                    message, longrepr = _format_traceback(
                        type(exc), exc, exc.__traceback__, self.tb_style, self.rootdir
                    )
            elif is_doctest_failure(exc):
                outcome = "failed"
                message, longrepr = format_doctest_failure(exc, self.doctest_report)
            else:
                outcome = "failed"
                message, longrepr = _format_traceback(
                    type(exc), exc, exc.__traceback__, self.tb_style, self.rootdir
                )

        return _TestReport(
            nodeid=item.nodeid,
            location=item.location,
            keywords=item.keywords,
            outcome=outcome,
            longrepr=longrepr,
            when=when,
            duration=call.duration,
            user_properties=item.user_properties,
            wasxfail=wasxfail,
            capstdout=capstdout,
            capstderr=capstderr,
            caplog=caplog,
            message=message,
            reason=reason,
        )

    def _invoke_makereport(
        self,
        item: _TestNode,
        call: _CallInfo,
        xfail_info: Optional[Dict[str, Any]] = None,
        capstdout: str = "",
        capstderr: str = "",
        caplog: str = "",
        subtest_fail_msg: Optional[str] = None,
    ) -> _TestReport:
        def _default(item: _TestNode = item, call: _CallInfo = call) -> _TestReport:
            return self._default_make_report(
                item,
                call,
                xfail_info=xfail_info,
                capstdout=capstdout,
                capstderr=capstderr,
                caplog=caplog,
                subtest_fail_msg=subtest_fail_msg,
            )

        if not self.hook_manager.has_hooks("pytest_runtest_makereport"):
            rep = _default()
        else:
            rep = self.hook_manager.call_hook(
                "pytest_runtest_makereport",
                {"item": item, "call": call},
                firstresult=True,
                default_impl=_default,
                lifo=True,
            )
            if rep is None:
                rep = _default()
        apply_fail_slow(rep, call, getattr(item, "_fail_slow_limits", None))
        self._log_report(item, rep)
        return rep

    def _log_report(self, item: _TestNode, rep: _TestReport) -> None:
        """`pytest_runtest_logreport(report)`; a failing hook is printed, not fatal (pytest: INTERNALERROR)."""
        if self.hook_manager.has_hooks("pytest_runtest_logreport"):
            try:
                self.hook_manager.call_hook(
                    "pytest_runtest_logreport",
                    {"report": rep},
                    allowed_conftest_ids=self._conftest_ids(item._conftests),
                )
            except Exception:
                traceback.print_exc(file=sys.__stderr__)
        if self.emit_logreports:
            self.send(_serialize_log_report(rep))

    def _log_item_hook(self, hook_name: str, node: _TestNode) -> None:
        """`pytest_runtest_logstart` / `pytest_runtest_logfinish(nodeid, location)`."""
        if not self.hook_manager.has_hooks(hook_name):
            return
        try:
            self.hook_manager.call_hook(
                hook_name,
                {"nodeid": node.nodeid, "location": node.location},
                allowed_conftest_ids=self._conftest_ids(node._conftests),
            )
        except Exception:
            traceback.print_exc(file=sys.__stderr__)

    def _call_runtest_hook(self, hook_name: str, node: _TestNode, default: Any, **extra: Any) -> None:
        """Run `pytest_runtest_{setup,call,teardown}`; kyto's own phase work is the default impl.

        Conftest impls run before it (pytest's built-in impl is registered first, so LIFO runs it
        last); wrappers wrap all of it. Exceptions raised here become the phase's exception.
        """
        if not self.hook_manager.has_hooks(hook_name):
            default()
            return
        self.hook_manager.call_hook(
            hook_name,
            {"item": node, **extra},
            default_impl=lambda **_kw: default(),
            lifo=True,
            allowed_conftest_ids=self._active_conftest_ids,
        )

    # ---- Execute a Single Test Item ----

    def _run_single_node(
        self,
        node: _TestNode,
        conftests: List[Dict[str, Any]],
        ut_class_setup_done: Dict[type, bool],
        next_node: Optional[_TestNode] = None,
        is_last_in_session: bool = False,
    ) -> Tuple[Dict[str, Any], List[Dict[str, Any]]]:
        node_loc = (
            f"{node.rel_path}:{node.location[1] + 1}"
            if node.location[1] is not None
            else node.nodeid
        )

        # 1. Check static skip / skipif markers before setup!
        skip_reason = self._check_skip_marks(node)
        if skip_reason is not None:
            now = time.perf_counter()
            skip_exc = _KytoSkipped(skip_reason)
            s_call = _CallInfo("setup", _ShimExceptionInfo(_KytoSkipped, skip_exc, None), now, now)
            rep_s = self._invoke_makereport(node, s_call)
            t_call = _CallInfo("teardown", None, now, now)
            self._invoke_makereport(node, t_call)
            return (
                {
                    "event": "test_result",
                    "nodeid": node.nodeid,
                    "outcome": "skipped" if rep_s.skipped else ("passed" if rep_s.passed else "error"),
                    "duration_ms": 0.0,
                    "setup_duration_ms": 0.0,
                    "teardown_duration_ms": 0.0,
                    "phase": "setup",
                    "message": rep_s._message or skip_reason,
                    "longrepr": "" if rep_s.skipped else rep_s.longreprtext,
                    "stdout": "",
                    "stderr": "",
                    "caplog": "",
                    "reruns": 0,
                    "reason": rep_s._reason or skip_reason,
                    "location": node_loc,
                    "is_subtest": False,
                    "subtest_context": None,
                    "subtest_passed_count": 0,
                    "user_properties": [(str(k), str(v)) for k, v in node.user_properties],
                    "xml_attributes": list(node._xml_attributes),
                },
                [],
            )

        xfail_info = self._get_xfail_mark(node)
        if xfail_info is not None and not xfail_info["run"]:
            now = time.perf_counter()
            xf_reason = xfail_info["reason"] or "[NOTRUN]"
            xf_exc = _KytoXFailed(xf_reason)
            s_call = _CallInfo("setup", _ShimExceptionInfo(_KytoXFailed, xf_exc, None), now, now)
            self._invoke_makereport(node, s_call, xfail_info=xfail_info)
            t_call = _CallInfo("teardown", None, now, now)
            self._invoke_makereport(node, t_call)
            return (
                {
                    "event": "test_result",
                    "nodeid": node.nodeid,
                    "outcome": "xfailed",
                    "duration_ms": 0.0,
                    "setup_duration_ms": 0.0,
                    "teardown_duration_ms": 0.0,
                    "phase": "setup",
                    "message": xf_reason,
                    "longrepr": "",
                    "stdout": "",
                    "stderr": "",
                    "caplog": "",
                    "reruns": 0,
                    "reason": xf_reason,
                    "location": node_loc,
                    "is_subtest": False,
                    "subtest_context": None,
                    "subtest_passed_count": 0,
                    "user_properties": [(str(k), str(v)) for k, v in node.user_properties],
                    "xml_attributes": list(node._xml_attributes),
                },
                [],
            )

        # Scope transition (tears down old class/module/package fixtures if changed)
        pkg_key = os.path.dirname(node.abs_path)
        cls_key = (
            (node.abs_path, node.cls.__name__)
            if node.cls is not None
            else (node.abs_path, "__fn__", node.nodeid)
        )
        prev_keys = dict(self.active_scope_keys)
        prev_td_errors = self._teardown_stale_param_fixtures(node)
        prev_td_errors.extend(self._transition_scopes(pkg_key, node.abs_path, cls_key))
        for sc, exc, tb in prev_td_errors:
            msg, lr = _format_traceback(type(exc), exc, tb, self.tb_style, self.rootdir)
            self.send(
                {
                    "event": "test_result",
                    "nodeid": f"{sc}::{prev_keys.get(sc, sc)}",
                    "outcome": "error",
                    "duration_ms": 0.0,
                    "setup_duration_ms": 0.0,
                    "teardown_duration_ms": 0.0,
                    "phase": "teardown",
                    "message": msg,
                    "longrepr": lr,
                    "stdout": "",
                    "stderr": "",
                    "caplog": "",
                    "reruns": 0,
                    "reason": None,
                    "is_subtest": False,
                    "subtest_context": None,
                    "subtest_passed_count": 0,
                }
            )
        self.active_scope_keys["function"] = node.nodeid

        self._current_fixture_map, self._current_autouse_tops = (
            self._collect_fixture_map_with_autouse(conftests, node.module, node.cls)
        )

        node._instance = None
        prev_active_cfs = self._active_conftest_ids
        self._active_conftest_ids = self._conftest_ids(conftests)

        need_phase_capture = (
            self.emit_logreports
            or self.hook_manager.has_hooks("pytest_runtest_makereport")
            or self.hook_manager.has_hooks("pytest_runtest_logreport")
        )

        # Start sys capture & per-test log capture
        capsys_handle: Optional[_CapSys] = None
        if self.capture:
            capsys_handle = _CapSys()
            capsys_handle.start()
            self._active_capsys = capsys_handle

        caplog_handle = _CapLog(
            level=self._log_level,
            fmt=self._log_format,
            datefmt=self._log_date_format,
        )
        self._active_caplog = caplog_handle

        subtests_obj = _Subtests(self, node)
        self._active_subtests = subtests_obj

        setup_ms = 0.0
        call_ms = 0.0
        teardown_ms = 0.0
        rep_setup: Optional[_TestReport] = None
        rep_call: Optional[_TestReport] = None
        rep_teardown: Optional[_TestReport] = None

        prev_warn_nodeid = self._current_warning_nodeid
        self._current_warning_nodeid = node.nodeid
        prev_buffer_warnings = self._buffer_warnings
        self._buffer_warnings = True
        prev_log_nodeid = self._current_log_nodeid
        self._current_log_nodeid = node.nodeid
        warn_ctx = warnings.catch_warnings()
        warn_ctx.__enter__()
        warnings.showwarning = self._showwarning_hook

        try:
            # ---- PHASE 1: SETUP ----
            self._current_log_phase = "setup"
            if self.randomly_seed is not None and self.randomly_reset_seed:
                _reseed_random(self.randomly_seed)

            t_setup0 = time.perf_counter()
            setup_excinfo: Optional[_ShimExceptionInfo] = None
            call_kwargs: Dict[str, Any] = {}
            node._fail_slow_limits = None
            try:
                self._call_runtest_hook(
                    "pytest_runtest_setup",
                    node,
                    lambda: self._setup_node(node, call_kwargs),
                )
            except BaseException as exc:
                if isinstance(exc, KeyboardInterrupt):
                    raise
                if isinstance(exc, bdb.BdbQuit):
                    self._pdb_quit_requested = True
                elif self.pdb_enabled and not isinstance(exc, self.skipped_types + self.xfailed_types):
                    self._enter_post_mortem(node, "setup", exc)
                setup_excinfo = _ShimExceptionInfo(type(exc), exc, exc.__traceback__)

            t_setup1 = time.perf_counter()
            setup_ms = (t_setup1 - t_setup0) * 1000.0
            setup_call = _CallInfo("setup", setup_excinfo, t_setup0, t_setup1)
            rep_setup = self._invoke_makereport(
                node,
                setup_call,
                xfail_info=xfail_info,
                capstdout=(capsys_handle._out.getvalue() if capsys_handle else "") if need_phase_capture else "",
                capstderr=(capsys_handle._err.getvalue() if capsys_handle else "") if need_phase_capture else "",
                caplog=caplog_handle.text if need_phase_capture else "",
            )

            # ---- PHASE 2: CALL (only if setup passed) ----
            if rep_setup.passed:
                self._current_log_phase = "call"
                if self.setup_show:
                    used = sorted(getattr(node, "fixturenames", None) or [])
                    used_txt = f" (fixtures used: {', '.join(used)})" if used else ""
                    self._send_setup_show(f"{' ' * 8}{node.nodeid}{used_txt}")
                if self.randomly_seed is not None and self.randomly_reset_seed:
                    _reseed_random(self.randomly_seed)

                t_call0 = time.perf_counter()
                call_excinfo: Optional[_ShimExceptionInfo] = None
                call_result: Any = None
                call_out: List[Any] = [None]
                try:
                    self._call_runtest_hook(
                        "pytest_runtest_call",
                        node,
                        lambda: call_out.__setitem__(
                            0, self._call_node(node, call_kwargs, ut_class_setup_done, subtests_obj)
                        ),
                    )
                    call_result = call_out[0]
                except BaseException as exc:
                    if isinstance(exc, KeyboardInterrupt):
                        raise
                    if isinstance(exc, bdb.BdbQuit):
                        self._pdb_quit_requested = True
                    elif self.pdb_enabled and not isinstance(exc, self.skipped_types + self.xfailed_types):
                        expected_xfail = xfail_info is not None and (
                            xfail_info["raises"] is None or isinstance(exc, xfail_info["raises"])
                        )
                        if not expected_xfail:
                            self._enter_post_mortem(node, "call", exc)
                    call_excinfo = _ShimExceptionInfo(type(exc), exc, exc.__traceback__)

                t_call1 = time.perf_counter()
                call_ms = (t_call1 - t_call0) * 1000.0
                subtest_fail_msg = None
                if call_excinfo is None and subtests_obj.failed_count > 0:
                    n_sf = subtests_obj.failed_count
                    subtest_fail_msg = f"contains {n_sf} failed subtest{'s' if n_sf != 1 else ''}"
                call_info = _CallInfo("call", call_excinfo, t_call0, t_call1, result=call_result)
                # Invoking makereport BEFORE teardown lets fixtures read `request.node.rep_call`!
                rep_call = self._invoke_makereport(
                    node,
                    call_info,
                    xfail_info=xfail_info,
                    capstdout=(capsys_handle._out.getvalue() if capsys_handle else "") if need_phase_capture else "",
                    capstderr=(capsys_handle._err.getvalue() if capsys_handle else "") if need_phase_capture else "",
                    caplog=caplog_handle.text if need_phase_capture else "",
                    subtest_fail_msg=subtest_fail_msg,
                )
        finally:
            # ---- PHASE 3: TEARDOWN ----
            self._current_log_phase = "teardown"
            if self.randomly_seed is not None and self.randomly_reset_seed:
                _reseed_random(self.randomly_seed)

            t_td0 = time.perf_counter()
            td_errors: List[Any] = []
            td_ran = [False]

            def _do_teardown() -> None:
                td_ran[0] = True
                td_errors.extend(self._teardown_node(node, next_node, is_last_in_session))

            try:
                self._call_runtest_hook(
                    "pytest_runtest_teardown", node, _do_teardown, nextitem=next_node
                )
            except BaseException as exc:
                if isinstance(exc, KeyboardInterrupt):
                    raise
                td_errors.insert(0, ("function", exc, exc.__traceback__))
            if not td_ran[0]:
                # A hook raised before kyto's teardown ran: fixtures must still be torn down.
                _do_teardown()

            t_td1 = time.perf_counter()
            teardown_ms = (t_td1 - t_td0) * 1000.0

            td_excinfo: Optional[_ShimExceptionInfo] = None
            if td_errors:
                _, exc, tb = td_errors[0]
                if self.pdb_enabled and not isinstance(exc, (bdb.BdbQuit, KeyboardInterrupt)):
                    self._enter_post_mortem(node, "teardown", exc)
                td_excinfo = _ShimExceptionInfo(type(exc), exc, tb)

            td_call = _CallInfo("teardown", td_excinfo, t_td0, t_td1)
            rep_teardown = self._invoke_makereport(
                node,
                td_call,
                xfail_info=None,
                capstdout=(capsys_handle._out.getvalue() if capsys_handle else "") if need_phase_capture else "",
                capstderr=(capsys_handle._err.getvalue() if capsys_handle else "") if need_phase_capture else "",
                caplog=caplog_handle.text if need_phase_capture else "",
            )

            self._active_subtests = None
            captured_out = ""
            captured_err = ""
            if capsys_handle is not None:
                cap = capsys_handle.stop()
                captured_out = cap.out
                captured_err = cap.err
                self._active_capsys = None

            captured_log = caplog_handle.text
            caplog_handle.finish()
            self._active_caplog = None

            warn_ctx.__exit__(None, None, None)
            self._current_warning_nodeid = prev_warn_nodeid
            self._buffer_warnings = prev_buffer_warnings
            if not self._buffer_warnings:
                self._flush_buffered_warnings()
            self._current_log_nodeid = prev_log_nodeid
            self._active_conftest_ids = prev_active_cfs

        # Combine setup / call / teardown reports into Kyto's TestResultRecord
        outcome = "passed"
        phase = "call"
        message = ""
        longrepr = ""
        reason: Optional[str] = None
        phase_rep = rep_call

        if rep_setup is not None and not rep_setup.passed:
            phase_rep = rep_setup
            phase = "setup"
            if rep_setup.skipped:
                if getattr(rep_setup, "wasxfail", None) is not None:
                    outcome = "xfailed"
                else:
                    outcome = "skipped"
                reason = rep_setup._reason or rep_setup._message or rep_setup.longreprtext or "skipped"
                message = reason
                longrepr = ""
            else:
                outcome = "error"
                message = rep_setup._message or rep_setup.longreprtext.splitlines()[0] if rep_setup.longreprtext else "setup error"
                longrepr = rep_setup.longreprtext
        elif rep_call is not None:
            phase = "call"
            wasxfail = getattr(rep_call, "wasxfail", None)
            if rep_call.passed:
                if wasxfail is not None:
                    outcome = "xpassed"
                    reason = rep_call._reason if rep_call._reason is not None else wasxfail
                else:
                    outcome = "passed"
            elif rep_call.skipped:
                if wasxfail is not None:
                    outcome = "xfailed"
                    reason = rep_call._reason or wasxfail
                else:
                    outcome = "skipped"
                    reason = rep_call._reason or rep_call._message or rep_call.longreprtext or "skipped"
                message = reason or ""
                longrepr = ""
            else:
                outcome = "failed"
                message = rep_call._message or (rep_call.longreprtext.splitlines()[0] if rep_call.longreprtext else "failed")
                longrepr = rep_call.longreprtext

        if rep_teardown is not None and rep_teardown.failed and outcome == "passed":
            phase_rep = rep_teardown
            phase = "teardown"
            outcome = "error"
            message = rep_teardown._message or (rep_teardown.longreprtext.splitlines()[0] if rep_teardown.longreprtext else "teardown error")
            longrepr = rep_teardown.longreprtext

        if self.session is not None and outcome in ("failed", "error"):
            self.session.testsfailed += 1

        parent_rec = {
            "event": "test_result",
            "nodeid": node.nodeid,
            "outcome": outcome,
            "duration_ms": call_ms,
            "setup_duration_ms": setup_ms,
            "teardown_duration_ms": teardown_ms,
            "phase": phase,
            "message": message,
            "longrepr": longrepr,
            "stdout": captured_out,
            "stderr": captured_err,
            "caplog": captured_log,
            "reruns": 0,
            "reason": reason,
            "location": node_loc,
            "is_subtest": False,
            "subtest_context": None,
            "subtest_passed_count": subtests_obj.passed_count,
            "user_properties": [(str(k), str(v)) for k, v in node.user_properties],
            "xml_attributes": list(node._xml_attributes),
        }
        sections = _plugin_sections(phase_rep)
        if sections:
            parent_rec["sections"] = sections
        extras = _report_extras(rep_setup, rep_call, rep_teardown)
        if extras:
            parent_rec["report_extras"] = extras
        return parent_rec, subtests_obj.records

    def _setup_node(self, node: _TestNode, call_kwargs: Dict[str, Any]) -> None:
        """kyto's own setup phase: marks, xunit hooks, autouse/usefixtures and test arguments."""
        # Built-in `pytest-fail-slow`: its marks win over `--fail-slow` / `--fail-slow-setup`.
        node._fail_slow_limits = resolve_fail_slow_limits(node, self.fail_slow, self.fail_slow_setup)

        # 0. Apply `@pytest.mark.filterwarnings(...)` marks (module -> class -> function -> param)
        mark_filters: List[str] = []
        for m in node.own_markers:
            if m.name == "filterwarnings":
                for arg in m.args:
                    mark_filters.append(str(arg))
        if mark_filters:
            _apply_parsed_warning_filters(mark_filters)

        # 1. Run module/class xunit hooks & unittest class/module hooks in proper scope order
        if not node.is_doctest:
            self._ensure_xunit_module_setup(node)
            if node.cls is not None:
                if node.is_unittest and self._django_plugin is not None:
                    self._django_plugin.setup_unittest_class(node)
                self._ensure_xunit_class_setup(node)

        # 1b. Fixtures a mark requests (`freeze_time` -> `freezer`, ...) set up first, as the
        #     plugins' `item.fixturenames.insert(0, ...)` does in pytest.
        if self._marker_fixtures and not node.is_doctest and not node.is_unittest:
            for mark_name, fx_name in self._marker_fixtures:
                if node.get_closest_marker(mark_name) is not None:
                    if fx_name not in node.fixturenames:
                        node.fixturenames.insert(0, fx_name)
                    self.resolve_fixture(fx_name, node, requesting_scope="function")

        # 2. Run autouse fixtures in scope order (session -> package -> module -> class -> function)
        if self._current_autouse_tops is not None:
            for fd in self._current_autouse_tops:
                self.resolve_fixture(fd.name, node, requesting_scope="function")
        else:
            autouse_tops: List[_FixtureDef] = []
            for stack in self._current_fixture_map.values():
                if any(fd.autouse for fd in stack):
                    autouse_tops.append(stack[-1])
            autouse_tops.sort(
                key=lambda fd: (SCOPE_ORDER[fd.resolve_scope(self.config_obj)], fd.owner_order),
            )
            for fd in autouse_tops:
                self.resolve_fixture(fd.name, node, requesting_scope="function")

        # 3. Run `@pytest.mark.usefixtures(...)`
        for m in node.own_markers:
            if m.name == "usefixtures":
                for fx_name in m.args:
                    self.resolve_fixture(str(fx_name), node, requesting_scope="function")

        if node.is_doctest and node._doctest_obj is not None:
            globs = dict(node._doctest_orig_globs)
            globs["getfixture"] = lambda name: self.resolve_fixture(
                name, node, requesting_scope="function"
            )
            if "doctest_namespace" in self._current_fixture_map:
                ns = self.resolve_fixture("doctest_namespace", node, requesting_scope="function")
                if isinstance(ns, dict):
                    globs.update(ns)
            node._doctest_obj.globs = globs
            return

        # 3b. Ensure async runtime fixtures (`anyio_backend` or `_{loop_scope}_scoped_runner`) are set up
        if not node.is_unittest:
            if not self.anyio_disabled and "anyio_backend" in node.fixturenames:
                self.resolve_fixture("anyio_backend", node, requesting_scope="function")
            elif not self.asyncio_disabled and node._is_asyncio_item and inspect.iscoroutinefunction(node.function):
                asyncio_mark = node.get_closest_marker("asyncio")
                explicit_ls = (
                    _parse_asyncio_marker(asyncio_mark, node.nodeid)
                    if asyncio_mark is not None
                    else None
                )
                loop_scope = explicit_ls or self.asyncio_default_test_loop_scope
                runner_name = f"_{loop_scope}_scoped_runner"
                if runner_name not in node.fixturenames:
                    node.fixturenames.append(runner_name)
                self.resolve_fixture(runner_name, node, requesting_scope="function")

        # 4. Resolve test function arguments
        is_static_method = False
        if node.cls is not None:
            for bcls in node.cls.__mro__:
                if node.originalname in bcls.__dict__:
                    is_static_method = isinstance(bcls.__dict__[node.originalname], staticmethod)
                    break
        fn_argnames = self._get_func_argnames(
            node.function, is_method=(node.cls is not None and not is_static_method)
        )
        if not node.is_unittest:
            for aname in fn_argnames:
                call_kwargs[aname] = self.resolve_fixture(aname, node, requesting_scope="function")
        else:
            for aname in fn_argnames:
                if aname in node.callspec_params:
                    call_kwargs[aname] = node.callspec_params[aname]

        # 5. Run function/method xunit setup hooks (in SETUP phase so errors report as setup ERROR!)
        if not node.is_unittest:
            self._run_xunit_func_setup(node)

    def _call_node(
        self,
        node: _TestNode,
        call_kwargs: Dict[str, Any],
        ut_class_setup_done: Dict[type, bool],
        subtests_obj: _Subtests,
    ) -> Any:
        """kyto's own call phase: run the test function and return its result."""
        if node.is_doctest and node._doctest_obj is not None and node._doctest_runner is not None:
            check_all_skipped(node._doctest_obj)
            failures: List[Any] = []
            node._doctest_runner.run(node._doctest_obj, out=failures)
            if failures:
                raise _MultipleDoctestFailures(failures)
            return None
        if node.is_unittest and node.cls is not None:
            self._run_unittest_method(node, call_kwargs, ut_class_setup_done, subtests_obj)
            return None
        if node.cls is not None:
            inst = node.get_class_instance()
            target_fn = getattr(inst, node.originalname)
        else:
            target_fn = node.function

        is_coro = inspect.iscoroutinefunction(target_fn)
        is_agen = inspect.isasyncgenfunction(target_fn)

        if (
            not is_coro
            and not is_agen
            and not self.asyncio_disabled
            and node.get_closest_marker("asyncio") is not None
        ):
            warnings.warn(
                _warning_cls("PytestWarning", UserWarning)(
                    f"The test {node.nodeid} is marked with '@pytest.mark.asyncio' "
                    "but it is not an async function. "
                    "Please remove the asyncio mark. "
                    "If the test is not marked explicitly, "
                    "check for global marks applied via 'pytestmark'."
                ),
                stacklevel=1,
            )

        if self.trace_enabled and not is_coro:
            dbg = self._make_pdb_instance()
            return dbg.runcall(target_fn, **call_kwargs)
        if is_coro:
            if not self.anyio_disabled and "anyio_backend" in node.fixturenames:
                backend_val = self.resolve_fixture("anyio_backend", node, requesting_scope="function")
                backend_name, backend_options = _extract_anyio_backend_and_options(backend_val)
                with self._anyio_manager.runner(backend_name, backend_options) as runner:
                    try:
                        runner.run_test(target_fn, call_kwargs)
                    except BaseException as exc:
                        _check_anyio_exception_group(exc, self.exit_types)
                        raise
                return None
            if not self.asyncio_disabled and node._is_asyncio_item:
                asyncio_mark = node.get_closest_marker("asyncio")
                explicit_ls = (
                    _parse_asyncio_marker(asyncio_mark, node.nodeid)
                    if asyncio_mark is not None
                    else None
                )
                loop_scope = explicit_ls or self.asyncio_default_test_loop_scope
                runner = self.resolve_fixture(
                    f"_{loop_scope}_scoped_runner", node, requesting_scope="function"
                )
                ctx = contextvars.copy_context()
                return runner.run(target_fn(**call_kwargs), context=ctx)
            raise AsyncFailed(UNSUPPORTED_ASYNC_TEST_MSG)

        res = target_fn(**call_kwargs)
        if inspect.isawaitable(res):
            if not self.anyio_disabled and "anyio_backend" in node.fixturenames:
                backend_val = self.resolve_fixture("anyio_backend", node, requesting_scope="function")
                backend_name, backend_options = _extract_anyio_backend_and_options(backend_val)

                async def _await_anyio(aw=res):
                    return await aw

                with self._anyio_manager.runner(backend_name, backend_options) as runner:
                    try:
                        runner.run_test(_await_anyio, {})
                    except BaseException as exc:
                        _check_anyio_exception_group(exc, self.exit_types)
                        raise
                return None
            if not self.asyncio_disabled:
                asyncio_mark = node.get_closest_marker("asyncio")
                if asyncio_mark is not None or self.effective_asyncio_mode == "auto":
                    explicit_ls = (
                        _parse_asyncio_marker(asyncio_mark, node.nodeid)
                        if asyncio_mark is not None
                        else None
                    )
                    loop_scope = explicit_ls or self.asyncio_default_test_loop_scope
                    runner = self.resolve_fixture(
                        f"_{loop_scope}_scoped_runner", node, requesting_scope="function"
                    )
                    ctx = contextvars.copy_context()
                    return runner.run(res, context=ctx)
            if inspect.iscoroutine(res):
                res.close()
            raise AsyncFailed(UNSUPPORTED_ASYNC_TEST_MSG)
        return res

    def _teardown_node(
        self, node: _TestNode, next_node: Optional[_TestNode], is_last_in_session: bool
    ) -> List[Any]:
        """kyto's own teardown phase: function fixtures plus scopes that end after this item."""
        td_errors = self._teardown_scope("function", node.nodeid)
        # In session mode, eagerly tear down scopes ending after this item so
        # session/module/class teardown runs before the final item's makereport:teardown
        # (matching pytest's exact lifecycle order!).
        if is_last_in_session:
            for sc_name in ("class", "module", "package", "session"):
                all_keys = list(
                    dict.fromkeys(
                        list(self.scope_finalizers[sc_name].keys())
                        + list(self.scope_entries[sc_name].keys())
                    )
                )
                for k in all_keys:
                    td_errors.extend(self._teardown_scope(sc_name, k))
                self.active_scope_keys[sc_name] = "session" if sc_name == "session" else None
        elif next_node is not None:
            td_errors.extend(self._teardown_stale_param_fixtures(next_node))
            next_pkg = os.path.dirname(next_node.abs_path)
            next_cls = (
                (next_node.abs_path, next_node.cls.__name__)
                if next_node.cls is not None
                else (next_node.abs_path, "__fn__", next_node.nodeid)
            )
            td_errors.extend(self._transition_scopes(next_pkg, next_node.abs_path, next_cls))
        return td_errors

    def _conftest_ids(self, conftests: List[Dict[str, Any]]) -> set:
        """Ids of the loaded conftest modules visible to an item (its hook scope, like pytest's ihook)."""
        if not conftests:
            return set()
        cf_key = (tuple(cf["abs_path"] for cf in conftests), len(self.conftest_cache))
        cached = self._conftest_ids_cache.get(cf_key)
        if cached is not None:
            return cached
        ids = set()
        for cf in conftests:
            mod = self.conftest_cache.get(self._cached_realpath(cf["abs_path"]))
            if mod is not None:
                ids.add(id(mod))
        self._conftest_ids_cache[cf_key] = ids
        return ids

    def _conftest_ids_for_nodeid(self, nodeid: str) -> set:
        """Ids of loaded ancestor conftests visible to `nodeid` on the controller."""
        rel_path = nodeid.split("::", 1)[0]
        target_path = os.path.realpath(os.path.join(self.rootdir, rel_path.replace("/", os.sep)))
        target_dir = os.path.dirname(target_path)
        ids = set()
        for cf_path, mod in self.conftest_cache.items():
            cf_dir = os.path.dirname(cf_path)
            try:
                if os.path.commonpath([cf_dir, target_dir]) == cf_dir:
                    ids.add(id(mod))
            except ValueError:
                pass
        return ids


# `_TestReport` attributes kyto sends itself; any other string attribute is a plugin's.
_REPORT_OWN_ATTRS = frozenset(
    {
        "nodeid", "location", "keywords", "outcome", "longrepr", "when", "duration",
        "user_properties", "sections", "wasxfail", "capstdout", "capstderr", "caplog",
        "_message", "_reason",
    }
)


def _plugin_sections(rep: Optional[_TestReport]) -> List[Tuple[str, str]]:
    """`report.sections` that plugins added (e.g. `Hypothesis`); kyto sends captured output apart."""
    if rep is None:
        return []
    return [
        (str(name), str(content))
        for name, content in getattr(rep, "sections", ())
        if not str(name).startswith("Captured ")
    ]


def _report_extras(*reps: Optional[_TestReport]) -> List[Tuple[str, str]]:
    """String attributes plugins set on the phase reports, for `pytest_terminal_summary`."""
    out: Dict[str, str] = {}
    for rep in reps:
        if rep is None:
            continue
        for key, value in vars(rep).items():
            if key not in _REPORT_OWN_ATTRS and isinstance(value, str):
                out[key] = value
    return list(out.items())


def _json_safe_value(value: Any) -> Tuple[bool, Any]:
    """Return `(True, converted)` if `value` is JSON-serializable, else `(False, None)`."""
    if value is None or isinstance(value, (str, int, float, bool)):
        return True, value
    if isinstance(value, (list, tuple)):
        out = []
        for item in value:
            ok, conv = _json_safe_value(item)
            if not ok:
                return False, None
            out.append(conv)
        return True, out
    if isinstance(value, dict):
        out_d: Dict[str, Any] = {}
        for k, v in value.items():
            if not isinstance(k, str):
                return False, None
            ok, conv = _json_safe_value(v)
            if not ok:
                return False, None
            out_d[k] = conv
        return True, out_d
    return False, None


def _serialize_log_report(rep: _TestReport) -> Dict[str, Any]:
    """Serialize a `_TestReport` into a `WorkerEvent::LogReport` IPC payload."""
    loc = getattr(rep, "location", None)
    if isinstance(loc, (tuple, list)) and len(loc) == 3:
        location = [str(loc[0]), int(loc[1]) if loc[1] is not None else None, str(loc[2])]
    else:
        location = [rep.nodeid.split("::", 1)[0], None, rep.nodeid]

    keywords = {str(k): 1 for k in (getattr(rep, "keywords", None) or {})}
    user_properties = []
    for k, v in getattr(rep, "user_properties", ()) or ():
        ok, conv = _json_safe_value(v)
        user_properties.append([str(k), conv if ok else str(v)])

    sections = [
        [str(name), str(content)]
        for name, content in (getattr(rep, "sections", ()) or ())
    ]

    extras = []
    for key, value in vars(rep).items():
        if key not in _REPORT_OWN_ATTRS:
            ok, conv = _json_safe_value(value)
            if ok:
                extras.append([key, conv])

    payload: Dict[str, Any] = {
        "event": "log_report",
        "nodeid": rep.nodeid,
        "location": location,
        "keywords": keywords,
        "outcome": rep.outcome,
        "longrepr": rep.longreprtext,
        "when": rep.when,
        "duration": float(getattr(rep, "duration", 0.0) or 0.0),
        "user_properties": user_properties,
        "sections": sections,
        "capstdout": str(getattr(rep, "capstdout", "") or ""),
        "capstderr": str(getattr(rep, "capstderr", "") or ""),
        "caplog": str(getattr(rep, "caplog", "") or ""),
        "message": str(getattr(rep, "_message", "") or ""),
    }
    wasxfail = getattr(rep, "wasxfail", None)
    if wasxfail is not None:
        payload["wasxfail"] = str(wasxfail)
    reason = getattr(rep, "_reason", None)
    if reason is not None:
        payload["reason"] = str(reason)
    if extras:
        payload["extras"] = extras
    return payload
