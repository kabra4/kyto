"""Built-in `pytest-socket`.

Follows the real plugin's flags, marks, fixtures and hooks; the installed `pytest_socket` module
does the blocking, so `SocketBlockedError`, `disable_socket()` and friends are the same objects
tests and conftest files import. The host sends the flags in `socket` when the plugin is
installed and not disabled.
"""

from __future__ import annotations

import inspect
from typing import TYPE_CHECKING, Any, Dict, Iterator, Optional

from kyto_worker.fixtures import _FixtureDef

if TYPE_CHECKING:
    from kyto_worker.config import _KytoConfigObj
    from kyto_worker.nodes import _TestNode

_MARKERS = (
    "disable_socket(): Disable socket connections for a specific test",
    "enable_socket(): Enable socket connections for a specific test",
    "allow_hosts([hosts]): Restrict socket connection to defined list of hosts",
)

# option flag -> (`config.option` dest, key in the host's options, default)
_OPTIONS = {
    "--disable-socket": ("disable_socket", "disable_socket", False),
    "--force-enable-socket": ("force_enable_socket", "force_enable_socket", False),
    "--allow-hosts": ("allow_hosts", "allow_hosts", None),
    "--allow-unix-socket": ("allow_unix_socket", "allow_unix_socket", False),
}


class SocketPlugin:
    """Registered as a built-in hook plugin, next to the HTTP / time mocking plugins."""

    name = "socket"
    # No mark requests a fixture (the HTTP / time mocking plugins' `marker_fixtures`).
    marker_fixtures: Dict[str, str] = {}

    def __init__(self, opts: Dict[str, Any]) -> None:
        import pytest_socket

        self._ps = pytest_socket
        self.opts = opts
        self._markers_added = False
        # DNS answers for `allow_hosts` names, kept for the session (pytest-socket 0.8+).
        self._resolution_cache: Dict[str, Any] = {}
        try:
            params = inspect.signature(pytest_socket.socket_allow_hosts).parameters
        except (TypeError, ValueError):
            params = {}
        self._has_resolution_cache = "resolution_cache" in params

    def seed_config(self, config: _KytoConfigObj) -> None:
        """Expose the plugin's options through `config.getoption` / `config.option`."""
        opt = config.option
        parser = config._parser
        for flag, (dest, key, default) in _OPTIONS.items():
            if not hasattr(opt, dest):
                val = self.opts.get(key)
                setattr(opt, dest, default if val is None else val)
            parser._opt_to_dest.setdefault(flag, dest)
            parser._opt_to_dest.setdefault(flag.lstrip("-"), dest)
            parser._opt_to_dest.setdefault(dest, dest)
        if not self._markers_added:
            for line in _MARKERS:
                config.addinivalue_line("markers", line)
            self._markers_added = True
        config.pluginmanager._plugins.setdefault(self.name, self)

    def make_fixtures(self) -> Dict[str, _FixtureDef]:
        ps = self._ps
        allow_unix = bool(self.opts.get("allow_unix_socket"))

        def socket_disabled() -> Iterator[None]:
            """disable socket.socket for duration of this test function"""
            ps.disable_socket(allow_unix_socket=allow_unix)
            yield

        def socket_enabled() -> Iterator[None]:
            """enable socket.socket for duration of this test function"""
            ps.enable_socket()
            yield

        return {
            f.__name__: _FixtureDef(f.__name__, f, scope="function", is_builtin=True)
            for f in (socket_disabled, socket_enabled)
        }

    def pytest_runtest_setup(self, item: _TestNode) -> None:
        """Pick the socket rules for this test, as pytest-socket's hook does."""
        if not hasattr(item, "fixturenames"):
            return
        ps = self._ps
        opts = self.opts
        allow_unix = bool(opts.get("allow_unix_socket"))
        fixturenames = item.fixturenames or ()

        # The `enable_socket` mark, the fixture or `--force-enable-socket` win.
        if (
            "socket_enabled" in fixturenames
            or item.get_closest_marker("enable_socket")
            or opts.get("force_enable_socket")
        ):
            ps.enable_socket()
            return

        if "socket_disabled" in fixturenames or item.get_closest_marker("disable_socket"):
            ps.disable_socket(allow_unix)
            return

        hosts = self._resolve_allow_hosts(item, allow_unix)
        if opts.get("disable_socket") and not hosts:
            ps.disable_socket(allow_unix)

    def pytest_runtest_teardown(self) -> None:
        self._ps._remove_restrictions()

    def _resolve_allow_hosts(self, item: _TestNode, allow_unix: bool) -> Optional[Any]:
        mark = item.get_closest_marker("allow_hosts")
        hosts: Optional[Any] = None
        if mark:
            hosts = mark.args[0]
        elif self.opts.get("allow_hosts"):
            hosts = self.opts["allow_hosts"]
        if self._has_resolution_cache:
            self._ps.socket_allow_hosts(
                hosts, allow_unix_socket=allow_unix, resolution_cache=self._resolution_cache
            )
        else:
            self._ps.socket_allow_hosts(hosts, allow_unix_socket=allow_unix)
        return hosts


def make_plugin(opts: Dict[str, Any]) -> Optional[SocketPlugin]:
    """The plugin when the host says pytest-socket is active, else None."""
    if not opts.get("active"):
        return None
    return SocketPlugin(opts)
