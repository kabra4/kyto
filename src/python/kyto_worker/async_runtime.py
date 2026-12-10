"""Async runtime parity for `pytest-asyncio` and `anyio` (loop scopes, modes, runners, port fixtures)."""

from __future__ import annotations

import asyncio
import contextlib
import contextvars
import inspect
import socket
import sys
import traceback
import warnings
from collections.abc import Sequence
from typing import Any, Callable, Dict, Iterator, List, Optional, Tuple

from kyto_worker.fixtures import SCOPE_ORDER

VALID_LOOP_SCOPES = tuple(SCOPE_ORDER.keys())
MATCH_FIXTURE_SCOPE = "fixture-scope"

UNSUPPORTED_ASYNC_TEST_MSG = (
    "async def functions are not natively supported.\n"
    "You need to install a suitable plugin for your async framework, for example:\n"
    "  - anyio\n"
    "  - pytest-asyncio\n"
    "  - pytest-tornasync\n"
    "  - pytest-trio\n"
    "  - pytest-twisted"
)

_DUPLICATE_LOOP_SCOPE_ERROR = (
    'An asyncio pytest marker defines both "scope" and "loop_scope", '
    'but it should only use "loop_scope".'
)

_MARKER_SCOPE_DEPRECATION = (
    'The "scope" keyword argument to the asyncio marker has been deprecated. '
    'Please use the "loop_scope" argument instead.'
)

_INVALID_LOOP_FACTORIES_KWARG = (
    "mark.asyncio 'loop_factories' must be a non-empty sequence of strings."
)

_RUNNER_TEARDOWN_WARNING = (
    "An exception occurred during teardown of an asyncio.Runner. "
    "The reason is likely that you closed the underlying event loop in a test, "
    "which prevents the cleanup of asynchronous generators by the runner.\n"
    "Here is the traceback of the exception triggered during teardown:\n%s"
)


class AsyncFailed(Exception):
    """Async plugin failure formatted without a Python traceback (like `pytest.fail(..., pytrace=False)`)."""

    pytrace = False


def _warning_cls(name: str, fallback: type) -> type:
    mod = sys.modules.get("pytest")
    cls = getattr(mod, name, None) if mod is not None else None
    return cls if isinstance(cls, type) and issubclass(cls, Warning) else fallback


def _get_event_loop_policy() -> Any:
    if not hasattr(asyncio, "get_event_loop_policy"):
        return None
    with warnings.catch_warnings():
        warnings.simplefilter("ignore", DeprecationWarning)
        return asyncio.get_event_loop_policy()


def _set_event_loop_policy(policy: Any) -> None:
    if policy is None or not hasattr(asyncio, "set_event_loop_policy"):
        return
    with warnings.catch_warnings():
        warnings.simplefilter("ignore", DeprecationWarning)
        asyncio.set_event_loop_policy(policy)


def _get_event_loop_no_warn() -> Optional[asyncio.AbstractEventLoop]:
    with warnings.catch_warnings():
        warnings.simplefilter("ignore", DeprecationWarning)
        try:
            return asyncio.get_event_loop()
        except RuntimeError:
            return None


def _set_event_loop(loop: Optional[asyncio.AbstractEventLoop]) -> None:
    with warnings.catch_warnings():
        warnings.simplefilter("ignore", DeprecationWarning)
        asyncio.set_event_loop(loop)


@contextlib.contextmanager
def _temporary_event_loop(loop: asyncio.AbstractEventLoop) -> Iterator[None]:
    old_loop = _get_event_loop_no_warn()
    if old_loop is loop:
        yield
        return
    _set_event_loop(loop)
    try:
        yield
    finally:
        _set_event_loop(old_loop)


@contextlib.contextmanager
def _temporary_event_loop_policy(policy: Any) -> Iterator[None]:
    if policy is None or not hasattr(asyncio, "set_event_loop_policy"):
        yield
        return
    old_policy = _get_event_loop_policy()
    if old_policy is policy:
        yield
        return
    _set_event_loop_policy(policy)
    try:
        yield
    finally:
        _set_event_loop_policy(old_policy)


class _CompatAsyncioRunner:
    """Minimal Python 3.9/3.10 fallback implementing the `asyncio.Runner` interface."""

    def __init__(
        self,
        *,
        debug: Optional[bool] = None,
        loop_factory: Optional[Callable[[], asyncio.AbstractEventLoop]] = None,
    ) -> None:
        self._debug = debug
        self._loop_factory = loop_factory
        self._loop: Optional[asyncio.AbstractEventLoop] = None
        self._context: Optional[contextvars.Context] = None
        self._closed = False

    def __enter__(self) -> "_CompatAsyncioRunner":
        return self

    def _lazy_init(self) -> asyncio.AbstractEventLoop:
        if self._closed:
            raise RuntimeError("Runner is closed")
        if self._loop is None:
            if self._loop_factory is None:
                self._loop = asyncio.new_event_loop()
                _set_event_loop(self._loop)
            else:
                self._loop = self._loop_factory()
            if self._debug is not None:
                self._loop.set_debug(self._debug)
            self._context = contextvars.copy_context()
        return self._loop

    def get_loop(self) -> asyncio.AbstractEventLoop:
        return self._lazy_init()

    def run(self, coro: Any, *, context: Optional[contextvars.Context] = None) -> Any:
        loop = self._lazy_init()
        ctx = context if context is not None else self._context
        if ctx is not None:
            task = ctx.run(loop.create_task, coro)
        else:
            task = loop.create_task(coro)
        return loop.run_until_complete(task)

    def __exit__(self, exc_type: Any, exc_val: Any, exc_tb: Any) -> None:
        self.close()

    def close(self) -> None:
        if self._closed:
            return
        self._closed = True
        loop = self._loop
        if loop is None:
            return
        try:
            if not loop.is_closed():
                to_cancel = asyncio.all_tasks(loop)
                if to_cancel:
                    for task in to_cancel:
                        task.cancel()
                    loop.run_until_complete(asyncio.gather(*to_cancel, return_exceptions=True))
                loop.run_until_complete(loop.shutdown_asyncgens())
                if hasattr(loop, "shutdown_default_executor"):
                    loop.run_until_complete(loop.shutdown_default_executor())
        finally:
            if self._loop_factory is None:
                _set_event_loop(None)
            if not loop.is_closed():
                loop.close()


def _new_asyncio_runner(
    *,
    debug: Optional[bool] = None,
    loop_factory: Optional[Callable[[], asyncio.AbstractEventLoop]] = None,
) -> Any:
    if hasattr(asyncio, "Runner"):
        return asyncio.Runner(debug=debug, loop_factory=loop_factory)
    return _CompatAsyncioRunner(debug=debug, loop_factory=loop_factory)


@contextlib.contextmanager
def _scoped_asyncio_runner_ctx(
    policy: Any,
    debug: bool,
    loop_factory: Optional[Callable[[], asyncio.AbstractEventLoop]] = None,
) -> Iterator[Any]:
    """Context manager matching `pytest-asyncio`'s `_{scope}_scoped_runner` fixture lifecycle."""
    effective_factory = loop_factory
    if effective_factory is None and policy is not None and not hasattr(asyncio, "set_event_loop_policy"):
        if hasattr(policy, "new_event_loop"):
            effective_factory = policy.new_event_loop
    with _temporary_event_loop_policy(policy):
        runner = _new_asyncio_runner(debug=debug, loop_factory=effective_factory).__enter__()
        if effective_factory is not None:
            _set_event_loop(runner.get_loop())
        try:
            yield runner
        except BaseException as exc:
            runner.__exit__(type(exc), exc, exc.__traceback__)
            raise
        else:
            with warnings.catch_warnings():
                warnings.filterwarnings("ignore", ".*BaseEventLoop.shutdown_asyncgens.*", RuntimeWarning)
                try:
                    runner.__exit__(None, None, None)
                except RuntimeError:
                    warnings.warn(
                        _RUNNER_TEARDOWN_WARNING % traceback.format_exc(),
                        RuntimeWarning,
                    )
        finally:
            if effective_factory is not None:
                _set_event_loop(None)


def _apply_contextvar_changes(context: contextvars.Context) -> Optional[Callable[[], None]]:
    """Copy contextvar updates from `context` to the active context; return a reset callback if any changed."""
    tokens: List[Tuple[contextvars.ContextVar[Any], contextvars.Token[Any]]] = []
    for var in context:
        try:
            if var.get() is context.get(var):
                continue
        except LookupError:
            pass
        tok = var.set(context.get(var))
        tokens.append((var, tok))
    if not tokens:
        return None

    def _restore() -> None:
        while tokens:
            var, tok = tokens.pop()
            var.reset(tok)

    return _restore


def _is_asyncio_fixture_function(obj: Any) -> bool:
    obj = getattr(obj, "__func__", obj)
    return bool(getattr(obj, "_force_asyncio_fixture", False))


def _get_fixture_loop_scope(obj: Any) -> Optional[str]:
    obj = getattr(obj, "__func__", obj)
    val = getattr(obj, "_loop_scope", None)
    return str(val) if val is not None else None


def _is_coroutine_or_asyncgen(obj: Any) -> bool:
    return inspect.iscoroutinefunction(obj) or inspect.isasyncgenfunction(obj)


def _parse_asyncio_marker(marker: Any, nodeid: str) -> Optional[str]:
    """Validate `@pytest.mark.asyncio(...)` arguments and return explicit `loop_scope` if given."""
    args = getattr(marker, "args", ()) or ()
    kwargs = getattr(marker, "kwargs", None) or {}
    if args or (kwargs and set(kwargs) - {"loop_scope", "scope", "loop_factories"}):
        raise AsyncFailed(
            f"{nodeid}: mark.asyncio accepts only keyword arguments 'loop_scope' and 'loop_factories'."
        )
    if "scope" in kwargs:
        if "loop_scope" in kwargs:
            raise AsyncFailed(f"{nodeid}: {_DUPLICATE_LOOP_SCOPE_ERROR}")
        warnings.warn(_warning_cls("PytestDeprecationWarning", DeprecationWarning)(_MARKER_SCOPE_DEPRECATION))
    scope = kwargs.get("loop_scope") or kwargs.get("scope")
    if scope is not None:
        if scope not in SCOPE_ORDER:
            raise AsyncFailed(
                f"{nodeid}: mark.asyncio got an unexpected loop scope value {scope!r}. "
                f"Valid scopes are: {', '.join(VALID_LOOP_SCOPES)}."
            )
    loop_factories = kwargs.get("loop_factories")
    if loop_factories is not None:
        if isinstance(loop_factories, str) or not isinstance(loop_factories, Sequence):
            raise AsyncFailed(f"{nodeid}: {_INVALID_LOOP_FACTORIES_KWARG}")
        if not loop_factories or any(
            not isinstance(name, str) or not name for name in loop_factories
        ):
            raise AsyncFailed(f"{nodeid}: {_INVALID_LOOP_FACTORIES_KWARG}")
        raise AsyncFailed(
            f"{nodeid}: mark.asyncio 'loop_factories' requires at least one "
            "pytest_asyncio_loop_factories hook implementation."
        )
    return str(scope) if scope is not None else None


# ---- Port fixtures (pytest-asyncio & anyio) ----


def _unused_port(socket_type: int) -> int:
    with contextlib.closing(socket.socket(type=socket_type)) as sock:
        sock.bind(("127.0.0.1", 0))
        return int(sock.getsockname()[1])


def _make_unused_port_factory(socket_type: int) -> Callable[[], int]:
    produced: set = set()

    def _factory() -> int:
        port = _unused_port(socket_type)
        while port in produced:
            port = _unused_port(socket_type)
        produced.add(port)
        return port

    return _factory


class _FreePortFactory:
    """AnyIO-compatible free port factory avoiding duplicate ports across calls."""

    def __init__(self, kind: socket.SocketKind) -> None:
        self._kind = kind
        self._generated: set = set()

    @property
    def kind(self) -> socket.SocketKind:
        return self._kind

    def __call__(self, family: Optional[socket.AddressFamily] = None) -> int:
        if family is not None:
            families = [family]
        else:
            families = [socket.AF_INET]
            if socket.has_ipv6:
                families.append(socket.AF_INET6)

        while True:
            port = 0
            with contextlib.ExitStack() as stack:
                for fam in families:
                    sock = stack.enter_context(socket.socket(fam, self._kind))
                    addr = "::1" if fam == socket.AF_INET6 else "127.0.0.1"
                    try:
                        sock.bind((addr, port))
                    except OSError:
                        break
                    if not port:
                        port = int(sock.getsockname()[1])
                else:
                    if port not in self._generated:
                        self._generated.add(port)
                        return port


# ---- AnyIO backend helpers & lease-based TestRunner manager ----


def _get_available_anyio_backends() -> Tuple[str, ...]:
    try:
        import anyio  # type: ignore

        if hasattr(anyio, "get_available_backends"):
            backends = tuple(anyio.get_available_backends())
            if backends:
                return backends
        if hasattr(anyio, "get_all_backends"):
            backends = tuple(anyio.get_all_backends())
            if backends:
                return backends
    except Exception:
        pass
    return ("asyncio",)


def _extract_anyio_backend_and_options(backend: Any) -> Tuple[str, Dict[str, Any]]:
    if isinstance(backend, str):
        return backend, {}
    if isinstance(backend, tuple) and len(backend) == 2:
        if isinstance(backend[0], str) and isinstance(backend[1], dict):
            return backend[0], backend[1]
    raise TypeError("anyio_backend must be either a string or tuple of (string, dict)")


class _StandaloneAnyioAsyncioRunner:
    """Standalone AnyIO-compatible asyncio TestRunner used when the `anyio` package is not installed."""

    def __init__(
        self,
        *,
        debug: Optional[bool] = None,
        use_uvloop: bool = False,
        loop_factory: Optional[Callable[[], asyncio.AbstractEventLoop]] = None,
    ) -> None:
        if use_uvloop and loop_factory is None:
            if sys.platform != "win32":
                import uvloop  # type: ignore

                loop_factory = uvloop.new_event_loop
            else:
                import winloop  # type: ignore

                loop_factory = winloop.new_event_loop
        self._runner = _new_asyncio_runner(debug=debug, loop_factory=loop_factory)
        self._queue: Optional[asyncio.Queue[Any]] = None
        self._runner_task: Optional[asyncio.Task[Any]] = None

    def __enter__(self) -> "_StandaloneAnyioAsyncioRunner":
        self._runner.__enter__()
        return self

    def __exit__(self, exc_type: Any, exc_val: Any, exc_tb: Any) -> None:
        if self._queue is not None and self._runner_task is not None and not self._runner_task.done():
            loop = self._runner.get_loop()
            if not loop.is_closed():
                self._queue.put_nowait(None)
                try:
                    loop.run_until_complete(self._runner_task)
                except BaseException:
                    pass
        self._runner_task = None
        self._queue = None
        self._runner.__exit__(exc_type, exc_val, exc_tb)

    def get_loop(self) -> asyncio.AbstractEventLoop:
        return self._runner.get_loop()

    def is_running(self) -> bool:
        try:
            asyncio.get_running_loop()
            return True
        except RuntimeError:
            return False

    async def _worker(self, queue: "asyncio.Queue[Any]") -> None:
        while True:
            item = await queue.get()
            if item is None:
                break
            coro, future = item
            try:
                res = await coro
            except BaseException as exc:
                if not future.cancelled():
                    future.set_exception(exc)
                if isinstance(exc, (KeyboardInterrupt, SystemExit)):
                    raise
            else:
                if not future.cancelled():
                    future.set_result(res)

    async def _call_in_task(self, func: Callable[..., Any], /, *args: Any, **kwargs: Any) -> Any:
        loop = self.get_loop()
        if self._runner_task is None or self._runner_task.done():
            self._queue = asyncio.Queue()
            self._runner_task = loop.create_task(self._worker(self._queue))
        assert self._queue is not None
        future: asyncio.Future[Any] = loop.create_future()
        self._queue.put_nowait((func(*args, **kwargs), future))
        return await future

    def run_fixture(self, fixture_func: Callable[..., Any], kwargs: Dict[str, Any]) -> Any:
        return self.get_loop().run_until_complete(self._call_in_task(fixture_func, **kwargs))

    def run_asyncgen_fixture(self, fixture_func: Callable[..., Any], kwargs: Dict[str, Any]) -> Iterator[Any]:
        agen = fixture_func(**kwargs)
        val = self.get_loop().run_until_complete(self._call_in_task(agen.asend, None))
        yield val
        try:
            self.get_loop().run_until_complete(self._call_in_task(agen.asend, None))
        except StopAsyncIteration:
            pass
        else:
            self.get_loop().run_until_complete(agen.aclose())
            raise RuntimeError("Async generator fixture did not stop")

    def run_test(self, test_func: Callable[..., Any], kwargs: Dict[str, Any]) -> None:
        self.get_loop().run_until_complete(self._call_in_task(test_func, **kwargs))


class _AnyioLease:
    __slots__ = ("_manager", "runner", "_released")

    def __init__(self, manager: "_AnyioRunnerManager", runner: Any) -> None:
        self._manager = manager
        self.runner = runner
        self._released = False

    def release(self) -> None:
        if not self._released:
            self._released = True
            self._manager._release()


class _AnyioRunnerManager:
    """Lease-counted AnyIO TestRunner lifecycle matching `anyio.pytest_plugin.get_runner`."""

    def __init__(self) -> None:
        self._current_runner: Any = None
        self._runner_stack: Optional[contextlib.ExitStack] = None
        self._leases: int = 0

    def acquire(self, backend_name: str, backend_options: Dict[str, Any]) -> _AnyioLease:
        if self._current_runner is None:
            stack = contextlib.ExitStack()
            try:
                runner = self._open_backend_runner(stack, backend_name, backend_options or {})
            except BaseException:
                stack.close()
                raise
            self._runner_stack = stack
            self._current_runner = runner
        self._leases += 1
        return _AnyioLease(self, self._current_runner)

    def _open_backend_runner(
        self,
        stack: contextlib.ExitStack,
        backend_name: str,
        backend_options: Dict[str, Any],
    ) -> Any:
        try:
            from anyio._core._eventloop import (  # type: ignore
                current_async_library,
                get_async_backend,
                reset_current_async_library,
                set_current_async_library,
            )

            asynclib = get_async_backend(backend_name)
            if current_async_library() is None:
                token = set_current_async_library(backend_name)
                stack.callback(reset_current_async_library, token)
            return stack.enter_context(asynclib.create_test_runner(backend_options))
        except ImportError as exc:
            # If `anyio` itself isn't installed, support `asyncio` natively and fail clearly for others.
            if getattr(exc, "name", None) and str(exc.name).startswith("anyio"):
                if backend_name != "asyncio":
                    raise LookupError(
                        f"AnyIO backend {backend_name!r} requires 'anyio' (and {backend_name!r}) to be installed"
                    ) from exc
                return stack.enter_context(_StandaloneAnyioAsyncioRunner(**backend_options))
            raise

    def _release(self) -> None:
        if self._leases <= 0:
            return
        self._leases -= 1
        if self._leases == 0:
            stack = self._runner_stack
            self._runner_stack = None
            self._current_runner = None
            if stack is not None:
                stack.close()

    @contextlib.contextmanager
    def runner(self, backend_name: str, backend_options: Dict[str, Any]) -> Iterator[Any]:
        lease = self.acquire(backend_name, backend_options)
        try:
            yield lease.runner
        finally:
            lease.release()

    def close_all(self) -> None:
        self._leases = 0
        stack = self._runner_stack
        self._runner_stack = None
        self._current_runner = None
        if stack is not None:
            stack.close()


def _is_anyio_runner_running(runner: Any) -> bool:
    is_running_fn = getattr(runner, "is_running", None)
    if callable(is_running_fn):
        return bool(is_running_fn())
    try:
        asyncio.get_running_loop()
        return True
    except RuntimeError:
        pass
    trio_mod = sys.modules.get("trio")
    if trio_mod is not None:
        try:
            return bool(trio_mod.lowlevel.in_trio_task())
        except Exception:
            pass
    return False


def _iterate_exception_group(exc: BaseException) -> Iterator[BaseException]:
    sub = getattr(exc, "exceptions", None)
    if sub is not None:
        for child in sub:
            yield from _iterate_exception_group(child)
    else:
        yield exc


def _check_anyio_exception_group(exc: BaseException, exit_types: Tuple[type, ...]) -> None:
    """Match `anyio.pytest_plugin`: unwrap `Exit`/`KeyboardInterrupt`/`SystemExit` from ExceptionGroups."""
    if not hasattr(exc, "exceptions"):
        return
    control = exit_types + (KeyboardInterrupt, SystemExit)
    for leaf in _iterate_exception_group(exc):
        if isinstance(leaf, control):
            raise leaf from exc
