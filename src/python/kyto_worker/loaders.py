"""Import loaders and meta path finder for rewritten sources."""

from __future__ import annotations

import importlib
import importlib.abc
import importlib.machinery
import linecache
import os
import sys
import types
import warnings
from typing import Any, Callable, Dict, List

from kyto_worker.assert_runtime import __kyto_rt__


class _PostImportHookLoader:
    """Wraps a real module loader to fire a one-shot callback immediately after `exec_module`."""

    def __init__(self, orig: Any, callback: Callable[[types.ModuleType], None]) -> None:
        self._orig = orig
        self._callback = callback

    def create_module(self, spec: Any) -> Any:
        if hasattr(self._orig, "create_module"):
            return self._orig.create_module(spec)
        return None

    def exec_module(self, module: types.ModuleType) -> None:
        self._orig.exec_module(module)
        self._callback(module)

    def __getattr__(self, name: str) -> Any:
        return getattr(self._orig, name)


class _RewrittenLoader(importlib.abc.SourceLoader):
    def __init__(self, fullname: str, path: str, source: str) -> None:
        self.fullname = fullname
        self.path = path
        self.source = source

    def get_filename(self, fullname: str) -> str:
        return self.path

    def get_data(self, path: str) -> bytes:
        return self.source.encode("utf-8")

    def exec_module(self, module: types.ModuleType) -> None:
        module.__dict__["__kyto_rt__"] = __kyto_rt__
        code = compile(self.source, self.path, "exec", dont_inherit=True)
        exec(code, module.__dict__)


class _RewrittenASTLoader(importlib.abc.Loader):
    """Loader for helper modules registered via `pytest.register_assert_rewrite(...)`."""

    def __init__(self, fullname: str, path: str, code: types.CodeType, orig_lines: List[str]) -> None:
        self.fullname = fullname
        self.path = path
        self.code = code
        self.orig_lines = orig_lines

    def create_module(self, spec: Any) -> None:
        return None

    def exec_module(self, module: types.ModuleType) -> None:
        real = os.path.realpath(self.path)
        size = sum(len(l) for l in self.orig_lines)
        linecache.cache[self.path] = (size, None, self.orig_lines, self.path)
        if real != self.path:
            linecache.cache[real] = (size, None, self.orig_lines, real)
        module.__dict__["__kyto_rt__"] = __kyto_rt__
        exec(self.code, module.__dict__)


class _RewrittenMetaFinder(importlib.abc.MetaPathFinder):
    def __init__(self) -> None:
        self.by_path: Dict[str, str] = {}
        self.registered_modules: List[str] = []
        self._rewritten_modnames: set = set()
        self._import_hooks: Dict[str, Callable[[types.ModuleType], None]] = {}
        self._in_find: bool = False

    def register(self, abs_path: str, rewritten_source: str) -> None:
        self.by_path[os.path.realpath(abs_path)] = rewritten_source

    def register_import_hook(self, fullname: str, callback: Callable[[types.ModuleType], None]) -> None:
        self._import_hooks[fullname] = callback

    def register_module_names(self, *names: str) -> None:
        for name in names:
            if name not in self.registered_modules:
                self.registered_modules.append(name)
            if name in sys.modules and name not in self._rewritten_modnames:
                warnings.warn(
                    f"Module already imported so cannot be rewritten: {name}",
                    UserWarning,
                    stacklevel=3,
                )

    def _matches_registered(self, fullname: str) -> bool:
        for reg in self.registered_modules:
            if fullname == reg or fullname.startswith(reg + "."):
                return True
        return False

    def find_spec(self, fullname: str, path: Any, target: Any = None):
        if self._in_find:
            return None
        hook = self._import_hooks.get(fullname)
        if hook is None and not self.by_path and not self.registered_modules:
            return None
        self._in_find = True
        try:
            if hook is not None:
                spec = None
                for finder in list(sys.meta_path):
                    if finder is self or not hasattr(finder, "find_spec"):
                        continue
                    try:
                        spec = finder.find_spec(fullname, path, target)
                    except Exception:
                        spec = None
                    if spec is not None:
                        break
                if spec is None:
                    return None
                if spec.loader is not None and hasattr(spec.loader, "exec_module"):
                    def _once_callback(mod: types.ModuleType, fn: str = fullname, cb: Callable[[types.ModuleType], None] = hook) -> None:
                        self._import_hooks.pop(fn, None)
                        cb(mod)

                    spec.loader = _PostImportHookLoader(spec.loader, _once_callback)
                    return spec
                return None

            spec = importlib.machinery.PathFinder.find_spec(fullname, path, target)
            if spec is None or not spec.origin:
                return None
            if self.by_path:
                real = os.path.realpath(spec.origin)
                src = self.by_path.get(real)
                if src is not None:
                    self._rewritten_modnames.add(fullname)
                    spec.loader = _RewrittenLoader(fullname, spec.origin, src)
                    return spec
            else:
                real = ""
            if self.registered_modules and self._matches_registered(fullname) and spec.origin.endswith(".py"):
                if not real:
                    real = os.path.realpath(spec.origin)
                if os.path.isfile(real):
                    try:
                        from kyto_worker.rewriter import _rewrite_python_ast_asserts

                        with open(real, "r", encoding="utf-8") as fh:
                            orig_src = fh.read()
                        orig_lines = orig_src.splitlines(keepends=True)
                        code = _rewrite_python_ast_asserts(orig_src, spec.origin)
                        self._rewritten_modnames.add(fullname)
                        spec.loader = _RewrittenASTLoader(fullname, spec.origin, code, orig_lines)
                        return spec
                    except Exception:
                        return None
            return None
        finally:
            self._in_find = False
