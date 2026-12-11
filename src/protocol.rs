use serde::{Deserialize, Serialize};
use std::collections::HashMap;

use crate::config::EnvRule;

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ConftestPayload {
    pub abs_path: String,
    pub rewritten_source: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ScheduledItemInfo {
    pub nodeid: String,
    pub rel_path: String,
    /// Scope key for `--dist=loadscope`: `rel_path::ClassName` for methods, `rel_path` for functions.
    pub scope: String,
    /// Resolved `xdist_group` name (sorted and joined with `_`) if marked, else `None`.
    #[serde(default)]
    pub xdist_group: Option<String>,
}

/// Built-in `pytest-django` options sent to the worker (flags; ini keys travel in `ini_values`).
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct DjangoOptions {
    /// `-p no:django`
    #[serde(default)]
    pub disabled: bool,
    /// `-p django` / `-p pytest_django` (runs even when pytest-django is not installed)
    #[serde(default)]
    pub explicitly_enabled: bool,
    #[serde(default)]
    pub ds: Option<String>,
    #[serde(default)]
    pub dc: Option<String>,
    #[serde(default)]
    pub reuse_db: bool,
    #[serde(default)]
    pub create_db: bool,
    #[serde(default)]
    pub nomigrations: bool,
    #[serde(default)]
    pub liveserver: Option<String>,
    #[serde(default)]
    pub fail_on_template_vars: bool,
    /// `--fast-db` / `[tool.kyto] fast_db = true`: content-addressed schema-hash template DB pool,
    /// dirty-table flush, external PG per-session tuning, and UNLOGGED tables.
    #[serde(default)]
    pub fast_db: bool,
    /// `--fast-pg` / `[tool.kyto] fast_pg = true`: managed ephemeral RAM/Unix-socket Postgres sidecar.
    #[serde(default)]
    pub fast_pg: bool,
    /// Unix socket directory of the managed `--fast-pg` sidecar (when running).
    #[serde(default)]
    pub fast_pg_socket_dir: Option<String>,
    /// Port of the managed `--fast-pg` sidecar (when running).
    #[serde(default)]
    pub fast_pg_port: Option<u16>,
    /// Superuser role of the managed `--fast-pg` sidecar (when running).
    #[serde(default)]
    pub fast_pg_user: Option<String>,
    /// Rust-computed `blake3` hash of Django migrations/models/settings/config (when `fast_db`).
    #[serde(default)]
    pub schema_hash: Option<String>,
}

/// Built-in `pytest-recording` / `pytest-vcr` for the worker.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct VcrOptions {
    /// `recording` (pytest-recording) or `vcr` (pytest-vcr); `None` when neither is active.
    #[serde(default)]
    pub plugin: Option<String>,
    #[serde(default)]
    pub record_mode: Option<String>,
    #[serde(default)]
    pub block_network: bool,
    #[serde(default)]
    pub allowed_hosts: Option<String>,
    #[serde(default)]
    pub allow_private_ips: bool,
    #[serde(default)]
    pub disable_recording: bool,
    #[serde(default)]
    pub vcr_record: Option<String>,
    #[serde(default)]
    pub vcr_record_mode: Option<String>,
    #[serde(default)]
    pub disable_vcr: bool,
}

/// Built-in `pytest-socket` for the worker.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct SocketOptions {
    /// True when pytest-socket is installed and not disabled.
    #[serde(default)]
    pub active: bool,
    #[serde(default)]
    pub disable_socket: bool,
    #[serde(default)]
    pub force_enable_socket: bool,
    #[serde(default)]
    pub allow_hosts: Option<String>,
    #[serde(default)]
    pub allow_unix_socket: bool,
}

/// Built-in Hypothesis plugin (`hypothesispytest`) for the worker.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct HypothesisOptions {
    /// True when `hypothesis` is installed and its pytest plugin is not disabled.
    #[serde(default)]
    pub active: bool,
    #[serde(default)]
    pub profile: Option<String>,
    #[serde(default)]
    pub verbosity: Option<String>,
    #[serde(default)]
    pub show_statistics: bool,
    #[serde(default)]
    pub seed: Option<String>,
    #[serde(default)]
    pub explain: bool,
    /// `-v` count (the report header line shows from `-v` on).
    #[serde(default)]
    pub verbose: u8,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ModuleKind {
    /// Regular Python test module (`test_*.py`, `*_test.py`, or explicit `.py` target).
    #[default]
    PythonTest,
    /// Python module collected only for doctests (`--doctest-modules` on non-test `.py`).
    DoctestModule,
    /// Python test module collected for both regular tests and doctests (`--doctest-modules`).
    PythonTestAndDoctest,
    /// Non-Python doctest text file (`test*.txt`, `--doctest-glob`, or explicit `.txt`/`.rst`).
    DoctestTextfile,
}

impl ModuleKind {
    pub fn has_doctests(self) -> bool {
        !matches!(self, ModuleKind::PythonTest)
    }

    pub fn has_python_tests(self) -> bool {
        matches!(
            self,
            ModuleKind::PythonTest | ModuleKind::PythonTestAndDoctest
        )
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ModulePayload {
    pub rel_path: String,
    pub abs_path: String,
    pub rewritten_source: Option<String>,
    pub conftests: Vec<ConftestPayload>,
    pub allowed_base_nodeids: Vec<String>,
    pub node_selectors: Vec<String>,
    #[serde(default)]
    pub kind: ModuleKind,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(tag = "cmd", rename_all = "snake_case")]
pub enum HostCommand {
    /// Lightweight pre-discovery command used ONLY when unknown CLI flags were passed and
    /// `conftest.py` defines `pytest_addoption`. Parses & disambiguates custom flags vs targets.
    ParseOptions {
        rootdir: String,
        pythonpath: Vec<String>,
        conftests: Vec<ConftestPayload>,
        tokens: Vec<String>,
        ini_values: HashMap<String, serde_json::Value>,
        config_file: Option<String>,
        env_vars: Vec<EnvRule>,
        #[serde(default = "default_import_mode")]
        import_mode: String,
        #[serde(default)]
        django: DjangoOptions,
    },
    Init {
        rootdir: String,
        pythonpath: Vec<String>,
        capture: bool,
        tb_style: String,
        xfail_strict: bool,
        k_expr: Option<String>,
        m_expr: Option<String>,
        lastfailed_only: Option<Vec<String>>,
        failed_first: Option<Vec<String>>,
        #[serde(default)]
        conftests: Vec<ConftestPayload>,
        #[serde(default)]
        extra_args: Vec<String>,
        #[serde(default)]
        raw_args: Vec<String>,
        #[serde(default)]
        ini_values: HashMap<String, serde_json::Value>,
        #[serde(default)]
        config_file: Option<String>,
        #[serde(default)]
        env_vars: Vec<EnvRule>,
        #[serde(default)]
        randomly_seed: Option<u64>,
        #[serde(default)]
        randomly_reorganize: bool,
        #[serde(default)]
        randomly_reset_seed: bool,
        #[serde(default)]
        random_order_bucket: Option<String>,
        #[serde(default)]
        random_order_seed: Option<String>,
        #[serde(default)]
        cov_enabled: bool,
        #[serde(default)]
        cov_source_roots: Vec<String>,
        #[serde(default)]
        cov_omit: Vec<String>,
        #[serde(default)]
        cov_include: Vec<String>,
        #[serde(default)]
        cov_norecursedirs: Vec<String>,
        #[serde(default)]
        cov_shard_path: Option<String>,
        /// `--cov-context=test`: record the lines of each test phase too.
        #[serde(default)]
        cov_contexts: bool,
        /// `--testmon`: where this worker appends what each test ran.
        #[serde(default)]
        testmon_shard_path: Option<String>,
        /// `--testmon`: node ids of unaffected tests to deselect.
        #[serde(default)]
        testmon_deselect: Vec<String>,
        #[serde(default)]
        worker_id: String,
        #[serde(default = "default_import_mode")]
        import_mode: String,
        #[serde(default)]
        filterwarnings: Vec<String>,
        #[serde(default)]
        pythonwarnings: Vec<String>,
        #[serde(default)]
        pdb: bool,
        #[serde(default)]
        pdbcls: Option<String>,
        #[serde(default)]
        trace: bool,
        #[serde(default)]
        log_cli_level: Option<String>,
        #[serde(default)]
        log_cli_format: Option<String>,
        #[serde(default)]
        log_cli_date_format: Option<String>,
        #[serde(default)]
        log_level: Option<String>,
        #[serde(default)]
        log_format: Option<String>,
        #[serde(default)]
        log_date_format: Option<String>,
        #[serde(default)]
        fallback_auto: bool,
        #[serde(default)]
        suppressed_plugins: Vec<String>,
        #[serde(default)]
        deselect: Vec<String>,
        #[serde(default)]
        strict_markers: bool,
        #[serde(default)]
        showlocals: bool,
        #[serde(default)]
        setup_show: bool,
        #[serde(default)]
        fail_slow: Option<f64>,
        #[serde(default)]
        fail_slow_setup: Option<f64>,
        #[serde(default)]
        stepwise_start: Option<String>,
        /// pytest-shard: keep items whose node id hash modulo `num_shards` is `shard_id`
        /// (`num_shards == 0`: no sharding).
        #[serde(default)]
        shard_id: u64,
        #[serde(default)]
        num_shards: u64,
        #[serde(default)]
        split: crate::split::SplitOptions,
        #[serde(default)]
        asyncio_mode: Option<String>,
        #[serde(default)]
        asyncio_debug: bool,
        #[serde(default)]
        asyncio_default_fixture_loop_scope: Option<String>,
        #[serde(default)]
        asyncio_default_test_loop_scope: Option<String>,
        #[serde(default)]
        anyio_mode: Option<String>,
        #[serde(default)]
        anyio_active_in_suite: bool,
        #[serde(default)]
        asyncio_disabled: bool,
        #[serde(default)]
        anyio_disabled: bool,
        #[serde(default)]
        asyncio_explicitly_enabled: bool,
        #[serde(default)]
        anyio_explicitly_enabled: bool,
        #[serde(default)]
        dist_mode: String,
        #[serde(default)]
        is_xdist_worker: bool,
        #[serde(default)]
        worker_count: usize,
        #[serde(default)]
        testrun_uid: String,
        #[serde(default)]
        numprocesses_opt: Option<usize>,
        #[serde(default)]
        maxprocesses_opt: Option<usize>,
        #[serde(default)]
        xdist_disabled: bool,
        #[serde(default)]
        doctest_modules: bool,
        #[serde(default)]
        doctest_glob: Vec<String>,
        #[serde(default = "default_doctest_report")]
        doctest_report: String,
        #[serde(default)]
        doctest_ignore_import_errors: bool,
        #[serde(default)]
        doctest_continue_on_failure: bool,
        #[serde(default = "default_doctest_optionflags")]
        doctest_optionflags: Vec<String>,
        #[serde(default = "default_doctest_encoding")]
        doctest_encoding: String,
        #[serde(default)]
        doctest_disabled: bool,
        #[serde(default)]
        django: DjangoOptions,
        #[serde(default)]
        vcr: VcrOptions,
        /// Built-in HTTP / time mocking plugins that are installed and active (normalized
        /// distribution names, e.g. `respx`, `pytest-freezer`).
        #[serde(default)]
        mock_plugins: Vec<String>,
        #[serde(default)]
        hypothesis: HypothesisOptions,
        #[serde(default)]
        socket: SocketOptions,
        /// `-o` / `--override-ini` values passed on CLI / addopts (exposed via `config.option.override_ini`).
        #[serde(default)]
        override_ini: Vec<String>,
        /// `--junitxml` output path if active (exposed via `config.option.xmlpath`).
        #[serde(default)]
        junitxml: Option<String>,
        /// `--junitprefix` / `--junit-prefix` (exposed via `config.option.junitprefix`).
        #[serde(default)]
        junit_prefix: Option<String>,
        /// Effective `junit_family` (`"legacy"`, `"xunit1"`, or `"xunit2"`).
        #[serde(default = "default_junit_family")]
        junit_family: String,
        /// True when `-p no:junitxml` disables the built-in junitxml plugin.
        #[serde(default)]
        junitxml_disabled: bool,
        /// True when the distributed controller wants workers to stream `LogReport` events.
        #[serde(default)]
        emit_logreports: bool,
        /// True when per-test `--timeout` enforcement is active (requires `TestStart` per test).
        #[serde(default)]
        timeout_enabled: bool,
        /// True when passing `test_result` events may be batched into `test_results` IPC frames
        /// (disabled under `--timeout` and `-v` verbose streaming).
        #[serde(default = "default_true")]
        batch_results: bool,
    },
    CollectModule {
        rel_path: String,
        abs_path: String,
        rewritten_source: Option<String>,
        conftests: Vec<ConftestPayload>,
        allowed_base_nodeids: Vec<String>,
        node_selectors: Vec<String>,
        #[serde(default)]
        kind: ModuleKind,
    },
    /// Collect all modules in one session so `pytest_collection_modifyitems` and `--randomly`
    /// operate across the entire test suite.
    CollectSession {
        modules: Vec<ModulePayload>,
    },
    /// `--fixtures`: import the modules and list every fixture they can see.
    ShowFixtures {
        modules: Vec<ModulePayload>,
    },
    RunModule {
        rel_path: String,
        abs_path: String,
        rewritten_source: Option<String>,
        conftests: Vec<ConftestPayload>,
        allowed_base_nodeids: Vec<String>,
        node_selectors: Vec<String>,
        #[serde(default)]
        kind: ModuleKind,
        skip_nodeids: Vec<String>,
        reruns: usize,
        maxfail_remaining: Option<usize>,
    },
    /// Collect and execute all modules in one session so cross-module `pytest_collection_modifyitems`
    /// and `--randomly` ordering apply globally across the session.
    RunSession {
        modules: Vec<ModulePayload>,
        skip_nodeids: Vec<String>,
        reruns: usize,
        maxfail_remaining: Option<usize>,
    },
    /// Collect modules and return scheduling metadata (`nodeid`, `rel_path`, `scope`, `xdist_group`),
    /// caching collected nodes in this worker for subsequent `RunItems` commands.
    CollectForSchedule {
        modules: Vec<ModulePayload>,
        session_mode: bool,
    },
    /// Execute a specific ordered list of test nodeids (potentially spanning multiple modules),
    /// lazily collecting any uncached modules in `modules` first.
    RunItems {
        modules: Vec<ModulePayload>,
        nodeids: Vec<String>,
        skip_nodeids: Vec<String>,
        session_mode: bool,
        reruns: usize,
        maxfail_remaining: Option<usize>,
    },
    /// Forward a worker phase report (`setup`/`call`/`teardown`) to the controller's
    /// `pytest_runtest_logreport` hooks.
    LogReport {
        report: LogReportRecord,
    },
    /// Response to `WorkerEvent::DjangoDbAcquire`: tells the worker whether to build the golden
    /// template DB, clone/reuse it, or fall back to standard Django setup.
    DjangoDbGrant {
        role: String,
        #[serde(default)]
        prune_stale: bool,
    },
    TeardownSession {
        #[serde(default)]
        exitstatus: i32,
        /// Final results for `pytest_terminal_summary`; sent only to the worker that runs it.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        summary_results: Option<Vec<TestResultRecord>>,
        /// Aggregated counts for the controller's `session.testscollected` / `session.testsfailed`.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        testscollected: Option<usize>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        testsfailed: Option<usize>,
    },
    Shutdown,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum TestOutcome {
    Passed,
    Failed,
    Skipped,
    Xfailed,
    Xpassed,
    Error,
}

impl TestOutcome {
    pub fn is_failure(&self) -> bool {
        matches!(self, TestOutcome::Failed | TestOutcome::Error)
    }
}

/// One fixture for `--fixtures`, as pytest lists it.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct FixtureInfo {
    pub name: String,
    pub scope: String,
    /// `path:line` of the fixture function, or empty for kyto built-ins.
    pub location: String,
    /// Python module that defines the fixture (heads each group of fixtures).
    pub module: String,
    /// Node id the fixture belongs to: "" for built-ins and the root conftest.
    pub baseid: String,
    #[serde(default)]
    pub builtin: bool,
    #[serde(default)]
    pub doc: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct TestResultRecord {
    pub nodeid: String,
    pub outcome: TestOutcome,
    pub duration_ms: f64,
    #[serde(default)]
    pub setup_duration_ms: f64,
    #[serde(default)]
    pub teardown_duration_ms: f64,
    #[serde(default = "default_phase")]
    pub phase: String,
    #[serde(default)]
    pub message: String,
    #[serde(default)]
    pub longrepr: String,
    #[serde(default)]
    pub stdout: String,
    #[serde(default)]
    pub stderr: String,
    #[serde(default)]
    pub caplog: String,
    #[serde(default)]
    pub reruns: usize,
    #[serde(default)]
    pub reason: Option<String>,
    #[serde(default)]
    pub location: Option<String>,
    /// True if this record represents a single subtest (`pytest-subtests` / `unittest.TestCase.subTest`).
    #[serde(default)]
    pub is_subtest: bool,
    /// Optional subtest context label, e.g. `[even] (i=1)`.
    #[serde(default)]
    pub subtest_context: Option<String>,
    /// Count of passing subtests inside this parent test (aggregated into summary).
    #[serde(default)]
    pub subtest_passed_count: usize,
    /// Per-test JUnit properties recorded via `record_property` / `item.user_properties`.
    #[serde(default)]
    pub user_properties: Vec<(String, String)>,
    /// Per-test JUnit XML attributes recorded via `record_xml_attribute` (emitted for `legacy`/`xunit1`).
    #[serde(default)]
    pub xml_attributes: Vec<(String, String)>,
    /// Extra report sections added by plugins (`report.sections`, e.g. `Hypothesis`), shown
    /// with a failure.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub sections: Vec<(String, String)>,
    /// String attributes plugins set on the report (`report.__dict__`, e.g. Hypothesis'
    /// statistics), handed back to `pytest_terminal_summary` reports.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub report_extras: Vec<(String, String)>,
}

/// Serialized `TestReport` phase event forwarded from xdist workers to the controller's
/// `pytest_runtest_logreport` hooks.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct LogReportRecord {
    pub nodeid: String,
    pub location: (String, Option<i64>, String),
    #[serde(default)]
    pub keywords: HashMap<String, i32>,
    pub outcome: String,
    #[serde(default)]
    pub longrepr: String,
    pub when: String,
    #[serde(default)]
    pub duration: f64,
    #[serde(default)]
    pub user_properties: Vec<(String, serde_json::Value)>,
    #[serde(default)]
    pub sections: Vec<(String, String)>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub wasxfail: Option<String>,
    #[serde(default)]
    pub capstdout: String,
    #[serde(default)]
    pub capstderr: String,
    #[serde(default)]
    pub caplog: String,
    #[serde(default)]
    pub message: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reason: Option<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub extras: Vec<(String, serde_json::Value)>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct WarningRecord {
    pub nodeid: String,
    pub filename: String,
    pub lineno: usize,
    pub category: String,
    pub message: String,
    #[serde(default)]
    pub source_line: String,
}

fn default_phase() -> String {
    "call".to_string()
}

fn default_import_mode() -> String {
    "prepend".to_string()
}

fn default_doctest_report() -> String {
    "udiff".to_string()
}

fn default_doctest_optionflags() -> Vec<String> {
    vec!["ELLIPSIS".to_string()]
}

fn default_doctest_encoding() -> String {
    "utf-8".to_string()
}

fn default_junit_family() -> String {
    "xunit2".to_string()
}

fn default_true() -> bool {
    true
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(tag = "event", rename_all = "snake_case")]
pub enum WorkerEvent {
    Ready {
        python_version: String,
        pytest_version: Option<String>,
        #[serde(default)]
        auth_token: Option<String>,
    },
    OptionsParsed {
        ok: bool,
        #[serde(default)]
        error: Option<String>,
        #[serde(default)]
        consumed_args: Vec<String>,
        #[serde(default)]
        remaining_targets: Vec<String>,
    },
    InitOk {
        /// Lines from `pytest_report_header`.
        #[serde(default)]
        report_header: Vec<String>,
        #[serde(default)]
        has_terminal_summary: bool,
        #[serde(default)]
        has_logreport: bool,
    },
    InitError {
        message: String,
        #[serde(default)]
        usage_error: bool,
    },
    FallbackRequired {
        reason: String,
    },
    Collected {
        rel_path: String,
        nodeids: Vec<String>,
        deselected: usize,
        error: Option<String>,
    },
    SessionCollected {
        nodeids: Vec<String>,
        deselected: usize,
        #[serde(default)]
        errors: Vec<(String, String)>,
    },
    /// Native collection-plugin diagnostics, emitted by one worker only.
    CollectionMessage {
        text: String,
    },
    ScheduleCollected {
        items: Vec<ScheduledItemInfo>,
        deselected: usize,
        #[serde(default)]
        errors: Vec<TestResultRecord>,
    },
    FixturesListed {
        fixtures: Vec<FixtureInfo>,
        #[serde(default)]
        errors: Vec<(String, String)>,
    },
    TestStart {
        nodeid: String,
    },
    LogReport(LogReportRecord),
    LogReportDone,
    TestResult(TestResultRecord),
    TestResults {
        results: Vec<TestResultRecord>,
    },
    Warning(WarningRecord),
    LiveLog {
        nodeid: String,
        phase: String,
        line: String,
    },
    PdbEnter,
    PdbExit,
    /// Worker requesting permission to build or clone a `--fast-db` golden template database.
    DjangoDbAcquire {
        key: String,
        scope_id: String,
    },
    /// Builder worker reporting whether creating the golden template database succeeded.
    DjangoDbBuilt {
        key: String,
        ok: bool,
    },
    ModuleDone {
        rel_path: String,
        deselected: usize,
        error: Option<String>,
    },
    ItemsDone {
        #[serde(default)]
        deselected: usize,
        #[serde(default)]
        module_deselected: Vec<(String, usize)>,
    },
    SessionRunDone {
        deselected: usize,
    },
    SessionDone {
        errors: Vec<TestResultRecord>,
        /// Text written by `pytest_terminal_summary` hooks.
        #[serde(default)]
        terminal_summary: String,
        /// Suite-level JUnit properties recorded via `record_testsuite_property`.
        #[serde(default)]
        testsuite_properties: Vec<(String, String)>,
        /// Set when `pytest_sessionfinish` modified `session.exitstatus`.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        session_exitstatus: Option<i32>,
    },
}
