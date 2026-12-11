//! pytest-xdist scheduling strategies: `load`, `loadscope`, `loadfile`, `loadgroup`, `worksteal`.

use std::cmp::Ordering;
use std::collections::{HashMap, HashSet, VecDeque};

use crate::cache::TimingsCache;
use crate::cli::{DistMode, XdistPlan};
use crate::discover::SelectedModule;
use crate::expr::FilterExpr;
use crate::protocol::{ModulePayload, ScheduledItemInfo};

/// Minimum estimated test items per worker when `-n auto` / `-n logical` scales down on small suites.
const MIN_ITEMS_PER_AUTO_WORKER: usize = 8;
/// Minimum estimated runtime (ms) per worker when `-n auto` scales up small-but-slow suites.
const MIN_MS_PER_AUTO_WORKER: f64 = 250.0;
/// Minimum estimated duration (ms) before splitting a module across multiple workers under
/// duration-guided LPT scheduling (avoids paying redundant Python module imports on tiny files).
const MIN_SPLIT_UNIT_MS: f64 = 50.0;
/// Soft duration budget (ms) for one `--dist=worksteal` batch when timings are known so slow tests
/// stay stealable in local deques instead of getting locked inside a large multi-test batch.
const WORKSTEAL_MAX_BATCH_MS: f64 = 100.0;

/// Adaptively cap `-n auto` / `-n logical` workers on small suites so worker boot overhead
/// does not outweigh parallel speedup. Explicit `-n <N>` counts and `--dist=each` are left intact.
pub fn cap_auto_workers(
    mut plan: XdistPlan,
    modules: &[SelectedModule],
    num_shards: u64,
    timings: &TimingsCache,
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
    let mut estimated_ms = 0.0f64;
    let mut any_dynamic = false;
    for m in modules {
        if m.needs_runtime_collection {
            any_dynamic = true;
            // Dynamic modules (parametrize expressions, generate_tests, Hypothesis, Django)
            // may expand at runtime; estimate conservatively so we don't under-parallelize.
            estimated_items = estimated_items.saturating_add(
                m.items
                    .len()
                    .max(1)
                    .saturating_mul(MIN_ITEMS_PER_AUTO_WORKER),
            );
            if let Some(ms) = timings.estimate_file_ms(&m.rel_path) {
                estimated_ms += ms;
            }
        } else {
            let mut static_count = 0usize;
            let mut mod_test_ms = 0.0f64;
            let mut any_test_timing = false;
            for it in &m.items {
                for nid in it.static_nodeids() {
                    static_count += 1;
                    if let Some(ms) = timings.estimate_test_ms(&nid) {
                        mod_test_ms += ms;
                        any_test_timing = true;
                    }
                }
            }
            estimated_items = estimated_items.saturating_add(static_count);
            if any_test_timing {
                estimated_ms += mod_test_ms;
            } else if let Some(ms) = timings.estimate_file_ms(&m.rel_path) {
                estimated_ms += ms;
            }
        }
    }
    if num_shards > 1 {
        estimated_items = estimated_items.div_ceil(num_shards as usize);
        estimated_ms /= num_shards as f64;
    }

    let count_cap = estimated_items.div_ceil(MIN_ITEMS_PER_AUTO_WORKER).max(1);
    let duration_cap = if estimated_ms > 0.0 {
        (estimated_ms / MIN_MS_PER_AUTO_WORKER).ceil() as usize
    } else {
        0
    };
    let mut cap = count_cap
        .max(duration_cap)
        .min(estimated_items.max(1))
        .max(1);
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

fn median_f64(values: &[f64]) -> f64 {
    if values.is_empty() {
        return 0.0;
    }
    let mut sorted = values.to_vec();
    sorted.sort_by(f64::total_cmp);
    let mid = sorted.len() / 2;
    if sorted.len() % 2 == 1 {
        sorted[mid]
    } else {
        (sorted[mid - 1] + sorted[mid]) / 2.0
    }
}

/// Sort `ModulePayload`s longest-first (LPT) for the `--dist=loadfile` fast path while preserving
/// `--ff` priority for failed files and original order when no timings exist.
pub(super) fn sort_module_payloads_lpt(
    jobs: &mut Vec<ModulePayload>,
    timings: &TimingsCache,
    failed_first: Option<&[String]>,
) {
    if jobs.len() <= 1 || timings.is_empty() {
        return;
    }

    let raw: Vec<Option<f64>> = jobs
        .iter()
        .map(|j| timings.estimate_file_ms(&j.rel_path))
        .collect();
    let known: Vec<f64> = raw.iter().copied().flatten().collect();
    if known.is_empty() {
        return;
    }
    let fallback_ms = median_f64(&known);

    let ff_rank: HashMap<&str, usize> = failed_first
        .map(|ff| {
            let mut m = HashMap::new();
            for (idx, nid) in ff.iter().enumerate() {
                let rel = nid.split("::").next().unwrap_or(nid.as_str());
                m.entry(rel).or_insert(idx);
            }
            m
        })
        .unwrap_or_default();

    let mut indexed: Vec<(usize, usize, f64, ModulePayload)> = jobs
        .drain(..)
        .enumerate()
        .map(|(orig_idx, job)| {
            let est_ms = raw[orig_idx].unwrap_or(fallback_ms);
            let ff_pos = ff_rank
                .get(job.rel_path.as_str())
                .copied()
                .unwrap_or(usize::MAX);
            (orig_idx, ff_pos, est_ms, job)
        })
        .collect();

    indexed.sort_by(|a, b| {
        let tier_a = usize::from(a.1 == usize::MAX);
        let tier_b = usize::from(b.1 == usize::MAX);
        tier_a
            .cmp(&tier_b)
            .then_with(|| a.1.cmp(&b.1))
            .then_with(|| b.2.total_cmp(&a.2))
            .then_with(|| a.0.cmp(&b.0))
    });

    jobs.extend(indexed.into_iter().map(|(_, _, _, job)| job));
}

/// Partition dynamic modules across `pre_count` workers for parallel pre-collection.
/// Uses LPT makespan bin-packing when file timings are available, falling back to contiguous
/// equal-count slicing on cold cache.
pub(super) fn partition_dynamic_modules(
    payloads: Vec<ModulePayload>,
    pre_count: usize,
    timings: Option<&TimingsCache>,
) -> Vec<Vec<ModulePayload>> {
    let w = pre_count.max(1);
    if payloads.is_empty() {
        return vec![Vec::new(); w];
    }

    if let Some(t) = timings.filter(|t| !t.is_empty()) {
        let raw: Vec<Option<f64>> = payloads
            .iter()
            .map(|p| t.estimate_file_ms(&p.rel_path))
            .collect();
        let known: Vec<f64> = raw.iter().copied().flatten().collect();
        if !known.is_empty() {
            let fallback_ms = median_f64(&known);
            let mut indexed: Vec<(usize, f64, ModulePayload)> = payloads
                .into_iter()
                .enumerate()
                .map(|(idx, p)| (idx, raw[idx].unwrap_or(fallback_ms), p))
                .collect();
            indexed.sort_by(|a, b| b.1.total_cmp(&a.1).then_with(|| a.0.cmp(&b.0)));

            let mut slices: Vec<Vec<ModulePayload>> = vec![Vec::new(); w];
            let mut loads: Vec<f64> = vec![0.0; w];
            for (_, est_ms, payload) in indexed {
                let target = (0..w)
                    .min_by(|&a, &b| {
                        loads[a]
                            .total_cmp(&loads[b])
                            .then_with(|| slices[a].len().cmp(&slices[b].len()))
                            .then_with(|| a.cmp(&b))
                    })
                    .unwrap_or(0);
                loads[target] += est_ms;
                slices[target].push(payload);
            }
            return slices;
        }
    }

    let dyn_len = payloads.len();
    let base = dyn_len / w;
    let rem = dyn_len % w;
    let mut slices: Vec<Vec<ModulePayload>> = Vec::with_capacity(w);
    let mut iter = payloads.into_iter();
    for widx in 0..w {
        let take = base + usize::from(widx < rem);
        slices.push(iter.by_ref().take(take).collect());
    }
    slices
}

/// Resolved per-item duration estimates (ms) for a set of scheduled items.
struct ItemEstimates {
    by_nodeid: HashMap<String, f64>,
    default_item_ms: f64,
    total_ms: f64,
}

impl ItemEstimates {
    fn build(items: &[ScheduledItemInfo], timings: Option<&TimingsCache>) -> Option<Self> {
        let t = timings.filter(|t| !t.is_empty())?;
        if items.is_empty() {
            return None;
        }

        let mut file_counts: HashMap<&str, usize> = HashMap::new();
        let mut file_known_sum: HashMap<&str, f64> = HashMap::new();
        let mut file_known_count: HashMap<&str, usize> = HashMap::new();
        let mut direct: Vec<Option<f64>> = Vec::with_capacity(items.len());
        let mut known_samples: Vec<f64> = Vec::new();

        for it in items {
            *file_counts.entry(it.rel_path.as_str()).or_insert(0) += 1;
            let est = t.estimate_test_ms(&it.nodeid);
            if let Some(ms) = est {
                *file_known_sum.entry(it.rel_path.as_str()).or_insert(0.0) += ms;
                *file_known_count.entry(it.rel_path.as_str()).or_insert(0) += 1;
                known_samples.push(ms);
            }
            direct.push(est);
        }

        // Also check file-level timings for files whose test names changed or aren't individually cached.
        let mut file_unknown_est: HashMap<&str, f64> = HashMap::new();
        let mut any_file_timing = false;
        for (&rel, &total_cnt) in &file_counts {
            let known_cnt = file_known_count.get(rel).copied().unwrap_or(0);
            let unknown_cnt = total_cnt.saturating_sub(known_cnt);
            if unknown_cnt == 0 {
                continue;
            }
            if let Some(file_ms) = t.estimate_file_ms(rel) {
                any_file_timing = true;
                let known_sum = file_known_sum.get(rel).copied().unwrap_or(0.0);
                if known_cnt == 0 {
                    let per_item = file_ms / unknown_cnt as f64;
                    file_unknown_est.insert(rel, per_item);
                    known_samples.push(per_item);
                } else if file_ms > known_sum {
                    file_unknown_est.insert(rel, (file_ms - known_sum) / unknown_cnt as f64);
                }
            }
        }

        if known_samples.is_empty() && !any_file_timing {
            return None;
        }
        let default_item_ms = median_f64(&known_samples);

        let mut by_nodeid = HashMap::with_capacity(items.len());
        let mut total_ms = 0.0;
        for (idx, it) in items.iter().enumerate() {
            let ms = direct[idx]
                .or_else(|| file_unknown_est.get(it.rel_path.as_str()).copied())
                .unwrap_or(default_item_ms);
            total_ms += ms;
            by_nodeid.insert(it.nodeid.clone(), ms);
        }

        Some(Self {
            by_nodeid,
            default_item_ms,
            total_ms,
        })
    }

    fn item_ms(&self, nodeid: &str) -> f64 {
        self.by_nodeid
            .get(nodeid)
            .copied()
            .unwrap_or(self.default_item_ms)
    }

    fn unit_ms(&self, unit: &WorkUnit) -> f64 {
        unit.nodeids.iter().map(|n| self.item_ms(n)).sum()
    }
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
///
/// When `timings` provides historical durations (and `--randomly` reorganize is not active),
/// work units are ordered longest-first (LPT) to eliminate parallel straggler tails, while
/// `--ff` failed units still take top priority.
pub fn build_work_units(
    dist_mode: DistMode,
    items: &[ScheduledItemInfo],
    requested_workers: usize,
    failed_first: Option<&[String]>,
    randomly_seed: Option<u64>,
    randomly_reorganize: bool,
    timings: Option<&TimingsCache>,
) -> Vec<WorkUnit> {
    if items.is_empty() {
        return Vec::new();
    }

    let shuffle_active = randomly_seed.is_some() && randomly_reorganize;
    let estimates = if shuffle_active {
        None
    } else {
        ItemEstimates::build(items, timings)
    };

    let mut units = match dist_mode {
        DistMode::LoadFile => group_by_key(items, |it| it.rel_path.clone()),
        DistMode::LoadScope => group_by_key(items, |it| it.scope.clone()),
        DistMode::LoadGroup => build_loadgroup_units(items),
        DistMode::Load => build_load_units(items, requested_workers, estimates.as_ref()),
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
    } else if let Some(ref est) = estimates
        && units.len() > 1
    {
        let mut with_est: Vec<(usize, f64, WorkUnit)> = units
            .into_iter()
            .enumerate()
            .map(|(idx, u)| {
                let ms = est.unit_ms(&u);
                (idx, ms, u)
            })
            .collect();
        with_est.sort_by(|a, b| b.1.total_cmp(&a.1).then_with(|| a.0.cmp(&b.0)));
        units = with_est.into_iter().map(|(_, _, u)| u).collect();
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

fn build_load_units(
    items: &[ScheduledItemInfo],
    requested_workers: usize,
    estimates: Option<&ItemEstimates>,
) -> Vec<WorkUnit> {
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

    let max_chunk_ms = estimates
        .filter(|e| e.total_ms > 0.0)
        .map(|e| (e.total_ms / target_chunks as f64).max(MIN_SPLIT_UNIT_MS));

    let mut units = Vec::new();
    for run in runs {
        let rel = run[0].rel_path.clone();
        if let (Some(est), Some(budget_ms)) = (estimates, max_chunk_ms) {
            let run_ms: f64 = run.iter().map(|it| est.item_ms(&it.nodeid)).sum();
            if run_ms <= budget_ms && (plenty_of_modules || run_ms <= MIN_SPLIT_UNIT_MS) {
                units.push(WorkUnit::from_items(rel, &run));
                continue;
            }
            if run_ms > budget_ms && run.len() > 1 {
                let mut chunks: Vec<Vec<ScheduledItemInfo>> = Vec::new();
                let mut cur: Vec<ScheduledItemInfo> = Vec::new();
                let mut cur_ms = 0.0;
                for it in run {
                    let it_ms = est.item_ms(&it.nodeid);
                    if !cur.is_empty() && cur_ms + it_ms > budget_ms {
                        chunks.push(std::mem::take(&mut cur));
                        cur_ms = 0.0;
                    }
                    cur_ms += it_ms;
                    cur.push(it);
                }
                if !cur.is_empty() {
                    chunks.push(cur);
                }
                let multi = chunks.len() > 1;
                for (cidx, chunk) in chunks.into_iter().enumerate() {
                    let label = if multi {
                        format!("{rel}#{cidx}")
                    } else {
                        rel.clone()
                    };
                    units.push(WorkUnit::from_items(label, &chunk));
                }
                continue;
            }
        }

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

#[derive(Debug, Clone)]
struct WeightedItem {
    item: ScheduledItemInfo,
    est_ms: f64,
}

/// Per-worker local deques implementing `--dist=worksteal` (`WorkStealingScheduling`).
///
/// When dynamic modules were pre-collected across workers, initial partitions align each worker's
/// deque with the modules it already imported to avoid redundant re-imports. When historical
/// timings are available, chunks are LPT-balanced across workers (longest work at deque fronts),
/// batches respect a duration budget, and idle workers steal half of the busiest peer's remaining
/// estimated duration from the back of its deque.
#[derive(Debug)]
pub struct WorkStealQueues {
    deques: Vec<VecDeque<WeightedItem>>,
    duration_guided: bool,
}

impl WorkStealQueues {
    pub fn new(
        mut items: Vec<ScheduledItemInfo>,
        num_workers: usize,
        failed_first: Option<&[String]>,
        randomly_seed: Option<u64>,
        randomly_reorganize: bool,
        timings: Option<&TimingsCache>,
        pre_collected_owner: Option<&HashMap<String, usize>>,
    ) -> Self {
        let w = num_workers.max(1);
        let shuffle_active = randomly_seed.is_some() && randomly_reorganize;
        let estimates = if shuffle_active {
            None
        } else {
            ItemEstimates::build(&items, timings)
        };
        let has_valid_affinity = !shuffle_active
            && pre_collected_owner.is_some_and(|owners| owners.values().any(|&owner| owner < w));

        if estimates.is_none() && !has_valid_affinity {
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
                        dq.push_back(WeightedItem {
                            item: it,
                            est_ms: 1.0,
                        });
                    }
                }
                deques.push(dq);
            }
            return Self {
                deques,
                duration_guided: false,
            };
        }

        let duration_guided = estimates.is_some();
        let owner_lookup = |rel: &str| -> Option<usize> {
            if !has_valid_affinity {
                return None;
            }
            pre_collected_owner
                .and_then(|m| m.get(rel).copied())
                .filter(|&owner| owner < w)
        };

        let ff_rank: HashMap<&str, usize> = failed_first
            .map(|ff| {
                ff.iter()
                    .enumerate()
                    .map(|(i, s)| (s.as_str(), i))
                    .collect()
            })
            .unwrap_or_default();

        let mut failed_items: Vec<(usize, WeightedItem)> = Vec::new();
        let mut normal_items: Vec<WeightedItem> = Vec::with_capacity(items.len());
        for it in items {
            let est_ms = estimates
                .as_ref()
                .map(|e| e.item_ms(&it.nodeid))
                .unwrap_or(1.0);
            let wi = WeightedItem { item: it, est_ms };
            if let Some(&rank) = ff_rank.get(wi.item.nodeid.as_str()) {
                failed_items.push((rank, wi));
            } else {
                normal_items.push(wi);
            }
        }
        failed_items.sort_by_key(|(rank, _)| *rank);

        // Group normal items into contiguous module runs.
        let mut owned_by_worker: Vec<Vec<(usize, f64, Vec<WeightedItem>)>> = vec![Vec::new(); w];
        let mut unowned_runs: Vec<(usize, Vec<WeightedItem>)> = Vec::new();
        let mut run_seq = 0usize;

        let mut cur_run: Vec<WeightedItem> = Vec::new();
        for wi in normal_items {
            if let Some(first) = cur_run.first()
                && first.item.rel_path != wi.item.rel_path
            {
                let finished = std::mem::take(&mut cur_run);
                let rel = finished[0].item.rel_path.as_str();
                if let Some(owner) = owner_lookup(rel) {
                    let weight: f64 = finished.iter().map(|x| x.est_ms).sum();
                    owned_by_worker[owner].push((run_seq, weight, finished));
                } else {
                    unowned_runs.push((run_seq, finished));
                }
                run_seq += 1;
            }
            cur_run.push(wi);
        }
        if !cur_run.is_empty() {
            let rel = cur_run[0].item.rel_path.as_str();
            if let Some(owner) = owner_lookup(rel) {
                let weight: f64 = cur_run.iter().map(|x| x.est_ms).sum();
                owned_by_worker[owner].push((run_seq, weight, cur_run));
            } else {
                unowned_runs.push((run_seq, cur_run));
            }
        }

        let mut worker_chunks: Vec<Vec<(usize, f64, Vec<WeightedItem>)>> = owned_by_worker;
        let mut worker_loads: Vec<f64> = worker_chunks
            .iter()
            .map(|chunks| chunks.iter().map(|(_, wt, _)| *wt).sum())
            .collect();
        let mut worker_counts: Vec<usize> = worker_chunks
            .iter()
            .map(|chunks| chunks.iter().map(|(_, _, c)| c.len()).sum())
            .collect();

        // Split oversized unowned runs when needed, then LPT bin-pack onto least-loaded workers.
        let total_tier1_weight: f64 = worker_loads.iter().sum::<f64>()
            + unowned_runs
                .iter()
                .flat_map(|(_, r)| r.iter().map(|x| x.est_ms))
                .sum::<f64>();
        let unowned_total_count: usize = unowned_runs.iter().map(|(_, r)| r.len()).sum();
        let few_unowned = unowned_runs.len() < w;

        let mut unowned_chunks: Vec<(usize, f64, Vec<WeightedItem>)> = Vec::new();
        for (seq, run) in unowned_runs {
            if duration_guided {
                let split_budget =
                    (total_tier1_weight / (w.saturating_mul(2)) as f64).max(MIN_SPLIT_UNIT_MS);
                let run_ms: f64 = run.iter().map(|x| x.est_ms).sum();
                if run_ms > split_budget && run.len() > 1 {
                    let mut cur: Vec<WeightedItem> = Vec::new();
                    let mut cur_ms = 0.0;
                    for wi in run {
                        if !cur.is_empty() && cur_ms + wi.est_ms > split_budget {
                            unowned_chunks.push((seq, cur_ms, std::mem::take(&mut cur)));
                            cur_ms = 0.0;
                        }
                        cur_ms += wi.est_ms;
                        cur.push(wi);
                    }
                    if !cur.is_empty() {
                        unowned_chunks.push((seq, cur_ms, cur));
                    }
                } else {
                    unowned_chunks.push((seq, run_ms, run));
                }
            } else if few_unowned && run.len() > (unowned_total_count / w).max(1) {
                let chunk_sz = (unowned_total_count / w).max(1);
                let mut iter = run.into_iter();
                loop {
                    let part: Vec<WeightedItem> = iter.by_ref().take(chunk_sz).collect();
                    if part.is_empty() {
                        break;
                    }
                    let wt = part.len() as f64;
                    unowned_chunks.push((seq, wt, part));
                }
            } else {
                let wt = run.len() as f64;
                unowned_chunks.push((seq, wt, run));
            }
        }

        if duration_guided {
            unowned_chunks.sort_by(|a, b| b.1.total_cmp(&a.1).then_with(|| a.0.cmp(&b.0)));
        }

        for (seq, wt, chunk) in unowned_chunks {
            let target = (0..w)
                .min_by(|&a, &b| {
                    worker_loads[a]
                        .total_cmp(&worker_loads[b])
                        .then_with(|| worker_counts[a].cmp(&worker_counts[b]))
                        .then_with(|| a.cmp(&b))
                })
                .unwrap_or(0);
            worker_loads[target] += wt;
            worker_counts[target] += chunk.len();
            worker_chunks[target].push((seq, wt, chunk));
        }

        // Flatten each worker's chunks into its deque (longest chunks at the front under LPT).
        let mut deques: Vec<VecDeque<WeightedItem>> = Vec::with_capacity(w);
        for mut chunks in worker_chunks {
            if duration_guided {
                chunks.sort_by(|a, b| b.1.total_cmp(&a.1).then_with(|| a.0.cmp(&b.0)));
            }
            let total: usize = chunks.iter().map(|(_, _, c)| c.len()).sum();
            let mut dq = VecDeque::with_capacity(total);
            for (_, _, chunk) in chunks {
                dq.extend(chunk);
            }
            deques.push(dq);
        }

        // Prepend `--ff` failed items at the front of worker deques (preserving `ff_rank` order).
        if !failed_items.is_empty() {
            let mut per_worker_ff: Vec<Vec<WeightedItem>> = vec![Vec::new(); w];
            let mut rr = 0usize;
            for (_, wi) in failed_items {
                let target = if let Some(owner) = owner_lookup(&wi.item.rel_path) {
                    owner
                } else {
                    let t = rr % w;
                    rr += 1;
                    t
                };
                per_worker_ff[target].push(wi);
            }
            for (widx, ff_vec) in per_worker_ff.into_iter().enumerate() {
                for wi in ff_vec.into_iter().rev() {
                    deques[widx].push_front(wi);
                }
            }
        }

        Self {
            deques,
            duration_guided,
        }
    }

    /// Pop the next item from `worker_idx`'s own deque, or steal half of the busiest peer's deque.
    #[cfg(test)]
    pub fn pop_or_steal(&mut self, worker_idx: usize) -> Option<ScheduledItemInfo> {
        self.ensure_local_or_steal(worker_idx)?;
        self.deques.get_mut(worker_idx)?.pop_front().map(|w| w.item)
    }

    /// Pop a contiguous same-module batch from `worker_idx`'s deque (shrinking near the tail
    /// so peers can still steal freely), or steal half of the busiest peer's deque first.
    pub fn pop_batch_or_steal(&mut self, worker_idx: usize, max_batch: usize) -> Option<WorkUnit> {
        self.ensure_local_or_steal(worker_idx)?;
        let local = self.deques.get_mut(worker_idx)?;
        let avail = local.len();
        if avail == 0 {
            return None;
        }
        let batch_limit = (avail / 4).clamp(1, max_batch.max(1));
        let duration_budget = if self.duration_guided {
            let local_ms: f64 = local.iter().map(|w| w.est_ms).sum();
            Some((local_ms / 4.0).min(WORKSTEAL_MAX_BATCH_MS))
        } else {
            None
        };

        let first = local.pop_front()?;
        let first_rel = first.item.rel_path.clone();
        let mut batch_ms = first.est_ms;
        let mut nodeids = Vec::with_capacity(batch_limit);
        nodeids.push(first.item.nodeid);
        while nodeids.len() < batch_limit {
            match local.front() {
                Some(next) if next.item.rel_path == first_rel => {
                    if let Some(budget) = duration_budget
                        && (batch_ms >= budget || batch_ms + next.est_ms > budget)
                    {
                        break;
                    }
                    if let Some(wi) = local.pop_front() {
                        batch_ms += wi.est_ms;
                        nodeids.push(wi.item.nodeid);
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
        if self.deques.get(worker_idx).is_some_and(|dq| !dq.is_empty()) {
            return Some(());
        }

        let (victim_idx, victim_len, victim_total_ms) = if self.duration_guided {
            self.deques
                .iter()
                .enumerate()
                .filter(|(idx, dq)| *idx != worker_idx && !dq.is_empty())
                .map(|(idx, dq)| {
                    let ms: f64 = dq.iter().map(|w| w.est_ms).sum();
                    (idx, dq.len(), ms)
                })
                .max_by(|a, b| {
                    a.2.total_cmp(&b.2)
                        .then_with(|| a.1.cmp(&b.1))
                        .then_with(|| Ordering::Equal)
                })?
        } else {
            self.deques
                .iter()
                .enumerate()
                .filter(|(idx, dq)| *idx != worker_idx && !dq.is_empty())
                .max_by_key(|(_, dq)| dq.len())
                .map(|(idx, dq)| (idx, dq.len(), 0.0))?
        };

        let steal_n = if self.duration_guided && victim_total_ms > 0.0 && victim_len > 1 {
            let half_ms = victim_total_ms / 2.0;
            let mut acc_ms = 0.0;
            let mut count = 0usize;
            // Always leave at least 1 item on the victim and steal at least 1 item.
            for wi in self.deques[victim_idx].iter().rev() {
                if count + 1 >= victim_len {
                    break;
                }
                acc_ms += wi.est_ms;
                count += 1;
                if acc_ms >= half_ms {
                    break;
                }
            }
            count.max(1)
        } else {
            (victim_len / 2).max(1)
        };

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

    #[cfg(test)]
    pub fn worker_nodeids(&self, worker_idx: usize) -> Vec<String> {
        self.deques
            .get(worker_idx)
            .map(|dq| dq.iter().map(|w| w.item.nodeid.clone()).collect())
            .unwrap_or_default()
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
        let units = build_work_units(DistMode::LoadFile, &items, 4, None, None, false, None);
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
        let units = build_work_units(DistMode::LoadScope, &items, 4, None, None, false, None);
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
        let units = build_work_units(DistMode::LoadGroup, &items, 4, None, None, false, None);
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
        let single_units = build_work_units(DistMode::Load, &single, 4, None, None, false, None);
        assert_eq!(single_units.len(), 8);

        // 40 files x 10 tests, 4 workers -> keeps each file whole (40 units, no split)
        let mut many = Vec::new();
        for f in 0..40 {
            let rel = format!("test_{f:02}.py");
            for t in 0..10 {
                many.push(item(&rel, &format!("test_{t}"), &rel, None));
            }
        }
        let many_units = build_work_units(DistMode::Load, &many, 4, None, None, false, None);
        assert_eq!(many_units.len(), 40);
        assert_eq!(many_units[0].nodeids.len(), 10);
    }

    #[test]
    fn worksteal_splits_contiguously_and_steals_half_from_busiest_back() {
        let items: Vec<_> = (0..8)
            .map(|i| item("a.py", &format!("test_{i}"), "a.py", None))
            .collect();
        let mut q = WorkStealQueues::new(items, 2, None, None, false, None, None);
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
        let units = build_work_units(DistMode::LoadGroup, &items, 2, Some(&ff), None, false, None);
        assert_eq!(units[0].label, "group:g3");

        let r1 = build_work_units(DistMode::LoadGroup, &items, 2, None, Some(42), true, None);
        let r2 = build_work_units(DistMode::LoadGroup, &items, 2, None, Some(42), true, None);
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
        let mut q = WorkStealQueues::new(items, 2, None, None, false, None, None);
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

        let empty_timings = TimingsCache::default();

        // Tiny suite (2 tests across 2 files) -> capped to 1 worker
        let tiny = vec![
            make_selected_module("test_a.py", 1, None, false),
            make_selected_module("test_b.py", 1, None, false),
        ];
        let capped_tiny = cap_auto_workers(auto_plan(DistMode::Load, 16), &tiny, 1, &empty_timings);
        assert_eq!(capped_tiny.workers, 1);
        assert_eq!(capped_tiny.numprocesses_opt, Some(1));

        // Small-but-slow suite (4 tests x 1s) scales up using cached timings, bounded by test count.
        let mut slow_timings = TimingsCache::default();
        for f in ["test_a.py", "test_b.py", "test_c.py", "test_d.py"] {
            slow_timings.tests.insert(format!("{f}::test_0"), 1000.0);
            slow_timings.files.insert(f.to_string(), 1000.0);
        }
        let small_slow: Vec<_> = ["test_a.py", "test_b.py", "test_c.py", "test_d.py"]
            .into_iter()
            .map(|f| make_selected_module(f, 1, None, false))
            .collect();
        let capped_slow =
            cap_auto_workers(auto_plan(DistMode::Load, 16), &small_slow, 1, &slow_timings);
        assert_eq!(capped_slow.workers, 4);

        // Small suite (20 tests across 4 files) -> ceil(20/8) = 3 workers
        let small: Vec<_> = (0..4)
            .map(|i| make_selected_module(&format!("test_{i}.py"), 5, None, false))
            .collect();
        let capped_small =
            cap_auto_workers(auto_plan(DistMode::Load, 16), &small, 1, &empty_timings);
        assert_eq!(capped_small.workers, 3);

        // Large suite (160 tests) -> keeps full CPU count
        let large: Vec<_> = (0..16)
            .map(|i| make_selected_module(&format!("test_{i}.py"), 10, None, false))
            .collect();
        let capped_large =
            cap_auto_workers(auto_plan(DistMode::Load, 10), &large, 1, &empty_timings);
        assert_eq!(capped_large.workers, 10);

        // Sharding divides estimated work before capping
        let sharded = cap_auto_workers(auto_plan(DistMode::Load, 10), &large, 10, &empty_timings);
        assert_eq!(sharded.workers, 2);

        // LoadFile never exceeds number of files
        let two_big_files = vec![
            make_selected_module("test_a.py", 50, None, false),
            make_selected_module("test_b.py", 50, None, false),
        ];
        let capped_lf = cap_auto_workers(
            auto_plan(DistMode::LoadFile, 10),
            &two_big_files,
            1,
            &empty_timings,
        );
        assert_eq!(capped_lf.workers, 2);

        // LoadScope caps to distinct scopes on static suites
        let one_scope = vec![make_selected_module(
            "test_a.py",
            40,
            Some("TestOnly"),
            false,
        )];
        let capped_ls = cap_auto_workers(
            auto_plan(DistMode::LoadScope, 10),
            &one_scope,
            1,
            &empty_timings,
        );
        assert_eq!(capped_ls.workers, 1);

        // Dynamic modules are estimated conservatively
        let dynamic = vec![make_selected_module("test_dyn.py", 4, None, true)];
        let capped_dyn =
            cap_auto_workers(auto_plan(DistMode::Load, 10), &dynamic, 1, &empty_timings);
        assert_eq!(capped_dyn.workers, 4);

        // Explicit `-n 8` (is_auto = false) is never capped
        let explicit = XdistPlan {
            is_auto: false,
            ..auto_plan(DistMode::Load, 8)
        };
        assert_eq!(
            cap_auto_workers(explicit, &tiny, 1, &empty_timings).workers,
            8
        );

        // `--dist=each` is never capped even under `-n auto`
        let each = cap_auto_workers(auto_plan(DistMode::Each, 6), &tiny, 1, &empty_timings);
        assert_eq!(each.workers, 6);
    }

    fn make_payload(rel: &str) -> ModulePayload {
        ModulePayload {
            rel_path: rel.to_string(),
            abs_path: rel.to_string(),
            rewritten_source: None,
            conftests: Vec::new(),
            allowed_base_nodeids: Vec::new(),
            node_selectors: Vec::new(),
            kind: crate::protocol::ModuleKind::PythonTest,
        }
    }

    #[test]
    fn lpt_orders_units_longest_first_and_respects_failed_first_and_randomly() {
        let items = vec![
            item("a_fast.py", "test_1", "a_fast.py", None),
            item("b_med.py", "test_1", "b_med.py", None),
            item("c_slow.py", "test_1", "c_slow.py", None),
            item("d_new.py", "test_1", "d_new.py", None),
        ];
        let mut timings = TimingsCache::default();
        timings.tests.insert("a_fast.py::test_1".into(), 10.0);
        timings.tests.insert("b_med.py::test_1".into(), 200.0);
        timings.tests.insert("c_slow.py::test_1".into(), 1500.0);

        // LPT puts slowest first; unknown `d_new.py` uses median (200ms) and stays after `b_med.py` (stable).
        let units = build_work_units(
            DistMode::LoadFile,
            &items,
            4,
            None,
            None,
            false,
            Some(&timings),
        );
        let labels: Vec<&str> = units.iter().map(|u| u.label.as_str()).collect();
        assert_eq!(
            labels,
            vec!["c_slow.py", "b_med.py", "d_new.py", "a_fast.py"]
        );

        // `--ff` prioritizes failed unit first while preserving LPT order for remaining units.
        let ff = vec!["a_fast.py::test_1".to_string()];
        let ff_units = build_work_units(
            DistMode::LoadFile,
            &items,
            4,
            Some(&ff),
            None,
            false,
            Some(&timings),
        );
        let ff_labels: Vec<&str> = ff_units.iter().map(|u| u.label.as_str()).collect();
        assert_eq!(
            ff_labels,
            vec!["a_fast.py", "c_slow.py", "b_med.py", "d_new.py"]
        );

        // `--randomly` disables LPT and stays deterministic for a fixed seed.
        let r1 = build_work_units(
            DistMode::LoadFile,
            &items,
            4,
            None,
            Some(99),
            true,
            Some(&timings),
        );
        let r2 = build_work_units(DistMode::LoadFile, &items, 4, None, Some(99), true, None);
        assert_eq!(r1, r2);
    }

    #[test]
    fn load_duration_aware_chunking_splits_slow_module_but_keeps_fast_modules_whole() {
        // 10 files x 5 tests across 4 workers: test_09.py has 5 x 400ms tests (2000ms);
        // the other 9 files have 5 x 1ms tests (5ms each).
        let mut items = Vec::new();
        let mut timings = TimingsCache::default();
        for f in 0..10 {
            let rel = format!("test_{f:02}.py");
            for t in 0..5 {
                let it = item(&rel, &format!("test_{t}"), &rel, None);
                let ms = if f == 9 { 400.0 } else { 1.0 };
                timings.tests.insert(it.nodeid.clone(), ms);
                items.push(it);
            }
        }
        let units = build_work_units(DistMode::Load, &items, 4, None, None, false, Some(&timings));
        // test_09.py splits into 5 single-test units (400ms each) scheduled first;
        // the 9 fast files stay whole (1 unit each, 5ms).
        assert_eq!(units.len(), 5 + 9);
        for u in &units[..5] {
            assert_eq!(u.rel_paths, vec!["test_09.py"]);
            assert_eq!(u.nodeids.len(), 1);
        }
        for u in &units[5..] {
            assert_eq!(u.nodeids.len(), 5);
        }
    }

    #[test]
    fn sort_module_payloads_lpt_and_partition_dynamic_modules_balance_by_duration() {
        let mut timings = TimingsCache::default();
        timings.files.insert("a.py".into(), 50.0);
        timings.files.insert("b.py".into(), 900.0);
        timings.files.insert("c.py".into(), 800.0);
        timings.files.insert("d.py".into(), 100.0);

        let mut jobs: Vec<ModulePayload> = ["a.py", "b.py", "c.py", "d.py"]
            .into_iter()
            .map(make_payload)
            .collect();
        let ff = vec!["a.py::test_fail".to_string()];
        sort_module_payloads_lpt(&mut jobs, &timings, Some(&ff));
        let order: Vec<&str> = jobs.iter().map(|j| j.rel_path.as_str()).collect();
        assert_eq!(order, vec!["a.py", "b.py", "c.py", "d.py"]);

        let slices = partition_dynamic_modules(jobs, 2, Some(&timings));
        assert_eq!(slices.len(), 2);
        // LPT bin-packing puts b (900) + a (50) = 950 on worker 0 and c (800) + d (100) = 900 on worker 1.
        let s0: Vec<&str> = slices[0].iter().map(|p| p.rel_path.as_str()).collect();
        let s1: Vec<&str> = slices[1].iter().map(|p| p.rel_path.as_str()).collect();
        assert_eq!(s0, vec!["b.py", "a.py"]);
        assert_eq!(s1, vec!["c.py", "d.py"]);
    }

    #[test]
    fn worksteal_aligns_precollected_shards_and_balances_static_modules() {
        let mut items = Vec::new();
        for f in ["dyn_0.py", "dyn_1.py", "static_a.py", "static_b.py"] {
            for t in 0..4 {
                items.push(item(f, &format!("test_{t}"), f, None));
            }
        }
        let mut owners = HashMap::new();
        owners.insert("dyn_0.py".to_string(), 0);
        owners.insert("dyn_1.py".to_string(), 1);
        // Out-of-range owner (worker 5 when num_workers=3) must be safely ignored.
        owners.insert("static_b.py".to_string(), 5);

        let q = WorkStealQueues::new(items, 3, None, None, false, None, Some(&owners));
        let w0 = q.worker_nodeids(0);
        let w1 = q.worker_nodeids(1);
        let w2 = q.worker_nodeids(2);

        // Pre-collected dynamic modules stay on their pre-collecting workers.
        assert!(
            w0.iter()
                .all(|n| n.starts_with("dyn_0.py::") || n.starts_with("static_"))
        );
        assert!(w0.iter().any(|n| n.starts_with("dyn_0.py::")));
        assert!(w1.iter().any(|n| n.starts_with("dyn_1.py::")));
        // Worker 2 (which pre-collected nothing) receives static work immediately!
        assert!(!w2.is_empty());
        assert!(w2.iter().all(|n| n.starts_with("static_")));
        assert_eq!(w0.len() + w1.len() + w2.len(), 16);
    }

    #[test]
    fn worksteal_duration_guided_lpt_steals_half_duration_and_limits_slow_batches() {
        // 1 file with 2 slow tests (500ms) and 6 fast tests (5ms) across 2 workers.
        let mut items = Vec::new();
        let mut timings = TimingsCache::default();
        for i in 0..8 {
            let it = item("mix.py", &format!("test_{i}"), "mix.py", None);
            let ms = if i < 2 { 500.0 } else { 5.0 };
            timings.tests.insert(it.nodeid.clone(), ms);
            items.push(it);
        }

        let mut q = WorkStealQueues::new(items, 2, None, None, false, Some(&timings), None);
        // Both workers get one 500ms test right at the front of their deques!
        let u0 = q.pop_batch_or_steal(0, 32).unwrap();
        let u1 = q.pop_batch_or_steal(1, 32).unwrap();
        assert_eq!(u0.nodeids, vec!["mix.py::test_0"]);
        assert_eq!(u1.nodeids, vec!["mix.py::test_1"]);

        // Test duration-weighted victim selection & half-duration stealing:
        // Worker 0 owns a pre-collected module with [500ms, 500ms, 5ms, 5ms, 5ms, 5ms] (1020ms total);
        // Worker 1 starts empty and steals from the back until >= 510ms -> steals [500ms, 5ms..5ms],
        // leaving [500ms] on worker 0 so both execute a 500ms test in parallel!
        let mut steal_items = Vec::new();
        let mut steal_timings = TimingsCache::default();
        for i in 0..6 {
            let it = item("dyn.py", &format!("test_{i}"), "dyn.py", None);
            let ms = if i < 2 { 500.0 } else { 5.0 };
            steal_timings.tests.insert(it.nodeid.clone(), ms);
            steal_items.push(it);
        }
        let mut owners = HashMap::new();
        owners.insert("dyn.py".to_string(), 0);
        let mut sq = WorkStealQueues::new(
            steal_items,
            2,
            None,
            None,
            false,
            Some(&steal_timings),
            Some(&owners),
        );
        // Worker 1 steals half the remaining duration -> immediately runs the second 500ms test as a 1-item batch!
        let stolen_first = sq.pop_batch_or_steal(1, 32).unwrap();
        assert_eq!(stolen_first.nodeids, vec!["dyn.py::test_1"]);
        // Worker 0 still has its first 500ms test.
        let local_first = sq.pop_batch_or_steal(0, 32).unwrap();
        assert_eq!(local_first.nodeids, vec!["dyn.py::test_0"]);
    }
}
