"""Built-in/dormant plugin names and detection of third-party pytest11 plugins."""

from __future__ import annotations

import os
import sys
import types
from typing import Optional


_KYTO_BUILTIN_PLUGINS = frozenset({
    "pytest",
    "pytest-xdist", "xdist", "xdist-looponfail",
    "pytest-cov", "cov",
    "pytest-mock", "mock",
    "pytest-timeout", "timeout",
    "pytest-rerunfailures", "rerunfailures",
    "pytest-randomly", "randomly",
    "pytest-random-order", "random-order",
    "pytest-env", "env",
    "pytest-subtests", "subtests", "subtests-plugin",
    "pytest-asyncio", "asyncio",
    "anyio",
    "pytest-django", "django",
    "pytest-sugar", "sugar",
    "pytest-rich", "rich",
    "pytest-github-actions-annotate-failures",
    "pytest-shard", "shard",
    "pytest-split", "pytest-split-plugin",
    "pytest-fail-slow", "fail-slow",
    "pytest-dotenv", "dotenv",
    "pytest-recording", "recording",
    "pytest-vcr", "vcr",
    "pytest-responses",
    "requests-mock",
    "respx",
    "time-machine",
    "pytest-freezer", "freezer",
    "pytest-freezegun", "freezegun",
    "pytest-socket", "socket",
    "pytest-testmon", "testmon",
    "hypothesis", "hypothesispytest",
    "cacheprovider", "capture", "logging", "junitxml", "warnings",
    "pythonpath", "monkeypatch", "tmpdir", "fixtures", "mark",
    "unittest", "skipping", "debugging", "assertion", "terminal",
    "faulthandler", "nose", "runner", "python", "main", "helpconfig",
    "reports", "recwarn",
})

_KYTO_DORMANT_PLUGINS = frozenset({
    "faker",
    "typeguard",
    "jaxtyping",
    "pytest-httpx",
    "pytest-httpserver", "httpserver",
    "syrupy",
    "inline-snapshot",
    "benchmark", "pytest-benchmark",
    "playwright", "pytest-playwright",
    "platformdirs",
    "celery", "pytest-celery",
    "docker-tools", "pytest-docker-tools",
})


def _norm_plugin_name(raw: str) -> str:
    return raw.strip().lower().replace("_", "-").replace(".", "-")


def _plugin_suppressed(ep_name: str, dist_name: str, suppressed: set) -> bool:
    if not suppressed:
        return False
    for raw in (ep_name, dist_name):
        n = _norm_plugin_name(raw)
        if not n:
            continue
        if n in suppressed:
            return True
        if n.startswith("pytest-") and n[len("pytest-"):] in suppressed:
            return True
        if f"pytest-{n}" in suppressed:
            return True
    return False


def _scan_exotic_pytest11_plugins(suppressed: set) -> Optional[str]:
    """Fast <1ms os.scandir safety net over real sys.path for eager third-party pytest11 plugins."""
    seen_dirs = set()
    for sp in sys.path:
        if not sp or not os.path.isdir(sp):
            continue
        try:
            real_sp = os.path.realpath(sp)
        except OSError:
            real_sp = sp
        if real_sp in seen_dirs:
            continue
        seen_dirs.add(real_sp)
        try:
            with os.scandir(sp) as it:
                for ent in it:
                    name = ent.name
                    if name.endswith(".dist-info"):
                        ep_file = os.path.join(ent.path, "entry_points.txt")
                        dist = _norm_plugin_name(name[:-len(".dist-info")].split("-", 1)[0])
                    elif name.endswith(".egg-info"):
                        ep_file = os.path.join(ent.path, "entry_points.txt")
                        dist = _norm_plugin_name(name[:-len(".egg-info")].split("-", 1)[0])
                    elif name.endswith(".egg") and ent.is_dir():
                        ep_file = os.path.join(ent.path, "EGG-INFO", "entry_points.txt")
                        dist = _norm_plugin_name(name[:-len(".egg")].split("-", 1)[0])
                    else:
                        continue
                    if not os.path.isfile(ep_file):
                        continue
                    try:
                        with open(ep_file, "r", encoding="utf-8", errors="ignore") as fh:
                            txt = fh.read()
                    except OSError:
                        continue
                    if "pytest11" not in txt:
                        continue
                    in_sec = False
                    for raw_line in txt.splitlines():
                        line = raw_line.strip()
                        if not line or line.startswith(("#", ";")):
                            continue
                        if line.startswith("[") and line.endswith("]"):
                            in_sec = line[1:-1].strip() == "pytest11"
                            continue
                        if not in_sec or "=" not in line:
                            continue
                        ep_name = line.split("=", 1)[0].strip()
                        if not ep_name:
                            continue
                        ep_norm = _norm_plugin_name(ep_name)
                        if _plugin_suppressed(ep_name, dist, suppressed):
                            continue
                        if ep_norm in _KYTO_BUILTIN_PLUGINS or dist in _KYTO_BUILTIN_PLUGINS:
                            continue
                        if ep_norm in _KYTO_DORMANT_PLUGINS or dist in _KYTO_DORMANT_PLUGINS:
                            continue
                        return f"unsupported pytest plugin installed: '{ep_name}' (from {dist})"
        except OSError:
            continue
    return None


def _check_mod_pytest_plugins(mod: types.ModuleType, label: str, suppressed: set) -> Optional[str]:
    raw = getattr(mod, "pytest_plugins", None)
    if not raw:
        return None
    if isinstance(raw, str):
        items = [raw]
    elif isinstance(raw, (list, tuple, set)):
        items = [str(x) for x in raw if x]
    else:
        return f"{label} declares dynamic pytest_plugins"
    unsupported = []
    for item in items:
        s = item.strip()
        if not s:
            continue
        if _plugin_suppressed(s, s, suppressed):
            continue
        if _norm_plugin_name(s) in _KYTO_BUILTIN_PLUGINS:
            continue
        unsupported.append(s)
    if unsupported:
        return f"{label} declares pytest_plugins ({', '.join(unsupported)})"
    return None
