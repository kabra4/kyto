"""Session helpers: env var rules and `--randomly` shuffling/reseeding."""

from __future__ import annotations

import os
import random
import re
import sys
from typing import TYPE_CHECKING, Any, Dict, List, Sequence

if TYPE_CHECKING:
    from kyto_worker.nodes import _TestNode


def _apply_env_rules(rules: Sequence[Dict[str, Any]]) -> None:
    """Apply `pytest-env` rules (`D:`, `R:`, `{VAR}` interpolation, `unset`)."""
    var_re = re.compile(r"\{([A-Za-z_][A-Za-z0-9_]*)\}")
    for rule in rules:
        key = str(rule.get("key", ""))
        if not key:
            continue
        if rule.get("unset"):
            os.environ.pop(key, None)
            continue
        if rule.get("skip_if_set") and key in os.environ:
            continue
        val = str(rule.get("value", ""))
        if rule.get("transform", True):
            val = var_re.sub(lambda m: os.environ.get(m.group(1), m.group(0)), val)
        os.environ[key] = val


def _randomly_shuffle_items(items: List["_TestNode"], seed: int) -> List["_TestNode"]:
    """
    Deterministic `pytest-randomly`-style hierarchical shuffling:
    preserves module and class grouping so scoped fixtures are not thrashed.
    """
    if len(items) <= 1:
        return list(items)
    rng = random.Random(seed)
    # Group by module preserving discovery order of distinct modules
    mod_order: List[str] = []
    by_mod: Dict[str, List["_TestNode"]] = {}
    for it in items:
        if it.rel_path not in by_mod:
            mod_order.append(it.rel_path)
            by_mod[it.rel_path] = []
        by_mod[it.rel_path].append(it)

    rng.shuffle(mod_order)
    out: List["_TestNode"] = []
    for mp in mod_order:
        mod_items = by_mod[mp]
        # Group by class within module (standalone functions form singleton groups)
        groups: List[List["_TestNode"]] = []
        cls_map: Dict[Any, List["_TestNode"]] = {}
        for it in mod_items:
            if it.cls is None:
                groups.append([it])
            else:
                if it.cls not in cls_map:
                    g: List["_TestNode"] = []
                    cls_map[it.cls] = g
                    groups.append(g)
                cls_map[it.cls].append(it)
        rng.shuffle(groups)
        for g in groups:
            if len(g) > 1:
                rng.shuffle(g)
            out.extend(g)
    return out


def _reseed_random(seed: int) -> None:
    """Reset Python stdlib `random` (and `numpy`/`faker` if already imported) to `seed`."""
    random.seed(seed)
    np_random = sys.modules.get("numpy.random")
    if np_random is not None and hasattr(np_random, "seed"):
        try:
            np_random.seed(seed % (2**32))
        except Exception:
            pass
    faker_mod = sys.modules.get("faker")
    if faker_mod is not None and hasattr(faker_mod, "Faker"):
        try:
            faker_mod.Faker.seed(seed)
        except Exception:
            pass
