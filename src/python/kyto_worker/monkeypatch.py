"""`monkeypatch` fixture implementation (`pytest.MonkeyPatch`)."""

from __future__ import annotations

import contextlib
import importlib
import os
import sys
from typing import Any, List, Optional, Tuple


class _KytoMonkeyPatch:
    _NOTSET = object()

    def __init__(self) -> None:
        self._setattr: List[Tuple[Any, str, Any]] = []
        self._setitem: List[Tuple[Any, Any, Any]] = []
        self._cwd: Optional[str] = None
        self._savesyspath: Optional[List[str]] = None

    @classmethod
    @contextlib.contextmanager
    def context(cls):
        m = cls()
        try:
            yield m
        finally:
            m.undo()

    @staticmethod
    def _resolve_dotted(target: str) -> Tuple[Any, str]:
        """Resolve `'pkg.mod.Class.attr'` walking modules left-to-right, matching pytest MonkeyPatch."""
        parts = target.split(".")
        if len(parts) < 2:
            raise ValueError(f"must be absolute import path string, not {target!r}")
        # Find longest importable module prefix
        mod: Any = None
        split_idx = 0
        for i in range(len(parts) - 1, 0, -1):
            mod_name = ".".join(parts[:i])
            try:
                mod = importlib.import_module(mod_name)
                split_idx = i
                break
            except ImportError:
                continue
        if mod is None:
            # Re-raise original ImportError for the parent module
            mod = importlib.import_module(".".join(parts[:-1]))
            split_idx = len(parts) - 1
        obj = mod
        for attr in parts[split_idx:-1]:
            obj = getattr(obj, attr)
        return obj, parts[-1]

    def setattr(self, target: Any, name: Any, value: Any = _NOTSET, raising: bool = True) -> None:
        if value is self._NOTSET:
            if not isinstance(target, str):
                raise TypeError("use setattr(target, name, value) or setattr('pkg.mod.attr', value)")
            value = name
            target, name = self._resolve_dotted(target)
        oldval = getattr(target, name, self._NOTSET)
        if raising and oldval is self._NOTSET:
            raise AttributeError(f"{target!r} has no attribute {name!r}")
        self._setattr.append((target, name, oldval))
        setattr(target, name, value)

    def delattr(self, target: Any, name: Any = _NOTSET, raising: bool = True) -> None:
        if name is self._NOTSET:
            target, name = self._resolve_dotted(target)
        if not hasattr(target, name):
            if raising:
                raise AttributeError(name)
            return
        oldval = getattr(target, name)
        self._setattr.append((target, name, oldval))
        delattr(target, name)

    def setitem(self, dic: Any, name: Any, value: Any) -> None:
        oldval = dic.get(name, self._NOTSET)
        self._setitem.append((dic, name, oldval))
        dic[name] = value

    def delitem(self, dic: Any, name: Any, raising: bool = True) -> None:
        if name not in dic:
            if raising:
                raise KeyError(name)
            return
        self._setitem.append((dic, name, dic[name]))
        del dic[name]

    def setenv(self, name: str, value: str, prepend: Optional[str] = None) -> None:
        value = str(value)
        if prepend and name in os.environ:
            value = value + prepend + os.environ[name]
        self.setitem(os.environ, name, value)

    def delenv(self, name: str, raising: bool = True) -> None:
        self.delitem(os.environ, name, raising=raising)

    def syspath_prepend(self, path: Any) -> None:
        if self._savesyspath is None:
            self._savesyspath = list(sys.path)
        sys.path.insert(0, str(path))

    def chdir(self, path: Any) -> None:
        if self._cwd is None:
            self._cwd = os.getcwd()
        os.chdir(os.fspath(path))

    def undo(self) -> None:
        for obj, name, val in reversed(self._setattr):
            if val is self._NOTSET:
                try:
                    delattr(obj, name)
                except AttributeError:
                    pass
            else:
                setattr(obj, name, val)
        self._setattr.clear()
        for dic, name, val in reversed(self._setitem):
            if val is self._NOTSET:
                dic.pop(name, None)
            else:
                dic[name] = val
        self._setitem.clear()
        if self._savesyspath is not None:
            sys.path[:] = self._savesyspath
            self._savesyspath = None
        if self._cwd is not None:
            os.chdir(self._cwd)
            self._cwd = None
