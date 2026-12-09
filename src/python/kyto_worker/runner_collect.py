"""Runner mixin: parametrize expansion, node collection, ordering and collection hooks."""

from __future__ import annotations

import hashlib
import inspect
import itertools
import os
import pathlib
import unittest
from typing import Any, Callable, Dict, List, Optional, Tuple

from kyto_worker.fixtures import SCOPE_ORDER, _FixtureDef, _SCOPED_GROUP_ORDER, _canonical_param_key, _extract_fixture_def
from kyto_worker.marks import _check_registered_marks, _extract_marks, _format_param_id, _is_param_set, _normalize_mark
from kyto_worker.nodes import _Metafunc, _TestNode
from kyto_worker.session_helpers import _randomly_shuffle_items
from kyto_worker.shim_types import _ShimMark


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

                if item_id is not None:
                    cid = str(item_id)
                elif explicit_ids is not None and idx < len(explicit_ids) and explicit_ids[idx] is not None:
                    cid = str(explicit_ids[idx])
                elif callable(ids_spec):
                    parts = []
                    for v in vals:
                        r = ids_spec(v)
                        parts.append(str(r) if r is not None else _format_param_id(v, "val", idx))
                    cid = "-".join(parts)
                else:
                    parts = [_format_param_id(v, n, idx) for n, v in zip(names, vals)]
                    cid = "-".join(parts)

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
            layer_options.append(opts)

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

    def _collect_module_nodes(
        self,
        rel_path: str,
        abs_path: str,
        rewritten_source: Optional[str],
        conftests: List[Dict[str, Any]],
        allowed_base_nodeids: List[str],
        node_selectors: List[str],
        apply_hooks: bool = True,
    ) -> Tuple[List[_TestNode], int]:
        prev_warn_nid = self._current_warning_nodeid
        self._current_warning_nodeid = rel_path
        try:
            cf_mods = self._load_conftests(conftests)
            if self._ignored_by_hook(abs_path, cf_mods):
                return [], 0
            mod = self._load_test_module(abs_path, rewritten_source)
        finally:
            self._current_warning_nodeid = prev_warn_nid
        mod_marks = _extract_marks(mod)

        generate_hooks = []
        for cfm in cf_mods:
            h = getattr(cfm, "pytest_generate_tests", None)
            if callable(h):
                generate_hooks.append(h)
        mh = getattr(mod, "pytest_generate_tests", None)
        if callable(mh):
            generate_hooks.append(mh)

        allowed_set = set(allowed_base_nodeids) if allowed_base_nodeids else None

        # Collect raw `(base_nodeid, cls, func_name, func_obj, is_unittest)` in module definition order.
        raw_targets: List[Tuple[str, Optional[type], str, Callable[..., Any], bool]] = []
        for aname, obj in vars(mod).items():
            if _extract_fixture_def(aname, obj, 0) is not None:
                continue
            if inspect.isfunction(obj) and getattr(obj, "__module__", None) == mod.__name__:
                base = f"{rel_path}::{aname}"
                if allowed_set is None or base in allowed_set:
                    if aname.startswith("test_") or (allowed_set is not None and base in allowed_set):
                        raw_targets.append((base, None, aname, obj, False))
            elif inspect.isclass(obj) and getattr(obj, "__module__", None) == mod.__name__:
                if getattr(obj, "__test__", True) is False:
                    continue
                is_ut = issubclass(obj, unittest.TestCase) and obj is not unittest.TestCase
                if not is_ut and "__init__" in vars(obj):
                    continue
                for mname, mobj in vars(obj).items():
                    if _extract_fixture_def(mname, mobj, 0) is not None:
                        continue
                    if inspect.isfunction(mobj):
                        base = f"{rel_path}::{aname}::{mname}"
                        if allowed_set is None:
                            if mname.startswith("test_") and (is_ut or aname.startswith("Test")):
                                raw_targets.append((base, obj, mname, mobj, is_ut))
                        elif base in allowed_set:
                            raw_targets.append((base, obj, mname, mobj, is_ut))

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
                        raw_targets.append((base, None, parts[1], fn, False))
                elif len(parts) == 3:
                    cls = getattr(mod, parts[1], None)
                    if inspect.isclass(cls):
                        fn = getattr(cls, parts[2], None)
                        if callable(fn):
                            is_ut = issubclass(cls, unittest.TestCase)
                            raw_targets.append((base, cls, parts[2], fn, is_ut))
            order_map = {b: i for i, b in enumerate(allowed_base_nodeids)}
            raw_targets.sort(key=lambda r: order_map.get(r[0], 10**9))

        nodes: List[_TestNode] = []
        deselected = 0

        for base_nodeid, cls, func_name, func_obj, is_ut in raw_targets:
            fmap = self._collect_fixture_map(conftests, mod, cls)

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
            func_argnames = self._get_func_argnames(func_obj, is_method=(cls is not None))
            if generate_hooks:
                mf = _Metafunc(func_obj, func_argnames, mod, cls, self.config_obj)
                for hook in generate_hooks:
                    hook(mf)
                param_layers.extend(mf.calls)

            # Expand parametrize layers
            param_cases = self._expand_parametrize_layers(param_layers)

            # Check for parametrized fixtures reachable by this test (following shadowing chains)!
            # Order stably by scope (session -> package -> module -> class -> function) matching pytest!
            needed_fxs, reachable_defs = self._collect_required_fixture_tree(func_argnames, fmap, all_marks)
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
                            pid = pval.id if pval.id is not None else _format_param_id(actual_val, fd.name, pidx)
                            for pm in pval.marks:
                                nm = _normalize_mark(pm)
                                if nm is not None:
                                    p_marks.append(nm)
                        else:
                            actual_val = pval
                            if fd.ids is not None and not callable(fd.ids) and pidx < len(fd.ids):
                                pid = str(fd.ids[pidx])
                            elif callable(fd.ids):
                                pid = str(fd.ids(actual_val))
                            else:
                                pid = _format_param_id(actual_val, fd.name, pidx)
                        layer.append((fd, pidx, actual_val, pid, p_marks))
                    fx_layers.append(layer)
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
                            fixturenames=needed_fxs,
                            callspec_param_scopes=p_scopes,
                            scoped_param_keys=scoped_keys,
                            active_param_keys=active_pkeys,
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
            return (abs_path, cls.__name__) if cls is not None else (abs_path, None)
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
        self.hook_manager.deselected_items.clear()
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

        removed = max(0, initial_count - len(nodes))
        deselected = max(removed, len(self.hook_manager.deselected_items))

        # Apply `pytest-randomly` reorganization if enabled
        if self.randomly_seed is not None and self.randomly_reorganize:
            if nodes and len({n.rel_path for n in nodes}) == 1:
                h = hashlib.sha256(f"{self.randomly_seed}:{nodes[0].rel_path}".encode("utf-8")).digest()
                mod_seed = int.from_bytes(h[:8], "little")
                nodes = _randomly_shuffle_items(nodes, mod_seed)
            else:
                nodes = _randomly_shuffle_items(nodes, self.randomly_seed)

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

    def _ignored_by_hook(self, abs_path: str, cf_mods: List[Any]) -> bool:
        """`pytest_ignore_collect(collection_path, config)` for each directory under rootdir, then the file.

        Like pytest, a path is asked only of conftests above it, and the first non-None answer wins.
        """
        if not self.hook_manager.has_hooks("pytest_ignore_collect"):
            return False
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
