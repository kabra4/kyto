//! pytest-xdist scheduling strategies: `load`, `loadscope`, `loadfile`, `loadgroup`, `worksteal`.

use std::collections::{HashMap, HashSet, VecDeque};

use crate::cli::{DistMode, XdistPlan};
use crate::discover::SelectedModule;
use crate::expr::FilterExpr;
use crate::protocol::ScheduledItemInfo;

/// Minimum estimated test items per worker when `-n auto` / `-n logical` scales down on small suites.
const MIN_ITEMS_PER_AUTO_WORKER: usize = 8;

/// Adaptively cap `-n auto` / `-n logical` workers on small suites so worker boot overhead
/// does not outweigh parallel speedup. Explicit `-n <N>` counts and `--dist=each` are left intact.
pub fn cap_auto_workers(
    mut plan: XdistPlan,
    modules: &[SelectedModule],
    num_shards: u64,
) -> XdistPlan {
    if !plan.is_auto || !plan.distributed || plan.dist_mode == DistMode::Each || plan.workers <= 1 {
        return plan;
    }
    if modules.is_empty() {
        plan.workers = 1;
        plan.numprocesses_opt = Some(1);
        return plan;
    }

    let mut estimated_items = 0usize;
    let mut any_dynamic = false;
    for m in modules {
        if m.needs_runtime_collection {
            any_dynamic = true;
            // Dynamic modules (parametrize expressions, generate_tests, Hypothesis, Django)
            // may expand at runtime; estimate conservatively so we don't under-parallelize.
            estimated_items =
                estimated_items.saturating_add(m.items.len().max(1).saturating_mul(MIN_ITEMS_PER_AUTO_WORKER));
        } else {
            let static_count: usize = m.items.iter().map(|it| it.static_nodeids().len()).sum();
            estimated_items = estimated_items.saturating_add(static_count);
        }
    }
    if num_shards > 1 {
        estimated_items = estimated_items.div_ceil(num_shards as usize);
    }

    let mut cap = estimated_items.div_ceil(MIN_ITEMS_PER_AUTO_WORKER).max(1);
    if plan.dist_mode == DistMode::LoadFile {
        cap = cap.min(modules.len().max(1));
    } else if plan.dist_mode == DistMode::LoadScope && !any_dynamic {
        let scopes: HashSet<String> = modules
            .iter()
            .flat_map(|m| m.items.iter().map(|it| it.loadscope_key()))
            .collect();
        cap = cap.min(scopes.len().max(1));
    }

    let capped = plan.workers.min(cap).max(1);
    plan.workers = capped;
    plan.numprocesses_opt = Some(capped);
    plan
}

/// One atomic unit of work dispatched to a single worker process.
/// All items in a `WorkUnit` execute sequentially on the same worker (even across crash/timeout respawns).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct WorkUnit {
    pub label: String,
    pub nodeids: Vec<String>,
    pub rel_paths: Vec<String>,
}

impl WorkUnit {
    fn from_items(label: String, items: &[ScheduledItemInfo]) -> Self {
        let mut nodeids = Vec::with_capacity(items.len());
        let mut rel_paths = Vec::new();
        let mut seen_rel = HashSet::new();
        for it in items {
            nodeids.push(it.nodeid.clone());
            if seen_rel.insert(it.rel_path.as_str()) {
                rel_paths.push(it.rel_path.clone());
            }
        }
        Self {
            label,
            nodeids,
            rel_paths,
        }
    }
}

/// Deterministic Fisher-Yates shuffle (SplitMix64) for `--randomly`.
pub(super) fn deterministic_shuffle<T>(items: &mut [T], seed: u64) {
    if items.len() <= 1 {
        return;
    }
    let mut state = seed ^ 0x9E37_79B9_7F4A_7C15;
    let mut next_u64 = || -> u64 {
        state = state.wrapping_add(0x9E37_79B9_7F4A_7C15);
        let mut z = state;
        z = (z ^ (z >> 30)).wrapping_mul(0xBF58_476D_1CE4_E5B9);
        z = (z ^ (z >> 27)).wrapping_mul(0x94D0_49BB_1331_11EB);
        z ^ (z >> 31)
    };
    for i in (1..items.len()).rev() {
        let j = (next_u64() as usize) % (i + 1);
        items.swap(i, j);
    }
}

/// Build `ScheduledItemInfo` entries purely from Rust static AST discovery for one module.
/// Returns `(selected_items, deselected_count)`.
pub(super) fn build_static_scheduled_items_for_module(
    m: &SelectedModule,
    k_expr: Option<&FilterExpr>,
    deselect: &[String],
    lastfailed_only: Option<&HashSet<&str>>,
) -> (Vec<ScheduledItemInfo>, usize) {
    let mut items = Vec::new();
    let mut deselected = 0usize;

    for item in &m.items {
        let scope = item.loadscope_key();
        let xdist_group = item.static_xdist_group();
        let markers_lower: Option<Vec<String>> = k_expr.map(|_| {
            item.markers
                .iter()
                .map(|mk| mk.to_ascii_lowercase())
                .collect()
        });

        for nid in item.static_nodeids() {
            if deselect.iter().any(|p| nid.starts_with(p.as_str())) {
                deselected += 1;
                continue;
            }
            if let (Some(ke), Some(ml)) = (k_expr, markers_lower.as_deref())
                && !ke.eval_keywords(&nid.to_ascii_lowercase(), ml)
            {
                deselected += 1;
                continue;
            }
            if !m.node_selectors.is_empty() {
                let tail = nid.split_once("::").map(|(_, r)| r).unwrap_or(&nid);
                let matched = m.node_selectors.iter().any(|sel| {
                    tail == sel
                        || tail.starts_with(&format!("{sel}["))
                        || item.class_name.as_deref() == Some(sel.as_str())
                });
                if !matched {
                    deselected += 1;
                    continue;
                }
            }
            if let Some(lf) = lastfailed_only
                && !lf.contains(nid.as_str())
            {
                deselected += 1;
                continue;
            }
            items.push(ScheduledItemInfo {
                nodeid: nid,
                rel_path: m.rel_path.clone(),
                scope: scope.clone(),
                xdist_group: xdist_group.clone(),
            });
        }
    }

    (items, deselected)
}

/// Group and order collected items into atomic `WorkUnit`s for the requested `DistMode`.
pub fn build_work_units(
    dist_mode: DistMode,
    items: &[ScheduledItemInfo],
    requested_workers: usize,
    failed_first: Option<&[String]>,
    randomly_seed: Option<u64>,
    randomly_reorganize: bool,
) -> Vec<WorkUnit> {
    if items.is_empty() {
        return Vec::new();
    }

    let mut units = match dist_mode {
        DistMode::LoadFile => group_by_key(items, |it| it.rel_path.clone()),
        DistMode::LoadScope => group_by_key(items, |it| it.scope.clone()),
        DistMode::LoadGroup => build_loadgroup_units(items),
        DistMode::Load => build_load_units(items, requested_workers),
        DistMode::WorkSteal => items
            .iter()
            .map(|it| WorkUnit {
                label: it.nodeid.clone(),
                nodeids: vec![it.nodeid.clone()],
                rel_paths: vec![it.rel_path.clone()],
            })
            .collect(),
        DistMode::Each | DistMode::No => vec![WorkUnit::from_items("session".into(), items)],
    };

    if let Some(seed) = randomly_seed
        && randomly_reorganize
    {
        deterministic_shuffle(&mut units, seed);
    }

    if let Some(ff) = failed_first
        && !ff.is_empty()
    {
        let ff_rank: HashMap<&str, usize> = ff
            .iter()
            .enumerate()
            .map(|(i, s)| (s.as_str(), i))
            .collect();
        for unit in &mut units {
            if unit.nodeids.len() > 1
                && unit
                    .nodeids
                    .iter()
                    .any(|n| ff_rank.contains_key(n.as_str()))
            {
                unit.nodeids.sort_by_key(|n| {
                    ff_rank
                        .get(n.as_str())
                        .map(|&r| (0usize, r))
                        .unwrap_or((1, usize::MAX))
                });
            }
        }
        units.sort_by_key(|u| {
            u.nodeids
                .iter()
                .filter_map(|n| ff_rank.get(n.as_str()).copied())
                .min()
                .map(|r| (0usize, r))
                .unwrap_or((1, usize::MAX))
        });
    }

    units
}

fn group_by_key<F>(items: &[ScheduledItemInfo], key_fn: F) -> Vec<WorkUnit>
where
    F: Fn(&ScheduledItemInfo) -> String,
{
    let mut order: Vec<String> = Vec::new();
    let mut buckets: HashMap<String, Vec<ScheduledItemInfo>> = HashMap::new();
    for it in items {
        let key = key_fn(it);
        if !buckets.contains_key(&key) {
            order.push(key.clone());
        }
        buckets.entry(key).or_default().push(it.clone());
    }
    order
        .into_iter()
        .map(|key| {
            let bucket = buckets.remove(&key).unwrap_or_default();
            WorkUnit::from_items(key, &bucket)
        })
        .collect()
}

fn build_loadgroup_units(items: &[ScheduledItemInfo]) -> Vec<WorkUnit> {
    #[derive(Hash, PartialEq, Eq, Clone)]
    enum GroupKey {
        Named(String),
        Unmarked(usize),
    }

    let mut order: Vec<GroupKey> = Vec::new();
    let mut buckets: HashMap<GroupKey, Vec<ScheduledItemInfo>> = HashMap::new();
    for (idx, it) in items.iter().enumerate() {
        let key = match &it.xdist_group {
            Some(g) => GroupKey::Named(g.clone()),
            None => GroupKey::Unmarked(idx),
        };
        if !buckets.contains_key(&key) {
            order.push(key.clone());
        }
        buckets.entry(key).or_default().push(it.clone());
    }

    order
        .into_iter()
        .map(|key| {
            let bucket = buckets.remove(&key).unwrap_or_default();
            let label = match key {
                GroupKey::Named(g) => format!("group:{g}"),
                GroupKey::Unmarked(_) => bucket
                    .first()
                    .map(|it| it.nodeid.clone())
                    .unwrap_or_default(),
            };
            WorkUnit::from_items(label, &bucket)
        })
        .collect()
}

fn build_load_units(items: &[ScheduledItemInfo], requested_workers: usize) -> Vec<WorkUnit> {
    // Partition into contiguous runs from the same module to preserve module import & fixture locality.
    let mut runs: Vec<Vec<ScheduledItemInfo>> = Vec::new();
    for it in items {
        if let Some(last) = runs.last_mut()
            && last[0].rel_path == it.rel_path
        {
            last.push(it.clone());
            continue;
        }
        runs.push(vec![it.clone()]);
    }

    let workers = requested_workers.max(1);
    let target_chunks = workers.saturating_mul(4).max(1);
    let chunk_size = (items.len() / target_chunks).max(1);
    let plenty_of_modules = runs.len() >= workers.saturating_mul(2);

    let mut units = Vec::new();
    for run in runs {
        let rel = run[0].rel_path.clone();
        if plenty_of_modules && run.len() <= chunk_size.saturating_add(chunk_size / 2) {
            units.push(WorkUnit::from_items(rel, &run));
        } else {
            for (cidx, chunk) in run.chunks(chunk_size).enumerate() {
                let label = if run.len() <= chunk_size {
                    rel.clone()
                } else {
                    format!("{rel}#{cidx}")
                };
                units.push(WorkUnit::from_items(label, chunk));
            }
        }
    }
    units
}

/// Per-worker local deques implementing `--dist=worksteal` (`WorkStealingScheduling`).
///
/// Items are partitioned into balanced contiguous slices (preserving module/class locality).
/// Each worker pops from the front of its own deque; when idle, it steals half of the
/// remaining pending items from the back of the busiest worker's deque.
#[derive(Debug)]
pub struct WorkStealQueues {
    deques: Vec<VecDeque<ScheduledItemInfo>>,
}

impl WorkStealQueues {
    pub fn new(
        mut items: Vec<ScheduledItemInfo>,
        num_workers: usize,
        failed_first: Option<&[String]>,
        randomly_seed: Option<u64>,
        randomly_reorganize: bool,
    ) -> Self {
        if let Some(seed) = randomly_seed
            && randomly_reorganize
        {
            deterministic_shuffle(&mut items, seed);
        }
        if let Some(ff) = failed_first
            && !ff.is_empty()
        {
            let ff_rank: HashMap<&str, usize> = ff
                .iter()
                .enumerate()
                .map(|(i, s)| (s.as_str(), i))
                .collect();
            items.sort_by_key(|it| {
                ff_rank
                    .get(it.nodeid.as_str())
                    .map(|&r| (0usize, r))
                    .unwrap_or((1, usize::MAX))
            });
        }

        let w = num_workers.max(1);
        let n = items.len();
        let base = n / w;
        let rem = n % w;
        let mut deques = Vec::with_capacity(w);
        let mut iter = items.into_iter();
        for idx in 0..w {
            let take = base + usize::from(idx < rem);
            let mut dq = VecDeque::with_capacity(take);
            for _ in 0..take {
                if let Some(it) = iter.next() {
                    dq.push_back(it);
                }
            }
            deques.push(dq);
        }
        Self { deques }
    }

    /// Pop the next item from `worker_idx`'s own deque, or steal half of the busiest peer's deque.
    #[cfg(test)]
    pub fn pop_or_steal(&mut self, worker_idx: usize) -> Option<ScheduledItemInfo> {
        self.ensure_local_or_steal(worker_idx)?;
        self.deques.get_mut(worker_idx)?.pop_front()
    }

    /// Pop a contiguous same-module batch from `worker_idx`'s deque (shrinking near the tail
    /// so peers can still steal freely), or steal half of the busiest peer's deque first.
    pub fn pop_batch_or_steal(
        &mut self,
        worker_idx: usize,
        max_batch: usize,
    ) -> Option<WorkUnit> {
        self.ensure_local_or_steal(worker_idx)?;
        let local = self.deques.get_mut(worker_idx)?;
        let avail = local.len();
        if avail == 0 {
            return None;
        }
        let batch_limit = (avail / 4).clamp(1, max_batch.max(1));
        let first = local.pop_front()?;
        let first_rel = first.rel_path.clone();
        let mut nodeids = Vec::with_capacity(batch_limit);
        nodeids.push(first.nodeid);
        while nodeids.len() < batch_limit {
            match local.front() {
                Some(next) if next.rel_path == first_rel => {
                    if let Some(it) = local.pop_front() {
                        nodeids.push(it.nodeid);
                    }
                }
                _ => break,
            }
        }
        let label = if nodeids.len() == 1 {
            nodeids[0].clone()
        } else {
            first_rel.clone()
        };
        Some(WorkUnit {
            label,
            nodeids,
            rel_paths: vec![first_rel],
        })
    }

    fn ensure_local_or_steal(&mut self, worker_idx: usize) -> Option<()> {
        if self
            .deques
            .get(worker_idx)
            .is_some_and(|dq| !dq.is_empty())
        {
            return Some(());
        }

        let (victim_idx, victim_len) = self
            .deques
            .iter()
            .enumerate()
            .filter(|(idx, dq)| *idx != worker_idx && !dq.is_empty())
            .max_by_key(|(_, dq)| dq.len())
            .map(|(idx, dq)| (idx, dq.len()))?;

        let steal_n = (victim_len / 2).max(1);
        let split_at = victim_len - steal_n;
        let stolen = self.deques[victim_idx].split_off(split_at);
        if let Some(local) = self.deques.get_mut(worker_idx) {
            local.extend(stolen);
        }
        Some(())
    }

    #[cfg(test)]
    pub fn is_empty(&self) -> bool {
        self.deques.iter().all(VecDeque::is_empty)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn item(rel: &str, suffix: &str, scope: &str, grp: Option<&str>) -> ScheduledItemInfo {
        ScheduledItemInfo {
            nodeid: format!("{rel}::{suffix}"),
            rel_path: rel.to_string(),
            scope: scope.to_string(),
            xdist_group: grp.map(String::from),
        }
    }

    #[test]
    fn loadfile_groups_all_items_per_file() {
        let items = vec![
            item("a.py", "test_1", "a.py", None),
            item("a.py", "TestC::test_2", "a.py::TestC", None),
            item("b.py", "test_3", "b.py", None),
            item("a.py", "test_4", "a.py", None),
        ];
        let units = build_work_units(DistMode::LoadFile, &items, 4, None, None, false);
        assert_eq!(units.len(), 2);
        assert_eq!(units[0].label, "a.py");
        assert_eq!(
            units[0].nodeids,
            vec!["a.py::test_1", "a.py::TestC::test_2", "a.py::test_4"]
        );
        assert_eq!(units[1].label, "b.py");
        assert_eq!(units[1].nodeids, vec!["b.py::test_3"]);
    }

    #[test]
    fn loadscope_groups_by_class_and_module_functions() {
        let items = vec![
            item("a.py", "test_fn1", "a.py", None),
            item("a.py", "TestA::test_1", "a.py::TestA", None),
            item("a.py", "TestA::test_2[x::y]", "a.py::TestA", None),
            item("a.py", "TestB::test_1", "a.py::TestB", None),
            item("a.py", "test_fn2", "a.py", None),
        ];
        let units = build_work_units(DistMode::LoadScope, &items, 4, None, None, false);
        assert_eq!(units.len(), 3);
        assert_eq!(units[0].label, "a.py");
        assert_eq!(units[0].nodeids, vec!["a.py::test_fn1", "a.py::test_fn2"]);
        assert_eq!(units[1].label, "a.py::TestA");
        assert_eq!(
            units[1].nodeids,
            vec!["a.py::TestA::test_1", "a.py::TestA::test_2[x::y]"]
        );
        assert_eq!(units[2].label, "a.py::TestB");
        assert_eq!(units[2].nodeids, vec!["a.py::TestB::test_1"]);
    }

    #[test]
    fn loadgroup_groups_across_files_and_keeps_unmarked_independent() {
        let items = vec![
            item("a.py", "test_u1", "a.py", None),
            item("a.py", "test_db1", "a.py", Some("db")),
            item("a.py", "test_u2", "a.py", None),
            item("b.py", "test_db2", "b.py", Some("db")),
            item("b.py", "test_def", "b.py", Some("default")),
            item("c.py", "test_def2", "c.py", Some("default")),
            item("c.py", "test_u3", "c.py", None),
        ];
        let units = build_work_units(DistMode::LoadGroup, &items, 4, None, None, false);
        // 3 unmarked individual units + 1 "db" unit + 1 "default" unit = 5 units
        assert_eq!(units.len(), 5);
        assert_eq!(units[0].nodeids, vec!["a.py::test_u1"]);
        assert_eq!(units[1].label, "group:db");
        assert_eq!(units[1].nodeids, vec!["a.py::test_db1", "b.py::test_db2"]);
        assert_eq!(units[1].rel_paths, vec!["a.py", "b.py"]);
        assert_eq!(units[2].nodeids, vec!["a.py::test_u2"]);
        assert_eq!(units[3].label, "group:default");
        assert_eq!(units[3].nodeids, vec!["b.py::test_def", "c.py::test_def2"]);
        assert_eq!(units[4].nodeids, vec!["c.py::test_u3"]);
    }

    #[test]
    fn load_splits_single_file_across_workers_but_keeps_many_files_whole() {
        // Single file with 8 tests, 4 workers -> splits to 8 single-test units
        let single: Vec<_> = (0..8)
            .map(|i| item("big.py", &format!("test_{i}"), "big.py", None))
            .collect();
        let single_units = build_work_units(DistMode::Load, &single, 4, None, None, false);
        assert_eq!(single_units.len(), 8);

        // 40 files x 10 tests, 4 workers -> keeps each file whole (40 units, no split)
        let mut many = Vec::new();
        for f in 0..40 {
            let rel = format!("test_{f:02}.py");
            for t in 0..10 {
                many.push(item(&rel, &format!("test_{t}"), &rel, None));
            }
        }
        let many_units = build_work_units(DistMode::Load, &many, 4, None, None, false);
        assert_eq!(many_units.len(), 40);
        assert_eq!(many_units[0].nodeids.len(), 10);
    }

    #[test]
    fn worksteal_splits_contiguously_and_steals_half_from_busiest_back() {
        let items: Vec<_> = (0..8)
            .map(|i| item("a.py", &format!("test_{i}"), "a.py", None))
            .collect();
        let mut q = WorkStealQueues::new(items, 2, None, None, false);
        // Worker 0 starts with [0,1,2,3], Worker 1 starts with [4,5,6,7]
        assert_eq!(q.pop_or_steal(1).unwrap().nodeid, "a.py::test_4");
        assert_eq!(q.pop_or_steal(1).unwrap().nodeid, "a.py::test_5");
        assert_eq!(q.pop_or_steal(1).unwrap().nodeid, "a.py::test_6");
        assert_eq!(q.pop_or_steal(1).unwrap().nodeid, "a.py::test_7");
        // Now worker 1 is empty; worker 0 still has [0,1,2,3].
        // Worker 1 steals half from back: [2,3] -> returns 2 immediately, queues 3 locally!
        assert_eq!(q.pop_or_steal(1).unwrap().nodeid, "a.py::test_2");
        assert_eq!(q.pop_or_steal(1).unwrap().nodeid, "a.py::test_3");
        // Worker 0 pops its own front [0], then worker 1 steals [1]
        assert_eq!(q.pop_or_steal(0).unwrap().nodeid, "a.py::test_0");
        assert_eq!(q.pop_or_steal(1).unwrap().nodeid, "a.py::test_1");
        assert!(q.pop_or_steal(0).is_none());
        assert!(q.pop_or_steal(1).is_none());
        assert!(q.is_empty());
    }

    #[test]
    fn failed_first_prioritizes_units_and_randomly_is_deterministic() {
        let items = vec![
            item("a.py", "test_1", "a.py", Some("g1")),
            item("b.py", "test_2", "b.py", Some("g2")),
            item("c.py", "test_3", "c.py", Some("g3")),
        ];
        let ff = vec!["c.py::test_3".to_string()];
        let units = build_work_units(DistMode::LoadGroup, &items, 2, Some(&ff), None, false);
        assert_eq!(units[0].label, "group:g3");

        let r1 = build_work_units(DistMode::LoadGroup, &items, 2, None, Some(42), true);
        let r2 = build_work_units(DistMode::LoadGroup, &items, 2, None, Some(42), true);
        assert_eq!(r1, r2);
    }

    #[test]
    fn worksteal_batches_same_module_shrinks_near_tail_and_steals() {
        let mut items = Vec::new();
        for i in 0..40 {
            items.push(item("a.py", &format!("test_{i}"), "a.py", None));
        }
        for i in 0..40 {
            items.push(item("b.py", &format!("test_{i}"), "b.py", None));
        }
        let mut q = WorkStealQueues::new(items, 2, None, None, false);
        // Worker 0 has 40 items in a.py -> avail/4 = 10, capped at 32 -> pops 10 in one batch
        let u0 = q.pop_batch_or_steal(0, 32).unwrap();
        assert_eq!(u0.rel_paths, vec!["a.py"]);
        assert_eq!(u0.nodeids.len(), 10);
        assert_eq!(u0.nodeids[0], "a.py::test_0");
        assert_eq!(u0.nodeids[9], "a.py::test_9");

        // Drain worker 1 completely (all 40 of b.py), then worker 1 steals half of worker 0's 30
        let mut seen = u0.nodeids;
        while let Some(u) = q.pop_batch_or_steal(1, 32) {
            assert_eq!(u.rel_paths.len(), 1);
            seen.extend(u.nodeids);
            // Stop once worker 1 has stolen into a.py
            if u.rel_paths[0] == "a.py" {
                break;
            }
        }
        // Drain remaining from both workers and verify every single item ran exactly once
        while let Some(u) = q.pop_batch_or_steal(0, 32) {
            seen.extend(u.nodeids);
        }
        while let Some(u) = q.pop_batch_or_steal(1, 32) {
            seen.extend(u.nodeids);
        }
        assert!(q.is_empty());
        assert_eq!(seen.len(), 80);
        let uniq: HashSet<_> = seen.iter().collect();
        assert_eq!(uniq.len(), 80);
    }

    fn make_selected_module(
        rel: &str,
        num_tests: usize,
        class_name: Option<&str>,
        dynamic: bool,
    ) -> SelectedModule {
        use crate::discover::DiscoveredTest;
        use crate::protocol::ModuleKind;
        use std::path::PathBuf;

        let items = (0..num_tests)
            .map(|i| DiscoveredTest {
                file_rel: rel.to_string(),
                class_name: class_name.map(String::from),
                func_name: format!("test_{i}"),
                base_nodeid: match class_name {
                    Some(c) => format!("{rel}::{c}::test_{i}"),
                    None => format!("{rel}::test_{i}"),
                },
                line: i + 1,
                is_async: false,
                is_unittest: false,
                argnames: Vec::new(),
                usefixtures: Vec::new(),
                markers: Vec::new(),
                xdist_groups: Vec::new(),
                has_dynamic_xdist_group: false,
                has_parametrize: false,
                has_dynamic_parametrize: false,
                has_dynamic_marks: false,
                static_param_ids: None,
            })
            .collect();
        SelectedModule {
            abs_path: PathBuf::from(rel),
            rel_path: rel.to_string(),
            content_hash: String::new(),
            conftests: Vec::new(),
            items,
            node_selectors: Vec::new(),
            parse_error: None,
            needs_runtime_collection: dynamic,
            has_dynamic_tests: false,
            has_dynamic_xdist_group: false,
            kind: ModuleKind::PythonTest,
        }
    }

    #[test]
    fn cap_auto_workers_scales_down_small_suites_and_preserves_explicit_counts() {
        let auto_plan = |dist_mode: DistMode, workers: usize| XdistPlan {
            distributed: true,
            workers,
            is_auto: true,
            dist_mode,
            numprocesses_opt: Some(workers),
            maxprocesses_opt: None,
        };

        // Tiny suite (2 tests across 2 files) -> capped to 1 worker
        let tiny = vec![
            make_selected_module("test_a.py", 1, None, false),
            make_selected_module("test_b.py", 1, None, false),
        ];
        let capped_tiny = cap_auto_workers(auto_plan(DistMode::Load, 16), &tiny, 1);
        assert_eq!(capped_tiny.workers, 1);
        assert_eq!(capped_tiny.numprocesses_opt, Some(1));

        // Small suite (20 tests across 4 files) -> ceil(20/8) = 3 workers
        let small: Vec<_> = (0..4)
            .map(|i| make_selected_module(&format!("test_{i}.py"), 5, None, false))
            .collect();
        let capped_small = cap_auto_workers(auto_plan(DistMode::Load, 16), &small, 1);
        assert_eq!(capped_small.workers, 3);

        // Large suite (160 tests) -> keeps full CPU count
        let large: Vec<_> = (0..16)
            .map(|i| make_selected_module(&format!("test_{i}.py"), 10, None, false))
            .collect();
        let capped_large = cap_auto_workers(auto_plan(DistMode::Load, 10), &large, 1);
        assert_eq!(capped_large.workers, 10);

        // Sharding divides estimated work before capping
        let sharded = cap_auto_workers(auto_plan(DistMode::Load, 10), &large, 10);
        assert_eq!(sharded.workers, 2);

        // LoadFile never exceeds number of files
        let two_big_files = vec![
            make_selected_module("test_a.py", 50, None, false),
            make_selected_module("test_b.py", 50, None, false),
        ];
        let capped_lf = cap_auto_workers(auto_plan(DistMode::LoadFile, 10), &two_big_files, 1);
        assert_eq!(capped_lf.workers, 2);

        // LoadScope caps to distinct scopes on static suites
        let one_scope = vec![make_selected_module("test_a.py", 40, Some("TestOnly"), false)];
        let capped_ls = cap_auto_workers(auto_plan(DistMode::LoadScope, 10), &one_scope, 1);
        assert_eq!(capped_ls.workers, 1);

        // Dynamic modules are estimated conservatively
        let dynamic = vec![make_selected_module("test_dyn.py", 4, None, true)];
        let capped_dyn = cap_auto_workers(auto_plan(DistMode::Load, 10), &dynamic, 1);
        assert_eq!(capped_dyn.workers, 4);

        // Explicit `-n 8` (is_auto = false) is never capped
        let explicit = XdistPlan {
            is_auto: false,
            ..auto_plan(DistMode::Load, 8)
        };
        assert_eq!(cap_auto_workers(explicit, &tiny, 1).workers, 8);

        // `--dist=each` is never capped even under `-n auto`
        let each = cap_auto_workers(auto_plan(DistMode::Each, 6), &tiny, 1);
        assert_eq!(each.workers, 6);
    }
}
