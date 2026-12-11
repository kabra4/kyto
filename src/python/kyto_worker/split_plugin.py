"""Native pytest-split selection on final items, after ordinary collection filters.

Duration files are read and written once by the Rust host, including for xdist runs.
Algorithms follow pytest-split 0.11 (including name-based least-duration tie breaking).
"""
import heapq
from typing import Any, Dict, List


class SplitPlugin:
    def __init__(self, options: Dict[str, Any], runner: Any) -> None:
        self.options = options
        self.runner = runner

    def seed_config(self, config: Any) -> None:
        for key in ("splits", "group", "splitting_algorithm", "durations_path",
                    "store_durations", "clean_durations"):
            if not hasattr(config.option, key):
                setattr(config.option, key, self.options.get(key))
        if self.options.get("splits"):
            config.pluginmanager._plugins.setdefault("pytestsplitplugin", self)
        if self.options.get("store_durations"):
            config.pluginmanager._plugins.setdefault("pytestsplitcacheplugin", self)

    def pytest_collection_modifyitems(self, config: Any, items: List[Any]) -> None:
        splits = self.options.get("splits")
        if splits is None:
            return
        target = self.options["group"] - 1
        cached = self.options.get("durations") or {}
        relevant = {item.nodeid: cached[item.nodeid] for item in items if item.nodeid in cached}
        average = sum(relevant.values()) / len(relevant) if relevant else 1.0
        times = [cached.get(item.nodeid, average) for item in items]
        assignments = [0] * len(items)
        totals = [0.0] * splits
        algorithm = self.options["splitting_algorithm"]
        if algorithm == "least_duration":
            # Upstream sorts str(item), then stably sorts by descending duration. Pytest's
            # item representation contains its type and name, not its full node id.
            def name_key(index: int) -> str:
                item = items[index]
                kind = ("DoctestItem" if item.is_doctest else
                        "TestCaseFunction" if item.is_unittest else
                        "Coroutine" if item._is_asyncio_item else "Function")
                return "<" + kind + " " + item.name + ">"

            indices = sorted(range(len(items)), key=name_key)
            indices.sort(key=lambda index: times[index], reverse=True)
            heap = [(0.0, group) for group in range(splits)]
            for index in indices:
                duration, group = heapq.heappop(heap)
                assignments[index] = group
                totals[group] = duration + times[index]
                heapq.heappush(heap, (totals[group], group))
        else:
            limit = sum(times) / splits
            group = 0
            for index, duration in enumerate(times):
                if totals[group] >= limit and group < splits - 1:
                    group += 1
                assignments[index] = group
                totals[group] += duration
        selected = [item for item, group in zip(items, assignments) if group == target]
        deselected = [item for item, group in zip(items, assignments) if group != target]
        items[:] = selected
        config.hook.pytest_deselected(items=deselected)
        if self.runner.worker_id in ("master", "collect", "gw0"):
            lines = []
            if not cached:
                lines.append("[pytest-split] No test durations found. Splitting tests evenly.")
            lines.extend([
                f"[pytest-split] Splitting tests with algorithm: {algorithm}",
                f"[pytest-split] Running group {target + 1}/{splits} (estimated duration: {totals[target]:.2f}s)",
            ])
            self.runner.send({"event": "collection_message", "text": "\n".join(lines)})


# Equivalent to @pytest.hookimpl(trylast=True), without importing pytest during startup.
SplitPlugin.pytest_collection_modifyitems.pytest_impl = {"trylast": True}
