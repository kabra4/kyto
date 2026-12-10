"""Runner mixin: warning capture hook and warning filter setup."""

from __future__ import annotations

import linecache
import os
import warnings
from typing import Any, List, Optional

from kyto_worker.warnings_util import _apply_parsed_warning_filters


class _RunnerWarningsMixin:
    def _showwarning_hook(
        self,
        message: Any,
        category: type,
        filename: str,
        lineno: int,
        file: Any = None,
        line: Optional[str] = None,
    ) -> None:
        # Respect explicit `file=` writes if someone explicitly calls warnings.showwarning(..., file=buf)
        if file is not None:
            if self._orig_showwarning is not None:
                self._orig_showwarning(message, category, filename, lineno, file=file, line=line)
            return
        src_line = line if line is not None else linecache.getline(filename, lineno)
        try:
            rel_fn = os.path.relpath(filename, self.rootdir)
        except ValueError:
            rel_fn = filename
        payload = {
            "event": "warning",
            "nodeid": self._current_warning_nodeid,
            "filename": rel_fn,
            "lineno": int(lineno or 0),
            "category": getattr(category, "__name__", str(category)),
            "message": str(message),
            "source_line": src_line.strip() if src_line else "",
        }
        if self._buffer_warnings:
            self._buffered_warnings.append(payload)
        else:
            self.send(payload)

    def _flush_buffered_warnings(self) -> None:
        if not self._buffered_warnings:
            return
        pending = self._buffered_warnings
        self._buffered_warnings = []
        for payload in pending:
            self.send(payload)

    def _configure_warning_filters(self) -> None:
        """Install pytest-compatible warning filter precedence: defaults -> config filterwarnings -> CLI -W."""
        warnings.filters[:] = list(self._base_warning_filters)
        # Match pytest: enable DeprecationWarning / PendingDeprecationWarning / ImportWarning / ResourceWarning by default
        warnings.simplefilter("default")

        # Gather config filterwarnings (including any added dynamically via `config.addinivalue_line`)
        cfg_filters: List[str] = list(self._config_filterwarnings)
        if self.config_obj is not None:
            raw_ini = self.config_obj._ini_values.get("filterwarnings")
            if isinstance(raw_ini, list):
                for item in raw_ini:
                    s = str(item).strip()
                    if s and s not in cfg_filters:
                        cfg_filters.append(s)
            elif isinstance(raw_ini, str):
                for line in raw_ini.splitlines():
                    s = line.strip()
                    if s and s not in cfg_filters:
                        cfg_filters.append(s)

        _apply_parsed_warning_filters(cfg_filters)
        _apply_parsed_warning_filters(self._cli_pythonwarnings)

        if self._orig_showwarning is None:
            self._orig_showwarning = warnings.showwarning
        warnings.showwarning = self._showwarning_hook
