"""Runner mixin: parametrize expansion, node collection, ordering and collection hooks."""

from __future__ import annotations

import inspect
import itertools
import os
import sys
import types
import warnings
from typing import Any, Callable, Dict, List, Optional, Tuple

from kyto_worker.fixtures import SCOPE_ORDER, _FixtureDef, _SCOPED_GROUP_ORDER, _canonical_param_key, _extract_fixture_def, _fast_is_coro_or_agen
from kyto_worker.marks import (
    _check_registered_marks,
    _extract_marks,
    _format_explicit_id,
    _format_param_id,
    _id_from_callable,
    _is_param_set,
    _make_unique_ids,
    _normalize_mark,
)
from kyto_worker.nodes import _Metafunc, _TestNode
from kyto_worker.outcomes import _KytoSkipped, _warning_cls
from kyto_worker.session_helpers import _random_order_shuffle_items, _randomly_shuffle_items
from kyto_worker.shim_types import _ShimMark


def _is_unittest_subclass(cls: type) -> bool:
    ut = sys.modules.get("unittest")
    if ut is None:
        return False
    tc = getattr(ut, "TestCase", None)
    return tc is not None and issubclass(cls, tc) and cls is not tc


class _RunnerCollectMixin:
    def _expand_parametrize_layers(
        self,
        param_marks: List[Tuple[List[str], List[Any], Any, Any, Optional[str]]],
    ) -> List[Tuple[Dict[str, Any], Dict[str, Any], Dict[str, str], List[Any], List[str], List[Tuple[str, str, int]]]]:
        """
        Expands a list of `(argnames, argvalues, ids, indirect, scope)` layers into concrete cases:
        each case is `(direct_params, indirect_params, param_scopes, extra_marks, id_parts, scoped_direct_keys)`.
        """
        if not param_marks:
            return [({}, {}, {}, [], [], [])]

        layer_options: List[List[Tuple[Dict[str, Any], Dict[str, Any], Dict[str, str], List[Any], str, Optional[Tuple[str, str, int]]]]] = []
        for layer_idx, (names, values, ids_spec, indirect, layer_scope) in enumerate(param_marks):
            opts = []
            if not values:
                skip_m = _ShimMark("skip", (), {"reason": f"got empty parameter set {names!r}"})
                empty_id = "-".join(f"{n}0" for n in names) or "empty"
                opts.append(({n: None for n in names}, {}, {}, [skip_m], empty_id, None))
                layer_options.append(opts)
                continue
            explicit_ids: Optional[List[Optional[str]]] = None
            if ids_spec is not None and not callable(ids_spec):
                explicit_ids = list(ids_spec)

            for idx, item in enumerate(values):
                extra_marks: List[Any] = []
                item_id: Optional[str] = None
                if _is_param_set(item):
                    vals = tuple(item.values)
                    for pm in item.marks:
                        nm = _normalize_mark(pm)
                        if nm is not None:
                            extra_marks.append(nm)
                    item_id = item.id
                elif len(names) == 1:
                    vals = (item,)
                else:
                    vals = tuple(item)

                if len(vals) != len(names):
                    raise ValueError(
                        f"parametrize expected {len(names)} values for {names}, got {len(vals)}"
                    )

                cfg = self.config_obj
                if item_id is not None:
                    cid = _format_explicit_id(item_id, cfg)
                elif explicit_ids is not None and idx < len(explicit_ids) and explicit_ids[idx] is not None:
                    cid = _format_explicit_id(explicit_ids[idx], cfg)
                elif callable(ids_spec):
                    cid = "-".join(_id_from_callable(ids_spec, v, n, idx, cfg) for n, v in zip(names, vals))
                else:
                    cid = "-".join(_format_param_id(v, n, idx, cfg) for n, v in zip(names, vals))

                direct_p: Dict[str, Any] = {}
                indirect_p: Dict[str, Any] = {}
                p_scopes: Dict[str, str] = {}
                for n, v in zip(names, vals):
                    is_ind = (indirect is True) or (
                        isinstance(indirect, (list, tuple, set)) and n in indirect
                    )
                    if is_ind:
                        indirect_p[n] = v
                    else:
                        direct_p[n] = v
                    if layer_scope is not None:
                        p_scopes[n] = layer_scope

                scoped_key = None
                if layer_scope in ("session", "package", "module", "class"):
                    scoped_key = (layer_scope, f"param:{','.join(names)}:{layer_idx}", idx)
                opts.append((direct_p, indirect_p, p_scopes, extra_marks, cid, scoped_key))
            unique = _make_unique_ids([o[4] for o in opts])
            layer_options.append([o[:4] + (uid,) + o[5:] for o, uid in zip(opts, unique)])

        cases: List[Tuple[Dict[str, Any], Dict[str, Any], Dict[str, str], List[Any], List[str], List[Tuple[str, str, int]]]] = []
        for combo in itertools.product(*layer_options):
            d_all: Dict[str, Any] = {}
            i_all: Dict[str, Any] = {}
            s_all: Dict[str, str] = {}
            m_all: List[Any] = []
            id_parts: List[str] = []
            sk_all: List[Tuple[str, str, int]] = []
            for dp, ip, ps, ms, cid, sk in combo:
                d_all.update(dp)
                i_all.update(ip)
                s_all.update(ps)
                m_all.extend(ms)
                id_parts.append(cid)
                if sk is not None:
                    sk_all.append(sk)
            cases.append((d_all, i_all, s_all, m_all, id_parts, sk_all))
        return cases

    def _effective_doctest_optionflags(self) -> List[str]:
        if self.config_obj is not None:
            try:
                val = self.config_obj.getini("doctest_optionflags")
                if isinstance(val, list):
                    return [str(x) for x in val]
                if isinstance(val, str):
                    return val.split()
            except Exception:
                pass
        return list(self.doctest_optionflags)

    def _effective_doctest_encoding(self) -> str:
        if self.config_obj is not None:
            try:
                val = self.config_obj.getini("doctest_encoding")
                if isinstance(val, str) and val.strip():
                    return val.strip()
            except Exception:
                pass
        return self.doctest_encoding

    def _make_doctest_node(
        self,
        rel_path: str,
        abs_path: str,
        mod: Optional[Any],
        conftests: List[Dict[str, Any]],
        dtest: Any,
        runner: Any,
        mod_marks: List[Any],
    ) -> _TestNode:
        item_name = str(dtest.name)
        full_nodeid = f"{rel_path}::{item_name}"
        fmap = self._collect_fixture_map(conftests, mod, None)
        autouse_names = [
            name for name, stack in fmap.items() if any(fd.autouse for fd in stack)
        ]
        if "doctest_namespace" in fmap and "doctest_namespace" not in autouse_names:
            autouse_names.append("doctest_namespace")
        return _TestNode(
            nodeid=full_nodeid,
            name=item_name,
            rel_path=rel_path,
            abs_path=abs_path,
            module=mod,
            cls=None,
            func=None,
            marks=list(mod_marks),
            callspec_params={},
            indirect_params={},
            fixture_param_choices={},
            is_unittest=False,
            config=self.config_obj,
            session=self.session,
            conftests=conftests,
            fixturenames=autouse_names,
            is_doctest=True,
            doctest_obj=dtest,
            doctest_runner=runner,
        )

    def _collect_module_nodes(
        self,
        rel_path: str,
        abs_path: str,
        rewritten_source: Optional[str],
        conftests: List[Dict[str, Any]],
        allowed_base_nodeids: List[str],
        node_selectors: List[str],
        apply_hooks: bool = True,
        kind: str = "python_test",
    ) -> Tuple[List[_TestNode], int]:
        prev_warn_nid = self._current_warning_nodeid
        self._current_warning_nodeid = rel_path
        try:
            cf_mods = self._load_conftests(conftests)
            if self._ignored_by_hook(abs_path, cf_mods):
                return [], 0

            if kind == "doctest_textfile":
                if self.doctest_disabled:
                    return [], 0
                from kyto_worker.doctest_runner import parse_textfile_doctest

                dt_nodes: List[_TestNode] = []
                dt_deselected = 0
                outcome_types = (
                    lambda: self.skipped_types + self.failed_types + self.xfailed_types + self.exit_types
                )
                continue_on_fail = self.doctest_continue_on_failure and not self.pdb_enabled
                parsed = parse_textfile_doctest(
                    abs_path,
                    self._effective_doctest_encoding(),
                    self._effective_doctest_optionflags(),
                    continue_on_fail,
                    outcome_types,
                )
                if parsed is not None:
                    dtest, runner = parsed
                    node = self._make_doctest_node(
                        rel_path, abs_path, None, conftests, dtest, runner, []
                    )
                    keep = True
                    if node_selectors:
                        node_tail = (
                            node.nodeid.split("::", 1)[1] if "::" in node.nodeid else node.name
                        )
                        if not any(
                            node_tail == sel or node_tail.startswith(sel + "[")
                            for sel in node_selectors
                        ):
                            keep = False
                            dt_deselected += 1
                    if keep and self.lastfailed_set is not None and node.nodeid not in self.lastfailed_set:
                        keep = False
                        dt_deselected += 1
                    if keep and self.testmon_deselect is not None and node.nodeid in self.testmon_deselect:
                        keep = False
                        dt_deselected += 1
                    if keep:
                        dt_nodes.append(node)
                if apply_hooks:
                    dt_nodes, hook_desel = self._apply_collection_hooks(dt_nodes)
                    dt_deselected += hook_desel
                return dt_nodes, dt_deselected

            try:
                mod = self._load_test_module(abs_path, rewritten_source)
            except BaseException as exc:
                if isinstance(exc, self.skipped_types):
                    raise
                if (
                    kind == "doctest_module"
                    and self.doctest_ignore_import_errors
                    and not isinstance(exc, (KeyboardInterrupt, SystemExit))
                ):
                    raise _KytoSkipped(
                        f"unable to import module {abs_path!r}", allow_module_level=True
                    ) from exc
                raise
        finally:
            self._current_warning_nodeid = prev_warn_nid
        mod_marks = _extract_marks(mod)

        nodes: List[_TestNode] = []
        deselected = 0

        if kind in ("doctest_module", "python_test_and_doctest") and not self.doctest_disabled:
            from kyto_worker.doctest_runner import find_module_doctests

            outcome_types = (
                lambda: self.skipped_types + self.failed_types + self.xfailed_types + self.exit_types
            )
            continue_on_fail = self.doctest_continue_on_failure and not self.pdb_enabled
            for dtest, runner in find_module_doctests(
                mod,
                self._effective_doctest_optionflags(),
                continue_on_fail,
                outcome_types,
            ):
                node = self._make_doctest_node(
                    rel_path, abs_path, mod, conftests, dtest, runner, mod_marks
                )
                if node_selectors:
                    node_tail = (
                        node.nodeid.split("::", 1)[1] if "::" in node.nodeid else node.name
                    )
                    if not any(
                        node_tail == sel or node_tail.startswith(sel + "[")
                        for sel in node_selectors
                    ):
                        deselected += 1
                        continue
                if self.lastfailed_set is not None and node.nodeid not in self.lastfailed_set:
                    deselected += 1
                    continue
                if self.testmon_deselect is not None and node.nodeid in self.testmon_deselect:
                    deselected += 1
                    continue
                nodes.append(node)

        if kind == "doctest_module":
            if apply_hooks:
                nodes, hook_deselected = self._apply_collection_hooks(nodes)
                deselected += hook_deselected
            return nodes, deselected

        generate_hooks = []
        for cfm in cf_mods:
            h = getattr(cfm, "pytest_generate_tests", None)
            if callable(h):
                generate_hooks.append(h)
        mh = getattr(mod, "pytest_generate_tests", None)
        if callable(mh):
            generate_hooks.append(mh)

        allowed_set = set(allowed_base_nodeids) if allowed_base_nodeids else None

        # Collect raw `(base_nodeid, cls, func_name, func_obj, is_unittest, is_static)` in module definition order.
        raw_targets: List[Tuple[str, Optional[type], str, Callable[..., Any], bool, bool]] = []
        for aname, obj in vars(mod).items():
            if _extract_fixture_def(aname, obj, 0) is not None:
                continue
            # Like pytest, imported test functions and classes count too (by the name they
            # have here); helpers that don't match the test patterns are skipped below.
            if inspect.isfunction(obj):
                base = f"{rel_path}::{aname}"
                if allowed_set is None or base in allowed_set:
                    if aname.startswith("test_") or (allowed_set is not None and base in allowed_set):
                        raw_targets.append((base, None, aname, obj, False, False))
            elif inspect.isclass(obj):
                if getattr(obj, "__test__", True) is False:
                    continue
                is_ut = _is_unittest_subclass(obj)
                if obj.__module__ != mod.__name__ and not (is_ut or aname.startswith("Test")):
                    continue
                if not is_ut and "__init__" in vars(obj):
                    continue
                seen_methods: set = set()
                ut_tc = getattr(sys.modules.get("unittest"), "TestCase", None) if is_ut else None
                for base_cls in obj.__mro__:
                    if base_cls is object or base_cls is ut_tc:
                        continue
                    for mname, mobj in vars(base_cls).items():
                        if mname in seen_methods:
                            continue
                        seen_methods.add(mname)
                        if _extract_fixture_def(mname, mobj, 0) is not None:
                            continue
                        is_st = isinstance(mobj, staticmethod)
                        actual_mobj = mobj.__func__ if is_st else mobj
                        if inspect.isfunction(actual_mobj):
                            base = f"{rel_path}::{aname}::{mname}"
                            if allowed_set is None:
                                if mname.startswith("test_") and (is_ut or aname.startswith("Test")):
                                    raw_targets.append((base, obj, mname, actual_mobj, is_ut, is_st))
                            elif base in allowed_set:
                                raw_targets.append((base, obj, mname, actual_mobj, is_ut, is_st))

        # Preserve order matching allowed_base_nodeids when provided (handles inherited methods too!)
        if allowed_set is not None:
            found_bases = {r[0] for r in raw_targets}
            for base in allowed_base_nodeids:
                if base in found_bases:
                    continue
                parts = base.split("::")
                if len(parts) == 2:
                    fn = getattr(mod, parts[1], None)
                    if callable(fn):
                        raw_targets.append((base, None, parts[1], fn, False, False))
                elif len(parts) == 3:
                    cls = getattr(mod, parts[1], None)
                    if inspect.isclass(cls):
                        raw_attr = None
                        for bcls in cls.__mro__:
                            if parts[2] in bcls.__dict__:
                                raw_attr = bcls.__dict__[parts[2]]
                                break
                        is_st = isinstance(raw_attr, staticmethod)
                        fn = raw_attr.__func__ if is_st else getattr(cls, parts[2], None)
                        if callable(fn):
                            is_ut = _is_unittest_subclass(cls)
                            raw_targets.append((base, cls, parts[2], fn, is_ut, is_st))
            order_map = {b: i for i, b in enumerate(allowed_base_nodeids)}
            raw_targets.sort(key=lambda r: order_map.get(r[0], 10**9))

        for base_nodeid, cls, func_name, func_obj, is_ut, is_st in raw_targets:
            fmap, autouse_tops = self._collect_fixture_map_with_autouse(conftests, mod, cls)

            # Gather marks from module + class + function
            cls_marks = _extract_marks(cls) if cls is not None else []
            fn_marks = _extract_marks(func_obj)
            all_marks = list(mod_marks) + cls_marks + fn_marks

            # Extract `@pytest.mark.parametrize` layers in pytest's exact application order
            # (bottom decorator first, matching `pytestmark` order).
            param_layers: List[Tuple[List[str], List[Any], Any, Any, Optional[str]]] = []
            for mark_src in (cls_marks, fn_marks):
                for m in mark_src:
                    if m.name == "parametrize":
                        argnames = m.args[0] if len(m.args) > 0 else m.kwargs.get("argnames", "")
                        argvalues = m.args[1] if len(m.args) > 1 else m.kwargs.get("argvalues", [])
                        ids_spec = m.kwargs.get("ids")
                        indirect = m.kwargs.get("indirect", False)
                        raw_scope = m.kwargs.get("scope")
                        p_scope = str(raw_scope) if raw_scope is not None and str(raw_scope) in SCOPE_ORDER else None
                        if isinstance(argnames, str):
                            names = [a.strip() for a in argnames.split(",") if a.strip()]
                        else:
                            names = list(argnames)
                        param_layers.append((names, list(argvalues), ids_spec, indirect, p_scope))

            # Invoke `pytest_generate_tests` hooks if any
            func_argnames = list(self._get_func_argnames(func_obj, is_method=(cls is not None and not is_st)))
            if generate_hooks:
                mf = _Metafunc(func_obj, func_argnames, mod, cls, self.config_obj)
                for hook in generate_hooks:
                    hook(mf)
                param_layers.extend(mf.calls)

            # Expand parametrize layers
            param_cases = self._expand_parametrize_layers(param_layers)

            # Determine native async framework participation (`anyio` / `pytest-asyncio`)
            if is_ut:
                is_coro_test, is_agen_test = False, False
            else:
                is_coro_test, is_agen_test = _fast_is_coro_or_agen(func_obj)
            extra_async_fxs: List[str] = []
            use_anyio_at_collect = False
            use_asyncio_at_collect = False
            if is_coro_test or is_agen_test:
                has_anyio_mark = any(m.name == "anyio" for m in all_marks)
                has_anyio_backend_req = (
                    "anyio_backend" in func_argnames
                    or any(
                        m.name == "usefixtures" and any(str(a) == "anyio_backend" for a in m.args)
                        for m in all_marks
                    )
                )
                has_asyncio_mark = any(m.name == "asyncio" for m in all_marks)
                use_anyio_at_collect = (
                    is_coro_test
                    and not self.anyio_disabled
                    and (has_anyio_mark or has_anyio_backend_req or self.effective_anyio_mode == "auto")
                )
                use_asyncio_at_collect = (
                    not use_anyio_at_collect
                    and not self.asyncio_disabled
                    and (has_asyncio_mark or self.effective_asyncio_mode == "auto")
                )

                if use_anyio_at_collect:
                    extra_async_fxs.append("anyio_backend")
                elif use_asyncio_at_collect:
                    if not has_asyncio_mark:
                        all_marks.append(_ShimMark("asyncio"))
                    if is_agen_test:
                        unsupported_msg = (
                            "Tests based on asynchronous generators are not supported. "
                            f"{func_name} will be ignored."
                        )
                        warnings.warn(
                            _warning_cls("PytestCollectionWarning", UserWarning)(unsupported_msg),
                            stacklevel=1,
                        )
                        all_marks.append(_ShimMark("xfail", (), {"run": False, "reason": unsupported_msg}))
                    else:
                        from kyto_worker.async_runtime import _parse_asyncio_marker

                        closest_asyncio = next((m for m in reversed(all_marks) if m.name == "asyncio"), None)
                        explicit_ls = (
                            _parse_asyncio_marker(closest_asyncio, base_nodeid)
                            if closest_asyncio is not None
                            else None
                        )
                        test_loop_scope = explicit_ls or self.asyncio_default_test_loop_scope
                        extra_async_fxs.append(f"_{test_loop_scope}_scoped_runner")

            # Check for parametrized fixtures reachable by this test (following shadowing chains)!
            # Order stably by scope (session -> package -> module -> class -> function) matching pytest!
            needed_fxs, reachable_defs = self._collect_required_fixture_tree(
                list(func_argnames) + extra_async_fxs if extra_async_fxs else func_argnames,
                fmap,
                all_marks,
                autouse_tops=autouse_tops,
            )
            parametrized_fxs: List[_FixtureDef] = [
                fd for fd in reachable_defs if fd.params is not None
            ]
            parametrized_fxs.sort(key=lambda fd: SCOPE_ORDER[fd.resolve_scope(self.config_obj)])

            # Build fixture param combinations keyed by `_FixtureDef` id (supporting shadowed param fixtures!)
            fx_param_combos: List[Tuple[Dict[Any, Tuple[int, Any]], List[Tuple[_FixtureDef, int, Any]], List[str], List[Any]]] = []
            if parametrized_fxs:
                fx_layers = []
                for fd in parametrized_fxs:
                    layer = []
                    for pidx, pval in enumerate(fd.params or []):
                        p_marks: List[Any] = []
                        if _is_param_set(pval):
                            actual_val = pval.values[0] if len(pval.values) == 1 else pval.values
                            pid = _format_explicit_id(pval.id, self.config_obj) if pval.id is not None else _format_param_id(actual_val, fd.name, pidx, self.config_obj)
                            for pm in pval.marks:
                                nm = _normalize_mark(pm)
                                if nm is not None:
                                    p_marks.append(nm)
                        else:
                            actual_val = pval
                            if fd.ids is not None and not callable(fd.ids) and pidx < len(fd.ids) and fd.ids[pidx] is not None:
                                pid = _format_explicit_id(fd.ids[pidx], self.config_obj)
                            elif callable(fd.ids):
                                pid = _id_from_callable(fd.ids, actual_val, fd.name, pidx, self.config_obj)
                            else:
                                pid = _format_param_id(actual_val, fd.name, pidx, self.config_obj)
                        layer.append((fd, pidx, actual_val, pid, p_marks))
                    unique = _make_unique_ids([e[3] for e in layer])
                    fx_layers.append([e[:3] + (uid,) + e[4:] for e, uid in zip(layer, unique)])
                for combo in itertools.product(*fx_layers):
                    choices: Dict[Any, Tuple[int, Any]] = {}
                    fd_choices: List[Tuple[_FixtureDef, int, Any]] = []
                    ids_p = []
                    ms = []
                    for fd, pidx, aval, pid, pms in combo:
                        choices[id(fd)] = (pidx, aval)
                        choices.setdefault(fd.name, (pidx, aval))
                        fd_choices.append((fd, pidx, aval))
                        ids_p.append(pid)
                        ms.extend(pms)
                    fx_param_combos.append((choices, fd_choices, ids_p, ms))
            else:
                fx_param_combos.append(({}, [], [], []))

            # Combine parametrize cases x fixture param combos
            for direct_p, indirect_p, p_scopes, p_marks, p_id_parts, scoped_direct_keys in param_cases:
                for fx_choices, fd_choices, fx_id_parts, fx_marks in fx_param_combos:
                    merged_fx_choices = dict(fx_choices)
                    for k, v in indirect_p.items():
                        merged_fx_choices[k] = (-1, v)
                        stack_k = fmap.get(k)
                        if stack_k:
                            merged_fx_choices[id(stack_k[-1])] = (-1, v)

                    all_id_parts = fx_id_parts + p_id_parts
                    if all_id_parts:
                        suffix = f"[{'-'.join(all_id_parts)}]"
                        full_nodeid = f"{base_nodeid}{suffix}"
                        item_name = f"{func_name}{suffix}"
                    else:
                        full_nodeid = base_nodeid
                        item_name = func_name

                    node_marks = list(all_marks) + p_marks + fx_marks
                    if self.strict_markers:
                        _check_registered_marks(node_marks, self.config_obj)

                    item_fixturenames = list(needed_fxs)
                    item_is_asyncio = bool(use_asyncio_at_collect and is_coro_test)
                    if is_coro_test and not self.asyncio_disabled and not use_anyio_at_collect:
                        param_asyncio_mark = next(
                            (m for m in reversed(p_marks + fx_marks) if m.name == "asyncio"),
                            None,
                        )
                        if param_asyncio_mark is not None:
                            from kyto_worker.async_runtime import _parse_asyncio_marker

                            item_is_asyncio = True
                            explicit_ls = _parse_asyncio_marker(param_asyncio_mark, full_nodeid)
                            item_ls = explicit_ls or self.asyncio_default_test_loop_scope
                            rname = f"_{item_ls}_scoped_runner"
                            if rname not in item_fixturenames:
                                item_fixturenames.append(rname)

                    # Apply explicit node_selectors (e.g. `test_add[1-2]` or `TestA::test_b`)
                    if node_selectors:
                        node_tail = full_nodeid.split("::", 1)[1] if "::" in full_nodeid else item_name
                        matched_sel = False
                        for sel in node_selectors:
                            if node_tail == sel or node_tail.startswith(sel + "[") or (cls is not None and sel == cls.__name__):
                                matched_sel = True
                                break
                        if not matched_sel:
                            deselected += 1
                            continue

                    # Apply --lf exact nodeid filter
                    if self.lastfailed_set is not None and full_nodeid not in self.lastfailed_set:
                        deselected += 1
                        continue
                    if self.testmon_deselect is not None and full_nodeid in self.testmon_deselect:
                        deselected += 1
                        continue

                    # Build scoped parameter grouping keys for `session`/`package`/`module`/`class`
                    scoped_keys: Dict[str, List[Any]] = {}
                    active_pkeys: Dict[Any, Any] = {}
                    for fd, pidx, aval in fd_choices:
                        sc = fd.resolve_scope(self.config_obj)
                        pkey = _canonical_param_key(pidx, aval)
                        active_pkeys[id(fd)] = pkey
                        if sc in _SCOPED_GROUP_ORDER:
                            skey = self._scope_key_from_parts(sc, abs_path, cls)
                            scoped_keys.setdefault(sc, []).append((id(fd), skey, pkey))
                    for k, v in indirect_p.items():
                        stack_k = fmap.get(k)
                        if stack_k:
                            top_fd = stack_k[-1]
                            sc = p_scopes.get(k) or top_fd.resolve_scope(self.config_obj)
                            pkey = _canonical_param_key(-1, v)
                            active_pkeys[id(top_fd)] = pkey
                            if sc in _SCOPED_GROUP_ORDER:
                                skey = self._scope_key_from_parts(sc, abs_path, cls)
                                scoped_keys.setdefault(sc, []).append((id(top_fd), skey, pkey))
                    for sc, layer_id, idx_val in scoped_direct_keys:
                        skey = self._scope_key_from_parts(sc, abs_path, cls)
                        scoped_keys.setdefault(sc, []).append((layer_id, skey, ("idx", idx_val)))

                    nodes.append(
                        _TestNode(
                            nodeid=full_nodeid,
                            name=item_name,
                            rel_path=rel_path,
                            abs_path=abs_path,
                            module=mod,
                            cls=cls,
                            func=func_obj,
                            marks=node_marks,
                            callspec_params=direct_p,
                            indirect_params=indirect_p,
                            fixture_param_choices=merged_fx_choices,
                            is_unittest=is_ut,
                            config=self.config_obj,
                            session=self.session,
                            conftests=conftests,
                            fixturenames=item_fixturenames,
                            callspec_param_scopes=p_scopes,
                            scoped_param_keys=scoped_keys,
                            active_param_keys=active_pkeys,
                            is_asyncio_item=item_is_asyncio,
                            originalname=func_name,
                        )
                    )

        if apply_hooks:
            nodes, hook_deselected = self._apply_collection_hooks(nodes)
            deselected += hook_deselected

        return nodes, deselected

    def _scope_key_from_parts(self, scope: str, abs_path: str, cls: Optional[type]) -> Any:
        if scope == "session":
            return "session"
        if scope == "package":
            return os.path.dirname(abs_path)
        if scope == "module":
            return abs_path
        if scope == "class":
            return (abs_path, cls.__name__) if cls is not None else None
        return abs_path

    def _reorder_items_by_fixture_scope(self, nodes: List[_TestNode]) -> List[_TestNode]:
        """
        Group items by higher-scoped parametrized fixtures (`class` -> `module` -> `package` -> `session`)
        so each scoped fixture parameter value is set up and torn down at most once, matching pytest.
        """
        if len(nodes) <= 1:
            return nodes
        if not any(n.scoped_param_keys for n in nodes):
            return nodes

        items = list(nodes)
        for scope in _SCOPED_GROUP_ORDER:
            # Check if any item has keys at this scope
            if not any(n.scoped_param_keys.get(scope) for n in items):
                continue

            # Collect distinct fixture/param slots at this scope in reverse discovery order
            # so the outermost/earliest fixture takes top priority within the scope.
            slot_ids: List[Any] = []
            seen_slots: set = set()
            for n in items:
                for fx_id, _skey, _pkey in n.scoped_param_keys.get(scope, []):
                    if fx_id not in seen_slots:
                        seen_slots.add(fx_id)
                        slot_ids.append(fx_id)

            for target_fx in reversed(slot_ids):
                by_key: Dict[Any, List[int]] = {}
                item_key: List[Optional[Any]] = [None] * len(items)
                for idx, n in enumerate(items):
                    matched_k = None
                    for fx_id, skey, pkey in n.scoped_param_keys.get(scope, []):
                        if fx_id == target_fx:
                            matched_k = (fx_id, skey, pkey)
                            break
                    item_key[idx] = matched_k
                    if matched_k is not None:
                        by_key.setdefault(matched_k, []).append(idx)

                placed: set = set()
                new_items: List[_TestNode] = []
                for idx in range(len(items)):
                    if idx in placed:
                        continue
                    k = item_key[idx]
                    if k is None:
                        placed.add(idx)
                        new_items.append(items[idx])
                        continue
                    for j in by_key[k]:
                        if j not in placed:
                            placed.add(j)
                            new_items.append(items[j])
                items = new_items

        return items

    def _apply_collection_hooks(self, nodes: List[_TestNode]) -> Tuple[List[_TestNode], int]:
        """Run scoped fixture grouping, `pytest_collection_modifyitems` (including -m/-k), `--randomly`, and `--ff`."""
        nodes = self._reorder_items_by_fixture_scope(nodes)
        split_active = getattr(self, "_split_active", False)
        if split_active:
            # Randomizers precede pytest-split's trylast selection hook. Shuffle the full
            # collection once, so chunks partition the same order as an unsplit run.
            nodes = self._randomize_collection(nodes)
        self.hook_manager.deselected_items.clear()
        self.shard_dropped = 0
        initial_count = len(nodes)
        if self.session is not None:
            self.session.items = nodes

        self.hook_manager.call_hook(
            "pytest_collection_modifyitems",
            {
                "session": self.session,
                "config": self.config_obj,
                "items": nodes,
            },
            lifo=True,
        )

        # pytest-shard drops items silently: they are not deselected.
        removed = max(0, initial_count - len(nodes) - self.shard_dropped)
        deselected = max(removed, len(self.hook_manager.deselected_items))

        # Support dynamic `item.add_marker(pytest.mark.anyio)` / `pytest.mark.asyncio(...)` added in hooks
        nodes = self._finalize_dynamic_async_items(nodes)

        if not split_active:
            nodes = self._randomize_collection(nodes)

        # Apply --ff ordering (last-failed items always run first)
        if self.failed_first_rank:
            nodes.sort(
                key=lambda n: (
                    0 if n.nodeid in self.failed_first_rank else 1,
                    self.failed_first_rank.get(n.nodeid, 0),
                )
            )

        if self.session is not None:
            self.session.items = nodes
            self.session.testscollected = len(nodes)

        return nodes, deselected

    def _randomize_collection(self, nodes: List[_TestNode]) -> List[_TestNode]:
        if self.randomly_seed is not None and self.randomly_reorganize:
            if nodes and len({n.rel_path for n in nodes}) == 1:
                import hashlib

                h = hashlib.sha256(f"{self.randomly_seed}:{nodes[0].rel_path}".encode("utf-8")).digest()
                mod_seed = int.from_bytes(h[:8], "little")
                nodes = _randomly_shuffle_items(nodes, mod_seed)
            else:
                nodes = _randomly_shuffle_items(nodes, self.randomly_seed)
        # Random-order shuffles after randomly, as in pytest.
        if self.random_order_seed is not None and self.random_order_bucket not in (None, "none"):
            nodes = _random_order_shuffle_items(nodes, self.random_order_bucket, self.random_order_seed)
        return nodes

    def _finalize_dynamic_async_items(self, nodes: List[_TestNode]) -> List[_TestNode]:
        """Handle `pytest.mark.anyio` / `pytest.mark.asyncio` added dynamically in collection hooks or params."""
        if not nodes:
            return nodes
        expanded_any = False
        out: List[_TestNode] = []
        for node in nodes:
            if node.is_unittest or node.is_doctest or not _fast_is_coro_or_agen(node.function)[0]:
                out.append(node)
                continue
            if (
                not self.anyio_disabled
                and node.get_closest_marker("anyio") is not None
                and "anyio_backend" not in node.fixturenames
            ):
                fmap = self._collect_fixture_map(node._conftests, node.module, node.cls)
                stack = fmap.get("anyio_backend")
                fd = stack[-1] if stack else None
                if fd is not None and fd.params is not None:
                    sc = fd.resolve_scope(self.config_obj)
                    skey = self._scope_key_from_parts(sc, node.abs_path, node.cls)
                    base_nodeid = node.nodeid.split("[", 1)[0]
                    base_name = node.name.split("[", 1)[0]
                    existing_suffix = (
                        node.name[node.name.find("[") + 1 : -1]
                        if "[" in node.name and node.name.endswith("]")
                        else ""
                    )
                    for pidx, pval in enumerate(fd.params):
                        if _is_param_set(pval):
                            aval = pval.values[0] if len(pval.values) == 1 else pval.values
                            pid = _format_explicit_id(pval.id, self.config_obj) if pval.id is not None else _format_param_id(aval, fd.name, pidx, self.config_obj)
                            extra_ms = [nm for pm in pval.marks if (nm := _normalize_mark(pm)) is not None]
                        else:
                            aval = pval
                            if fd.ids is not None and not callable(fd.ids) and pidx < len(fd.ids) and fd.ids[pidx] is not None:
                                pid = _format_explicit_id(fd.ids[pidx], self.config_obj)
                            elif callable(fd.ids):
                                pid = _id_from_callable(fd.ids, aval, fd.name, pidx, self.config_obj)
                            else:
                                pid = _format_param_id(aval, fd.name, pidx, self.config_obj)
                            extra_ms = []
                        full_id = f"{pid}-{existing_suffix}" if existing_suffix else pid
                        new_choices = dict(node.fixture_param_choices)
                        new_choices[id(fd)] = (pidx, aval)
                        new_choices.setdefault("anyio_backend", (pidx, aval))
                        pkey = _canonical_param_key(pidx, aval)
                        new_active = dict(node.active_param_keys)
                        new_active[id(fd)] = pkey
                        new_scoped = {k: list(v) for k, v in node.scoped_param_keys.items()}
                        if sc in _SCOPED_GROUP_ORDER and skey is not None:
                            new_scoped.setdefault(sc, []).append((id(fd), skey, pkey))
                        new_fxs = list(node.fixturenames) + ["anyio_backend"]
                        out.append(
                            _TestNode(
                                nodeid=f"{base_nodeid}[{full_id}]",
                                name=f"{base_name}[{full_id}]",
                                rel_path=node.rel_path,
                                abs_path=node.abs_path,
                                module=node.module,
                                cls=node.cls,
                                func=node.function,
                                marks=list(node.own_markers) + extra_ms,
                                callspec_params=dict(node.callspec_params),
                                indirect_params=dict(node.indirect_params),
                                fixture_param_choices=new_choices,
                                is_unittest=False,
                                config=node.config,
                                session=node.session,
                                conftests=node._conftests,
                                fixturenames=new_fxs,
                                callspec_param_scopes=dict(node.callspec_param_scopes),
                                scoped_param_keys=new_scoped,
                                active_param_keys=new_active,
                            )
                        )
                    expanded_any = True
                    continue
                node.fixturenames.append("anyio_backend")
            elif (
                not self.asyncio_disabled
                and node._is_asyncio_item
                and "anyio_backend" not in node.fixturenames
            ):
                mk = node.get_closest_marker("asyncio")
                if mk is not None:
                    from kyto_worker.async_runtime import _parse_asyncio_marker

                    explicit_ls = _parse_asyncio_marker(mk, node.nodeid)
                    ls = explicit_ls or self.asyncio_default_test_loop_scope
                    rname = f"_{ls}_scoped_runner"
                    if rname not in node.fixturenames:
                        node.fixturenames.append(rname)
            out.append(node)

        if expanded_any:
            out = self._reorder_items_by_fixture_scope(out)
        return out

    def _ignored_by_hook(self, abs_path: str, cf_mods: List[Any]) -> bool:
        """`pytest_ignore_collect(collection_path, config)` for each directory under rootdir, then the file.

        Like pytest, a path is asked only of conftests above it, and the first non-None answer wins.
        """
        if not self.hook_manager.has_hooks("pytest_ignore_collect"):
            return False
        import pathlib

        root = pathlib.Path(self.rootdir)
        target = pathlib.Path(abs_path)
        try:
            parts = target.relative_to(root).parts
        except ValueError:
            parts = (target.name,)
            root = target.parent
        cf_dirs = [(id(m), os.path.dirname(os.path.realpath(getattr(m, "__file__", "") or ""))) for m in cf_mods]
        path = root
        for part in parts:
            path = path / part
            parent = os.path.realpath(str(path.parent))
            allowed = {
                mid for mid, d in cf_dirs if parent == d or parent.startswith(d.rstrip(os.sep) + os.sep)
            }
            res = self.hook_manager.call_hook(
                "pytest_ignore_collect",
                {"collection_path": path, "path": path, "config": self.config_obj},
                firstresult=True,
                allowed_conftest_ids=allowed,
            )
            if res:
                return True
        return False

    @staticmethod
    def _extract_xdist_group(node: _TestNode) -> Optional[str]:
        """Resolve `@pytest.mark.xdist_group(...)` matching pytest-xdist 3.7+ semantics."""
        gnames: set = set()
        for mark in node.iter_markers("xdist_group"):
            name = mark.args[0] if len(mark.args) > 0 else mark.kwargs.get("name", "default")
            gnames.add(str(name))
        if not gnames:
            return None
        return "_".join(sorted(gnames))

    @staticmethod
    def _loadscope_key(node: _TestNode) -> str:
        """Scope key for `--dist=loadscope`: class path for methods, file path for standalone functions."""
        if node.cls is not None:
            # Strip parameter suffix `[...]` only from the portion after `rel_path` so brackets
            # in directory names never break splitting, and `::` inside param IDs is ignored.
            if node.nodeid.startswith(node.rel_path):
                tail = node.nodeid[len(node.rel_path):].split("[", 1)[0]
                base = node.rel_path + tail
            else:
                base = node.nodeid.split("[", 1)[0]
            if "::" in base:
                return base.rsplit("::", 1)[0]
            return f"{node.rel_path}::{node.cls.__name__}"
        return node.rel_path

    def _scheduled_item_info(self, node: _TestNode) -> Dict[str, Any]:
        return {
            "nodeid": node.nodeid,
            "rel_path": node.rel_path,
            "scope": self._loadscope_key(node),
            "xdist_group": self._extract_xdist_group(node),
        }
