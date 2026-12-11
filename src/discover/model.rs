//! Discovery data types: discovered tests, fixtures, per-file results, and the summary.

use serde::{Deserialize, Serialize};
use std::collections::BTreeSet;
use std::path::PathBuf;

use crate::protocol::ModuleKind;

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
    "pytest_runtest_setup",
    "pytest_runtest_call",
    "pytest_runtest_teardown",
    "pytest_runtest_logstart",
    "pytest_runtest_logfinish",
    "pytest_runtest_logreport",
    "pytest_report_header",
    "pytest_terminal_summary",
    "pytest_ignore_collect",
    "pytest_recording_configure",
    "pytest_configure_node",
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
    #[serde(default)]
    pub markers: Vec<String>,
    /// Static `xdist_group` names from `@pytest.mark.xdist_group(...)` / `pytestmark`.
    #[serde(default)]
    pub xdist_groups: Vec<String>,
    /// True if any `xdist_group` mark had a non-literal argument (requires runtime collection under `--dist=loadgroup`).
    #[serde(default)]
    pub has_dynamic_xdist_group: bool,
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

    /// Resolved static `xdist_group` key (deduplicated, lexically sorted, joined with `_`),
    /// matching `pytest-xdist` 3.7+ semantics.
    pub fn static_xdist_group(&self) -> Option<String> {
        if self.xdist_groups.is_empty() {
            return None;
        }
        let sorted: BTreeSet<&str> = self.xdist_groups.iter().map(String::as_str).collect();
        let joined: Vec<&str> = sorted.into_iter().collect();
        Some(joined.join("_"))
    }

    /// Scope key for `--dist=loadscope`: `rel_path::ClassName` for methods, `rel_path` for functions.
    pub fn loadscope_key(&self) -> String {
        if self.class_name.is_some() {
            if let Some((scope, _)) = self.base_nodeid.rsplit_once("::") {
                return scope.to_string();
            }
        }
        self.file_rel.clone()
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
    pub has_ignore_collect_hook: bool,
    #[serde(default)]
    pub has_logreport_hook: bool,
    #[serde(default)]
    pub has_terminal_summary_hook: bool,
    #[serde(default)]
    pub has_report_header_hook: bool,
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
    /// True if the module may define tests invisible to single-file static AST discovery
    /// (e.g. `setattr(TestCls, ...)`, inherited test methods from non-framework base classes,
    /// or conditional/loop test definitions). Forces runtime collection with an unrestricted
    /// `allowed_base_nodeids` list.
    #[serde(default)]
    pub has_dynamic_tests: bool,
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
    pub has_dynamic_tests: bool,
    pub has_dynamic_xdist_group: bool,
    pub kind: ModuleKind,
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
    /// A conftest implements `pytest_ignore_collect`, so only the worker knows which files count.
    pub has_ignore_collect_hook: bool,
    pub has_logreport_hook: bool,
    pub has_terminal_summary_hook: bool,
    pub has_report_header_hook: bool,
    pub has_scoped_parametrized_fixture: bool,
    pub total_files_scanned: usize,
    pub cache_hits: usize,
    pub static_selected_count: usize,
    pub static_deselected_count: usize,
    pub parse_errors: Vec<(String, String)>,
    pub fallback_signals: DiscoveryFallbackSignals,
}
