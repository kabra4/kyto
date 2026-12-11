"""Plugin and hook manager (`pytest_*` hook calling with hookwrappers)."""

from __future__ import annotations

import inspect
import sys
from typing import Any, Callable, Dict, List, Optional, Tuple


class _PluginManager:
    def __init__(self, hook_manager: "_HookManager") -> None:
        self._hooks = hook_manager
        self._plugins: Dict[str, Any] = {}
        self._added_hookspecs: bool = False

    def register(self, plugin: Any, name: Optional[str] = None) -> str:
        pname = name or getattr(plugin, "__name__", None) or f"plugin_{id(plugin)}"
        self._plugins[pname] = plugin
        self._hooks.register_plugin(plugin)
        return pname

    def add_hookspecs(self, module_or_class: Any) -> None:
        self._added_hookspecs = True

    def unregister(self, plugin: Any = None, name: Optional[str] = None) -> Any:
        if name and name in self._plugins:
            return self._plugins.pop(name)
        for k, v in list(self._plugins.items()):
            if v is plugin:
                return self._plugins.pop(k)
        return None

    def getplugin(self, name: str) -> Any:
        return self._plugins.get(name)

    def get_plugin(self, name: str) -> Any:
        return self.getplugin(name)

    def hasplugin(self, name: str) -> bool:
        return name in self._plugins

    def has_plugin(self, name: str) -> bool:
        return self.hasplugin(name)


class _HookOutcome:
    """Pluggy-compatible outcome object yielded to `@pytest.hookimpl(hookwrapper=True)` hooks."""

    def __init__(self, result: Any = None, excinfo: Optional[Tuple[Any, Any, Any]] = None) -> None:
        self._result = result
        self._excinfo = excinfo

    @property
    def excinfo(self) -> Optional[Tuple[Any, Any, Any]]:
        return self._excinfo

    def get_result(self) -> Any:
        if self._excinfo is not None:
            _, exc, tb = self._excinfo
            raise exc.with_traceback(tb)
        return self._result

    def force_result(self, result: Any) -> None:
        self._result = result
        self._excinfo = None

    def force_exception(self, exception: BaseException) -> None:
        self._result = None
        self._excinfo = (type(exception), exception, exception.__traceback__)


def _extract_hookimpl_meta(fn: Any) -> Dict[str, Any]:
    meta = getattr(fn, "pytest_impl", None)
    if meta is None:
        meta = getattr(fn, "_kyto_hookimpl", None)
    if isinstance(meta, dict):
        return {
            "hookwrapper": bool(meta.get("hookwrapper", False)),
            "wrapper": bool(meta.get("wrapper", False)),
            "tryfirst": bool(meta.get("tryfirst", False)),
            "trylast": bool(meta.get("trylast", False)),
            "specname": meta.get("specname"),
        }
    if meta is not None:
        return {
            "hookwrapper": bool(getattr(meta, "hookwrapper", False)),
            "wrapper": bool(getattr(meta, "wrapper", False)),
            "tryfirst": bool(getattr(meta, "tryfirst", False)),
            "trylast": bool(getattr(meta, "trylast", False)),
            "specname": getattr(meta, "specname", None),
        }
    return {
        "hookwrapper": False,
        "wrapper": False,
        "tryfirst": False,
        "trylast": False,
        "specname": None,
    }


def _call_hook_fn(fn: Callable[..., Any], kwargs: Dict[str, Any]) -> Any:
    try:
        sig = inspect.signature(fn)
    except (ValueError, TypeError):
        return fn(**kwargs)
    has_var_kw = any(p.kind == inspect.Parameter.VAR_KEYWORD for p in sig.parameters.values())
    if has_var_kw:
        return fn(**kwargs)
    accepted = {k: v for k, v in kwargs.items() if k in sig.parameters}
    return fn(**accepted)


class _HookEntry:
    __slots__ = (
        "name",
        "fn",
        "hookwrapper",
        "wrapper",
        "tryfirst",
        "trylast",
        "order",
        "is_builtin",
        "plugin_id",
        "is_conftest",
    )

    def __init__(
        self,
        name: str,
        fn: Callable[..., Any],
        meta: Dict[str, Any],
        order: int,
        is_builtin: bool = False,
        plugin_id: int = 0,
        is_conftest: bool = False,
    ) -> None:
        self.name = name
        self.fn = fn
        self.hookwrapper = meta["hookwrapper"]
        self.wrapper = meta["wrapper"]
        self.tryfirst = meta["tryfirst"]
        self.trylast = meta["trylast"]
        self.order = order
        self.is_builtin = is_builtin
        self.plugin_id = plugin_id
        self.is_conftest = is_conftest


class _HookCallerProxy:
    def __init__(self, manager: "_HookManager") -> None:
        self._manager = manager

    def __getattr__(self, hook_name: str) -> Callable[..., Any]:
        def _invoke(**kwargs: Any) -> Any:
            return self._manager.call_hook(hook_name, kwargs)

        return _invoke


class _HookManager:
    """Lightweight pluggy-compatible hook dispatcher supporting tryfirst/trylast/hookwrapper/wrapper."""

    SUPPORTED_HOOKS = (
        "pytest_addoption",
        "pytest_configure",
        "pytest_unconfigure",
        "pytest_sessionstart",
        "pytest_sessionfinish",
        "pytest_collection_modifyitems",
        "pytest_deselected",
        "pytest_runtest_makereport",
        "pytest_assertrepr_compare",
        "pytest_runtest_setup",
        "pytest_runtest_call",
        "pytest_runtest_teardown",
        "pytest_runtest_logstart",
        "pytest_runtest_logfinish",
        "pytest_runtest_logreport",
        "pytest_report_header",
        "pytest_terminal_summary",
        "pytest_ignore_collect",
        # pytest-recording's hook (built in; called with the VCR instance per cassette)
        "pytest_recording_configure",
        # xdist's per-worker setup hook; each worker calls it on itself (runner_init).
        "pytest_configure_node",
    )

    _RUNTEST_HOOK_NAMES = frozenset(
        {
            "pytest_runtest_setup",
            "pytest_runtest_call",
            "pytest_runtest_teardown",
            "pytest_runtest_makereport",
            "pytest_runtest_logreport",
            "pytest_runtest_logstart",
            "pytest_runtest_logfinish",
        }
    )

    def __init__(self) -> None:
        self._entries: Dict[str, List[_HookEntry]] = {}
        self._registered_ids: set = set()
        self._seq: int = 0
        self._has_any_runtest_hook: bool = False
        self.deselected_items: List[Any] = []
        self.proxy = _HookCallerProxy(self)

    def register_plugin(self, plugin: Any, is_builtin: bool = False, is_conftest: bool = False) -> None:
        pid = id(plugin)
        if pid in self._registered_ids:
            return
        self._registered_ids.add(pid)
        for attr_name in dir(plugin):
            try:
                fn = getattr(plugin, attr_name)
                # pluggy's marker stores a dict; mocks (e.g. `mock.call`) answer any attribute.
                is_impl = attr_name.startswith("pytest_") or (
                    callable(fn) and isinstance(getattr(fn, "pytest_impl", None), dict)
                )
            except Exception:
                continue
            if not is_impl or not callable(fn):
                continue
            meta = _extract_hookimpl_meta(fn)
            specname = meta.get("specname")
            hook_name = specname if isinstance(specname, str) and specname else attr_name
            if not hook_name.startswith("pytest_"):
                continue
            self._seq += 1
            entry = _HookEntry(
                hook_name,
                fn,
                meta,
                self._seq,
                is_builtin=is_builtin,
                plugin_id=pid,
                is_conftest=is_conftest,
            )
            self._entries.setdefault(hook_name, []).append(entry)
            if hook_name in self._RUNTEST_HOOK_NAMES:
                self._has_any_runtest_hook = True

    def has_hooks(self, hook_name: str) -> bool:
        return bool(self._entries.get(hook_name))

    def find_unsupported_hooks(self) -> List[str]:
        supported = set(self.SUPPORTED_HOOKS) | {"pytest_generate_tests"}
        return sorted(h for h in self._entries.keys() if h not in supported)

    def _ordered_entries(
        self,
        hook_name: str,
        lifo: bool = True,
        allowed_conftest_ids: Optional[set] = None,
    ) -> List[_HookEntry]:
        entries = list(self._entries.get(hook_name, []))
        if allowed_conftest_ids is not None:
            entries = [
                e for e in entries if (not e.is_conftest or e.plugin_id in allowed_conftest_ids)
            ]
        # Priority buckets: tryfirst (0) -> normal user (1) -> normal builtin (2) -> trylast (3)
        def _key(e: _HookEntry) -> Tuple[int, int]:
            if e.tryfirst:
                bucket = 0
            elif e.trylast:
                bucket = 3
            elif e.is_builtin:
                bucket = 2
            else:
                bucket = 1
            ord_val = -e.order if lifo else e.order
            return (bucket, ord_val)

        entries.sort(key=_key)
        return entries

    def call_hook(
        self,
        hook_name: str,
        kwargs: Dict[str, Any],
        *,
        firstresult: bool = False,
        default_impl: Optional[Callable[..., Any]] = None,
        lifo: bool = True,
        allowed_conftest_ids: Optional[set] = None,
    ) -> Any:
        if hook_name == "pytest_deselected":
            items = kwargs.get("items")
            if items:
                self.deselected_items.extend(items)

        ordered = self._ordered_entries(
            hook_name, lifo=lifo, allowed_conftest_ids=allowed_conftest_ids
        )
        wrappers = [e for e in ordered if e.hookwrapper or e.wrapper]
        impls = [e for e in ordered if not e.hookwrapper and not e.wrapper]

        # Enter all wrapper generators before inner hooks
        started_wrappers: List[Tuple[_HookEntry, Any]] = []
        try:
            for w in wrappers:
                gen = _call_hook_fn(w.fn, kwargs)
                next(gen)
                started_wrappers.append((w, gen))

            result: Any = None if firstresult else []
            excinfo: Optional[Tuple[Any, Any, Any]] = None
            try:
                if firstresult:
                    for e in impls:
                        res = _call_hook_fn(e.fn, kwargs)
                        if res is not None:
                            result = res
                            break
                    if result is None and default_impl is not None:
                        result = default_impl(**kwargs)
                else:
                    for e in impls:
                        res = _call_hook_fn(e.fn, kwargs)
                        if res is not None:
                            result.append(res)
                    if default_impl is not None:
                        res = default_impl(**kwargs)
                        if res is not None:
                            result.append(res)
            except BaseException:
                excinfo = sys.exc_info()

            # Unwind wrappers in reverse order (LIFO), honoring both legacy hookwrapper & pytest 8+ wrapper
            for w, gen in reversed(started_wrappers):
                if w.hookwrapper:
                    outcome = _HookOutcome(result=result, excinfo=excinfo)
                    try:
                        gen.send(outcome)
                    except StopIteration:
                        pass
                    except BaseException:
                        excinfo = sys.exc_info()
                        result = None
                        continue
                    result = outcome._result
                    excinfo = outcome._excinfo
                else:
                    # New-style `@pytest.hookimpl(wrapper=True)`
                    try:
                        if excinfo is not None:
                            gen.throw(excinfo[0], excinfo[1], excinfo[2])
                        else:
                            gen.send(result)
                    except StopIteration as stop:
                        result = stop.value
                        excinfo = None
                    except BaseException:
                        excinfo = sys.exc_info()
                        result = None

            if excinfo is not None:
                _, exc, tb = excinfo
                raise exc.with_traceback(tb)
            return result
        finally:
            for _, gen in reversed(started_wrappers):
                try:
                    gen.close()
                except Exception:
                    pass
