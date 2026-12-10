"""`pytest_django` import shim for projects that run kyto without pytest-django installed.

`install()` appends a finder to `sys.meta_path`, so an installed pytest-django always wins.
`pytest_django.asserts` is served by `django_asserts`; every other submodule by `django_plugin`.
"""

from __future__ import annotations

import importlib
import importlib.abc
import importlib.util
import sys
import types
from typing import Any, Optional

_PACKAGE = "pytest_django"
_SUBMODULES = {
    "pytest_django.asserts": "kyto_worker.django_asserts",
    "pytest_django.plugin": "kyto_worker.django_plugin",
    "pytest_django.fixtures": "kyto_worker.django_plugin",
    "pytest_django.lazy_django": "kyto_worker.django_plugin",
    "pytest_django.live_server_helper": "kyto_worker.django_plugin",
    "pytest_django.django_compat": "kyto_worker.django_plugin",
}
_EXPORTS = ("DjangoAssertNumQueries", "DjangoCaptureOnCommitCallbacks", "DjangoDbBlocker", "Settings")


class _AliasLoader(importlib.abc.Loader):
    def __init__(self, target: Optional[str]) -> None:
        self.target = target

    def create_module(self, spec: Any) -> types.ModuleType:
        if self.target is not None:
            return importlib.import_module(self.target)
        from kyto_worker import django_plugin

        pkg = types.ModuleType(_PACKAGE)
        pkg.__path__ = []  # type: ignore[attr-defined]
        pkg.__version__ = "kyto"  # type: ignore[attr-defined]
        pkg.__all__ = list(_EXPORTS) + ["__version__"]  # type: ignore[attr-defined]
        for name in _EXPORTS:
            setattr(pkg, name, getattr(django_plugin, name))
        return pkg

    def exec_module(self, module: types.ModuleType) -> None:
        pass


class _PytestDjangoShimFinder(importlib.abc.MetaPathFinder):
    def find_spec(self, fullname: str, path: Any = None, target: Any = None) -> Any:
        if fullname == _PACKAGE:
            return importlib.util.spec_from_loader(fullname, _AliasLoader(None), is_package=True)
        alias = _SUBMODULES.get(fullname)
        if alias is not None:
            return importlib.util.spec_from_loader(fullname, _AliasLoader(alias))
        return None


def install() -> None:
    if not any(isinstance(f, _PytestDjangoShimFinder) for f in sys.meta_path):
        sys.meta_path.append(_PytestDjangoShimFinder())
