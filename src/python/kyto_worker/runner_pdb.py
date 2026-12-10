"""Runner mixin: `--pdb` / `--trace` / `breakpoint()` and logging configuration."""

from __future__ import annotations

import contextlib
import importlib
import sys
from typing import TYPE_CHECKING, Any, Dict

from kyto_worker.log_capture import _make_live_log_handler, _parse_log_level
from kyto_worker.outcomes import _KytoUsageError
from kyto_worker.state import _REAL_STDERR, _REAL_STDIN, _REAL_STDOUT
from kyto_worker.tracebacks import _format_traceback

if TYPE_CHECKING:
    from kyto_worker.nodes import _TestNode


class _RunnerPdbLoggingMixin:
    def _get_pdb_cls(self) -> type:
        if self._pdb_cls is None:
            import pdb

            self._pdb_cls = pdb.Pdb
        return self._pdb_cls

    def _make_pdb_instance(self) -> Any:
        runner = self
        base_cls = self._get_pdb_cls()

        class _KytoPdb(base_cls):  # type: ignore[valid-type,misc]
            def interaction(self, frame: Any, tb: Any) -> Any:
                with runner._suspend_capture_for_pdb():
                    return super().interaction(frame, tb)

        try:
            return _KytoPdb(stdin=_REAL_STDIN, stdout=_REAL_STDOUT)
        except TypeError:
            return _KytoPdb()

    @contextlib.contextmanager
    def _suspend_capture_for_pdb(self):
        prev_cs = self._active_capsys
        prev_cf = self._active_capfd
        cs_was_active = prev_cs is not None and prev_cs._active
        cf_was_active = prev_cf is not None and prev_cf._active
        saved_stdin = sys.stdin
        saved_stdout = sys.stdout
        saved_stderr = sys.stderr

        if cf_was_active and prev_cf is not None:
            prev_cf.stop()
        if cs_was_active and prev_cs is not None:
            prev_cs._active = False
        sys.stdin = _REAL_STDIN
        sys.stdout = _REAL_STDOUT
        sys.stderr = _REAL_STDERR
        self.send({"event": "pdb_enter"})
        try:
            yield (_REAL_STDIN, _REAL_STDOUT)
        finally:
            try:
                _REAL_STDOUT.flush()
                _REAL_STDERR.flush()
            except Exception:
                pass
            self.send({"event": "pdb_exit"})
            sys.stdin = saved_stdin
            sys.stdout = saved_stdout
            sys.stderr = saved_stderr
            if cs_was_active and prev_cs is not None:
                prev_cs._active = True
                sys.stdout = prev_cs._out
                sys.stderr = prev_cs._err
            if cf_was_active and prev_cf is not None:
                prev_cf.start()

    def _breakpointhook(self, *args: Any, **kwargs: Any) -> None:
        dbg = self._make_pdb_instance()
        frame = sys._getframe().f_back
        dbg.set_trace(frame)

    def _enter_post_mortem(self, node: _TestNode, phase: str, exc: BaseException) -> None:
        import bdb

        msg, lr = _format_traceback(type(exc), exc, exc.__traceback__, self.tb_style, self.rootdir)
        with self._suspend_capture_for_pdb() as (_real_in, real_out):
            banner = f"\n>>>>>>>>>>>>>>>>>>> PDB post_mortem ({node.nodeid} [{phase}]) >>>>>>>>>>>>>>>>>>>\n"
            real_out.write(banner)
            if lr:
                real_out.write(lr + "\n")
            elif msg:
                real_out.write(msg + "\n")
            real_out.flush()
            pdb_cls = self._get_pdb_cls()
            try:
                dbg = pdb_cls(stdin=_REAL_STDIN, stdout=_REAL_STDOUT)
            except TypeError:
                dbg = pdb_cls()
            dbg.reset()
            try:
                dbg.interaction(None, exc.__traceback__)
            except bdb.BdbQuit:
                self._pdb_quit_requested = True
            if getattr(dbg, "quitting", False):
                self._pdb_quit_requested = True

    def _configure_pdb_and_logging(self, cmd: Dict[str, Any]) -> None:
        self.pdb_enabled = bool(cmd.get("pdb", False))
        self.trace_enabled = bool(cmd.get("trace", False))
        self._pdb_quit_requested = False

        pdbcls_spec = cmd.get("pdbcls")
        if pdbcls_spec:
            if ":" not in pdbcls_spec:
                raise _KytoUsageError(
                    f"--pdbcls must be formatted as modulename:classname, got {pdbcls_spec!r}"
                )
            mod_name, cls_name = pdbcls_spec.rsplit(":", 1)
            try:
                mod = importlib.import_module(mod_name)
                cls_obj = getattr(mod, cls_name)
            except Exception as exc:
                raise _KytoUsageError(f"failed to load --pdbcls {pdbcls_spec!r}: {exc}") from exc
            self._pdb_cls = cls_obj
        else:
            self._pdb_cls = None

        if self._orig_breakpointhook is None:
            self._orig_breakpointhook = sys.breakpointhook
        sys.breakpointhook = self._breakpointhook

        # Configure live CLI logging (`--log-cli-level`) & captured logging (`--log-level`)
        self._log_cli_level = _parse_log_level(cmd.get("log_cli_level"))
        self._log_cli_format = cmd.get("log_cli_format")
        self._log_cli_date_format = cmd.get("log_cli_date_format")
        self._log_level = _parse_log_level(cmd.get("log_level"))
        self._log_format = cmd.get("log_format")
        self._log_date_format = cmd.get("log_date_format")

        if self._live_log_handler is not None:
            import logging

            logging.getLogger().removeHandler(self._live_log_handler)
            self._live_log_handler = None
        if self._log_cli_level is not None:
            import logging

            root_logger = logging.getLogger()
            if self._saved_root_log_level is None:
                self._saved_root_log_level = root_logger.level
            if root_logger.level == logging.NOTSET or root_logger.level > self._log_cli_level:
                root_logger.setLevel(self._log_cli_level)
            self._live_log_handler = _make_live_log_handler(
                self,
                level=self._log_cli_level,
                fmt=self._log_cli_format,
                datefmt=self._log_cli_date_format,
            )
            root_logger.addHandler(self._live_log_handler)
