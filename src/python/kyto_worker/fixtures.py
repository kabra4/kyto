"""Fixture definitions, active fixture entries and fixture extraction."""

from __future__ import annotations

import inspect
import types
from typing import Any, Callable, List, Optional


SCOPE_ORDER = {"session": 0, "package": 1, "module": 2, "class": 3, "function": 4}
_SCOPED_GROUP_ORDER = ("class", "module", "package", "session")
_CO_COROUTINE = 0x80
_CO_ASYNC_GENERATOR = 0x200
_NON_FIXTURE_TYPES = frozenset(
    {
        str,
        int,
        float,
        bool,
        bytes,
        list,
        dict,
        tuple,
        set,
        frozenset,
        type(None),
        types.ModuleType,
        types.BuiltinFunctionType,
        types.GetSetDescriptorType,
        types.MemberDescriptorType,
        types.MethodDescriptorType,
        types.WrapperDescriptorType,
    }
)


def _fast_is_coro_or_agen(fn: Any) -> tuple[bool, bool]:
    if type(fn) is types.FunctionType:
        d = fn.__dict__
        if "__wrapped__" not in d and "_is_coroutine_marker" not in d:
            flags = fn.__code__.co_flags
            return bool(flags & _CO_COROUTINE), bool(flags & _CO_ASYNC_GENERATOR)
    return inspect.iscoroutinefunction(fn), inspect.isasyncgenfunction(fn)


def _canonical_param_key(pidx: int, pval: Any) -> Any:
    if pidx >= 0:
        return ("idx", pidx)
    try:
        hash(pval)
        return ("val", type(pval), pval)
    except TypeError:
        return ("id", id(pval))


class _FixtureDef:
    __slots__ = (
        "name",
        "func",
        "raw_scope",
        "_resolved_scope",
        "_resolved_config_id",
        "autouse",
        "_params",
        "_params_loader",
        "ids",
        "is_builtin",
        "owner_order",
        "is_method",
    )

    def __init__(
        self,
        name: str,
        func: Callable[..., Any],
        scope: Any = "function",
        autouse: bool = False,
        params: Optional[List[Any]] = None,
        ids: Any = None,
        is_builtin: bool = False,
        owner_order: int = 0,
        is_method: bool = False,
        params_loader: Optional[Callable[[], Optional[List[Any]]]] = None,
    ) -> None:
        self.name = name
        self.func = func
        self.raw_scope = scope
        self._resolved_scope: Optional[str] = scope if isinstance(scope, str) and scope in SCOPE_ORDER else None
        self._resolved_config_id: Optional[int] = None
        self.autouse = autouse
        self._params = params
        self._params_loader = params_loader
        self.ids = ids
        self.is_builtin = is_builtin
        self.owner_order = owner_order
        self.is_method = is_method

    @property
    def params(self) -> Optional[List[Any]]:
        if self._params_loader is not None:
            loader = self._params_loader
            self._params_loader = None
            self._params = loader()
        return self._params

    @params.setter
    def params(self, value: Optional[List[Any]]) -> None:
        self._params_loader = None
        self._params = value

    @property
    def scope(self) -> str:
        if self._resolved_scope is not None:
            return self._resolved_scope
        if isinstance(self.raw_scope, str) and self.raw_scope in SCOPE_ORDER:
            return self.raw_scope
        return "function"

    def resolve_scope(self, config: Optional[Any]) -> str:
        if isinstance(self.raw_scope, str):
            if self.raw_scope not in SCOPE_ORDER:
                raise ValueError(f"fixture '{self.name}' got unknown scope {self.raw_scope!r}")
            self._resolved_scope = self.raw_scope
            return self.raw_scope
        if callable(self.raw_scope):
            cfg_id = id(config) if config is not None else None
            if self._resolved_scope is not None and self._resolved_config_id == cfg_id:
                return self._resolved_scope
            res = self.raw_scope(fixture_name=self.name, config=config)
            if not isinstance(res, str) or res not in SCOPE_ORDER:
                raise ValueError(
                    f"fixture '{self.name}' dynamic scope callable returned invalid scope {res!r}"
                )
            self._resolved_scope = res
            self._resolved_config_id = cfg_id
            return res
        raise ValueError(f"fixture '{self.name}' got invalid scope {self.raw_scope!r}")


class _ActiveFixtureEntry:
    __slots__ = ("fd_id", "name", "scope", "scope_key", "param_key", "value", "finalizers", "deps")

    def __init__(
        self,
        fd_id: Any,
        name: str,
        scope: str,
        scope_key: Any,
        param_key: Any,
        value: Any,
        deps: Optional[set] = None,
    ) -> None:
        self.fd_id = fd_id
        self.name = name
        self.scope = scope
        self.scope_key = scope_key
        self.param_key = param_key
        self.value = value
        self.finalizers: List[Callable[[], Any]] = []
        self.deps: set = set(deps or ())


def _extract_fixture_def(
    attr_name: str,
    obj: Any,
    owner_order: int,
    is_method: bool = False,
) -> Optional[_FixtureDef]:
    # Reject classes (`type(obj)` avoids invoking lazy `__class__` descriptors like Django's
    # `LazySettings`) and fast-path plain functions/primitives before falling back to
    # `inspect.getattr_static` (so mock/proxy objects like `MagicMock` / `LocalProxy` never
    # invoke `__getattr__` and fabricate fake fixture markers).
    obj_type = type(obj)
    if obj_type is types.FunctionType:
        d = obj.__dict__
        if not d:
            return None
        has_marker = "_fixture_function_marker" in d
        has_legacy = not has_marker and "_pytestfixturefunction" in d
        has_shim = not has_marker and not has_legacy and "_kyto_fixture" in d
        if not (has_marker or has_legacy or has_shim):
            return None
    elif obj_type in _NON_FIXTURE_TYPES or issubclass(obj_type, type):
        return None
    else:
        try:
            has_marker = inspect.getattr_static(obj, "_fixture_function_marker", None) is not None
            has_legacy = (
                not has_marker
                and inspect.getattr_static(obj, "_pytestfixturefunction", None) is not None
            )
            has_shim = (
                not has_marker
                and not has_legacy
                and inspect.getattr_static(obj, "_kyto_fixture", None) is not None
            )
        except Exception:
            return None

    if has_marker:
        try:
            marker = getattr(obj, "_fixture_function_marker", None)
        except Exception:
            return None
        # pytest 8.4+ / 9.x: FixtureFunctionDefinition
        if marker is not None:
            fn = getattr(obj, "_fixture_function", None)
            if fn is None and hasattr(obj, "_get_wrapped_function"):
                fn = obj._get_wrapped_function()
            if fn is None:
                return None
            scope = getattr(marker, "scope", "function")
            params = getattr(marker, "params", None)
            raw_name = getattr(marker, "name", None) or getattr(obj, "name", None) or attr_name
            name = raw_name if isinstance(raw_name, str) else attr_name
            return _FixtureDef(
                name=name,
                func=fn,
                scope=scope,
                autouse=bool(getattr(marker, "autouse", False)),
                params=list(params) if params is not None else None,
                ids=getattr(marker, "ids", None),
                owner_order=owner_order,
                is_method=is_method,
            )

    # pytest 7.x / early 8.x: _pytestfixturefunction attribute on function
    if has_legacy:
        try:
            legacy = getattr(obj, "_pytestfixturefunction", None)
        except Exception:
            return None
        if legacy is not None:
            scope = getattr(legacy, "scope", "function")
            params = getattr(legacy, "params", None)
            raw_name = getattr(legacy, "name", None) or attr_name
            name = raw_name if isinstance(raw_name, str) else attr_name
            return _FixtureDef(
                name=name,
                func=obj,
                scope=scope,
                autouse=bool(getattr(legacy, "autouse", False)),
                params=list(params) if params is not None else None,
                ids=getattr(legacy, "ids", None),
                owner_order=owner_order,
                is_method=is_method,
            )

    # Kyto built-in shim
    if has_shim:
        try:
            shim = getattr(obj, "_kyto_fixture", None)
        except Exception:
            return None
        if isinstance(shim, dict):
            raw_name = shim.get("name") or attr_name
            name = raw_name if isinstance(raw_name, str) else attr_name
            return _FixtureDef(
                name=name,
                func=obj,
                scope=shim.get("scope", "function"),
                autouse=bool(shim.get("autouse", False)),
                params=shim.get("params"),
                ids=shim.get("ids"),
                owner_order=owner_order,
                is_method=is_method,
            )

    return None
