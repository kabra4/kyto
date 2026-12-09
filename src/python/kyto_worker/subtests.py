"""`subtests` fixture (pytest-subtests compatible)."""

from __future__ import annotations

import contextlib
import time
import unittest
from typing import TYPE_CHECKING, Any, Dict, List, Optional

from kyto_worker.tracebacks import _format_traceback

if TYPE_CHECKING:
    from kyto_worker.nodes import _TestNode
    from kyto_worker.runner import _WorkerRunner


_UT_SUBTEST_SENTINEL = getattr(unittest.case, "_subtest_msg_sentinel", object())


class _Subtests:
    """Built-in `pytest-subtests` & `unittest.TestCase.subTest` support."""

    def __init__(self, runner: "_WorkerRunner", node: "_TestNode") -> None:
        self._runner = runner
        self._node = node
        self.passed_count: int = 0
        self.failed_count: int = 0
        self.skipped_count: int = 0
        self.xfailed_count: int = 0
        self.records: List[Dict[str, Any]] = []

    @staticmethod
    def _format_context(msg: Any, params: Dict[str, Any]) -> str:
        parts: List[str] = []
        if msg is not None and msg is not _UT_SUBTEST_SENTINEL:
            parts.append(f"[{msg}]")
        if params:
            p_str = ", ".join(f"{k}={v!r}" for k, v in params.items())
            parts.append(f"({p_str})")
        return " ".join(parts) if parts else "(<subtest>)"

    @contextlib.contextmanager
    def test(self, msg: Any = None, **params: Any):
        ctx_label = self._format_context(msg, params)
        t0 = time.perf_counter()
        outcome = "passed"
        message = ""
        longrepr = ""
        reason: Optional[str] = None
        try:
            yield
        except self._runner.skipped_types as exc:
            outcome = "skipped"
            reason = getattr(exc, "msg", None) or str(exc) or "skipped"
            message = reason
            self.skipped_count += 1
        except self._runner.xfailed_types as exc:
            outcome = "xfailed"
            reason = getattr(exc, "msg", None) or str(exc) or "xfail"
            message = reason
            self.xfailed_count += 1
        except BaseException as exc:
            if isinstance(exc, (KeyboardInterrupt, SystemExit)):
                raise
            outcome = "failed"
            self.failed_count += 1
            message, longrepr = _format_traceback(
                type(exc), exc, exc.__traceback__, self._runner.tb_style, self._runner.rootdir
            )
        else:
            self.passed_count += 1

        dur_ms = (time.perf_counter() - t0) * 1000.0
        rec = {
            "event": "test_result",
            "nodeid": self._node.nodeid,
            "outcome": outcome,
            "duration_ms": dur_ms,
            "setup_duration_ms": 0.0,
            "teardown_duration_ms": 0.0,
            "phase": "call",
            "message": message,
            "longrepr": longrepr,
            "stdout": "",
            "stderr": "",
            "reruns": 0,
            "reason": reason,
            "is_subtest": True,
            "subtest_context": ctx_label,
            "subtest_passed_count": 0,
        }
        self.records.append(rec)
