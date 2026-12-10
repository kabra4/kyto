//! Static test discovery: finds test files, parses them, and selects items to run.

mod conftest;
mod fixtures;
mod hooks;
mod marks;
mod model;
mod parametrize;
mod parse;
mod select;
mod skip;
mod walk;

use anyhow::Result;
use rayon::prelude::*;
use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::fs;
use std::path::PathBuf;

use crate::cache::{CacheStore, CachedFileEntry, file_stat_key, hash_bytes};
use crate::cli::TargetSpec;
use crate::config::{KytoConfig, absolutize, canonicalize_lossy};
use crate::expr::FilterExpr;
use crate::protocol::ModuleKind;

pub use conftest::find_initial_conftests_for_addoption;
pub use model::{
    DiscoveredFixture, DiscoveredTest, DiscoveryFallbackSignals, DiscoverySummary, FileDiscovery,
    InitialConftestScan, SUPPORTED_PYTEST_HOOKS, SelectedModule,
};
pub use parse::parse_file_discovery;
pub use walk::{IgnoreRules, find_ancestor_conftests, make_rel_path};

use select::matches_node_selector;
use walk::{DoctestWalkRules, is_excluded_doctest_py, walk_test_files_and_conftests};

#[derive(Debug, Clone, Default)]
pub struct DoctestDiscoveryOptions {
    pub enabled: bool,
    pub modules: bool,
    pub globs: Vec<String>,
}

fn merge_module_kind(a: ModuleKind, b: ModuleKind) -> ModuleKind {
    match (a, b) {
        (ModuleKind::PythonTestAndDoctest, _) | (_, ModuleKind::PythonTestAndDoctest) => {
            ModuleKind::PythonTestAndDoctest
        }
        (ModuleKind::PythonTest, ModuleKind::DoctestModule)
        | (ModuleKind::DoctestModule, ModuleKind::PythonTest) => ModuleKind::PythonTestAndDoctest,
        (ModuleKind::DoctestTextfile, _) | (_, ModuleKind::DoctestTextfile) => {
            ModuleKind::DoctestTextfile
        }
        (x, _) => x,
    }
}

#[derive(Debug, Clone, Copy, Default)]
pub struct DiscoveryHints {
    /// True when built-in pytest-django may run: Django `@tag(...)` on test classes become marks at runtime.
    pub django_tags: bool,
    /// True when `async def` tests can gain the `asyncio` marker automatically at runtime.
    pub asyncio_auto: bool,
    /// True when `anyio_mode == "auto"` (every `async def` test uses `anyio_backend`).
    pub anyio_auto: bool,
    pub asyncio_disabled: bool,
    pub anyio_disabled: bool,
    /// True when the built-in Hypothesis plugin runs: `@given` tests gain the `hypothesis` mark
    /// at runtime.
    pub hypothesis_marks: bool,
}

#[allow(clippy::too_many_arguments)]
pub fn discover_tests(
    config: &KytoConfig,
    raw_targets: &[String],
    k_expr: Option<&FilterExpr>,
    m_expr: Option<&FilterExpr>,
    lastfailed_only: Option<&[String]>,
    ignore_rules: &IgnoreRules,
    async_hints: DiscoveryHints,
    doctest_opts: &DoctestDiscoveryOptions,
    cache: &mut CacheStore,
) -> Result<DiscoverySummary> {
    let file_globs = config.build_file_globset()?;
    let class_globs = config.build_class_globset()?;
    let func_globs = config.build_function_globset()?;
    let norecurse_globs = config.build_norecurse_globset()?;
    let doctest_rules = DoctestWalkRules::new(
        &config.rootdir,
        doctest_opts.enabled,
        doctest_opts.modules,
        &doctest_opts.globs,
    )?;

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

    // Map canonical file path -> (ModuleKind, list of optional node_suffix selectors).
    let mut file_selectors: BTreeMap<PathBuf, Vec<Option<String>>> = BTreeMap::new();
    let mut file_kinds: HashMap<PathBuf, ModuleKind> = HashMap::new();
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
            let ext = canon
                .extension()
                .and_then(|e| e.to_str())
                .map(|e| e.to_ascii_lowercase());
            let name = canon.file_name().and_then(|n| n.to_str()).unwrap_or("");
            let kind = if ext.as_deref() == Some("py") {
                if doctest_rules.modules && !is_excluded_doctest_py(&canon) {
                    if name == "conftest.py" {
                        ModuleKind::DoctestModule
                    } else {
                        ModuleKind::PythonTestAndDoctest
                    }
                } else {
                    ModuleKind::PythonTest
                }
            } else if doctest_rules.matches_explicit_textfile(&canon) {
                ModuleKind::DoctestTextfile
            } else if !doctest_rules.enabled && matches!(ext.as_deref(), Some("txt" | "rst")) {
                continue;
            } else {
                ModuleKind::PythonTest
            };
            file_kinds
                .entry(canon.clone())
                .and_modify(|k| *k = merge_module_kind(*k, kind))
                .or_insert(kind);
            file_selectors
                .entry(canon)
                .or_default()
                .push(spec.node_suffix.clone());
        } else if canon.is_dir() {
            let (found_tests, found_conftests) = walk_test_files_and_conftests(
                &canon,
                &file_globs,
                &norecurse_globs,
                ignore_rules,
                &doctest_rules,
            )?;
            for (found, kind) in found_tests {
                file_kinds
                    .entry(found.clone())
                    .and_modify(|k| *k = merge_module_kind(*k, kind))
                    .or_insert(kind);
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
    // Pure doctest modules & doctest textfiles do not need Rust Python-test AST parsing.
    let mut discoveries: HashMap<PathBuf, FileDiscovery> =
        HashMap::with_capacity(total_files_scanned);
    let mut to_parse: Vec<(PathBuf, String, Option<(u64, u32, u64)>)> = Vec::new();
    let mut cache_hits = 0usize;

    for abs_path in &candidate_files {
        let kind = file_kinds
            .get(abs_path)
            .copied()
            .unwrap_or(ModuleKind::PythonTest);
        if !kind.has_python_tests() {
            continue;
        }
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
    let mut any_ignore_collect_hook = false;
    let mut any_logreport_hook = false;
    let mut any_terminal_summary_hook = false;
    let mut any_report_header_hook = false;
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
            any_ignore_collect_hook |= cfd.has_ignore_collect_hook;
            any_logreport_hook |= cfd.has_logreport_hook;
            any_terminal_summary_hook |= cfd.has_terminal_summary_hook;
            any_report_header_hook |= cfd.has_report_header_hook;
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
        let kind = file_kinds
            .get(&abs_path)
            .copied()
            .unwrap_or(ModuleKind::PythonTest);
        let conftests = conftests_by_file.remove(&abs_path).unwrap_or_default();

        if !kind.has_python_tests() {
            let rel_path = make_rel_path(&config.rootdir, &abs_path);
            let raw_sels = file_selectors.get(&abs_path).cloned().unwrap_or_default();
            let whole_file = raw_sels.iter().any(|s| s.is_none());
            let explicit_sels: Vec<String> = if whole_file {
                Vec::new()
            } else {
                raw_sels.into_iter().flatten().collect()
            };
            if let Some(ref lf_set) = lastfailed_set {
                let prefix = format!("{rel_path}::");
                if !lf_set
                    .iter()
                    .any(|id| id == &rel_path || id.starts_with(&prefix))
                {
                    continue;
                }
            }
            modules.push(SelectedModule {
                abs_path,
                rel_path,
                content_hash: String::new(),
                conftests,
                items: Vec::new(),
                node_selectors: explicit_sels,
                parse_error: None,
                needs_runtime_collection: true,
                has_dynamic_tests: false,
                has_dynamic_xdist_group: false,
                kind,
            });
            continue;
        }

        let disc = discoveries.remove(&abs_path).unwrap();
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
                has_dynamic_tests: false,
                has_dynamic_xdist_group: false,
                kind,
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
        let mut needs_runtime = kind.has_doctests()
            || disc.has_generate_tests_hook
            || disc.has_module_level_skip
            || disc.has_dynamic_tests
            || has_conftest_generate_hook
            || has_autouse_param_fx
            || has_conftest_modifyitems_hook;

        // `@given` tests gain the `hypothesis` mark in the worker; the module must import it.
        let imports_hypothesis = async_hints.hypothesis_marks
            && disc
                .imports
                .iter()
                .any(|i| i == "hypothesis" || i.starts_with("hypothesis."));
        for item in disc.tests {
            let item_uses_anyio = !async_hints.anyio_disabled
                && item.is_async
                && (async_hints.anyio_auto
                    || item.markers.iter().any(|m| m == "anyio")
                    || item.argnames.iter().any(|a| a == "anyio_backend")
                    || item.usefixtures.iter().any(|u| u == "anyio_backend"));
            let item_uses_param_policy = !async_hints.asyncio_disabled
                && item.is_async
                && parametrized_fx_names.contains("event_loop_policy");
            let item_can_gain_asyncio_mark = !async_hints.asyncio_disabled
                && item.is_async
                && async_hints.asyncio_auto
                && !item_uses_anyio;
            let item_can_gain_django_tags = async_hints.django_tags && item.class_name.is_some();
            let item_can_gain_hypothesis_mark = imports_hypothesis;
            let uses_param_fx = item_uses_anyio
                || item_uses_param_policy
                || (!parametrized_fx_names.is_empty()
                    && (!item.argnames.is_empty()
                        || item
                            .argnames
                            .iter()
                            .any(|a| parametrized_fx_names.contains(a))));
            let static_ids = item.static_nodeids();
            let expanded_count = static_ids.len();

            // 1. Explicit nodeid selector matching (e.g. `TestCls`, `TestCls::test_a`, `test_a[1-2]`)
            if !explicit_sels.is_empty() {
                let matches_any_sel = explicit_sels
                    .iter()
                    .any(|sel| matches_node_selector(&item, sel));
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
                    || has_conftest_modifyitems_hook
                    || item_can_gain_asyncio_mark
                    || item_can_gain_django_tags
                    || item_can_gain_hypothesis_mark;
                if !can_have_runtime_marks && !me.eval_markers(&item.markers) {
                    static_deselected_count += expanded_count;
                    continue;
                }
                if item_can_gain_asyncio_mark
                    || item_can_gain_django_tags
                    || item_can_gain_hypothesis_mark
                {
                    needs_runtime = true;
                }
            }

            // 4. Static -k filter (only drop if no parametrize/param-fixture/modifyitems OR all param IDs are known statically)
            if let Some(ke) = k_expr {
                let markers_lower: Vec<String> = item
                    .markers
                    .iter()
                    .map(|m| m.to_ascii_lowercase())
                    .collect();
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
                            let full =
                                format!("{}[{}]", item.base_nodeid, pid).to_ascii_lowercase();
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

        let keep_for_doctests = kind.has_doctests()
            && lastfailed_set.as_ref().map_or(true, |lf_set| {
                let prefix = format!("{}::", disc.file_rel);
                lf_set
                    .iter()
                    .any(|id| id == &disc.file_rel || id.starts_with(&prefix))
            });
        let keep_for_dynamic_tests = disc.has_dynamic_tests
            && lastfailed_set.as_ref().map_or(true, |lf_set| {
                let prefix = format!("{}::", disc.file_rel);
                lf_set
                    .iter()
                    .any(|id| id == &disc.file_rel || id.starts_with(&prefix))
            });

        if !selected_items.is_empty()
            || disc.has_generate_tests_hook
            || keep_for_dynamic_tests
            || keep_for_doctests
        {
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
            let has_dynamic_xdist_group = disc.has_dynamic_pytestmark
                || selected_items.iter().any(|it| it.has_dynamic_xdist_group);
            // If every regular Python test in this file was statically filtered out (e.g. by
            // `-k`, `-m`, `--lf`, or explicit doctest node selector), downgrade to `DoctestModule`
            // so the worker collects only doctests and does not re-collect deselected regular tests.
            let effective_kind = if kind == ModuleKind::PythonTestAndDoctest
                && selected_items.is_empty()
                && !disc.has_generate_tests_hook
                && !disc.has_dynamic_tests
            {
                ModuleKind::DoctestModule
            } else {
                kind
            };
            modules.push(SelectedModule {
                abs_path,
                rel_path: disc.file_rel,
                content_hash: disc.content_hash,
                conftests,
                items: selected_items,
                node_selectors: explicit_sels,
                parse_error: None,
                needs_runtime_collection: needs_runtime,
                has_dynamic_tests: disc.has_dynamic_tests,
                has_dynamic_xdist_group,
                kind: effective_kind,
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
        has_ignore_collect_hook: any_ignore_collect_hook,
        has_logreport_hook: any_logreport_hook,
        has_terminal_summary_hook: any_terminal_summary_hook,
        has_report_header_hook: any_report_header_hook,
        has_scoped_parametrized_fixture: any_scoped_param_fixture,
        total_files_scanned,
        cache_hits,
        static_selected_count,
        static_deselected_count,
        parse_errors,
        fallback_signals,
    })
}
