"""Runner mixin: fixture closure discovery, resolution, scopes and teardown."""

from __future__ import annotations

import functools
import inspect
import os
import types
from typing import Any, Callable, Dict, List, Optional, Sequence, Tuple

from kyto_worker.fixtures import SCOPE_ORDER, _ActiveFixtureEntry, _FixtureDef, _canonical_param_key, _extract_fixture_def
from kyto_worker.nodes import _FixtureRequest, _TestNode
from kyto_worker.tracebacks import _saferepr


_CO_GENERATOR = 0x20
_CO_COROUTINE = 0x80
_CO_ASYNC_GENERATOR = 0x200


def _inline_is_asyncio_fixture(obj: Any) -> bool:
    obj = getattr(obj, "__func__", obj)
    return bool(getattr(obj, "_force_asyncio_fixture", False))


class _RunnerFixturesMixin:
    def _show_fixture_setup(
        self,
        entry: _ActiveFixtureEntry,
        fd: _FixtureDef,
        dep_names: Sequence[str],
        param_choice: Optional[Tuple[int, Any]],
    ) -> None:
        """`--setup-show`: print the SETUP line now and the TEARDOWN line after teardown."""
        suffix = ""
        if param_choice is not None:
            pidx, pval = param_choice
            shown = pval
            if fd.ids is not None and pidx >= 0:
                try:
                    shown = fd.ids(pval) if callable(fd.ids) else fd.ids[pidx]
                except Exception:
                    shown = pval
            suffix = f"[{_saferepr(shown, maxsize=42)}]"
        indent = " " * 2 * SCOPE_ORDER[entry.scope]
        head = f"{entry.scope[0].upper()} {entry.name}"
        deps = sorted(d for d in dep_names if d != "request")
        used = f" (fixtures used: {', '.join(deps)})" if deps else ""
        self._send_setup_show(f"{indent}{'SETUP':<8} {head}{used}{suffix}")
        # First in the list, so it runs after the fixture's own teardown code.
        entry.finalizers.insert(0, lambda: self._send_setup_show(f"{indent}{'TEARDOWN':<8} {head}{suffix}"))

    def _send_setup_show(self, line: str) -> None:
        self.send(
            {
                "event": "live_log",
                "nodeid": self._current_log_nodeid,
                "phase": "setup_show",
                "line": line,
            }
        )

    def _cached_realpath(self, path: str) -> str:
        res = self._realpath_cache.get(path)
        if res is None:
            res = os.path.realpath(path)
            self._realpath_cache[path] = res
        return res

    def _collect_fixture_map_with_autouse(
        self,
        conftests: List[Dict[str, Any]],
        module: Optional[types.ModuleType],
        cls: Optional[type],
    ) -> Tuple[Dict[str, List[_FixtureDef]], Optional[Tuple[_FixtureDef, ...]]]:
        """Build (and cache) per-fixture-name precedence stacks and pre-sorted autouse fixtures."""
        cf_key = tuple(cf["abs_path"] for cf in conftests)
        cache_key = (cf_key, module, cls, len(self.conftest_fixtures_cache))
        cached = self._fixture_map_cache.get(cache_key)
        if cached is not None:
            return cached

        fmap: Dict[str, List[_FixtureDef]] = {
            name: [fd] for name, fd in self.builtin_fixtures.items()
        }

        def _push(fd: _FixtureDef) -> None:
            stack = fmap.setdefault(fd.name, [])
            if not stack or stack[-1].func is not fd.func or stack[-1].owner_order != fd.owner_order:
                stack.append(fd)

        for cf in conftests:
            real = self._cached_realpath(cf["abs_path"])
            for fd in self.conftest_fixtures_cache.get(real, []):
                _push(fd)

        # Cache module/class _FixtureDef objects per (container, attr) so id(fd) stays stable
        # across collection and execution for scoped fixture caching & grouping!
        if module is not None:
            mod_fxs = getattr(module, "_kyto_cached_fixtures", None)
            if mod_fxs is None:
                mod_fxs = []
                for aname, val in vars(module).items():
                    fd = _extract_fixture_def(aname, val, owner_order=100, is_method=False)
                    if fd is not None:
                        mod_fxs.append(fd)
                try:
                    setattr(module, "_kyto_cached_fixtures", mod_fxs)
                except Exception:
                    pass
            for fd in mod_fxs:
                _push(fd)

        if cls is not None:
            for base_idx, base in enumerate(reversed(cls.__mro__)):
                if base is object:
                    continue
                cls_fxs = base.__dict__.get("_kyto_cached_fixtures")
                if cls_fxs is None:
                    cls_fxs = []
                    for aname, raw_val in base.__dict__.items():
                        if aname == "_kyto_cached_fixtures":
                            continue
                        is_meth = not isinstance(raw_val, (staticmethod, classmethod))
                        val = raw_val.__func__ if isinstance(raw_val, (staticmethod, classmethod)) else raw_val
                        fd = _extract_fixture_def(
                            aname, val, owner_order=200 + base_idx, is_method=is_meth
                        )
                        if fd is not None:
                            cls_fxs.append(fd)
                    try:
                        setattr(base, "_kyto_cached_fixtures", cls_fxs)
                    except Exception:
                        pass
                for fd in cls_fxs:
                    _push(fd)

        autouse_tops: List[_FixtureDef] = []
        has_dynamic_scope = False
        for stack in fmap.values():
            if any(fd.autouse for fd in stack):
                top = stack[-1]
                autouse_tops.append(top)
                if callable(top.raw_scope) or top._resolved_scope is None:
                    has_dynamic_scope = True
        if has_dynamic_scope:
            cached_autouse: Optional[Tuple[_FixtureDef, ...]] = None
        else:
            autouse_tops.sort(key=lambda fd: (SCOPE_ORDER[fd.scope], fd.owner_order))
            cached_autouse = tuple(autouse_tops)

        entry = (fmap, cached_autouse)
        self._fixture_map_cache[cache_key] = entry
        return entry

    def _collect_fixture_map(
        self,
        conftests: List[Dict[str, Any]],
        module: Optional[types.ModuleType],
        cls: Optional[type],
    ) -> Dict[str, List[_FixtureDef]]:
        """Build per-fixture-name precedence stacks (lowest -> highest) supporting shadowing."""
        return self._collect_fixture_map_with_autouse(conftests, module, cls)[0]

    # ---- Test Item Expansion (parametrize, parametrized fixtures, generate_tests) ----

    def _get_func_argnames(self, func: Callable[..., Any], is_method: bool) -> Tuple[str, ...]:
        cache_key = (func, is_method)
        try:
            cached = self._argnames_cache.get(cache_key)
            if cached is not None:
                return cached
        except TypeError:
            cache_key = None  # type: ignore[assignment]

        if (
            type(func) is types.FunctionType
            and "__wrapped__" not in func.__dict__
            and "__signature__" not in func.__dict__
        ):
            co = func.__code__
            n_args = co.co_argcount + co.co_kwonlyargcount
            raw_names = co.co_varnames[:n_args]
            if is_method and raw_names and raw_names[0] in ("self", "cls"):
                raw_names = raw_names[1:]
            patchings = func.__dict__.get("patchings")
            if patchings:
                import unittest.mock as _umock

                num_injected = sum(
                    1 for p in patchings if getattr(p, "new", _umock.DEFAULT) is _umock.DEFAULT
                )
                if num_injected > 0:
                    raw_names = raw_names[num_injected:]
            res: Tuple[str, ...] = raw_names
        else:
            try:
                sig = inspect.signature(func)
            except (ValueError, TypeError):
                res = ()
            else:
                names = []
                for idx, (pname, p) in enumerate(sig.parameters.items()):
                    if is_method and idx == 0 and pname in ("self", "cls"):
                        continue
                    if p.kind in (inspect.Parameter.VAR_POSITIONAL, inspect.Parameter.VAR_KEYWORD):
                        continue
                    names.append(pname)
                # Account for `@unittest.mock.patch(...)` decorators which inject positional mock args!
                patchings = getattr(func, "patchings", None)
                if patchings:
                    import unittest.mock as _umock

                    num_injected = sum(
                        1 for p in patchings if getattr(p, "new", _umock.DEFAULT) is _umock.DEFAULT
                    )
                    if num_injected > 0:
                        names = names[num_injected:]
                res = tuple(names)

        if cache_key is not None:
            try:
                self._argnames_cache[cache_key] = res
            except TypeError:
                pass
        return res

    def _collect_required_fixture_tree(
        self,
        initial_names: Sequence[str],
        fmap: Dict[str, List[_FixtureDef]],
        marks: Sequence[Any],
        autouse_tops: Optional[Tuple[_FixtureDef, ...]] = None,
    ) -> Tuple[List[str], List[_FixtureDef]]:
        """
        Find all fixtures reachable from initial_names + usefixtures + autouse,
        following fixture shadowing chains (`def db(db):` -> parent `db`).
        Returns `(unique_fixture_names, reachable_fixture_defs)`.
        """
        # Queue items are `(name, stack_idx_or_None)`
        queue: List[Tuple[str, Optional[int]]] = []
        if autouse_tops is not None:
            for fd in autouse_tops:
                stack = fmap.get(fd.name)
                if stack:
                    queue.append((fd.name, len(stack) - 1))
        else:
            for fname, stack in fmap.items():
                # In pytest, if any definition in the stack is autouse, the active override runs automatically.
                if any(fd.autouse for fd in stack):
                    queue.append((fname, len(stack) - 1))
        for m in marks:
            if m.name == "usefixtures":
                for arg in m.args:
                    queue.append((str(arg), None))
        for nm in initial_names:
            queue.append((nm, None))

        if not queue:
            return [], []

        needed_names: List[str] = []
        seen_names: set = set()
        reachable_defs: List[_FixtureDef] = []
        seen_slots: set = set()

        q_idx = 0
        while q_idx < len(queue):
            name, explicit_idx = queue[q_idx]
            q_idx += 1
            if name == "request":
                continue
            stack = fmap.get(name)
            if not stack:
                if name not in seen_names:
                    seen_names.add(name)
                    needed_names.append(name)
                continue
            idx = (len(stack) - 1) if explicit_idx is None else explicit_idx
            if idx < 0 or idx >= len(stack):
                continue
            slot = (name, idx)
            if slot in seen_slots:
                continue
            seen_slots.add(slot)
            if name not in seen_names:
                seen_names.add(name)
                needed_names.append(name)
            fd = stack[idx]
            reachable_defs.append(fd)
            for dep in self._get_func_argnames(fd.func, is_method=fd.is_method):
                if dep == name:
                    if idx > 0:
                        queue.append((dep, idx - 1))
                else:
                    queue.append((dep, None))
        return needed_names, reachable_defs

    # ---- Fixture Resolution & Scope Teardown ----

    def add_finalizer(self, scope: str, scope_key: Any, fn: Callable[[], Any]) -> None:
        self.scope_finalizers[scope].setdefault(scope_key, []).append(fn)

    def _run_finalizer_list(self, scope: str, fins: List[Callable[[], Any]]) -> List[Tuple[str, BaseException, Any]]:
        errors: List[Tuple[str, BaseException, Any]] = []
        for fn in reversed(fins):
            try:
                res = fn()
                if res is not None and inspect.isawaitable(res):
                    self._get_event_loop().run_until_complete(res)
            except BaseException as exc:
                errors.append((scope, exc, exc.__traceback__))
        return errors

    def _teardown_scope(self, scope: str, scope_key: Any) -> List[Tuple[str, BaseException, Any]]:
        errors: List[Tuple[str, BaseException, Any]] = []
        # First tear down standalone finalizers registered after entries (LIFO), then entries in reverse creation order
        fins = self.scope_finalizers[scope].pop(scope_key, None)
        if fins:
            errors.extend(self._run_finalizer_list(scope, fins))
        entries = self.scope_entries[scope].pop(scope_key, None)
        if entries:
            is_higher = scope != "function"
            for entry in reversed(entries):
                if is_higher and entry.param_key is not None:
                    self._active_param_higher_entries.discard((scope, scope_key, entry.fd_id))
                if entry.finalizers:
                    errors.extend(self._run_finalizer_list(scope, entry.finalizers))
                    entry.finalizers.clear()
        return errors

    def _teardown_entry_and_dependents(
        self,
        target_scope: str,
        target_scope_key: Any,
        target_fd_id: Any,
    ) -> List[Tuple[str, BaseException, Any]]:
        """Tear down a specific active fixture entry and all active entries transitively depending on it (LIFO)."""
        target_id = (target_scope, target_scope_key, target_fd_id)
        to_remove: set = {target_id}

        # Fixed-point closure across all scopes to find transitive dependents
        changed = True
        while changed:
            changed = False
            for sc in ("function", "class", "module", "package", "session"):
                for skey, entries in self.scope_entries[sc].items():
                    for e in entries:
                        eid = (sc, skey, e.fd_id)
                        if eid not in to_remove and (e.deps & to_remove):
                            to_remove.add(eid)
                            changed = True

        errors: List[Tuple[str, BaseException, Any]] = []
        # Tear down narrowest scope -> widest scope, reverse creation order within each scope
        for sc in ("function", "class", "module", "package", "session"):
            for skey in list(self.scope_entries[sc].keys()):
                entries = self.scope_entries[sc].get(skey, [])
                kept: List[_ActiveFixtureEntry] = []
                doomed: List[_ActiveFixtureEntry] = []
                for e in entries:
                    if (sc, skey, e.fd_id) in to_remove:
                        doomed.append(e)
                    else:
                        kept.append(e)
                if doomed:
                    if kept:
                        self.scope_entries[sc][skey] = kept
                    else:
                        self.scope_entries[sc].pop(skey, None)
                    for e in reversed(doomed):
                        if sc != "function" and e.param_key is not None:
                            self._active_param_higher_entries.discard((sc, skey, e.fd_id))
                        if e.finalizers:
                            errors.extend(self._run_finalizer_list(sc, e.finalizers))
                            e.finalizers.clear()
        return errors

    def _teardown_stale_param_fixtures(self, next_node: _TestNode) -> List[Tuple[str, BaseException, Any]]:
        """Tear down active higher-scoped parametrized fixtures whose parameter is not reused by `next_node`."""
        if not self._active_param_higher_entries:
            return []
        errors: List[Tuple[str, BaseException, Any]] = []
        for sc in ("class", "module", "package", "session"):
            for skey in list(self.scope_entries[sc].keys()):
                entries = list(self.scope_entries[sc].get(skey, []))
                for e in reversed(entries):
                    if e.param_key is None:
                        continue
                    if next_node.active_param_keys.get(e.fd_id) != e.param_key:
                        errors.extend(self._teardown_entry_and_dependents(sc, skey, e.fd_id))
        return errors

    def _transition_scopes(self, new_pkg: str, new_mod: str, new_cls: Optional[Tuple[Any, ...]]) -> List[Tuple[str, BaseException, Any]]:
        errors: List[Tuple[str, BaseException, Any]] = []
        if self.active_scope_keys["class"] is not None and self.active_scope_keys["class"] != new_cls:
            errors.extend(self._teardown_scope("class", self.active_scope_keys["class"]))
        if self.active_scope_keys["module"] is not None and self.active_scope_keys["module"] != new_mod:
            errors.extend(self._teardown_scope("module", self.active_scope_keys["module"]))
        if self.active_scope_keys["package"] is not None and self.active_scope_keys["package"] != new_pkg:
            errors.extend(self._teardown_scope("package", self.active_scope_keys["package"]))
        self.active_scope_keys["package"] = new_pkg
        self.active_scope_keys["module"] = new_mod
        self.active_scope_keys["class"] = new_cls
        return errors

    def _scope_key_for(self, scope: str, node: _TestNode) -> Any:
        if scope == "session":
            return "session"
        if scope == "package":
            return os.path.dirname(node.abs_path)
        if scope == "module":
            return node.abs_path
        if scope == "class":
            return (
                (node.abs_path, node.cls.__name__)
                if node.cls is not None
                else (node.abs_path, "__fn__", node.nodeid)
            )
        return node.nodeid

    def resolve_fixture(
        self,
        name: str,
        node: _TestNode,
        requesting_scope: str = "function",
        max_stack_idx: Optional[int] = None,
        requester_entry: Optional[_ActiveFixtureEntry] = None,
    ) -> Any:
        # Direct callspec param (non-indirect) is available at its declared scope (default: function) or narrower
        if max_stack_idx is None and name in node.callspec_params:
            param_scope = node.callspec_param_scopes.get(name, "function")
            if SCOPE_ORDER[param_scope] <= SCOPE_ORDER[requesting_scope]:
                return node.callspec_params[name]

        if name == "request":
            return _FixtureRequest(
                runner=self,
                node=node,
                scope=requesting_scope,
                fixturename=None,
                scope_key=self._scope_key_for(requesting_scope, node),
                owner_entry=requester_entry,
            )

        stack = self._current_fixture_map.get(name)
        if not stack:
            raise LookupError(f"fixture '{name}' not found")

        idx = (len(stack) - 1) if max_stack_idx is None else max_stack_idx
        if idx < 0:
            cycle = " -> ".join([n for n, _ in self._resolving_stack] + [name])
            raise RuntimeError(f"Recursive fixture dependency detected: {cycle}")
        fd = stack[idx]

        # Resolve dynamic callable scope (`scope=callable`) against config
        fd_scope = fd.resolve_scope(self.config_obj)

        # Validate scope compatibility (a wider-scoped fixture cannot depend on a narrower one)
        if SCOPE_ORDER[fd_scope] > SCOPE_ORDER[requesting_scope]:
            raise RuntimeError(
                f"ScopeMismatch: You tried to access the {fd_scope} scoped fixture {name} "
                f"with a {requesting_scope} scoped request object"
            )

        slot = (name, idx)
        if slot in self._resolving_stack:
            cycle = " -> ".join([n for n, _ in self._resolving_stack] + [name])
            raise RuntimeError(f"Recursive fixture dependency detected: {cycle}")

        scope_key = self._scope_key_for(fd_scope, node)
        # Match fixture param by exact FixtureDef identity first, falling back to indirect name on top override
        param_choice = node.fixture_param_choices.get(id(fd))
        if param_choice is None and idx == len(stack) - 1 and name in node.indirect_params:
            param_choice = (-1, node.indirect_params[name])
        if param_choice is not None:
            pidx, pval = param_choice
            param_key = _canonical_param_key(pidx, pval)
        else:
            param_key = None

        fd_id = id(fd)
        entries = self.scope_entries[fd_scope].setdefault(scope_key, [])
        existing_entry: Optional[_ActiveFixtureEntry] = None
        for e in entries:
            if e.fd_id == fd_id:
                existing_entry = e
                break

        if existing_entry is not None:
            if existing_entry.param_key == param_key:
                if requester_entry is not None:
                    requester_entry.deps.add((fd_scope, scope_key, fd_id))
                return existing_entry.value
            # Active parametrized fixture has a different parameter -> tear it down cleanly first!
            self._teardown_entry_and_dependents(fd_scope, scope_key, fd_id)
            entries = self.scope_entries[fd_scope].setdefault(scope_key, [])

        # Pre-create entry so `request.addfinalizer` and dependency tracking bind directly to it
        entry = _ActiveFixtureEntry(
            fd_id=fd_id,
            name=name,
            scope=fd_scope,
            scope_key=scope_key,
            param_key=param_key,
            value=None,
        )

        self._resolving_stack.append(slot)
        try:
            dep_names = self._get_func_argnames(fd.func, is_method=fd.is_method)
            kwargs: Dict[str, Any] = {}
            for dep in dep_names:
                if dep == "request":
                    kwargs["request"] = _FixtureRequest(
                        runner=self,
                        node=node,
                        scope=fd_scope,
                        fixturename=name,
                        scope_key=scope_key,
                        param=param_choice[1] if param_choice is not None else None,
                        has_param=param_choice is not None,
                        fixture_stack_idx=idx,
                        owner_entry=entry,
                    )
                elif dep == name:
                    # Fixture shadowing (`def db(db):`): resolve parent fixture one level down the stack!
                    kwargs[dep] = self.resolve_fixture(
                        dep,
                        node,
                        requesting_scope=fd_scope,
                        max_stack_idx=idx - 1,
                        requester_entry=entry,
                    )
                else:
                    kwargs[dep] = self.resolve_fixture(
                        dep,
                        node,
                        requesting_scope=fd_scope,
                        max_stack_idx=None,
                        requester_entry=entry,
                    )

            call_fn = fd.func
            if fd.is_method and node.cls is not None:
                if fd_scope == "function":
                    instance = node.get_class_instance()
                elif node.is_unittest:
                    instance = node.cls(methodName=node.originalname)
                else:
                    instance = node.cls()
                call_fn = functools.partial(fd.func, instance)

            # Execute fixture: async gen, async func, sync gen (yield), or plain sync func
            fn_obj = fd.func
            if (
                type(fn_obj) is types.FunctionType
                and "__wrapped__" not in fn_obj.__dict__
                and "_is_coroutine_marker" not in fn_obj.__dict__
            ):
                co_flags = fn_obj.__code__.co_flags
                is_agen = bool(co_flags & _CO_ASYNC_GENERATOR)
                is_coro = bool(co_flags & _CO_COROUTINE)
                is_gen = bool(co_flags & _CO_GENERATOR)
            else:
                is_agen = inspect.isasyncgenfunction(fn_obj)
                is_coro = inspect.iscoroutinefunction(fn_obj)
                is_gen = inspect.isgeneratorfunction(fn_obj)
            is_forced_asyncio = _inline_is_asyncio_fixture(fn_obj)

            if is_agen or is_coro or is_forced_asyncio:
                import contextvars
                from kyto_worker.async_runtime import (
                    AsyncFailed,
                    MATCH_FIXTURE_SCOPE,
                    _apply_contextvar_changes,
                    _extract_anyio_backend_and_options,
                    _get_fixture_loop_scope,
                    _is_anyio_runner_running,
                    _temporary_event_loop,
                )

                use_anyio = (
                    (is_agen or is_coro)
                    and not is_forced_asyncio
                    and not self.anyio_disabled
                    and "anyio_backend" in node.fixturenames
                )
                use_asyncio = (
                    not use_anyio
                    and not self.asyncio_disabled
                    and (is_forced_asyncio or self.effective_asyncio_mode == "auto")
                )

                if use_anyio:
                    if "anyio_backend" in kwargs:
                        backend_val = kwargs["anyio_backend"]
                    else:
                        backend_val = self.resolve_fixture(
                            "anyio_backend",
                            node,
                            requesting_scope=fd_scope,
                            max_stack_idx=None,
                            requester_entry=entry,
                        )
                    backend_name, backend_options = _extract_anyio_backend_and_options(backend_val)
                    lease = self._get_anyio_manager().acquire(backend_name, backend_options)
                    if _is_anyio_runner_running(lease.runner):
                        lease.release()
                        raise RuntimeError(
                            "Cannot schedule a coroutine in the test runner while another is already running; "
                            "likely caused by request.getfixturevalue() on an async fixture."
                        )
                    if is_agen:
                        gen = lease.runner.run_asyncgen_fixture(call_fn, kwargs)
                        try:
                            val = next(gen)
                        except BaseException:
                            try:
                                gen.close()
                            finally:
                                lease.release()
                            raise

                        def _fin_anyio_agen(g=gen, l=lease) -> None:
                            try:
                                try:
                                    next(g)
                                except StopIteration:
                                    pass
                                finally:
                                    g.close()
                            finally:
                                l.release()

                        entry.finalizers.append(_fin_anyio_agen)
                    else:
                        try:
                            val = lease.runner.run_fixture(call_fn, kwargs)
                        except BaseException:
                            lease.release()
                            raise
                        entry.finalizers.append(lease.release)

                elif use_asyncio:
                    explicit_ls = _get_fixture_loop_scope(fd.func)
                    default_fls = self.asyncio_default_fixture_loop_scope
                    if explicit_ls is not None:
                        loop_scope = explicit_ls
                    elif default_fls is not None and default_fls != MATCH_FIXTURE_SCOPE:
                        loop_scope = default_fls
                    else:
                        loop_scope = fd_scope
                    if loop_scope not in SCOPE_ORDER:
                        raise ValueError(
                            f"fixture '{name}' got invalid loop_scope {loop_scope!r}"
                        )
                    runner_name = f"_{loop_scope}_scoped_runner"
                    runner = self.resolve_fixture(
                        runner_name,
                        node,
                        requesting_scope=fd_scope,
                        max_stack_idx=None,
                        requester_entry=entry,
                    )
                    if is_agen:
                        agen = call_fn(**kwargs)

                        async def _setup_agen(ag=agen):
                            return await ag.__anext__()

                        ctx = contextvars.copy_context()
                        val = runner.run(_setup_agen(), context=ctx)
                        reset_cv = _apply_contextvar_changes(ctx)

                        def _fin_asyncio_agen(ag=agen, r=runner, c=ctx, rcv=reset_cv) -> None:
                            async def _teardown_agen() -> None:
                                try:
                                    await ag.__anext__()
                                except StopAsyncIteration:
                                    pass
                                else:
                                    await ag.aclose()
                                    raise ValueError(
                                        "Async generator fixture didn't stop.Yield only once."
                                    )

                            try:
                                r.run(_teardown_agen(), context=c)
                            finally:
                                if rcv is not None:
                                    rcv()

                        entry.finalizers.append(_fin_asyncio_agen)
                    elif is_coro:
                        async def _setup_coro(fn=call_fn, kw=kwargs):
                            return await fn(**kw)

                        ctx = contextvars.copy_context()
                        val = runner.run(_setup_coro(), context=ctx)
                        reset_cv = _apply_contextvar_changes(ctx)
                        if reset_cv is not None:
                            entry.finalizers.append(reset_cv)
                    elif is_gen:
                        loop = runner.get_loop()
                        with _temporary_event_loop(loop):
                            gen = call_fn(**kwargs)
                            val = next(gen)

                        def _fin_sync_asyncio_gen(g=gen, lp=loop) -> None:
                            with _temporary_event_loop(lp):
                                try:
                                    next(g)
                                except StopIteration:
                                    pass
                                finally:
                                    g.close()

                        entry.finalizers.append(_fin_sync_asyncio_gen)
                    else:
                        with _temporary_event_loop(runner.get_loop()):
                            val = call_fn(**kwargs)

                elif is_agen or is_coro:
                    auto_str = " with autouse=True" if fd.autouse else ""
                    raise AsyncFailed(
                        f"{node.name!r} requested an async fixture {name!r}{auto_str}, "
                        "with no plugin or hook that handled it. "
                        "This is an error, as pytest does not natively support it."
                    )
                elif is_gen:
                    gen = call_fn(**kwargs)
                    val = next(gen)

                    def _fin_gen_fallback(g=gen):
                        try:
                            next(g)
                        except StopIteration:
                            pass
                        finally:
                            g.close()

                    entry.finalizers.append(_fin_gen_fallback)
                else:
                    val = call_fn(**kwargs)
            elif is_gen:
                gen = call_fn(**kwargs)
                val = next(gen)

                def _fin_gen(g=gen):
                    try:
                        next(g)
                    except StopIteration:
                        pass
                    finally:
                        g.close()

                entry.finalizers.append(_fin_gen)
            else:
                val = call_fn(**kwargs)

            entry.value = val
            if self.setup_show:
                self._show_fixture_setup(entry, fd, dep_names, param_choice)
            self.scope_entries[fd_scope].setdefault(scope_key, []).append(entry)
            if fd_scope != "function" and param_key is not None:
                self._active_param_higher_entries.add((fd_scope, scope_key, fd_id))
            if requester_entry is not None:
                requester_entry.deps.add((fd_scope, scope_key, fd_id))
            return val
        except BaseException:
            # If setup failed AFTER registering finalizers via `request.addfinalizer`, run them in teardown!
            if entry.finalizers:
                self.scope_entries[fd_scope].setdefault(scope_key, []).append(entry)
                if fd_scope != "function" and param_key is not None:
                    self._active_param_higher_entries.add((fd_scope, scope_key, fd_id))
            raise
        finally:
            self._resolving_stack.pop()
