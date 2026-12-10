"""`capsys` and `capfd` output capture fixtures."""

from __future__ import annotations

import contextlib
import io
import os
import sys
from typing import Any, Optional, Tuple

from kyto_worker.state import CaptureResult


class _CapSys:
    __slots__ = ("_out", "_err", "_prev_out", "_prev_err", "_active")

    def __init__(self) -> None:
        self._out = io.StringIO()
        self._err = io.StringIO()
        self._prev_out: Any = None
        self._prev_err: Any = None
        self._active = False

    def start(self) -> None:
        if not self._active:
            if self._out.closed:
                self._out = io.StringIO()
            if self._err.closed:
                self._err = io.StringIO()
            self._prev_out = sys.stdout
            self._prev_err = sys.stderr
            sys.stdout = self._out
            sys.stderr = self._err
            self._active = True

    def reset_and_start(self) -> None:
        if self._out.closed:
            self._out = io.StringIO()
        elif self._out.getvalue():
            self._out.seek(0)
            self._out.truncate(0)
        if self._err.closed:
            self._err = io.StringIO()
        elif self._err.getvalue():
            self._err.seek(0)
            self._err.truncate(0)
        if not self._active:
            self._prev_out = sys.stdout
            self._prev_err = sys.stderr
            self._active = True
        sys.stdout = self._out
        sys.stderr = self._err

    def stop(self) -> CaptureResult:
        if self._active:
            sys.stdout = self._prev_out
            sys.stderr = self._prev_err
            self._active = False
        return CaptureResult(self._out.getvalue(), self._err.getvalue())

    def stop_and_drain(self) -> Tuple[str, str]:
        if self._active:
            sys.stdout = self._prev_out
            sys.stderr = self._prev_err
            self._active = False
        if self._out.closed:
            out = ""
            self._out = io.StringIO()
        else:
            out = self._out.getvalue()
            if out:
                self._out.seek(0)
                self._out.truncate(0)
        if self._err.closed:
            err = ""
            self._err = io.StringIO()
        else:
            err = self._err.getvalue()
            if err:
                self._err.seek(0)
                self._err.truncate(0)
        return out, err

    def readouterr(self) -> CaptureResult:
        out = self._out.getvalue()
        err = self._err.getvalue()
        self._out.seek(0)
        self._out.truncate(0)
        self._err.seek(0)
        self._err.truncate(0)
        return CaptureResult(out, err)

    @contextlib.contextmanager
    def disabled(self):
        was_active = self._active
        if was_active:
            sys.stdout = self._prev_out
            sys.stderr = self._prev_err
            self._active = False
        try:
            yield
        finally:
            if was_active:
                sys.stdout = self._out
                sys.stderr = self._err
                self._active = True


class _CapFD:
    def __init__(self) -> None:
        self._saved_out_fd: Optional[int] = None
        self._saved_err_fd: Optional[int] = None
        self._tmp_out: Any = None
        self._tmp_err: Any = None
        self._active = False

    def start(self) -> None:
        if self._active:
            return
        import tempfile

        sys.stdout.flush()
        sys.stderr.flush()
        self._saved_out_fd = os.dup(1)
        self._saved_err_fd = os.dup(2)
        self._tmp_out = tempfile.TemporaryFile(mode="w+b")
        self._tmp_err = tempfile.TemporaryFile(mode="w+b")
        os.dup2(self._tmp_out.fileno(), 1)
        os.dup2(self._tmp_err.fileno(), 2)
        self._active = True

    def readouterr(self) -> CaptureResult:
        sys.stdout.flush()
        sys.stderr.flush()
        if not self._active:
            return CaptureResult("", "")
        self._tmp_out.seek(0)
        out = self._tmp_out.read().decode("utf-8", errors="replace")
        self._tmp_out.seek(0)
        self._tmp_out.truncate(0)
        self._tmp_err.seek(0)
        err = self._tmp_err.read().decode("utf-8", errors="replace")
        self._tmp_err.seek(0)
        self._tmp_err.truncate(0)
        return CaptureResult(out, err)

    def stop(self) -> None:
        if not self._active:
            return
        sys.stdout.flush()
        sys.stderr.flush()
        if self._saved_out_fd is not None:
            os.dup2(self._saved_out_fd, 1)
            os.close(self._saved_out_fd)
            self._saved_out_fd = None
        if self._saved_err_fd is not None:
            os.dup2(self._saved_err_fd, 2)
            os.close(self._saved_err_fd)
            self._saved_err_fd = None
        if self._tmp_out is not None:
            self._tmp_out.close()
            self._tmp_out = None
        if self._tmp_err is not None:
            self._tmp_err.close()
            self._tmp_err = None
        self._active = False

    @contextlib.contextmanager
    def disabled(self):
        was_active = self._active
        if was_active:
            self.stop()
        try:
            yield
        finally:
            if was_active:
                self.start()
