"""Built-in VCR.py plugins: `pytest-recording` (entry point `recording`) and `pytest-vcr` (`vcr`).

Both wrap tests in VCR.py cassettes from `@pytest.mark.vcr`; VCR.py itself (`vcrpy`) does the
recording and playback, as with the real plugins. Only one flavor runs (`opts["plugin"]`), picked
by the host from the installed plugin. Fixture names, scopes, option precedence and cassette paths
follow pytest-recording 0.15 and pytest-vcr 1.0.2.
"""

from __future__ import annotations

import hashlib
import ipaddress
import os
import re
import socket
import sys
import threading
import warnings
from contextlib import contextmanager
from copy import deepcopy
from itertools import chain
from typing import TYPE_CHECKING, Any, Callable, Dict, Iterable, Iterator, List, Optional, Tuple

from kyto_worker.fixtures import _FixtureDef

if TYPE_CHECKING:
    from kyto_worker.config import _KytoConfigObj
    from kyto_worker.nodes import _FixtureRequest, _TestNode


RECORDING = "recording"
PYTEST_VCR = "vcr"

_RECORDING_MARKERS = (
    "vcr: Mark the test as using VCR.py.",
    "block_network: Block network access except for VCR recording.",
    "default_cassette: Override the default cassette name.",
    "allowed_hosts: List of regexes to match hosts to where connection must be allowed.",
)
_VCR_MARKERS = ("vcr: Mark the test as using VCR.py.",)

# option flag -> (`config.option` dest, CLI value key in `opts`, default)
_RECORDING_OPTIONS = {
    "--record-mode": ("record_mode", "record_mode", None),
    "--block-network": ("block_network", "block_network", False),
    "--allowed-hosts": ("allowed_hosts", "allowed_hosts", None),
    "--allow-private-ips": ("allow_private_ips", "allow_private_ips", False),
    "--disable-recording": ("disable_recording", "disable_recording", False),
}
_VCR_OPTIONS = {
    "--vcr-record": ("vcr_record", "vcr_record", None),
    "--vcr-record-mode": ("deprecated_vcr_record", "vcr_record_mode", None),
    "--disable-vcr": ("disable_vcr", "disable_vcr", False),
}

_ALLOWED_BLOCK_NETWORK_ARGUMENTS = ["allowed_hosts", "allow_private_ips"]

try:
    _MAX_FILENAME_LEN = os.pathconf(".", "PC_NAME_MAX")
except (AttributeError, ValueError, OSError):
    _MAX_FILENAME_LEN = 255


class UsageError(Exception):
    """Error in plugin usage (pytest-recording's `UsageError`)."""

    __module__ = "builtins"


class VcrPlugin:
    """The active flavor's markers, options and fixtures. Registered as a built-in hook plugin."""

    def __init__(self, opts: Dict[str, Any]) -> None:
        self.flavor: str = opts["plugin"]
        self.opts = opts
        self._markers_added = False

    def seed_config(self, config: _KytoConfigObj) -> None:
        """Expose the plugin's options through `config.getoption` / `config.option`."""
        opt = config.option
        parser = config._parser
        for flag, (dest, key, default) in self._options().items():
            if not hasattr(opt, dest):
                val = self.opts.get(key)
                setattr(opt, dest, default if val is None else val)
            parser._opt_to_dest.setdefault(flag, dest)
            parser._opt_to_dest.setdefault(flag.lstrip("-"), dest)
            parser._opt_to_dest.setdefault(dest, dest)
        if not self._markers_added:
            for line in _RECORDING_MARKERS if self.flavor == RECORDING else _VCR_MARKERS:
                config.addinivalue_line("markers", line)
            self._markers_added = True
        config.pluginmanager._plugins.setdefault(self.flavor, self)

    def pytest_configure(self, config: _KytoConfigObj) -> None:
        if self.flavor == RECORDING:
            _install_pycurl_wrapper()

    def pytest_unconfigure(self) -> None:
        if self.flavor == RECORDING:
            _uninstall_pycurl_wrapper()

    def make_fixtures(self) -> Dict[str, _FixtureDef]:
        if self.flavor == RECORDING:
            return _recording_fixtures()
        return _pytest_vcr_fixtures()

    def _options(self) -> Dict[str, Tuple[str, str, Any]]:
        return _RECORDING_OPTIONS if self.flavor == RECORDING else _VCR_OPTIONS


def make_plugin(opts: Dict[str, Any]) -> Optional[VcrPlugin]:
    """The built-in plugin for `opts["plugin"]`, or `None` when neither plugin is active."""
    if opts.get("plugin") not in (RECORDING, PYTEST_VCR):
        return None
    return VcrPlugin(opts)


# ---------------------------------------------------------------------------------------------
# pytest-recording
# ---------------------------------------------------------------------------------------------


def _recording_fixtures() -> Dict[str, _FixtureDef]:
    def record_mode(request: _FixtureRequest) -> str:
        """When recording is disabled the VCR recording mode should be "none" to prevent network access."""
        return request.config.getoption("--record-mode") or "none"

    def disable_recording(request: _FixtureRequest) -> bool:
        """Disable VCR.py integration."""
        return bool(request.config.getoption("--disable-recording"))

    def vcr_config() -> Dict[str, Any]:
        """A shareable configuration for VCR.use_cassette call."""
        return {}

    def allowed_hosts(request: _FixtureRequest) -> Optional[List[str]]:
        """List of regexes to match hosts to where connection must be allowed."""
        mark = request.node.get_closest_marker("block_network")
        config = request.getfixturevalue("vcr_config")
        hosts = (
            getattr(mark, "kwargs", {}).get("allowed_hosts")
            or request.config.getoption("--allowed-hosts")
            or config.get("allowed_hosts")
        )
        if isinstance(hosts, str):
            hosts = hosts.split(",")
        return hosts

    def allow_private_ips(request: _FixtureRequest) -> bool:
        """Whether connections to private IP addresses are allowed while network is blocked."""
        mark = request.node.get_closest_marker("block_network")
        config = request.getfixturevalue("vcr_config")
        return bool(
            getattr(mark, "kwargs", {}).get("allow_private_ips")
            or request.config.getoption("--allow-private-ips")
            or config.get("allow_private_ips")
        )

    def vcr_markers(request: _FixtureRequest) -> List[Any]:
        """All markers applied to the certain test together with cassette names associated with each marker."""
        return _markers_closest_first(request.node, "vcr")

    def block_network(request: _FixtureRequest, record_mode: str, vcr_markers: List[Any]) -> Iterator[None]:
        """Block network access in tests except for "none" VCR recording mode."""
        mark = request.node.get_closest_marker("block_network")
        if mark is not None:
            _validate_block_network_mark(mark)
        if vcr_markers:
            # `--record-mode` wins over the `vcr` mark, which wins over `vcr_config`.
            config = request.getfixturevalue("vcr_config")
            merged = _merge_kwargs(config, vcr_markers)
            if request.config.getoption("--record-mode") is None:
                record_mode = merged.get("record_mode", "none")
        if (mark or request.config.getoption("--block-network")) and (not vcr_markers or record_mode == "none"):
            hosts = request.getfixturevalue("allowed_hosts")
            private = request.getfixturevalue("allow_private_ips")
            with _blocking_context(allowed_hosts=hosts, allow_private_ips=private):
                yield
        else:
            yield

    def vcr(
        request: _FixtureRequest,
        vcr_markers: List[Any],
        vcr_cassette_dir: str,
        record_mode: str,
        disable_recording: bool,
        pytestconfig: Any,
    ) -> Iterator[Any]:
        """Install a cassette if a test is marked with `pytest.mark.vcr`."""
        if disable_recording or not vcr_markers:
            yield None
            return
        config = request.getfixturevalue("vcr_config")
        default_cassette = request.getfixturevalue("default_cassette_name")
        with _recording_use_cassette(
            default_cassette, vcr_cassette_dir, record_mode, vcr_markers, config, pytestconfig
        ) as cassette:
            yield cassette

    def vcr_cassette_dir(request: _FixtureRequest) -> str:
        """Each test module has its own cassettes directory to avoid name collisions."""
        module = request.node.path
        return os.path.join(str(module.parent), "cassettes", module.stem)

    def default_cassette_name(request: _FixtureRequest) -> str:
        mark = request.node.get_closest_marker("default_cassette")
        if mark is not None:
            assert mark.args, (
                "You should pass the cassette name as an argument to the `pytest.mark.default_cassette` marker"
            )
            return mark.args[0]
        return get_default_cassette_name(request.cls, request.node.name)

    return _fixture_defs(
        [
            (record_mode, "session", False),
            (disable_recording, "session", False),
            (vcr_config, "function", False),
            (allowed_hosts, "function", False),
            (allow_private_ips, "function", False),
            (vcr_markers, "function", False),
            (block_network, "function", True),
            (vcr, "function", True),
            (vcr_cassette_dir, "module", False),
            (default_cassette_name, "function", False),
        ]
    )


def get_default_cassette_name(test_class: Any, test_name: str) -> str:
    name = f"{test_class.__name__}.{test_name}" if test_class else test_name
    # Characters that file names cannot hold become `-`.
    for ch in r"<>?%*:|\"'/\\":
        name = name.replace(ch, "-")
    return name


def _recording_use_cassette(
    default_cassette: str,
    vcr_cassette_dir: str,
    record_mode: str,
    markers: List[Any],
    config: Dict[str, Any],
    pytestconfig: Any,
) -> Any:
    """A VCR instance's `use_cassette` context for the merged `vcr_config` and `vcr` marks."""
    from vcr import VCR

    merged = _merge_kwargs(config, markers)

    suffix = merged.get("serializer", ".yaml")
    if len(default_cassette) + len(suffix) > _MAX_FILENAME_LEN:
        hash_part = hashlib.md5(default_cassette.encode()).hexdigest()
        prefix = default_cassette[: _MAX_FILENAME_LEN - len(suffix) - len(hash_part) - 3]
        default_cassette = f"{prefix}...{hash_part}"

    if "record_mode" in merged:
        record_mode = merged["record_mode"]
    path_transformer = VCR.ensure_suffix(f".{merged['serializer']}" if "serializer" in merged else ".yaml")
    if record_mode == "rewrite":
        path = path_transformer(os.path.join(vcr_cassette_dir, default_cassette))
        try:
            os.remove(path)
        except FileNotFoundError:
            pass
        except OSError as exc:
            warnings.warn(f"Failed to remove cassette {path!r}: {exc}", stacklevel=2)
        record_mode = "new_episodes"
        # VCR.py does not know the "rewrite" mode and validates `record_mode`.
        if "record_mode" in merged:
            merged["record_mode"] = record_mode
    vcr = VCR(
        path_transformer=path_transformer,
        cassette_library_dir=vcr_cassette_dir,
        record_mode=record_mode,
    )

    def _extra_path(path: str) -> str:
        # Relative extra cassettes live in `vcr_cassette_dir`.
        return path if os.path.isabs(path) else os.path.join(vcr_cassette_dir, path)

    extra_paths = [_extra_path(path) for mark in markers for path in mark.args]
    vcr.register_persister(_combined_persister(extra_paths))
    pytestconfig.hook.pytest_recording_configure(config=pytestconfig, vcr=vcr)
    return vcr.use_cassette(default_cassette, **merged)


def _combined_persister(extra_paths: List[str]) -> Any:
    """A filesystem persister that also loads `extra_paths`, but saves only the main cassette."""
    from vcr.persisters.filesystem import FilesystemPersister
    from vcr.serialize import deserialize

    try:
        from vcr.cassette import CassetteNotFoundError
    except ImportError:  # VCR.py < 5
        CassetteNotFoundError = ValueError  # type: ignore[misc,assignment]

    def _load(path: str, serializer: Any) -> Tuple[List[Any], List[Any]]:
        try:
            with open(path, encoding="utf8") as f:
                content = f.read()
        except OSError:
            return [], []
        return deserialize(content, serializer)

    class CombinedPersister(FilesystemPersister):  # type: ignore[misc,valid-type]
        @classmethod
        def load_cassette(cls, cassette_path: Any, serializer: Any) -> Tuple[List[Any], List[Any]]:
            requests: List[Any] = []
            responses: List[Any] = []
            for path in _unique(chain((str(cassette_path),), extra_paths)):
                reqs, resps = _load(path, serializer)
                requests.extend(reqs)
                responses.extend(resps)
            if not requests or not responses:
                raise CassetteNotFoundError("No cassettes found.")
            return requests, responses

    return CombinedPersister


def _merge_kwargs(config: Dict[str, Any], markers: List[Any]) -> Dict[str, Any]:
    """`vcr_config` updated by the `vcr` marks' kwargs; the closest mark wins."""
    kwargs = deepcopy(config)
    for mark in reversed(markers):
        kwargs.update(mark.kwargs)
    return kwargs


def _validate_block_network_mark(mark: Any) -> None:
    if mark.args or not set(mark.kwargs) <= set(_ALLOWED_BLOCK_NETWORK_ARGUMENTS):
        allowed = ", ".join(f"`{arg}`" for arg in _ALLOWED_BLOCK_NETWORK_ARGUMENTS)
        raise UsageError(
            "Invalid arguments to `block_network`. "
            f"It accepts only the following keyword arguments: {allowed}. "
            f"Got args: {mark.args!r}; kwargs: {mark.kwargs!r}"
        )


# ---------------------------------------------------------------------------------------------
# pytest-vcr
# ---------------------------------------------------------------------------------------------


def _pytest_vcr_fixtures() -> Dict[str, _FixtureDef]:
    def _vcr_marker(request: _FixtureRequest) -> None:
        if request.node.get_closest_marker("vcr"):
            request.getfixturevalue("vcr_cassette")

    def vcr(request: _FixtureRequest, vcr_config: Dict[str, Any], vcr_cassette_dir: str) -> Any:
        """The VCR instance"""
        from vcr import VCR

        if request.config.getoption("--vcr-record-mode"):
            warnings.warn(
                "--vcr-record-mode has been deprecated and will be removed in a future "
                "release. Use --vcr-record instead.",
                DeprecationWarning,
            )
        kwargs = dict(
            cassette_library_dir=vcr_cassette_dir,
            path_transformer=VCR.ensure_suffix(".yaml"),
        )
        kwargs.update(vcr_config)
        _vcr_update_kwargs(request, kwargs)
        return VCR(**kwargs)

    def vcr_cassette(request: _FixtureRequest, vcr: Any, vcr_cassette_name: str) -> Iterator[Any]:
        """Wrap a test in a VCR.py cassette"""
        kwargs: Dict[str, Any] = {}
        _vcr_update_kwargs(request, kwargs)
        with vcr.use_cassette(vcr_cassette_name, **kwargs) as cassette:
            yield cassette

    def vcr_cassette_dir(request: _FixtureRequest) -> str:
        return os.path.join(str(request.node.path.parent), "cassettes")

    def vcr_cassette_name(request: _FixtureRequest) -> str:
        """Name of the VCR cassette"""
        if request.cls:
            return f"{request.cls.__name__}.{request.node.name}"
        return request.node.name

    def vcr_config() -> Dict[str, Any]:
        """Custom configuration for VCR.py"""
        return {}

    return _fixture_defs(
        [
            (_vcr_marker, "function", True),
            (vcr, "module", False),
            (vcr_cassette, "function", False),
            (vcr_cassette_dir, "module", False),
            (vcr_cassette_name, "function", False),
            (vcr_config, "module", False),
        ]
    )


def _vcr_update_kwargs(request: _FixtureRequest, kwargs: Dict[str, Any]) -> None:
    mark = request.node.get_closest_marker("vcr")
    if mark:
        kwargs.update(mark.kwargs)
    record_mode = request.config.getoption("--vcr-record-mode")
    record_mode = request.config.getoption("--vcr-record") or record_mode
    if record_mode:
        kwargs["record_mode"] = record_mode
    if request.config.getoption("--disable-vcr"):
        # Record but discard every response: no playback and no recording.
        kwargs["record_mode"] = "new_episodes"
        kwargs["before_record_response"] = lambda *args, **kwargs: None


# ---------------------------------------------------------------------------------------------
# Network blocking (pytest-recording's `--block-network` / `block_network` mark)
# ---------------------------------------------------------------------------------------------

# `socket.socket` itself stays usable (live servers); only the calls that reach a remote are guarded.
_original_connect = socket.socket.connect
_original_connect_ex = socket.socket.connect_ex
_original_socketpair = socket.socketpair

# On Windows `socket.socketpair()` makes a real loopback `connect()` (asyncio's self-pipe uses it);
# the guard lets it through while a `socketpair()` call runs on the same thread.
_socketpair_state = threading.local()

_pycurl: Any = None
_disable_pycurl = False
_pycurl_allowed_hosts: Optional[List[str]] = None
_pycurl_allow_private_ips = False


@contextmanager
def _blocking_context(allowed_hosts: Optional[List[str]] = None, allow_private_ips: bool = False) -> Iterator[None]:
    _block(allowed_hosts, allow_private_ips)
    try:
        yield
    finally:
        _unblock()


def _block(allowed_hosts: Optional[List[str]], allow_private_ips: bool) -> None:
    global _disable_pycurl, _pycurl_allowed_hosts, _pycurl_allow_private_ips
    socket.socket.connect = _network_guard(_original_connect, allowed_hosts, allow_private_ips)  # type: ignore[method-assign]
    socket.socket.connect_ex = _network_guard(_original_connect_ex, allowed_hosts, allow_private_ips)  # type: ignore[method-assign]
    socket.socketpair = _socketpair_guard(_original_socketpair)
    _disable_pycurl = True
    _pycurl_allowed_hosts = allowed_hosts
    _pycurl_allow_private_ips = allow_private_ips


def _unblock() -> None:
    global _disable_pycurl, _pycurl_allowed_hosts, _pycurl_allow_private_ips
    _disable_pycurl = False
    _pycurl_allowed_hosts = None
    _pycurl_allow_private_ips = False
    socket.socket.connect = _original_connect  # type: ignore[method-assign]
    socket.socket.connect_ex = _original_connect_ex  # type: ignore[method-assign]
    socket.socketpair = _original_socketpair


def _socketpair_guard(original: Callable[..., Any]) -> Callable[..., Any]:
    def socketpair_guard(*args: Any, **kwargs: Any) -> Any:
        previous = getattr(_socketpair_state, "active", False)
        _socketpair_state.active = True
        try:
            return original(*args, **kwargs)
        finally:
            _socketpair_state.active = previous

    return socketpair_guard


def _network_guard(
    original: Callable[..., Any], allowed_hosts: Optional[List[str]], allow_private_ips: bool
) -> Callable[..., Any]:
    def network_guard(self: Any, address: Any, *args: Any, **kwargs: Any) -> Any:
        if getattr(_socketpair_state, "active", False):
            return original(self, address, *args, **kwargs)
        host: Any = ""
        if self.family in (socket.AF_INET, socket.AF_INET6):
            host = address[0]
        elif self.family == getattr(socket, "AF_UNIX", object()):
            host = address
        if _is_host_allowed(host, allowed_hosts, allow_private_ips):
            return original(self, address, *args, **kwargs)
        raise _network_disabled_error(host, allowed_hosts, allow_private_ips)

    return network_guard


def _network_disabled_error(host: Any, allowed_hosts: Optional[List[str]], allow_private_ips: bool) -> RuntimeError:
    message = f"Network is disabled for host {host!r}"
    allowed = [repr(h) for h in allowed_hosts or ()]
    if allow_private_ips:
        allowed.append("private IPs")
    if allowed:
        message += f" (allowed hosts: {', '.join(allowed)})"
    return RuntimeError(message)


def _is_host_allowed(host: Any, allowed_hosts: Optional[List[str]], allow_private_ips: bool) -> bool:
    text = host.decode() if isinstance(host, (bytes, bytearray)) else host
    if allowed_hosts is not None:
        combined = "(" + ")|(".join(allowed_hosts) + ")"
        if re.match(combined, text):
            return True
    if allow_private_ips:
        try:
            return ipaddress.ip_address(text).is_private
        except ValueError:
            return False
    return False


def _install_pycurl_wrapper() -> None:
    """Swap `sys.modules["pycurl"]` for a proxy whose `Curl.perform` obeys network blocking."""
    global _pycurl
    try:
        import pycurl
    except ImportError:
        return
    _pycurl = pycurl

    class Curl:
        url: Optional[str] = None

        def __init__(self) -> None:
            object.__setattr__(self, "handle", pycurl.Curl())

        def __getattribute__(self, item: str) -> Any:
            handle = object.__getattribute__(self, "handle")
            if _disable_pycurl and item == "perform":
                from urllib.parse import urlparse

                host = urlparse(object.__getattribute__(self, "url")).hostname
                if not host or _is_host_allowed(host, _pycurl_allowed_hosts, _pycurl_allow_private_ips):
                    return getattr(handle, item)
                raise _network_disabled_error(host, _pycurl_allowed_hosts, _pycurl_allow_private_ips)
            if item in ("handle", "setopt", "url"):
                return object.__getattribute__(self, item)
            return getattr(handle, item)

        def __setattr__(self, key: str, value: Any) -> None:
            setattr(object.__getattribute__(self, "handle"), key, value)

        def setopt(self, option: int, value: Any) -> None:
            if option == pycurl.URL:
                type(self).url = value
            object.__getattribute__(self, "handle").setopt(option, value)

    class PyCurlWrapper:
        def __getattribute__(self, item: str) -> Any:
            if item == "Curl":
                return Curl
            return getattr(pycurl, item)

    sys.modules["pycurl"] = PyCurlWrapper()  # type: ignore[assignment]


def _uninstall_pycurl_wrapper() -> None:
    if _pycurl is not None:
        sys.modules["pycurl"] = _pycurl


# ---------------------------------------------------------------------------------------------
# Helpers
# ---------------------------------------------------------------------------------------------


def _fixture_defs(specs: Iterable[Tuple[Callable[..., Any], str, bool]]) -> Dict[str, _FixtureDef]:
    out: Dict[str, _FixtureDef] = {}
    for func, scope, autouse in specs:
        name = func.__name__
        out[name] = _FixtureDef(name, func, scope=scope, autouse=autouse, is_builtin=True)
    return out


def _markers_closest_first(node: _TestNode, name: str) -> List[Any]:
    """`node.iter_markers(name)` in pytest's order: the test's own marks first, then class, module."""
    return [m for m in reversed(node.own_markers) if m.name == name]


def _unique(items: Iterable[str]) -> Iterator[str]:
    seen = set()
    for item in items:
        if item not in seen:
            seen.add(item)
            yield item
