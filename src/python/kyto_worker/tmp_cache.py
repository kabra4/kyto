"""`tmp_path_factory`, legacy `tmpdir` and `cache` fixtures."""

from __future__ import annotations

import json
import pathlib
import re
import shutil
import tempfile
from typing import Any, Dict, List


class _TmpPathFactory:
    def __init__(self) -> None:
        self._base = pathlib.Path(tempfile.mkdtemp(prefix="kyto-")).resolve()
        self._counters: Dict[str, int] = {}

    def getbasetemp(self) -> pathlib.Path:
        return self._base

    def mktemp(self, basename: str, numbered: bool = True) -> pathlib.Path:
        safe = re.sub(r"[^A-Za-z0-9._-]+", "_", basename).strip("_") or "tmp"
        if numbered:
            n = self._counters.get(safe, 0)
            self._counters[safe] = n + 1
            p = self._base / f"{safe}{n}"
        else:
            p = self._base / safe
        p.mkdir(parents=True, exist_ok=True)
        return p

    def cleanup(self) -> None:
        shutil.rmtree(self._base, ignore_errors=True)


class _LegacyTmpDir:
    """Minimal py.path.local-compatible wrapper around pathlib.Path for legacy `tmpdir` fixture."""

    def __init__(self, path: pathlib.Path) -> None:
        self._path = path

    def __fspath__(self) -> str:
        return str(self._path)

    def __str__(self) -> str:
        return str(self._path)

    def __truediv__(self, other: str) -> "_LegacyTmpDir":
        return _LegacyTmpDir(self._path / other)

    def join(self, *parts: str) -> "_LegacyTmpDir":
        p = self._path
        for part in parts:
            p = p / part
        return _LegacyTmpDir(p)

    def mkdir(self, *parts: str) -> "_LegacyTmpDir":
        target = self.join(*parts) if parts else self
        target._path.mkdir(parents=True, exist_ok=True)
        return target

    def write(self, data: Any, mode: str = "w") -> None:
        self._path.parent.mkdir(parents=True, exist_ok=True)
        if isinstance(data, bytes):
            self._path.write_bytes(data)
        else:
            self._path.write_text(str(data))

    def read(self, mode: str = "r") -> Any:
        if "b" in mode:
            return self._path.read_bytes()
        return self._path.read_text()

    def open(self, mode: str = "r", ensure: bool = False, **kwargs: Any) -> Any:
        if ensure:
            self._path.parent.mkdir(parents=True, exist_ok=True)
        return open(self._path, mode, **kwargs)

    def ensure(self, *args: str, dir: bool = False) -> "_LegacyTmpDir":
        target = self.join(*args) if args else self
        if dir:
            target._path.mkdir(parents=True, exist_ok=True)
        else:
            target._path.parent.mkdir(parents=True, exist_ok=True)
            target._path.touch()
        return target

    def listdir(self) -> List["_LegacyTmpDir"]:
        return [_LegacyTmpDir(p) for p in self._path.iterdir()]

    def exists(self) -> bool:
        return self._path.exists()

    @property
    def basename(self) -> str:
        return self._path.name

    @property
    def dirname(self) -> str:
        return str(self._path.parent)

    @property
    def strpath(self) -> str:
        return str(self._path)


class _UserCache:
    def __init__(self, rootdir: str) -> None:
        self._path = pathlib.Path(rootdir) / ".kyto_cache" / "user_cache.json"
        self._data: Dict[str, Any] = {}
        if self._path.is_file():
            try:
                self._data = json.loads(self._path.read_text())
            except Exception:
                self._data = {}

    def get(self, key: str, default: Any) -> Any:
        return self._data.get(key, default)

    def set(self, key: str, value: Any) -> None:
        self._data[key] = value
        try:
            self._path.parent.mkdir(parents=True, exist_ok=True)
            self._path.write_text(json.dumps(self._data))
        except Exception:
            pass
