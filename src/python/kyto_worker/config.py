"""`config` and `session` objects exposed to hooks and fixtures."""

from __future__ import annotations

import types
from typing import TYPE_CHECKING, Any, Dict, List, Optional, Sequence, Tuple

from kyto_worker.hooks import _HookManager, _PluginManager
from kyto_worker.options import _InvocationParams, _OPTION_NOTSET, _Parser
from kyto_worker.outcomes import _KytoSkipped
from kyto_worker.shim_types import _Stash

if TYPE_CHECKING:
    import pathlib
    from kyto_worker.nodes import _TestNode
    from kyto_worker.tmp_cache import _UserCache


_BUILTIN_INI_SPECS: Dict[str, Tuple[str, Any]] = {
    "markers": ("linelist", []),
    "filterwarnings": ("linelist", []),
    "env": ("linelist", []),
    "testpaths": ("args", []),
    "python_files": ("args", ["test_*.py", "*_test.py"]),
    "python_classes": ("args", ["Test*"]),
    "python_functions": ("args", ["test_*"]),
    "norecursedirs": ("args", []),
    "pythonpath": ("args", []),
    "addopts": ("args", []),
    "required_plugins": ("args", []),
    "xfail_strict": ("bool", False),
    "strict_xfail": ("bool", False),
    "strict_markers": ("bool", False),
    "strict_config": ("bool", False),
    "strict": ("bool", False),
    "asyncio_debug": ("bool", False),
    "asyncio_mode": ("string", "strict"),
    "anyio_mode": ("string", "strict"),
    "asyncio_default_fixture_loop_scope": ("string", None),
    "asyncio_default_test_loop_scope": ("string", "function"),
    "log_cli": ("bool", False),
    "log_cli_level": ("string", None),
    "log_cli_format": ("string", None),
    "log_cli_date_format": ("string", None),
    "log_level": ("string", None),
    "log_format": ("string", None),
    "log_date_format": ("string", None),
    "junit_family": ("string", "xunit2"),
    "junit_suite_name": ("string", "pytest"),
    "junit_logging": ("string", "no"),
    "junit_log_passing_tests": ("bool", True),
    "junit_duration_report": ("string", "total"),
    "minversion": ("string", None),
    "cache_dir": ("string", ".pytest_cache"),
    "console_output_style": ("string", "progress"),
    "empty_parameter_set_mark": ("string", "xfail"),
    "tmp_path_retention_count": ("string", "3"),
    "tmp_path_retention_policy": ("string", "all"),
}


class _KytoConfigObj:
    def __init__(
        self,
        rootdir: str,
        cache: _UserCache,
        parser: _Parser,
        hook_manager: _HookManager,
        ini_values: Optional[Dict[str, Any]] = None,
        config_file: Optional[str] = None,
        raw_args: Optional[Sequence[str]] = None,
    ) -> None:
        self._rootpath: Optional[pathlib.Path] = None
        self.rootdir = rootdir
        self._config_file = config_file
        self._inipath_resolved = False
        self._inipath: Optional[pathlib.Path] = None
        self.cache = cache
        self._parser = parser
        self._hook_manager = hook_manager
        self.hook = hook_manager.proxy
        self.pluginmanager = _PluginManager(hook_manager)
        self.stash = _Stash()
        self.option: Any = types.SimpleNamespace()
        self._ini_values: Dict[str, Any] = dict(ini_values or {})
        self.invocation_params = _InvocationParams(raw_args or [], rootdir)
        self.args: List[str] = list(raw_args or [])

    @property
    def rootpath(self) -> pathlib.Path:
        if self._rootpath is None:
            import pathlib

            self._rootpath = pathlib.Path(self.rootdir)
        return self._rootpath

    @property
    def inipath(self) -> Optional[pathlib.Path]:
        if not self._inipath_resolved:
            self._inipath_resolved = True
            if self._config_file:
                import pathlib

                self._inipath = pathlib.Path(self._config_file)
        return self._inipath

    def set_parsed_options(self, ns: Any) -> None:
        self.option = ns

    def getoption(self, name: str, default: Any = _OPTION_NOTSET, skip: bool = False) -> Any:
        dest = self._parser._opt_to_dest.get(name)
        if dest is None:
            norm = name.lstrip("-").replace("-", "_")
            dest = self._parser._opt_to_dest.get(norm, norm)
        if hasattr(self.option, dest):
            val = getattr(self.option, dest)
            if skip and not val:
                raise _KytoSkipped(f"no {name!r} option found")
            return val
        if default is not _OPTION_NOTSET:
            return default
        raise ValueError(f"no option named {name!r}")

    def getvalue(self, name: str, path: Any = None) -> Any:
        """Deprecated pytest alias of `getoption`."""
        return self.getoption(name)

    def addinivalue_line(self, name: str, line: str) -> None:
        cur = self._ini_values.get(name)
        if cur is None:
            self._ini_values[name] = [line]
        elif isinstance(cur, list):
            cur.append(line)
        elif isinstance(cur, str):
            self._ini_values[name] = [l for l in cur.splitlines() if l.strip()] + [line]
        else:
            self._ini_values[name] = [str(cur), line]

    def getini(self, name: str) -> Any:
        spec = self._parser._ini_specs.get(name) or _BUILTIN_INI_SPECS.get(name)
        if name in self._ini_values:
            raw = self._ini_values[name]
            if spec is None:
                return raw
            ini_type, _ = spec
            return self._coerce_ini(raw, ini_type)
        if spec is not None:
            default = spec[1]
            return list(default) if isinstance(default, list) else default
        raise ValueError(f"unknown configuration value: {name!r}")

    def _coerce_ini(self, raw: Any, ini_type: str) -> Any:
        if ini_type == "bool":
            if isinstance(raw, bool):
                return raw
            return str(raw).strip().lower() in ("1", "true", "yes", "on")
        if ini_type == "int":
            return int(raw)
        if ini_type == "float":
            return float(raw)
        if ini_type == "linelist":
            if isinstance(raw, list):
                return [str(x) for x in raw]
            return [l.strip() for l in str(raw).splitlines() if l.strip()]
        if ini_type == "args":
            if isinstance(raw, list):
                return [str(x) for x in raw]
            text = str(raw)
            try:
                import shlex

                return shlex.split(text)
            except ValueError:
                return text.split()
        if ini_type == "paths":
            items = raw if isinstance(raw, list) else str(raw).split()
            return [self.rootpath / str(p) for p in items]
        if ini_type == "pathlist":
            items = raw if isinstance(raw, list) else str(raw).split()
            return [str(self.rootpath / str(p)) for p in items]
        # string
        if isinstance(raw, list):
            return "\n".join(str(x) for x in raw)
        return str(raw)


class _Session:
    """Pytest-compatible `Session` object passed to `pytest_sessionstart`, `pytest_collection_modifyitems`, `pytest_sessionfinish`."""

    def __init__(self, config: _KytoConfigObj) -> None:
        self.config = config
        self.items: List["_TestNode"] = []
        self.testscollected: int = 0
        self.testsfailed: int = 0
        self.exitstatus: int = 0
        self.shouldfail: Any = False
        self.shouldstop: Any = False
        self.stash = _Stash()
