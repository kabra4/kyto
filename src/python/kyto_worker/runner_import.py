"""Runner mixin: module naming and importing of test modules and conftests."""

from __future__ import annotations

import importlib
import importlib.machinery
import importlib.util
import linecache
import os
import re
import sys
import types
from typing import TYPE_CHECKING, Any, Dict, List, Optional, Tuple

from kyto_worker.assert_runtime import __kyto_rt__
from kyto_worker.capture import _CapSys
from kyto_worker.fixtures import _FixtureDef, _extract_fixture_def
from kyto_worker.hooks import _call_hook_fn

if TYPE_CHECKING:
    import pathlib


class _RunnerImportMixin:
    # ---- Module & Conftest Loading (`prepend`, `append`, `importlib`) ----

    def _compute_module_name(self, abs_path: str) -> Tuple[str, str]:
        """Determine dotted module name respecting `__init__.py` packages, plus sys.path root."""
        real = self._cached_realpath(abs_path)
        fname = os.path.basename(real)
        stem = os.path.splitext(fname)[0]
        parts: List[str] = [] if fname == "__init__.py" else [stem]
        cur = os.path.dirname(real)
        while os.path.isfile(os.path.join(cur, "__init__.py")):
            parts.append(os.path.basename(cur))
            parent = os.path.dirname(cur)
            if parent == cur:
                break
            cur = parent
        parts.reverse()
        if not parts:
            parts = [stem]
        return ".".join(parts), cur

    @staticmethod
    def _sanitize_mod_part(part: str) -> str:
        s = re.sub(r"[^A-Za-z0-9_]", "_", part)
        if not s or s[0].isdigit():
            s = f"_{s}"
        return s

    def _compute_importlib_module_name(self, abs_path: str) -> Tuple[str, pathlib.Path]:
        """
        Compute a unique dotted module name for `--import-mode=importlib` without mutating `sys.path`.
        Prefers a matching `sys.path` root INSIDE `rootdir` (e.g., `pythonpath = ["src"]`) for
        PEP 420 namespace packages, otherwise computes relative to `rootdir`.
        Returns `(dotted_name, anchor_dir)`.
        """
        import pathlib

        p = pathlib.Path(abs_path).resolve()
        root = pathlib.Path(self.rootdir).resolve()

        # Check explicit sys.path roots inside rootdir (longest matching prefix wins, e.g. `root/src`)
        best_base: Optional[pathlib.Path] = None
        for sp in sys.path:
            if not sp:
                continue
            try:
                sp_path = pathlib.Path(sp).resolve()
                # Only anchor to sys.path entries at or below rootdir (never parent dirs like /tmp!)
                sp_path.relative_to(root)
                p.relative_to(sp_path)
                if best_base is None or len(sp_path.parts) > len(best_base.parts):
                    best_base = sp_path
            except Exception:
                continue

        if best_base is None:
            try:
                p.relative_to(root)
                best_base = root
            except ValueError:
                mod_name, pkg_root = self._compute_module_name(abs_path)
                return mod_name, pathlib.Path(pkg_root)

        if p.name == "__init__.py" and p.parent != best_base:
            rel = p.parent.relative_to(best_base)
        else:
            rel = p.relative_to(best_base).with_suffix("")
        parts = [self._sanitize_mod_part(part) for part in rel.parts]
        return ".".join(parts), best_base

    def _ensure_importlib_parents(self, mod_name: str, anchor_dir: pathlib.Path, file_path: pathlib.Path) -> None:
        """Create/load parent packages (both regular `__init__.py` and PEP 420 namespace packages) for `importlib` mode."""
        if "." not in mod_name:
            return
        parent_parts = mod_name.split(".")[:-1]
        # Walk directories corresponding to parent_parts relative to file_path.parent
        # Reconstruct exact directory chain from anchor_dir down to file_path.parent
        rel_dir_parts = file_path.parent.relative_to(anchor_dir).parts if file_path.parent != anchor_dir else ()
        cur_dir = anchor_dir
        cur_mod_name = ""
        for idx, part in enumerate(parent_parts):
            cur_mod_name = f"{cur_mod_name}.{part}" if cur_mod_name else part
            if idx < len(rel_dir_parts):
                cur_dir = cur_dir / rel_dir_parts[idx]
            if cur_mod_name in sys.modules:
                continue
            # Try standard import first if anchor is on sys.path (e.g. `src/` namespace package)
            init_py = cur_dir / "__init__.py"
            if init_py.is_file():
                pkg_mod = types.ModuleType(cur_mod_name)
                pkg_mod.__file__ = str(init_py)
                pkg_mod.__path__ = [str(cur_dir)]
                pkg_mod.__package__ = cur_mod_name
                pkg_mod.__spec__ = importlib.util.spec_from_file_location(
                    cur_mod_name,
                    str(init_py),
                    submodule_search_locations=[str(cur_dir)],
                )
                pkg_mod.__dict__["__kyto_rt__"] = __kyto_rt__
                sys.modules[cur_mod_name] = pkg_mod
                gp = None
                attr = ""
                if "." in cur_mod_name:
                    gp_name, attr = cur_mod_name.rsplit(".", 1)
                    gp = sys.modules.get(gp_name)
                    if gp is not None:
                        setattr(gp, attr, pkg_mod)
                src = init_py.read_text(encoding="utf-8")
                try:
                    exec(compile(src, str(init_py), "exec", dont_inherit=True), pkg_mod.__dict__)
                except BaseException:
                    if sys.modules.get(cur_mod_name) is pkg_mod:
                        sys.modules.pop(cur_mod_name, None)
                    if gp is not None and getattr(gp, attr, None) is pkg_mod:
                        try:
                            delattr(gp, attr)
                        except Exception:
                            pass
                    raise
            else:
                # PEP 420 namespace package (no `__init__.py`)
                ns_mod = types.ModuleType(cur_mod_name)
                ns_mod.__path__ = [str(cur_dir)]
                ns_mod.__package__ = cur_mod_name
                spec = importlib.machinery.ModuleSpec(cur_mod_name, None, is_package=True)
                spec.submodule_search_locations = [str(cur_dir)]
                ns_mod.__spec__ = spec
                sys.modules[cur_mod_name] = ns_mod
                if "." in cur_mod_name:
                    gp_name, attr = cur_mod_name.rsplit(".", 1)
                    gp = sys.modules.get(gp_name)
                    if gp is not None:
                        setattr(gp, attr, ns_mod)

    def _exec_file_as_module(
        self,
        abs_path: str,
        rewritten_source: Optional[str],
        mod_name: str,
        importlib_anchor: Optional[pathlib.Path] = None,
    ) -> types.ModuleType:
        real = self._cached_realpath(abs_path)
        if rewritten_source is not None:
            src = rewritten_source
            self.finder.register(real, src)
        else:
            with open(real, "r", encoding="utf-8") as fh:
                src = fh.read()

        # Populate linecache with original source lines so tracebacks show clean user source!
        try:
            with open(real, "r", encoding="utf-8") as fh:
                orig_lines = fh.readlines()
            linecache.cache[abs_path] = (len(src), None, orig_lines, abs_path)
            if real != abs_path:
                linecache.cache[real] = (len(src), None, orig_lines, real)
        except Exception:
            pass

        # Ensure parent packages exist in sys.modules if dotted name
        if "." in mod_name:
            if importlib_anchor is not None:
                import pathlib

                self._ensure_importlib_parents(mod_name, importlib_anchor, pathlib.Path(real))
            else:
                parent_name = mod_name.rsplit(".", 1)[0]
                if parent_name not in sys.modules:
                    try:
                        importlib.import_module(parent_name)
                    except Exception:
                        pass

        is_pkg_init = os.path.basename(abs_path) == "__init__.py"
        mod = types.ModuleType(mod_name)
        mod.__file__ = abs_path
        if is_pkg_init:
            pkg_dir = os.path.dirname(abs_path)
            mod.__path__ = [pkg_dir]
            mod.__package__ = mod_name
            spec = importlib.util.spec_from_file_location(
                mod_name, abs_path, submodule_search_locations=[pkg_dir]
            )
        else:
            mod.__package__ = mod_name.rsplit(".", 1)[0] if "." in mod_name else ""
            spec = importlib.util.spec_from_file_location(mod_name, abs_path)
        if spec is not None:
            mod.__spec__ = spec
        mod.__dict__["__kyto_rt__"] = __kyto_rt__
        sys.modules[mod_name] = mod

        parent_mod = None
        attr_name = ""
        if "." in mod_name:
            parent_name, attr_name = mod_name.rsplit(".", 1)
            parent_mod = sys.modules.get(parent_name)
            if parent_mod is not None:
                try:
                    setattr(parent_mod, attr_name, mod)
                except Exception:
                    pass

        try:
            code = compile(src, abs_path, "exec", dont_inherit=True)
            if self.capture and self._active_capsys is None:
                imp_cap = _CapSys()
                imp_cap.start()
                self._active_capsys = imp_cap
                try:
                    exec(code, mod.__dict__)
                finally:
                    imp_cap.stop()
                    self._active_capsys = None
            else:
                exec(code, mod.__dict__)
        except BaseException:
            if sys.modules.get(mod_name) is mod:
                sys.modules.pop(mod_name, None)
            if parent_mod is not None and getattr(parent_mod, attr_name, None) is mod:
                try:
                    delattr(parent_mod, attr_name)
                except Exception:
                    pass
            raise
        return mod

    def _load_conftests(self, conftest_payloads: List[Dict[str, Any]]) -> List[types.ModuleType]:
        mods: List[types.ModuleType] = []
        for idx, cf in enumerate(conftest_payloads):
            abs_p = cf["abs_path"]
            real = self._cached_realpath(abs_p)
            if real in self.conftest_cache:
                mods.append(self.conftest_cache[real])
                continue
            anchor: Optional[pathlib.Path] = None
            if self.import_mode == "importlib":
                mod_name, anchor = self._compute_importlib_module_name(abs_p)
                existing = sys.modules.get(mod_name)
                if existing is not None and os.path.realpath(getattr(existing, "__file__", "") or "") != real:
                    safe_id = re.sub(r"[^A-Za-z0-9_]", "_", os.path.relpath(real, self.rootdir))
                    mod_name = f"_kyto_conftest_{safe_id}"
                    anchor = None
            else:
                cand_name, pkg_root = self._compute_module_name(abs_p)
                if self.import_mode == "prepend":
                    if pkg_root not in sys.path:
                        sys.path.insert(0, pkg_root)
                elif self.import_mode == "append":
                    if pkg_root not in sys.path:
                        sys.path.append(pkg_root)
                existing = sys.modules.get(cand_name)
                if existing is None or os.path.realpath(getattr(existing, "__file__", "") or "") == real:
                    mod_name = cand_name
                else:
                    safe_id = re.sub(r"[^A-Za-z0-9_]", "_", os.path.relpath(real, self.rootdir))
                    mod_name = f"_kyto_conftest_{safe_id}"

            mod = self._exec_file_as_module(
                abs_p, cf.get("rewritten_source"), mod_name, importlib_anchor=anchor
            )
            self.conftest_cache[real] = mod
            fxs: List[_FixtureDef] = []
            for aname, val in vars(mod).items():
                fd = _extract_fixture_def(aname, val, owner_order=10 + idx)
                if fd is not None:
                    fxs.append(fd)
            self.conftest_fixtures_cache[real] = fxs
            self.hook_manager.register_plugin(mod, is_conftest=True)
            if self._configured and self.config_obj is not None:
                cfg_hook = getattr(mod, "pytest_configure", None)
                if callable(cfg_hook):
                    _call_hook_fn(cfg_hook, {"config": self.config_obj})
            mods.append(mod)
        return mods

    def _load_test_module(self, abs_path: str, rewritten_source: Optional[str]) -> types.ModuleType:
        real = self._cached_realpath(abs_path)
        if real in self.conftest_cache:
            return self.conftest_cache[real]
        if self.import_mode == "importlib":
            mod_name, anchor = self._compute_importlib_module_name(abs_path)
            existing = sys.modules.get(mod_name)
            if existing is not None and getattr(existing, "__file__", None):
                if os.path.realpath(existing.__file__) == real:
                    return existing
                safe = re.sub(r"[^A-Za-z0-9_]", "_", os.path.relpath(real, self.rootdir))
                mod_name = f"_kyto_mod_{safe}"
                anchor = None
            return self._exec_file_as_module(abs_path, rewritten_source, mod_name, importlib_anchor=anchor)

        mod_name, pkg_root = self._compute_module_name(abs_path)
        if self.import_mode == "prepend":
            if not sys.path or sys.path[0] != pkg_root:
                try:
                    sys.path.remove(pkg_root)
                except ValueError:
                    pass
                sys.path.insert(0, pkg_root)
        elif self.import_mode == "append":
            if pkg_root not in sys.path:
                sys.path.append(pkg_root)

        # Ensure parent package resolves to pkg_root (avoid colliding with another editable pkg's `tests`)
        if "." in mod_name and self.import_mode == "prepend":
            top_pkg = mod_name.split(".", 1)[0]
            loaded_top = sys.modules.get(top_pkg)
            if loaded_top is not None:
                top_file = getattr(loaded_top, "__file__", None) or ""
                if top_file and not os.path.realpath(top_file).startswith(os.path.realpath(pkg_root)):
                    for k in [m for m in list(sys.modules) if m == top_pkg or m.startswith(top_pkg + ".")]:
                        sys.modules.pop(k, None)

        # Match pytest's `prepend` / `append` ImportPathMismatchError when two non-package test files
        # inside the project share the same basename without `__init__.py`!
        existing = sys.modules.get(mod_name)
        if existing is not None and getattr(existing, "__file__", None):
            existing_real = os.path.realpath(existing.__file__)
            if existing_real == real:
                return existing
            root_real = os.path.realpath(self.rootdir)
            if existing_real.startswith(root_real) and real.startswith(root_real):
                raise ImportError(
                    f"import file mismatch:\n"
                    f"imported module {mod_name!r} has this __file__ attribute:\n"
                    f"  {existing.__file__}\n"
                    f"which is not the same as the test file we want to collect:\n"
                    f"  {abs_path}\n"
                    f"HINT: use --import-mode=importlib or add __init__.py to make packages distinct"
                )
            safe = re.sub(r"[^A-Za-z0-9_]", "_", os.path.relpath(abs_path, self.rootdir))
            mod_name = f"_kyto_mod_{safe}"
        return self._exec_file_as_module(abs_path, rewritten_source, mod_name)
