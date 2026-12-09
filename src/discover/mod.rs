use anyhow::Result;
use globset::GlobSet;
use ignore::WalkBuilder;
use rayon::prelude::*;
use ruff_python_ast::{Decorator, Expr, ModModule, Number, Stmt, UnaryOp};
use ruff_python_parser::parse_module;
use ruff_text_size::Ranged;
use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::fs;
use std::path::{Path, PathBuf};

use crate::cache::{CacheStore, CachedFileEntry, file_stat_key, hash_bytes};
use crate::cli::TargetSpec;
use crate::config::{KytoConfig, absolutize, canonicalize_lossy};
use crate::expr::FilterExpr;

pub const SUPPORTED_PYTEST_HOOKS: &[&str] = &[
    "pytest_addoption",
    "pytest_configure",
    "pytest_unconfigure",
    "pytest_sessionstart",
    "pytest_sessionfinish",
    "pytest_generate_tests",
    "pytest_collection_modifyitems",
    "pytest_deselected",
    "pytest_runtest_makereport",
    "pytest_assertrepr_compare",
];

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct DiscoveredFixture {
    pub name: String,
    pub scope: String,
    pub autouse: bool,
    pub has_params: bool,
    #[serde(default)]
    pub is_async: bool,
    #[serde(default)]
    pub argnames: Vec<String>,
    pub line: usize,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct DiscoveredTest {
    pub file_rel: String,
    pub class_name: Option<String>,
    pub func_name: String,
    /// Base nodeid without parameter suffix, e.g. `tests/test_a.py::TestCls::test_foo`
    pub base_nodeid: String,
    pub line: usize,
    pub is_async: bool,
    pub is_unittest: bool,
    #[serde(default)]
    pub argnames: Vec<String>,
    #[serde(default)]
    pub usefixtures: Vec<String>,
    pub markers: Vec<String>,
    pub has_parametrize: bool,
    pub has_dynamic_parametrize: bool,
    pub has_dynamic_marks: bool,
    /// Statically expanded parameter ID suffixes (e.g., `["1-2", "3-4"]`) when all
    /// `@pytest.mark.parametrize` decorators on this item are statically resolvable literals.
    pub static_param_ids: Option<Vec<String>>,
}

impl DiscoveredTest {
    /// Returns all statically known nodeids for this test (expanded if `static_param_ids` is Some).
    pub fn static_nodeids(&self) -> Vec<String> {
        if let Some(ref ids) = self.static_param_ids {
            if !ids.is_empty() {
                return ids
                    .iter()
                    .map(|id| format!("{}[{}]", self.base_nodeid, id))
                    .collect();
            }
        }
        vec![self.base_nodeid.clone()]
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct FileDiscovery {
    pub file_rel: String,
    pub content_hash: String,
    pub tests: Vec<DiscoveredTest>,
    pub fixtures: Vec<DiscoveredFixture>,
    pub imports: Vec<String>,
    pub has_dynamic_pytestmark: bool,
    pub has_generate_tests_hook: bool,
    #[serde(default)]
    pub has_addoption_hook: bool,
    #[serde(default)]
    pub has_configure_hook: bool,
    #[serde(default)]
    pub has_collection_modifyitems_hook: bool,
    #[serde(default)]
    pub has_session_hooks: bool,
    #[serde(default)]
    pub has_makereport_hook: bool,
    #[serde(default)]
    pub has_assertrepr_hook: bool,
    #[serde(default)]
    pub pytest_plugins: Vec<String>,
    #[serde(default)]
    pub has_dynamic_pytest_plugins: bool,
    #[serde(default)]
    pub unsupported_hooks: Vec<String>,
    #[serde(default)]
    pub module_usefixtures: Vec<String>,
    #[serde(default)]
    pub has_module_level_skip: bool,
    pub parse_error: Option<String>,
}

#[derive(Debug, Clone, Default)]
pub struct DiscoveryFallbackSignals {
    /// `(file_rel, static_plugin_names, has_dynamic_plugins)` from conftest.py files.
    pub conftest_pytest_plugins: Vec<(String, Vec<String>, bool)>,
    /// `(file_rel, static_plugin_names, has_dynamic_plugins)` from selected test modules.
    pub module_pytest_plugins: Vec<(String, Vec<String>, bool)>,
    /// `(file_rel, unsupported_hook_names)` from conftest.py files (and target-dir conftests).
    pub unsupported_hooks: Vec<(String, Vec<String>)>,
    /// All static markers seen on selected tests/modules.
    pub markers: BTreeSet<String>,
    /// All fixture names requested by selected tests (`argnames` + `usefixtures`) and fixtures.
    pub requested_fixtures: BTreeSet<String>,
    /// All fixture names locally defined in selected modules or discovered conftests.
    pub defined_fixtures: BTreeSet<String>,
    /// Top-level imported root module names across selected modules and conftests.
    pub imports: BTreeSet<String>,
    /// True if any selected test or discovered fixture is `async def`.
    pub has_async: bool,
    /// True if any selected module or test has dynamic marks or dynamic `pytestmark`.
    pub has_dynamic_marks: bool,
}

#[derive(Debug, Clone)]
pub struct InitialConftestScan {
    pub conftests: Vec<PathBuf>,
    pub has_addoption: bool,
    pub pytest_plugins: Vec<(String, Vec<String>, bool)>,
    pub unsupported_hooks: Vec<(String, Vec<String>)>,
}

#[derive(Debug, Clone)]
pub struct SelectedModule {
    pub abs_path: PathBuf,
    pub rel_path: String,
    pub content_hash: String,
    pub conftests: Vec<PathBuf>,
    pub items: Vec<DiscoveredTest>,
    /// Optional explicit nodeid filters targeting items inside this module (e.g. `test_foo[1-2]` or `TestA::test_b`).
    pub node_selectors: Vec<String>,
    pub parse_error: Option<String>,
    pub needs_runtime_collection: bool,
}

#[derive(Debug, Clone)]
pub struct DiscoverySummary {
    pub modules: Vec<SelectedModule>,
    pub all_conftests: Vec<PathBuf>,
    pub has_addoption_hook: bool,
    pub has_configure_hook: bool,
    pub has_collection_modifyitems_hook: bool,
    pub has_session_hooks: bool,
    pub has_makereport_hook: bool,
    pub has_assertrepr_hook: bool,
    pub has_scoped_parametrized_fixture: bool,
    pub total_files_scanned: usize,
    pub cache_hits: usize,
    pub static_selected_count: usize,
    pub static_deselected_count: usize,
    pub parse_errors: Vec<(String, String)>,
    pub fallback_signals: DiscoveryFallbackSignals,
}

pub fn discover_tests(
    config: &KytoConfig,
    raw_targets: &[String],
    k_expr: Option<&FilterExpr>,
    m_expr: Option<&FilterExpr>,
    lastfailed_only: Option<&[String]>,
    cache: &mut CacheStore,
) -> Result<DiscoverySummary> {
    let file_globs = config.build_file_globset()?;
    let class_globs = config.build_class_globset()?;
    let func_globs = config.build_function_globset()?;
    let norecurse_globs = config.build_norecurse_globset()?;

    let cwd = std::env::current_dir().unwrap_or_else(|_| PathBuf::from("."));

    // Parse targets or default to config.testpaths / rootdir.
    let target_specs: Vec<TargetSpec> = if raw_targets.is_empty() {
        if config.testpaths.is_empty() {
            vec![TargetSpec {
                path: config.rootdir.clone(),
                node_suffix: None,
            }]
        } else {
            config
                .testpaths
                .iter()
                .map(|tp| TargetSpec {
                    path: config.rootdir.join(tp),
                    node_suffix: None,
                })
                .collect()
        }
    } else {
        raw_targets.iter().map(|s| TargetSpec::parse(s)).collect()
    };

    // Map canonical file path -> list of optional node_suffix selectors (empty means whole file).
    let mut file_selectors: BTreeMap<PathBuf, Vec<Option<String>>> = BTreeMap::new();
    // Track extra `conftest.py` files inside target directories (so custom file collectors like
    // `pytest_collect_file` are still detected even when a directory has 0 `test_*.py` files).
    let mut extra_dir_conftests: BTreeSet<PathBuf> = BTreeSet::new();

    for spec in &target_specs {
        let abs = absolutize(&cwd, &spec.path);
        if !abs.exists() {
            anyhow::bail!("file or directory not found: {}", spec.path.display());
        }
        let canon = canonicalize_lossy(&abs);
        if canon.is_file() {
            file_selectors
                .entry(canon)
                .or_default()
                .push(spec.node_suffix.clone());
        } else if canon.is_dir() {
            let (found_tests, found_conftests) =
                walk_test_files_and_conftests(&canon, &file_globs, &norecurse_globs)?;
            for found in found_tests {
                file_selectors.entry(found).or_default().push(None);
            }
            for cf in found_conftests {
                extra_dir_conftests.insert(cf);
            }
        }
    }

    let candidate_files: Vec<PathBuf> = file_selectors.keys().cloned().collect();
    let total_files_scanned = candidate_files.len();

    // Check stat cache first on main thread, collect misses to parse in parallel via Rayon.
    let mut discoveries: HashMap<PathBuf, FileDiscovery> = HashMap::with_capacity(total_files_scanned);
    let mut to_parse: Vec<(PathBuf, String, Option<(u64, u32, u64)>)> = Vec::new();
    let mut cache_hits = 0usize;

    for abs_path in &candidate_files {
        let rel = make_rel_path(&config.rootdir, abs_path);
        let stat = file_stat_key(abs_path);
        if let Some((ms, mn, sz)) = stat {
            if let Some(hit) = cache.lookup_by_stat(&rel, ms, mn, sz) {
                discoveries.insert(abs_path.clone(), hit.discovery.clone());
                cache_hits += 1;
                continue;
            }
        }
        to_parse.push((abs_path.clone(), rel, stat));
    }

    // Read & parse misses in parallel using Rayon + Ruff parser!
    let parsed_results: Vec<(PathBuf, String, Option<(u64, u32, u64)>, FileDiscovery)> = to_parse
        .into_par_iter()
        .map(|(abs_path, rel, stat)| {
            let bytes = fs::read(&abs_path).unwrap_or_default();
            let hash = hash_bytes(&bytes);
            let source = String::from_utf8_lossy(&bytes);
            let disc = parse_file_discovery(&rel, &hash, &source, &class_globs, &func_globs);
            (abs_path, rel, stat, disc)
        })
        .collect();

    for (abs_path, rel, stat, disc) in parsed_results {
        if let Some((ms, mn, sz)) = stat {
            cache.insert(
                rel.clone(),
                CachedFileEntry {
                    mtime_secs: ms,
                    mtime_nanos: mn,
                    size: sz,
                    content_hash: disc.content_hash.clone(),
                    discovery: disc.clone(),
                },
            );
        }
        discoveries.insert(abs_path, disc);
    }

    let lastfailed_set: Option<BTreeSet<String>> =
        lastfailed_only.map(|lf| lf.iter().cloned().collect());

    // Collect and parse all unique ancestor conftest.py files (plus rootdir/conftest.py)
    // so we know about parametrized fixtures and hooks during static discovery!
    let mut all_conftest_paths: BTreeSet<PathBuf> = BTreeSet::new();
    let root_conftest = config.rootdir.join("conftest.py");
    if root_conftest.is_file() {
        all_conftest_paths.insert(canonicalize_lossy(&root_conftest));
    }
    let mut conftests_by_file: HashMap<PathBuf, Vec<PathBuf>> = HashMap::new();
    for abs_path in &candidate_files {
        let cfs = find_ancestor_conftests(&config.rootdir, abs_path);
        for cf in &cfs {
            all_conftest_paths.insert(cf.clone());
        }
        conftests_by_file.insert(abs_path.clone(), cfs);
    }

    let mut conftest_discoveries: HashMap<PathBuf, FileDiscovery> = HashMap::new();
    for cf_path in &all_conftest_paths {
        let rel = make_rel_path(&config.rootdir, cf_path);
        let stat = file_stat_key(cf_path);
        if let Some((ms, mn, sz)) = stat {
            if let Some(hit) = cache.lookup_by_stat(&rel, ms, mn, sz) {
                conftest_discoveries.insert(cf_path.clone(), hit.discovery.clone());
                continue;
            }
        }
        let bytes = fs::read(cf_path).unwrap_or_default();
        let hash = hash_bytes(&bytes);
        let source = String::from_utf8_lossy(&bytes);
        let disc = parse_file_discovery(&rel, &hash, &source, &class_globs, &func_globs);
        if let Some((ms, mn, sz)) = stat {
            cache.insert(
                rel,
                CachedFileEntry {
                    mtime_secs: ms,
                    mtime_nanos: mn,
                    size: sz,
                    content_hash: disc.content_hash.clone(),
                    discovery: disc.clone(),
                },
            );
        }
        conftest_discoveries.insert(cf_path.clone(), disc);
    }

    // Order all discovered conftests from shallowest (rootdir) to deepest directory.
    let mut ordered_conftests: Vec<PathBuf> = all_conftest_paths.into_iter().collect();
    ordered_conftests.sort_by_key(|p| (p.components().count(), p.clone()));

    let mut any_addoption_hook = false;
    let mut any_configure_hook = false;
    let mut any_collection_modifyitems_hook = false;
    let mut any_session_hooks = false;
    let mut any_makereport_hook = false;
    let mut any_assertrepr_hook = false;
    let mut any_scoped_param_fixture = false;
    let mut fallback_signals = DiscoveryFallbackSignals::default();

    for cf_path in &ordered_conftests {
        if let Some(cfd) = conftest_discoveries.get(cf_path) {
            any_addoption_hook |= cfd.has_addoption_hook;
            any_configure_hook |= cfd.has_configure_hook;
            any_collection_modifyitems_hook |= cfd.has_collection_modifyitems_hook;
            any_session_hooks |= cfd.has_session_hooks;
            any_makereport_hook |= cfd.has_makereport_hook;
            any_assertrepr_hook |= cfd.has_assertrepr_hook;
            if !cfd.pytest_plugins.is_empty() || cfd.has_dynamic_pytest_plugins {
                fallback_signals.conftest_pytest_plugins.push((
                    cfd.file_rel.clone(),
                    cfd.pytest_plugins.clone(),
                    cfd.has_dynamic_pytest_plugins,
                ));
            }
            if !cfd.unsupported_hooks.is_empty() {
                fallback_signals
                    .unsupported_hooks
                    .push((cfd.file_rel.clone(), cfd.unsupported_hooks.clone()));
            }
            for imp in &cfd.imports {
                if let Some(root) = imp.split('.').next() {
                    if !root.is_empty() {
                        fallback_signals.imports.insert(root.to_string());
                    }
                }
            }
            for uf in &cfd.module_usefixtures {
                fallback_signals.requested_fixtures.insert(uf.clone());
            }
            for fx in &cfd.fixtures {
                fallback_signals.defined_fixtures.insert(fx.name.clone());
                if fx.is_async {
                    fallback_signals.has_async = true;
                }
                for a in &fx.argnames {
                    fallback_signals.requested_fixtures.insert(a.clone());
                }
                if fx.has_params && fx.scope != "function" {
                    any_scoped_param_fixture = true;
                }
            }
        }
    }

    // Inspect any additional `conftest.py` inside target directories that had no matching `test_*.py`
    // files (e.g., directories using `pytest_collect_file` for `.yaml`/`.feature` tests or `pytest_plugins`).
    for extra_cf in &extra_dir_conftests {
        if conftest_discoveries.contains_key(extra_cf) {
            continue;
        }
        let rel = make_rel_path(&config.rootdir, extra_cf);
        let stat = file_stat_key(extra_cf);
        let cfd = if let Some((ms, mn, sz)) = stat {
            if let Some(hit) = cache.lookup_by_stat(&rel, ms, mn, sz) {
                hit.discovery.clone()
            } else {
                let bytes = fs::read(extra_cf).unwrap_or_default();
                let hash = hash_bytes(&bytes);
                let source = String::from_utf8_lossy(&bytes);
                let d = parse_file_discovery(&rel, &hash, &source, &class_globs, &func_globs);
                cache.insert(
                    rel,
                    CachedFileEntry {
                        mtime_secs: ms,
                        mtime_nanos: mn,
                        size: sz,
                        content_hash: d.content_hash.clone(),
                        discovery: d.clone(),
                    },
                );
                d
            }
        } else {
            let bytes = fs::read(extra_cf).unwrap_or_default();
            let hash = hash_bytes(&bytes);
            let source = String::from_utf8_lossy(&bytes);
            parse_file_discovery(&rel, &hash, &source, &class_globs, &func_globs)
        };
        if !cfd.pytest_plugins.is_empty() || cfd.has_dynamic_pytest_plugins {
            fallback_signals.conftest_pytest_plugins.push((
                cfd.file_rel.clone(),
                cfd.pytest_plugins.clone(),
                cfd.has_dynamic_pytest_plugins,
            ));
        }
        if !cfd.unsupported_hooks.is_empty() {
            fallback_signals
                .unsupported_hooks
                .push((cfd.file_rel.clone(), cfd.unsupported_hooks.clone()));
        }
    }

    let mut modules = Vec::new();
    let mut parse_errors = Vec::new();
    let mut static_selected_count = 0usize;
    let mut static_deselected_count = 0usize;

    for abs_path in candidate_files {
        let disc = discoveries.remove(&abs_path).unwrap();
        let conftests = conftests_by_file.remove(&abs_path).unwrap_or_default();
        if let Some(ref err) = disc.parse_error {
            parse_errors.push((disc.file_rel.clone(), err.clone()));
            modules.push(SelectedModule {
                abs_path: abs_path.clone(),
                rel_path: disc.file_rel.clone(),
                content_hash: disc.content_hash.clone(),
                conftests,
                items: Vec::new(),
                node_selectors: Vec::new(),
                parse_error: Some(err.clone()),
                needs_runtime_collection: false,
            });
            continue;
        }

        // Gather parametrized fixture names & hooks visible to this module.
        let mut parametrized_fx_names: BTreeSet<String> = BTreeSet::new();
        let mut has_autouse_param_fx = false;
        let mut has_conftest_generate_hook = false;
        let mut has_conftest_modifyitems_hook = any_collection_modifyitems_hook;
        for cf_p in &conftests {
            if let Some(cfd) = conftest_discoveries.get(cf_p) {
                if cfd.has_generate_tests_hook {
                    has_conftest_generate_hook = true;
                }
                if cfd.has_collection_modifyitems_hook {
                    has_conftest_modifyitems_hook = true;
                }
                for fx in &cfd.fixtures {
                    if fx.has_params {
                        parametrized_fx_names.insert(fx.name.clone());
                        if fx.autouse {
                            has_autouse_param_fx = true;
                        }
                    }
                }
            }
        }
        for fx in &disc.fixtures {
            if fx.has_params {
                parametrized_fx_names.insert(fx.name.clone());
                if fx.autouse {
                    has_autouse_param_fx = true;
                }
            }
        }

        let raw_sels = file_selectors.get(&abs_path).cloned().unwrap_or_default();
        let whole_file = raw_sels.iter().any(|s| s.is_none());
        let explicit_sels: Vec<String> = if whole_file {
            Vec::new()
        } else {
            raw_sels.into_iter().flatten().collect()
        };

        let mut selected_items = Vec::new();
        let mut needs_runtime = disc.has_generate_tests_hook
            || disc.has_module_level_skip
            || has_conftest_generate_hook
            || has_autouse_param_fx
            || has_conftest_modifyitems_hook;

        for item in disc.tests {
            let uses_param_fx = !parametrized_fx_names.is_empty()
                && (!item.argnames.is_empty()
                    || item
                        .argnames
                        .iter()
                        .any(|a| parametrized_fx_names.contains(a)));
            let static_ids = item.static_nodeids();
            let expanded_count = static_ids.len();

            // 1. Explicit nodeid selector matching (e.g. `TestCls`, `TestCls::test_a`, `test_a[1-2]`)
            if !explicit_sels.is_empty() {
                let matches_any_sel = explicit_sels.iter().any(|sel| {
                    matches_node_selector(&item, sel)
                });
                if !matches_any_sel {
                    static_deselected_count += expanded_count;
                    continue;
                }
            }

            // 2. --lf filter
            if let Some(ref lf_set) = lastfailed_set {
                let item_matches_lf = lf_set.iter().any(|failed_id| {
                    failed_id == &item.base_nodeid
                        || failed_id.starts_with(&format!("{}[", item.base_nodeid))
                });
                if !item_matches_lf {
                    static_deselected_count += expanded_count;
                    continue;
                }
            }

            // 3. Static -m filter (only drop if we're 100% sure runtime marks can't flip the result!)
            if let Some(me) = m_expr {
                let can_have_runtime_marks = disc.has_dynamic_pytestmark
                    || item.has_dynamic_marks
                    || uses_param_fx
                    || has_conftest_modifyitems_hook;
                if !can_have_runtime_marks && !me.eval_markers(&item.markers) {
                    static_deselected_count += expanded_count;
                    continue;
                }
            }

            // 4. Static -k filter (only drop if no parametrize/param-fixture/modifyitems OR all param IDs are known statically)
            if let Some(ke) = k_expr {
                let markers_lower: Vec<String> =
                    item.markers.iter().map(|m| m.to_ascii_lowercase()).collect();
                if !has_conftest_modifyitems_hook
                    && !item.has_parametrize
                    && !uses_param_fx
                    && !has_autouse_param_fx
                {
                    if !ke.eval_keywords(&item.base_nodeid.to_ascii_lowercase(), &markers_lower) {
                        static_deselected_count += 1;
                        continue;
                    }
                } else if !has_conftest_modifyitems_hook
                    && !item.has_dynamic_parametrize
                    && !uses_param_fx
                    && !has_autouse_param_fx
                {
                    if let Some(ref ids) = item.static_param_ids {
                        let any_matches = ids.iter().any(|pid| {
                            let full = format!("{}[{}]", item.base_nodeid, pid).to_ascii_lowercase();
                            ke.eval_keywords(&full, &markers_lower)
                        });
                        if !any_matches {
                            static_deselected_count += ids.len().max(1);
                            continue;
                        }
                    }
                }
            }

            if item.has_dynamic_parametrize || item.has_dynamic_marks || uses_param_fx {
                needs_runtime = true;
            }

            static_selected_count += expanded_count;
            selected_items.push(item);
        }

        if !selected_items.is_empty() || disc.has_generate_tests_hook {
            if !disc.pytest_plugins.is_empty() || disc.has_dynamic_pytest_plugins {
                fallback_signals.module_pytest_plugins.push((
                    disc.file_rel.clone(),
                    disc.pytest_plugins.clone(),
                    disc.has_dynamic_pytest_plugins,
                ));
            }
            if !disc.unsupported_hooks.is_empty() {
                fallback_signals
                    .unsupported_hooks
                    .push((disc.file_rel.clone(), disc.unsupported_hooks.clone()));
            }
            if disc.has_dynamic_pytestmark {
                fallback_signals.has_dynamic_marks = true;
            }
            for imp in &disc.imports {
                if let Some(root) = imp.split('.').next() {
                    if !root.is_empty() {
                        fallback_signals.imports.insert(root.to_string());
                    }
                }
            }
            for uf in &disc.module_usefixtures {
                fallback_signals.requested_fixtures.insert(uf.clone());
            }
            for fx in &disc.fixtures {
                fallback_signals.defined_fixtures.insert(fx.name.clone());
                if fx.is_async {
                    fallback_signals.has_async = true;
                }
                for a in &fx.argnames {
                    fallback_signals.requested_fixtures.insert(a.clone());
                }
            }
            for item in &selected_items {
                if item.is_async {
                    fallback_signals.has_async = true;
                }
                if item.has_dynamic_marks {
                    fallback_signals.has_dynamic_marks = true;
                }
                for mk in &item.markers {
                    fallback_signals.markers.insert(mk.clone());
                }
                for arg in &item.argnames {
                    fallback_signals.requested_fixtures.insert(arg.clone());
                }
                for uf in &item.usefixtures {
                    fallback_signals.requested_fixtures.insert(uf.clone());
                }
            }
            modules.push(SelectedModule {
                abs_path,
                rel_path: disc.file_rel,
                content_hash: disc.content_hash,
                conftests,
                items: selected_items,
                node_selectors: explicit_sels,
                parse_error: None,
                needs_runtime_collection: needs_runtime,
            });
        }
    }

    Ok(DiscoverySummary {
        modules,
        all_conftests: ordered_conftests,
        has_addoption_hook: any_addoption_hook,
        has_configure_hook: any_configure_hook,
        has_collection_modifyitems_hook: any_collection_modifyitems_hook,
        has_session_hooks: any_session_hooks,
        has_makereport_hook: any_makereport_hook,
        has_assertrepr_hook: any_assertrepr_hook,
        has_scoped_parametrized_fixture: any_scoped_param_fixture,
        total_files_scanned,
        cache_hits,
        static_selected_count,
        static_deselected_count,
        parse_errors,
        fallback_signals,
    })
}

fn matches_node_selector(item: &DiscoveredTest, sel: &str) -> bool {
    // Strip any `[...]` parameter suffix from selector to compare base part first.
    let sel_base = sel.split('[').next().unwrap_or(sel);
    let item_suffix = item
        .base_nodeid
        .split_once("::")
        .map(|(_, r)| r)
        .unwrap_or(&item.func_name);

    if item_suffix == sel_base {
        return true;
    }
    // Selector could be just the class name `TestFoo` matching `TestFoo::test_bar`
    if let Some(ref cls) = item.class_name {
        if cls == sel_base {
            return true;
        }
    }
    false
}

fn walk_test_files_and_conftests(
    dir: &Path,
    file_globs: &GlobSet,
    norecurse_globs: &GlobSet,
) -> Result<(Vec<PathBuf>, Vec<PathBuf>)> {
    let mut found = Vec::new();
    let mut conftests = Vec::new();
    let norecurse = norecurse_globs.clone();

    let walker = WalkBuilder::new(dir)
        .standard_filters(false)
        .hidden(false)
        .filter_entry(move |entry| {
            if entry.depth() == 0 {
                return true;
            }
            let name = entry.file_name().to_string_lossy();
            if entry.file_type().map(|ft| ft.is_dir()).unwrap_or(false) {
                if norecurse.is_match(name.as_ref()) {
                    return false;
                }
            }
            true
        })
        .build();

    for entry in walker {
        let Ok(entry) = entry else { continue };
        if !entry.file_type().map(|ft| ft.is_file()).unwrap_or(false) {
            continue;
        }
        let name = entry.file_name().to_string_lossy();
        if name == "conftest.py" {
            conftests.push(canonicalize_lossy(entry.path()));
        } else if file_globs.is_match(name.as_ref()) {
            found.push(canonicalize_lossy(entry.path()));
        }
    }

    found.sort();
    conftests.sort();
    Ok((found, conftests))
}

pub fn find_ancestor_conftests(rootdir: &Path, file_path: &Path) -> Vec<PathBuf> {
    let mut dirs = Vec::new();
    let mut cur = file_path.parent();
    while let Some(d) = cur {
        dirs.push(d.to_path_buf());
        if d == rootdir {
            break;
        }
        cur = d.parent();
    }
    dirs.reverse();

    let mut conftests = Vec::new();
    for d in dirs {
        let cf = d.join("conftest.py");
        if cf.is_file() {
            conftests.push(canonicalize_lossy(&cf));
        }
    }
    conftests
}

/// Quickly locate initial `conftest.py` files (rootdir, testpaths, candidate targets, and ancestors)
/// and report whether any of them statically define `pytest_addoption`, `pytest_plugins`, or
/// unsupported pytest hooks.
pub fn find_initial_conftests_for_addoption(
    config: &KytoConfig,
    candidate_targets: &[PathBuf],
) -> InitialConftestScan {
    let cwd = std::env::current_dir().unwrap_or_else(|_| PathBuf::from("."));
    let mut paths: BTreeSet<PathBuf> = BTreeSet::new();

    let root_cf = config.rootdir.join("conftest.py");
    if root_cf.is_file() {
        paths.insert(canonicalize_lossy(&root_cf));
    }

    let mut dirs_to_check: Vec<PathBuf> = Vec::new();
    for tp in &config.testpaths {
        dirs_to_check.push(config.rootdir.join(tp));
    }
    for t in candidate_targets {
        let abs = absolutize(&cwd, t);
        if abs.exists() {
            dirs_to_check.push(canonicalize_lossy(&abs));
        }
    }
    if dirs_to_check.is_empty() {
        dirs_to_check.push(config.rootdir.clone());
    }

    for p in dirs_to_check {
        let start_dir = if p.is_file() {
            p.parent().unwrap_or(&config.rootdir).to_path_buf()
        } else {
            p.clone()
        };
        for cf in find_ancestor_conftests(&config.rootdir, &start_dir.join("__placeholder__.py")) {
            paths.insert(cf);
        }
        // Also check 1-level child conftest.py inside rootdir/testpaths if running from root
        if start_dir.is_dir() {
            if let Ok(entries) = fs::read_dir(&start_dir) {
                for ent in entries.flatten() {
                    let ep = ent.path();
                    if ep.is_dir() {
                        let sub_cf = ep.join("conftest.py");
                        if sub_cf.is_file() {
                            paths.insert(canonicalize_lossy(&sub_cf));
                        }
                    }
                }
            }
        }
    }

    let mut ordered: Vec<PathBuf> = paths.into_iter().collect();
    ordered.sort_by_key(|p| (p.components().count(), p.clone()));

    let Ok(cg) = config.build_class_globset() else {
        return InitialConftestScan {
            conftests: ordered,
            has_addoption: false,
            pytest_plugins: Vec::new(),
            unsupported_hooks: Vec::new(),
        };
    };
    let Ok(fg) = config.build_function_globset() else {
        return InitialConftestScan {
            conftests: ordered,
            has_addoption: false,
            pytest_plugins: Vec::new(),
            unsupported_hooks: Vec::new(),
        };
    };

    let mut any_addoption = false;
    let mut pytest_plugins = Vec::new();
    let mut unsupported_hooks = Vec::new();
    for cf in &ordered {
        if let Ok(bytes) = fs::read(cf) {
            let src = String::from_utf8_lossy(&bytes);
            let rel = make_rel_path(&config.rootdir, cf);
            let disc = parse_file_discovery(&rel, "", &src, &cg, &fg);
            if disc.has_addoption_hook {
                any_addoption = true;
            }
            if !disc.pytest_plugins.is_empty() || disc.has_dynamic_pytest_plugins {
                pytest_plugins.push((
                    disc.file_rel.clone(),
                    disc.pytest_plugins,
                    disc.has_dynamic_pytest_plugins,
                ));
            }
            if !disc.unsupported_hooks.is_empty() {
                unsupported_hooks.push((disc.file_rel, disc.unsupported_hooks));
            }
        }
    }

    InitialConftestScan {
        conftests: ordered,
        has_addoption: any_addoption,
        pytest_plugins,
        unsupported_hooks,
    }
}

pub fn make_rel_path(rootdir: &Path, abs: &Path) -> String {
    let rel = abs.strip_prefix(rootdir).unwrap_or(abs);
    rel.to_string_lossy().replace('\\', "/")
}

/// Pure-Rust static AST analysis of a single Python test file using Ruff's parser.
pub fn parse_file_discovery(
    file_rel: &str,
    content_hash: &str,
    source: &str,
    class_globs: &GlobSet,
    func_globs: &GlobSet,
) -> FileDiscovery {
    let parsed = match parse_module(source) {
        Ok(p) => p,
        Err(e) => {
            return FileDiscovery {
                file_rel: file_rel.to_string(),
                content_hash: content_hash.to_string(),
                tests: Vec::new(),
                fixtures: Vec::new(),
                imports: Vec::new(),
                has_dynamic_pytestmark: false,
                has_generate_tests_hook: false,
                has_addoption_hook: false,
                has_configure_hook: false,
                has_collection_modifyitems_hook: false,
                has_session_hooks: false,
                has_makereport_hook: false,
                has_assertrepr_hook: false,
                pytest_plugins: Vec::new(),
                has_dynamic_pytest_plugins: false,
                unsupported_hooks: Vec::new(),
                module_usefixtures: Vec::new(),
                has_module_level_skip: false,
                parse_error: Some(format!("SyntaxError: {e}")),
            };
        }
    };

    let module: ModModule = parsed.into_syntax();
    let line_index = LineIndex::new(source);
    let is_conftest = file_rel == "conftest.py" || file_rel.ends_with("/conftest.py");

    let mut tests = Vec::new();
    let mut fixtures = Vec::new();
    let mut imports = Vec::new();
    let mut module_marks: Vec<String> = Vec::new();
    let mut module_usefixtures: Vec<String> = Vec::new();
    let mut has_dynamic_pytestmark = false;
    let mut has_generate_tests_hook = false;
    let mut has_addoption_hook = false;
    let mut has_configure_hook = false;
    let mut has_collection_modifyitems_hook = false;
    let mut has_session_hooks = false;
    let mut has_makereport_hook = false;
    let mut has_assertrepr_hook = false;
    let mut pytest_plugins: Vec<String> = Vec::new();
    let mut has_dynamic_pytest_plugins = false;
    let mut unsupported_hooks: Vec<String> = Vec::new();
    let mut has_module_level_skip = false;

    // First pass: gather module-level pytestmark, pytest_plugins, imports, fixtures, hooks.
    for stmt in &module.body {
        if !has_module_level_skip && stmt_has_module_level_skip(stmt) {
            has_module_level_skip = true;
        }
        match stmt {
            Stmt::Import(imp) => {
                for alias in &imp.names {
                    imports.push(alias.name.to_string());
                }
            }
            Stmt::ImportFrom(imp) => {
                if let Some(ref m) = imp.module {
                    imports.push(m.to_string());
                }
            }
            Stmt::Assign(assign) => {
                for target in &assign.targets {
                    if let Expr::Name(n) = target {
                        if n.id.as_str() == "pytestmark" {
                            let (ms, ufs, dynamic) = extract_pytestmark_expr(&assign.value);
                            module_marks.extend(ms);
                            module_usefixtures.extend(ufs);
                            if dynamic {
                                has_dynamic_pytestmark = true;
                            }
                        } else if n.id.as_str() == "pytest_plugins" {
                            let (ps, dyn_p) = extract_pytest_plugins_expr(&assign.value);
                            pytest_plugins.extend(ps);
                            if dyn_p {
                                has_dynamic_pytest_plugins = true;
                            }
                        }
                    }
                }
            }
            Stmt::AnnAssign(ann) => {
                if let Expr::Name(n) = ann.target.as_ref() {
                    if let Some(ref value) = ann.value {
                        if n.id.as_str() == "pytestmark" {
                            let (ms, ufs, dynamic) = extract_pytestmark_expr(value);
                            module_marks.extend(ms);
                            module_usefixtures.extend(ufs);
                            if dynamic {
                                has_dynamic_pytestmark = true;
                            }
                        } else if n.id.as_str() == "pytest_plugins" {
                            let (ps, dyn_p) = extract_pytest_plugins_expr(value);
                            pytest_plugins.extend(ps);
                            if dyn_p {
                                has_dynamic_pytest_plugins = true;
                            }
                        }
                    }
                }
            }
            Stmt::AugAssign(aug) => {
                if let Expr::Name(n) = aug.target.as_ref() {
                    if n.id.as_str() == "pytest_plugins" {
                        let (ps, dyn_p) = extract_pytest_plugins_expr(&aug.value);
                        pytest_plugins.extend(ps);
                        if dyn_p {
                            has_dynamic_pytest_plugins = true;
                        }
                    }
                }
            }
            Stmt::FunctionDef(f) => {
                let is_fx = is_fixture_decorator_list(&f.decorator_list);
                if let Some(fx) = extract_fixture_def(f, &line_index) {
                    fixtures.push(fx);
                }
                if !is_fx {
                    let hook_name = extract_hook_name(f, is_conftest);
                    if let Some(ref hname) = hook_name {
                        match hname.as_str() {
                            "pytest_generate_tests" => has_generate_tests_hook = true,
                            "pytest_addoption" => has_addoption_hook = true,
                            "pytest_configure" | "pytest_unconfigure" => has_configure_hook = true,
                            "pytest_collection_modifyitems" => {
                                has_collection_modifyitems_hook = true
                            }
                            "pytest_sessionstart" | "pytest_sessionfinish" => {
                                has_session_hooks = true
                            }
                            "pytest_runtest_makereport" => has_makereport_hook = true,
                            "pytest_assertrepr_compare" => has_assertrepr_hook = true,
                            "pytest_deselected" => {}
                            _ => {
                                if !unsupported_hooks.contains(hname) {
                                    unsupported_hooks.push(hname.clone());
                                }
                            }
                        }
                    }
                    if has_hookspec_decorator(&f.decorator_list) {
                        let spec_label = format!("@hookspec {}", f.name.as_str());
                        if !unsupported_hooks.contains(&spec_label) {
                            unsupported_hooks.push(spec_label);
                        }
                    }
                }
            }
            _ => {}
        }
    }

    dedup_preserve_order(&mut pytest_plugins);
    dedup_preserve_order(&mut module_usefixtures);

    // Second pass: collect test functions and test classes.
    for stmt in &module.body {
        match stmt {
            Stmt::FunctionDef(f) => {
                if is_fixture_decorator_list(&f.decorator_list) {
                    continue;
                }
                let fname = f.name.as_str();
                if func_globs.is_match(fname) {
                    let dec_info = inspect_decorators(&f.decorator_list);
                    let mut markers = module_marks.clone();
                    markers.extend(dec_info.markers);
                    dedup_preserve_order(&mut markers);

                    let mut usefixtures = module_usefixtures.clone();
                    usefixtures.extend(dec_info.usefixtures);
                    dedup_preserve_order(&mut usefixtures);

                    let static_param_ids = if dec_info.has_parametrize && !dec_info.has_dynamic_parametrize {
                        Some(combine_param_id_layers(&dec_info.param_id_layers))
                    } else {
                        None
                    };

                    tests.push(DiscoveredTest {
                        file_rel: file_rel.to_string(),
                        class_name: None,
                        func_name: fname.to_string(),
                        base_nodeid: format!("{file_rel}::{fname}"),
                        line: line_index.line_number(f.range().start().to_usize()),
                        is_async: f.is_async,
                        is_unittest: false,
                        argnames: extract_func_param_names(&f.parameters, false),
                        usefixtures,
                        markers,
                        has_parametrize: dec_info.has_parametrize,
                        has_dynamic_parametrize: dec_info.has_dynamic_parametrize,
                        has_dynamic_marks: dec_info.has_dynamic_marks,
                        static_param_ids,
                    });
                }
            }
            Stmt::ClassDef(cls) => {
                let cname = cls.name.as_str();
                let is_unittest_cls = inherits_from_testcase(cls);
                let name_matches = class_globs.is_match(cname);

                if !name_matches && !is_unittest_cls {
                    continue;
                }
                if class_has_test_false(cls) {
                    continue;
                }
                if !is_unittest_cls && class_defines_init(cls) {
                    // pytest skips plain Test* classes with __init__
                    continue;
                }

                let cls_dec = inspect_decorators(&cls.decorator_list);

                for member in &cls.body {
                    if let Stmt::FunctionDef(m) = member {
                        if is_fixture_decorator_list(&m.decorator_list) {
                            continue;
                        }
                        let mname = m.name.as_str();
                        if !func_globs.is_match(mname) {
                            continue;
                        }
                        let m_dec = inspect_decorators(&m.decorator_list);
                        let mut markers = module_marks.clone();
                        markers.extend(cls_dec.markers.iter().cloned());
                        markers.extend(m_dec.markers);
                        dedup_preserve_order(&mut markers);

                        let mut usefixtures = module_usefixtures.clone();
                        usefixtures.extend(cls_dec.usefixtures.iter().cloned());
                        usefixtures.extend(m_dec.usefixtures);
                        dedup_preserve_order(&mut usefixtures);

                        let has_parametrize = cls_dec.has_parametrize || m_dec.has_parametrize;
                        let has_dynamic_parametrize =
                            cls_dec.has_dynamic_parametrize || m_dec.has_dynamic_parametrize;
                        let has_dynamic_marks =
                            cls_dec.has_dynamic_marks || m_dec.has_dynamic_marks;

                        let mut layers = cls_dec.param_id_layers.clone();
                        layers.extend(m_dec.param_id_layers);
                        let static_param_ids = if has_parametrize && !has_dynamic_parametrize {
                            Some(combine_param_id_layers(&layers))
                        } else {
                            None
                        };

                        tests.push(DiscoveredTest {
                            file_rel: file_rel.to_string(),
                            class_name: Some(cname.to_string()),
                            func_name: mname.to_string(),
                            base_nodeid: format!("{file_rel}::{cname}::{mname}"),
                            line: line_index.line_number(m.range().start().to_usize()),
                            is_async: m.is_async,
                            is_unittest: is_unittest_cls,
                            argnames: extract_func_param_names(&m.parameters, true),
                            usefixtures,
                            markers,
                            has_parametrize,
                            has_dynamic_parametrize,
                            has_dynamic_marks,
                            static_param_ids,
                        });
                    }
                }
            }
            _ => {}
        }
    }

    FileDiscovery {
        file_rel: file_rel.to_string(),
        content_hash: content_hash.to_string(),
        tests,
        fixtures,
        imports,
        has_dynamic_pytestmark,
        has_generate_tests_hook,
        has_addoption_hook,
        has_configure_hook,
        has_collection_modifyitems_hook,
        has_session_hooks,
        has_makereport_hook,
        has_assertrepr_hook,
        pytest_plugins,
        has_dynamic_pytest_plugins,
        unsupported_hooks,
        module_usefixtures,
        has_module_level_skip,
        parse_error: None,
    }
}

/// Detect top-level calls/raises that can skip a module at import time
/// (`pytest.importorskip(...)`, `pytest.skip(...)`, `raise unittest.SkipTest(...)`),
/// without descending into `def` or `class` bodies.
fn stmt_has_module_level_skip(stmt: &Stmt) -> bool {
    match stmt {
        Stmt::FunctionDef(_) | Stmt::ClassDef(_) => false,
        Stmt::Expr(e) => expr_has_module_level_skip(&e.value),
        Stmt::Assign(a) => expr_has_module_level_skip(&a.value),
        Stmt::AnnAssign(a) => a
            .value
            .as_deref()
            .is_some_and(expr_has_module_level_skip),
        Stmt::AugAssign(a) => expr_has_module_level_skip(&a.value),
        Stmt::Raise(r) => r.exc.as_deref().is_some_and(expr_is_skiptest_raise),
        Stmt::If(s) => {
            expr_has_module_level_skip(&s.test)
                || s.body.iter().any(stmt_has_module_level_skip)
                || s.elif_else_clauses.iter().any(|c| {
                    c.test.as_ref().is_some_and(expr_has_module_level_skip)
                        || c.body.iter().any(stmt_has_module_level_skip)
                })
        }
        Stmt::Try(s) => {
            s.body.iter().any(stmt_has_module_level_skip)
                || s.handlers.iter().any(|h| match h {
                    ruff_python_ast::ExceptHandler::ExceptHandler(eh) => {
                        eh.body.iter().any(stmt_has_module_level_skip)
                    }
                })
                || s.orelse.iter().any(stmt_has_module_level_skip)
                || s.finalbody.iter().any(stmt_has_module_level_skip)
        }
        Stmt::With(s) => {
            s.items
                .iter()
                .any(|i| expr_has_module_level_skip(&i.context_expr))
                || s.body.iter().any(stmt_has_module_level_skip)
        }
        Stmt::For(s) => {
            s.body.iter().any(stmt_has_module_level_skip)
                || s.orelse.iter().any(stmt_has_module_level_skip)
        }
        Stmt::While(s) => {
            s.body.iter().any(stmt_has_module_level_skip)
                || s.orelse.iter().any(stmt_has_module_level_skip)
        }
        Stmt::Match(s) => s
            .cases
            .iter()
            .any(|c| c.body.iter().any(stmt_has_module_level_skip)),
        _ => false,
    }
}

fn expr_has_module_level_skip(expr: &Expr) -> bool {
    match expr {
        Expr::Call(call) => {
            let is_skip_call = match call.func.as_ref() {
                Expr::Attribute(attr) => {
                    let method = attr.attr.as_str();
                    if method == "importorskip" {
                        true
                    } else if method == "skip" {
                        // Match `pytest.skip(...)` / `_pytest.outcomes.skip(...)`
                        matches!(attr.value.as_ref(), Expr::Name(n) if n.id.as_str() == "pytest")
                            || matches!(attr.value.as_ref(), Expr::Attribute(a) if a.attr.as_str() == "outcomes")
                    } else {
                        false
                    }
                }
                Expr::Name(n) => matches!(n.id.as_str(), "importorskip" | "skip"),
                _ => false,
            };
            is_skip_call
                || expr_has_module_level_skip(&call.func)
                || call
                    .arguments
                    .args
                    .iter()
                    .any(expr_has_module_level_skip)
                || call
                    .arguments
                    .keywords
                    .iter()
                    .any(|kw| expr_has_module_level_skip(&kw.value))
        }
        Expr::Named(n) => expr_has_module_level_skip(&n.value),
        Expr::If(i) => {
            expr_has_module_level_skip(&i.test)
                || expr_has_module_level_skip(&i.body)
                || expr_has_module_level_skip(&i.orelse)
        }
        Expr::BoolOp(b) => b.values.iter().any(expr_has_module_level_skip),
        _ => false,
    }
}

fn expr_is_skiptest_raise(expr: &Expr) -> bool {
    let target = match expr {
        Expr::Call(c) => c.func.as_ref(),
        other => other,
    };
    match target {
        Expr::Name(n) => matches!(n.id.as_str(), "SkipTest" | "Skipped"),
        Expr::Attribute(a) => matches!(a.attr.as_str(), "SkipTest" | "Skipped"),
        _ => false,
    }
}

struct DecoratorInfo {
    markers: Vec<String>,
    usefixtures: Vec<String>,
    has_parametrize: bool,
    has_dynamic_parametrize: bool,
    has_dynamic_marks: bool,
    param_id_layers: Vec<Vec<String>>,
}

fn inspect_decorators(decorators: &[Decorator]) -> DecoratorInfo {
    let mut info = DecoratorInfo {
        markers: Vec::new(),
        usefixtures: Vec::new(),
        has_parametrize: false,
        has_dynamic_parametrize: false,
        has_dynamic_marks: false,
        param_id_layers: Vec::new(),
    };

    // Decorators in Python apply bottom-up; pytest's stacked parametrize
    // matches decorator application order (bottom decorator = outer loop).
    for dec in decorators.iter().rev() {
        if let Some((mark_name, call_opt)) = parse_mark_expr(&dec.expression) {
            if !info.markers.contains(&mark_name) {
                info.markers.push(mark_name.clone());
            }
            if mark_name == "usefixtures" {
                if let Some(call) = call_opt {
                    for arg in &call.arguments.args {
                        if let Expr::StringLiteral(s) = arg {
                            let v = s.value.to_str().to_string();
                            if !v.is_empty() && !info.usefixtures.contains(&v) {
                                info.usefixtures.push(v);
                            }
                        }
                    }
                }
            }
            if mark_name == "parametrize" {
                info.has_parametrize = true;
                if let Some(call) = call_opt {
                    match extract_static_parametrize_ids(call) {
                        Some((ids, has_marks)) => {
                            info.param_id_layers.push(ids);
                            if has_marks {
                                info.has_dynamic_marks = true;
                            }
                        }
                        None => {
                            info.has_dynamic_parametrize = true;
                            info.has_dynamic_marks = true;
                        }
                    }
                } else {
                    info.has_dynamic_parametrize = true;
                }
            }
        }
    }

    info
}

/// Extracts `(mark_name, Option<&ExprCall>)` from expressions like:
/// - `pytest.mark.slow`
/// - `pytest.mark.skip(reason="...")`
/// - `mark.parametrize(...)`
/// - `unittest.skip(...)` / `unittest.skipIf(...)`
fn parse_mark_expr<'a>(expr: &'a Expr) -> Option<(String, Option<&'a ruff_python_ast::ExprCall>)> {
    match expr {
        Expr::Call(call) => {
            let name = parse_mark_target(&call.func)?;
            Some((name, Some(call)))
        }
        other => {
            let name = parse_mark_target(other)?;
            Some((name, None))
        }
    }
}

fn parse_mark_target(expr: &Expr) -> Option<String> {
    match expr {
        Expr::Attribute(attr) => {
            let attr_name = attr.attr.as_str();
            match attr.value.as_ref() {
                // pytest.mark.<name>
                Expr::Attribute(inner) if inner.attr.as_str() == "mark" => {
                    Some(attr_name.to_string())
                }
                // mark.<name>
                Expr::Name(n) if n.id.as_str() == "mark" => Some(attr_name.to_string()),
                // unittest.skip / skipIf / skipUnless / expectedFailure
                Expr::Name(n)
                    if n.id.as_str() == "unittest"
                        && matches!(
                            attr_name,
                            "skip" | "skipIf" | "skipUnless" | "expectedFailure"
                        ) =>
                {
                    Some(attr_name.to_string())
                }
                _ => None,
            }
        }
        _ => None,
    }
}

fn extract_usefixtures_from_call(call: &ruff_python_ast::ExprCall, out: &mut Vec<String>) {
    for arg in &call.arguments.args {
        if let Expr::StringLiteral(s) = arg {
            let v = s.value.to_str().to_string();
            if !v.is_empty() && !out.contains(&v) {
                out.push(v);
            }
        }
    }
}

fn extract_pytestmark_expr(expr: &Expr) -> (Vec<String>, Vec<String>, bool) {
    match expr {
        Expr::List(l) => {
            let mut out = Vec::new();
            let mut ufs = Vec::new();
            let mut dyn_flag = false;
            for el in &l.elts {
                if let Some((m, call_opt)) = parse_mark_expr(el) {
                    if m == "usefixtures" {
                        if let Some(call) = call_opt {
                            extract_usefixtures_from_call(call, &mut ufs);
                        }
                    }
                    out.push(m);
                } else {
                    dyn_flag = true;
                }
            }
            (out, ufs, dyn_flag)
        }
        Expr::Tuple(t) => {
            let mut out = Vec::new();
            let mut ufs = Vec::new();
            let mut dyn_flag = false;
            for el in &t.elts {
                if let Some((m, call_opt)) = parse_mark_expr(el) {
                    if m == "usefixtures" {
                        if let Some(call) = call_opt {
                            extract_usefixtures_from_call(call, &mut ufs);
                        }
                    }
                    out.push(m);
                } else {
                    dyn_flag = true;
                }
            }
            (out, ufs, dyn_flag)
        }
        other => {
            if let Some((m, call_opt)) = parse_mark_expr(other) {
                let mut ufs = Vec::new();
                if m == "usefixtures" {
                    if let Some(call) = call_opt {
                        extract_usefixtures_from_call(call, &mut ufs);
                    }
                }
                (vec![m], ufs, false)
            } else {
                (Vec::new(), Vec::new(), true)
            }
        }
    }
}

/// Extract statically known plugin module names from `pytest_plugins = ...`.
/// Returns `(static_plugins, is_dynamic)`. Empty lists/tuples/strings return `(vec![], false)`.
fn extract_pytest_plugins_expr(expr: &Expr) -> (Vec<String>, bool) {
    match expr {
        Expr::StringLiteral(s) => {
            let text = s.value.to_str().trim();
            if text.is_empty() {
                (Vec::new(), false)
            } else {
                (vec![text.to_string()], false)
            }
        }
        Expr::List(l) => {
            let mut out = Vec::new();
            let mut is_dyn = false;
            for el in &l.elts {
                if let Expr::StringLiteral(s) = el {
                    let text = s.value.to_str().trim();
                    if !text.is_empty() {
                        out.push(text.to_string());
                    }
                } else {
                    is_dyn = true;
                }
            }
            (out, is_dyn)
        }
        Expr::Tuple(t) => {
            let mut out = Vec::new();
            let mut is_dyn = false;
            for el in &t.elts {
                if let Expr::StringLiteral(s) = el {
                    let text = s.value.to_str().trim();
                    if !text.is_empty() {
                        out.push(text.to_string());
                    }
                } else {
                    is_dyn = true;
                }
            }
            (out, is_dyn)
        }
        Expr::NoneLiteral(_) => (Vec::new(), false),
        _ => (Vec::new(), true),
    }
}

/// Returns the pytest hook name implemented by `f`, if any.
/// Inspects `@pytest.hookimpl(specname=...)` / `@hookimpl(...)` decorators anywhere,
/// and bare `def pytest_*` functions in `conftest.py` (or `pytest_generate_tests` anywhere).
fn extract_hook_name(f: &ruff_python_ast::StmtFunctionDef, is_conftest: bool) -> Option<String> {
    let fname = f.name.as_str();
    for dec in &f.decorator_list {
        let (target, call_opt) = match &dec.expression {
            Expr::Call(c) => (c.func.as_ref(), Some(c)),
            other => (other, None),
        };
        let is_hookimpl = match target {
            Expr::Attribute(a) => a.attr.as_str() == "hookimpl",
            Expr::Name(n) => n.id.as_str() == "hookimpl",
            _ => false,
        };
        if is_hookimpl {
            if let Some(call) = call_opt {
                if let Some(kw) = call
                    .arguments
                    .keywords
                    .iter()
                    .find(|k| k.arg.as_deref() == Some("specname"))
                {
                    if let Expr::StringLiteral(s) = &kw.value {
                        let sn = s.value.to_str().trim();
                        if !sn.is_empty() {
                            return Some(sn.to_string());
                        }
                    }
                }
            }
            return Some(fname.to_string());
        }
    }

    if is_conftest && fname.starts_with("pytest_") {
        return Some(fname.to_string());
    }
    if fname == "pytest_generate_tests" {
        return Some(fname.to_string());
    }
    None
}

fn has_hookspec_decorator(decorators: &[Decorator]) -> bool {
    decorators.iter().any(|dec| {
        let target = match &dec.expression {
            Expr::Call(c) => c.func.as_ref(),
            other => other,
        };
        match target {
            Expr::Attribute(a) => a.attr.as_str() == "hookspec",
            Expr::Name(n) => n.id.as_str() == "hookspec",
            _ => false,
        }
    })
}

/// Attempts to statically extract parameter IDs from `@pytest.mark.parametrize(argnames, argvalues, ids=...)`.
/// Returns `Some((ids, has_per_param_marks))` if completely static, or `None` if dynamic.
fn extract_static_parametrize_ids(
    call: &ruff_python_ast::ExprCall,
) -> Option<(Vec<String>, bool)> {
    let args = &call.arguments.args;
    let kwargs = &call.arguments.keywords;

    let argnames_expr = args
        .first()
        .or_else(|| kwargs.iter().find(|k| k.arg.as_deref() == Some("argnames")).map(|k| &k.value))?;
    let argvalues_expr = args
        .get(1)
        .or_else(|| kwargs.iter().find(|k| k.arg.as_deref() == Some("argvalues")).map(|k| &k.value))?;

    let argnames = extract_argnames(argnames_expr)?;
    let elements = match argvalues_expr {
        Expr::List(l) => &l.elts,
        Expr::Tuple(t) => &t.elts,
        _ => return None,
    };

    // Check optional `ids=` keyword
    let explicit_ids: Option<Vec<String>> = if let Some(ids_kw) =
        kwargs.iter().find(|k| k.arg.as_deref() == Some("ids"))
    {
        match &ids_kw.value {
            Expr::NoneLiteral(_) => None,
            Expr::List(l) => {
                let mut out = Vec::with_capacity(l.elts.len());
                for el in &l.elts {
                    out.push(expr_to_literal_id(el)?);
                }
                Some(out)
            }
            Expr::Tuple(t) => {
                let mut out = Vec::with_capacity(t.elts.len());
                for el in &t.elts {
                    out.push(expr_to_literal_id(el)?);
                }
                Some(out)
            }
            // Callable ids=... -> dynamic!
            _ => return None,
        }
    } else {
        None
    };

    let mut out_ids = Vec::with_capacity(elements.len());
    let mut has_param_marks = false;

    for (idx, el) in elements.iter().enumerate() {
        // Check if element is `pytest.param(*values, id=..., marks=...)`
        if let Expr::Call(pcall) = el {
            if is_pytest_param_call(pcall) {
                if pcall
                    .arguments
                    .keywords
                    .iter()
                    .any(|k| k.arg.as_deref() == Some("marks"))
                {
                    has_param_marks = true;
                }
                if let Some(id_kw) = pcall
                    .arguments
                    .keywords
                    .iter()
                    .find(|k| k.arg.as_deref() == Some("id"))
                {
                    if let Some(id_str) = expr_to_literal_id(&id_kw.value) {
                        out_ids.push(id_str);
                        continue;
                    }
                    return None;
                }
                // Build ID from param args
                let parts: Option<Vec<String>> = pcall
                    .arguments
                    .args
                    .iter()
                    .enumerate()
                    .map(|(ai, a)| {
                        let fallback_name = argnames.get(ai).map(|s| s.as_str()).unwrap_or("val");
                        expr_to_pytest_id(a, fallback_name, idx)
                    })
                    .collect();
                out_ids.push(parts?.join("-"));
                continue;
            }
        }

        if let Some(ref eids) = explicit_ids {
            if let Some(id) = eids.get(idx) {
                out_ids.push(id.clone());
                continue;
            }
        }

        if argnames.len() > 1 {
            let tuple_elts = match el {
                Expr::Tuple(t) => &t.elts,
                Expr::List(l) => &l.elts,
                _ => return None,
            };
            let parts: Option<Vec<String>> = tuple_elts
                .iter()
                .enumerate()
                .map(|(ai, a)| {
                    let fallback_name = argnames.get(ai).map(|s| s.as_str()).unwrap_or("val");
                    expr_to_pytest_id(a, fallback_name, idx)
                })
                .collect();
            out_ids.push(parts?.join("-"));
        } else {
            let fallback_name = argnames.first().map(|s| s.as_str()).unwrap_or("val");
            out_ids.push(expr_to_pytest_id(el, fallback_name, idx)?);
        }
    }

    Some((out_ids, has_param_marks))
}

fn is_pytest_param_call(call: &ruff_python_ast::ExprCall) -> bool {
    match call.func.as_ref() {
        Expr::Attribute(a) => a.attr.as_str() == "param",
        Expr::Name(n) => n.id.as_str() == "param",
        _ => false,
    }
}

fn extract_argnames(expr: &Expr) -> Option<Vec<String>> {
    match expr {
        Expr::StringLiteral(s) => {
            let text = s.value.to_str();
            let names: Vec<String> = text
                .split(',')
                .map(|x| x.trim().to_string())
                .filter(|x| !x.is_empty())
                .collect();
            Some(names)
        }
        Expr::List(l) => l
            .elts
            .iter()
            .map(|e| match e {
                Expr::StringLiteral(s) => Some(s.value.to_str().to_string()),
                _ => None,
            })
            .collect(),
        Expr::Tuple(t) => t
            .elts
            .iter()
            .map(|e| match e {
                Expr::StringLiteral(s) => Some(s.value.to_str().to_string()),
                _ => None,
            })
            .collect(),
        _ => None,
    }
}

fn expr_to_literal_id(expr: &Expr) -> Option<String> {
    match expr {
        Expr::StringLiteral(s) => Some(s.value.to_str().to_string()),
        Expr::NumberLiteral(n) => match &n.value {
            Number::Int(i) => Some(i.to_string()),
            Number::Float(f) => Some(format!("{f}")),
            Number::Complex { .. } => None,
        },
        Expr::BooleanLiteral(b) => Some(if b.value { "True".into() } else { "False".into() }),
        Expr::NoneLiteral(_) => Some("None".into()),
        Expr::UnaryOp(u) if matches!(u.op, UnaryOp::USub) => {
            let inner = expr_to_literal_id(&u.operand)?;
            Some(format!("-{inner}"))
        }
        _ => None,
    }
}

fn expr_to_pytest_id(expr: &Expr, argname: &str, idx: usize) -> Option<String> {
    if let Some(lit) = expr_to_literal_id(expr) {
        return Some(lit);
    }
    // For compound literals (lists, dicts, sets, tuples), pytest formats as `<argname><idx>`.
    match expr {
        Expr::List(_) | Expr::Dict(_) | Expr::Set(_) | Expr::Tuple(_) => {
            Some(format!("{argname}{idx}"))
        }
        _ => None,
    }
}

fn extract_func_param_names(params: &ruff_python_ast::Parameters, is_method: bool) -> Vec<String> {
    let mut out = Vec::new();
    let mut first = true;
    for p in params.posonlyargs.iter().chain(params.args.iter()).chain(params.kwonlyargs.iter()) {
        let name = p.parameter.name.as_str();
        if is_method && first && (name == "self" || name == "cls") {
            first = false;
            continue;
        }
        first = false;
        out.push(name.to_string());
    }
    out
}

fn combine_param_id_layers(layers: &[Vec<String>]) -> Vec<String> {
    if layers.is_empty() {
        return Vec::new();
    }
    let mut acc = layers[0].clone();
    for layer in &layers[1..] {
        let mut next = Vec::with_capacity(acc.len() * layer.len());
        for a in &acc {
            for b in layer {
                next.push(format!("{a}-{b}"));
            }
        }
        acc = next;
    }
    acc
}

fn is_fixture_decorator_list(decorators: &[Decorator]) -> bool {
    decorators.iter().any(is_fixture_decorator)
}

fn is_fixture_decorator(dec: &Decorator) -> bool {
    let target = match &dec.expression {
        Expr::Call(c) => c.func.as_ref(),
        other => other,
    };
    match target {
        Expr::Attribute(a) => a.attr.as_str() == "fixture",
        Expr::Name(n) => n.id.as_str() == "fixture",
        _ => false,
    }
}

fn extract_fixture_def(
    f: &ruff_python_ast::StmtFunctionDef,
    line_index: &LineIndex,
) -> Option<DiscoveredFixture> {
    let dec = f.decorator_list.iter().find(|d| is_fixture_decorator(d))?;
    let mut scope = "function".to_string();
    let mut autouse = false;
    let mut has_params = false;
    let mut name = f.name.to_string();

    if let Expr::Call(call) = &dec.expression {
        if let Some(first_arg) = call.arguments.args.first() {
            if let Expr::StringLiteral(s) = first_arg {
                scope = s.value.to_str().to_string();
            } else {
                scope = "dynamic".to_string();
            }
        }
        for kw in &call.arguments.keywords {
            match kw.arg.as_deref() {
                Some("scope") => {
                    if let Expr::StringLiteral(s) = &kw.value {
                        scope = s.value.to_str().to_string();
                    } else {
                        scope = "dynamic".to_string();
                    }
                }
                Some("autouse") => {
                    if let Expr::BooleanLiteral(b) = &kw.value {
                        autouse = b.value;
                    }
                }
                Some("params") => {
                    if !matches!(kw.value, Expr::NoneLiteral(_)) {
                        has_params = true;
                    }
                }
                Some("name") => {
                    if let Expr::StringLiteral(s) = &kw.value {
                        name = s.value.to_str().to_string();
                    }
                }
                _ => {}
            }
        }
    }

    Some(DiscoveredFixture {
        name,
        scope,
        autouse,
        has_params,
        is_async: f.is_async,
        argnames: extract_func_param_names(&f.parameters, false),
        line: line_index.line_number(f.range().start().to_usize()),
    })
}

fn inherits_from_testcase(cls: &ruff_python_ast::StmtClassDef) -> bool {
    let Some(ref args) = cls.arguments else {
        return false;
    };
    for base in &args.args {
        match base {
            Expr::Name(n) if n.id.as_str().ends_with("TestCase") => return true,
            Expr::Attribute(a) if a.attr.as_str().ends_with("TestCase") => return true,
            _ => {}
        }
    }
    false
}

fn class_defines_init(cls: &ruff_python_ast::StmtClassDef) -> bool {
    cls.body
        .iter()
        .any(|s| matches!(s, Stmt::FunctionDef(f) if f.name.as_str() == "__init__"))
}

fn class_has_test_false(cls: &ruff_python_ast::StmtClassDef) -> bool {
    for stmt in &cls.body {
        if let Stmt::Assign(a) = stmt {
            let is_test_attr = a
                .targets
                .iter()
                .any(|t| matches!(t, Expr::Name(n) if n.id.as_str() == "__test__"));
            if is_test_attr && matches!(a.value.as_ref(), Expr::BooleanLiteral(b) if !b.value) {
                return true;
            }
        }
    }
    false
}

fn dedup_preserve_order(items: &mut Vec<String>) {
    let mut seen = BTreeSet::new();
    items.retain(|x| seen.insert(x.clone()));
}

struct LineIndex {
    line_starts: Vec<usize>,
}

impl LineIndex {
    fn new(source: &str) -> Self {
        let mut line_starts = vec![0];
        for (i, b) in source.bytes().enumerate() {
            if b == b'\n' {
                line_starts.push(i + 1);
            }
        }
        Self { line_starts }
    }

    fn line_number(&self, offset: usize) -> usize {
        match self.line_starts.binary_search(&offset) {
            Ok(idx) => idx + 1,
            Err(idx) => idx,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_functions_classes_markers_and_parametrize() {
        let cfg = KytoConfig::default();
        let cg = cfg.build_class_globset().unwrap();
        let fg = cfg.build_function_globset().unwrap();

        let src = r#"
import pytest
import unittest

pytestmark = pytest.mark.unit

@pytest.fixture(scope="module")
def db():
    return "conn"

@pytest.mark.slow
def test_basic():
    assert 1 == 1

@pytest.mark.parametrize("a,b", [(1, 2), pytest.param(3, 4, id="three_four")])
def test_add(a, b):
    assert a + b > 0

class TestMath:
    def test_mul(self):
        assert 2 * 3 == 6

class TestWithInit:
    def __init__(self):
        pass
    def test_skipped(self):
        pass

class MyUnit(unittest.TestCase):
    def test_legacy(self):
        self.assertEqual(1, 1)
"#;

        let disc = parse_file_discovery("tests/test_sample.py", "abc", src, &cg, &fg);
        assert!(disc.parse_error.is_none());
        assert_eq!(disc.fixtures.len(), 1);
        assert_eq!(disc.fixtures[0].name, "db");
        assert_eq!(disc.fixtures[0].scope, "module");

        assert_eq!(disc.tests.len(), 4);
        assert_eq!(disc.tests[0].base_nodeid, "tests/test_sample.py::test_basic");
        assert!(disc.tests[0].markers.contains(&"unit".to_string()));
        assert!(disc.tests[0].markers.contains(&"slow".to_string()));

        assert_eq!(disc.tests[1].base_nodeid, "tests/test_sample.py::test_add");
        assert!(!disc.tests[1].has_dynamic_parametrize);
        assert_eq!(
            disc.tests[1].static_nodeids(),
            vec![
                "tests/test_sample.py::test_add[1-2]",
                "tests/test_sample.py::test_add[three_four]",
            ]
        );

        assert_eq!(
            disc.tests[2].base_nodeid,
            "tests/test_sample.py::TestMath::test_mul"
        );
        assert_eq!(
            disc.tests[3].base_nodeid,
            "tests/test_sample.py::MyUnit::test_legacy"
        );
        assert!(disc.tests[3].is_unittest);
    }

    #[test]
    fn detects_pytest_plugins_unsupported_hooks_and_usefixtures() {
        let cfg = KytoConfig::default();
        let cg = cfg.build_class_globset().unwrap();
        let fg = cfg.build_function_globset().unwrap();

        let conftest_src = r#"
import pytest

pytest_plugins = ["my_pkg.plugin", "pytester"]

@pytest.fixture
def pytest_not_a_hook(anyio_backend):
    return anyio_backend

def pytest_configure(config):
    pass

def pytest_terminal_summary(terminalreporter):
    pass

@pytest.hookimpl(specname="pytest_runtest_setup")
def custom_setup_name(item):
    pass

@pytest.hookspec
def pytest_custom_hook(arg):
    pass
"#;
        let cf_disc = parse_file_discovery("tests/conftest.py", "h1", conftest_src, &cg, &fg);
        assert_eq!(cf_disc.pytest_plugins, vec!["my_pkg.plugin", "pytester"]);
        assert!(!cf_disc.has_dynamic_pytest_plugins);
        assert!(cf_disc.has_configure_hook);
        assert!(cf_disc.unsupported_hooks.contains(&"pytest_terminal_summary".to_string()));
        assert!(cf_disc.unsupported_hooks.contains(&"pytest_runtest_setup".to_string()));
        assert!(cf_disc.unsupported_hooks.iter().any(|h| h.contains("pytest_custom_hook")));
        assert!(!cf_disc.unsupported_hooks.contains(&"pytest_not_a_hook".to_string()));
        assert_eq!(cf_disc.fixtures.len(), 1);
        assert_eq!(cf_disc.fixtures[0].argnames, vec!["anyio_backend"]);

        let test_src = r#"
import pytest

pytestmark = pytest.mark.usefixtures("httpserver")

@pytest.mark.usefixtures("faker")
def test_uses_fixtures():
    assert True
"#;
        let t_disc = parse_file_discovery("tests/test_x.py", "h2", test_src, &cg, &fg);
        assert!(t_disc.pytest_plugins.is_empty());
        assert!(t_disc.unsupported_hooks.is_empty());
        assert_eq!(t_disc.module_usefixtures, vec!["httpserver"]);
        assert_eq!(t_disc.tests[0].usefixtures, vec!["httpserver", "faker"]);

        // Empty pytest_plugins = [] should not trigger
        let empty_cf = parse_file_discovery("conftest.py", "h3", "pytest_plugins = []\n", &cg, &fg);
        assert!(empty_cf.pytest_plugins.is_empty());
        assert!(!empty_cf.has_dynamic_pytest_plugins);
    }
}
