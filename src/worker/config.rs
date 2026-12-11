//! Worker runtime configuration built from CLI flags and project config.

use anyhow::Result;
use std::collections::HashMap;
use std::path::PathBuf;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{SystemTime, UNIX_EPOCH};

use crate::cache::hash_bytes;
use crate::cli::{DistMode, DoctestReport, ShardPlan, XdistPlan};
use crate::config::{EnvRule, KytoConfig};
use crate::ipc::IpcTransportKind;
use crate::protocol::{DjangoOptions, HypothesisOptions, SocketOptions, VcrOptions};

static TESTRUN_UID_SEQ: AtomicU64 = AtomicU64::new(1);

fn generate_testrun_uid() -> String {
    let seq = TESTRUN_UID_SEQ.fetch_add(1, Ordering::Relaxed);
    let nanos = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_nanos())
        .unwrap_or(0);
    let seed = format!("kyto-run:{}:{seq}:{nanos}", std::process::id());
    hash_bytes(seed.as_bytes())[..32].to_string()
}

#[derive(Debug, Clone)]
pub struct WorkerRuntimeConfig {
    pub python_exe: PathBuf,
    pub rootdir: PathBuf,
    pub pythonpath: Vec<String>,
    pub capture: bool,
    pub tb_style: String,
    pub xfail_strict: bool,
    pub rewrite: bool,
    pub k_expr: Option<String>,
    pub m_expr: Option<String>,
    pub lastfailed_only: Option<Vec<String>>,
    pub failed_first: Option<Vec<String>>,
    pub workers: usize,
    pub verbose: u8,
    pub timeout: Option<f64>,
    pub fail_slow: Option<f64>,
    pub fail_slow_setup: Option<f64>,
    pub reruns: usize,
    pub maxfail: Option<usize>,
    pub ipc_kind: IpcTransportKind,
    pub conftests: Vec<PathBuf>,
    pub extra_args: Vec<String>,
    pub raw_args: Vec<String>,
    pub ini_values: HashMap<String, serde_json::Value>,
    pub config_file: Option<String>,
    pub env_vars: Vec<EnvRule>,
    pub randomly_seed: Option<u64>,
    pub randomly_reorganize: bool,
    pub randomly_reset_seed: bool,
    /// Resolved `--random-order-bucket` (`None` when pytest-random-order is off).
    pub random_order_bucket: Option<String>,
    /// Resolved `--random-order-seed`, passed to Python's `random.seed` as a string.
    pub random_order_seed: Option<String>,
    pub cov_enabled: bool,
    pub cov_source_roots: Vec<String>,
    pub cov_omit: Vec<String>,
    pub cov_include: Vec<String>,
    pub cov_norecursedirs: Vec<String>,
    pub cov_shard_dir: Option<PathBuf>,
    /// `--cov-context=test`.
    pub cov_contexts: bool,
    /// `--testmon` collection: the directory of the workers' dependency shards.
    pub testmon_shard_dir: Option<PathBuf>,
    /// `--testmon` selection: node ids of unaffected tests.
    pub testmon_deselect: Vec<String>,
    pub use_session_mode: bool,
    pub import_mode: String,
    pub filterwarnings: Vec<String>,
    pub pythonwarnings: Vec<String>,
    pub pdb: bool,
    pub pdbcls: Option<String>,
    pub trace: bool,
    pub log_cli_level: Option<String>,
    pub log_cli_format: Option<String>,
    pub log_cli_date_format: Option<String>,
    pub log_level: Option<String>,
    pub log_format: Option<String>,
    pub log_date_format: Option<String>,
    pub fallback_auto: bool,
    pub suppressed_plugins: Vec<String>,
    pub deselect: Vec<String>,
    pub strict_markers: bool,
    pub showlocals: bool,
    pub setup_show: bool,
    /// `--sw`: the worker deselects the items before this test in its module.
    pub stepwise_start: Option<String>,
    /// True when `--sw` / `--sw-skip` / `--sw-reset` is active (disables LPT reordering).
    pub stepwise_enabled: bool,
    /// pytest-shard split; `None` for a single shard.
    pub shard: Option<ShardPlan>,
    pub split: crate::split::SplitOptions,
    pub asyncio_mode: Option<String>,
    pub asyncio_debug: bool,
    pub asyncio_default_fixture_loop_scope: Option<String>,
    pub asyncio_default_test_loop_scope: Option<String>,
    pub anyio_mode: Option<String>,
    pub anyio_active_in_suite: bool,
    pub asyncio_disabled: bool,
    pub anyio_disabled: bool,
    pub asyncio_explicitly_enabled: bool,
    pub anyio_explicitly_enabled: bool,
    pub dist_mode: DistMode,
    pub is_xdist_worker: bool,
    pub worker_count: usize,
    pub testrun_uid: String,
    pub numprocesses_opt: Option<usize>,
    pub maxprocesses_opt: Option<usize>,
    pub xdist_disabled: bool,
    pub doctest_modules: bool,
    pub doctest_glob: Vec<String>,
    pub doctest_report: DoctestReport,
    pub doctest_ignore_import_errors: bool,
    pub doctest_continue_on_failure: bool,
    pub doctest_optionflags: Vec<String>,
    pub doctest_encoding: String,
    pub doctest_disabled: bool,
    pub django: DjangoOptions,
    pub vcr: VcrOptions,
    pub mock_plugins: Vec<String>,
    pub hypothesis: HypothesisOptions,
    pub socket: SocketOptions,
    pub override_ini: Vec<String>,
    pub junitxml: Option<String>,
    pub junit_prefix: Option<String>,
    pub junit_family: String,
    pub junitxml_disabled: bool,
    pub has_collection_modifyitems_hook: bool,
    pub has_ignore_collect_hook: bool,
    pub has_scoped_parametrized_fixture: bool,
    /// True when conftests define controller-side hooks (`pytest_configure`, `pytest_sessionfinish`,
    /// `pytest_runtest_logreport`, `pytest_terminal_summary`, `pytest_report_header`, etc.).
    pub has_controller_hooks: bool,
}

#[allow(clippy::too_many_arguments)]
pub fn build_worker_runtime_config(
    cli: &crate::cli::Cli,
    config: &KytoConfig,
    python_exe: PathBuf,
    conftests: Vec<PathBuf>,
    lastfailed_only: Option<Vec<String>>,
    failed_first: Option<Vec<String>>,
    randomly_seed: Option<u64>,
    cov_source_roots: Vec<String>,
    cov_shard_dir: Option<PathBuf>,
    use_session_mode: bool,
    fallback_auto: bool,
    suppressed_plugins: Vec<String>,
    anyio_active_in_suite: bool,
    asyncio_disabled: bool,
    anyio_disabled: bool,
    asyncio_explicitly_enabled: bool,
    anyio_explicitly_enabled: bool,
    xdist_plan: XdistPlan,
    xdist_disabled: bool,
    doctest_report: DoctestReport,
    doctest_disabled: bool,
    django: DjangoOptions,
) -> Result<WorkerRuntimeConfig> {
    let import_mode = cli
        .import_mode
        .map(|m| m.as_str().to_string())
        .or_else(|| config.import_mode.clone())
        .unwrap_or_else(|| "prepend".to_string());
    let log_cli_level = cli.log_cli_level.clone().or_else(|| {
        if config.log_cli {
            Some(
                config
                    .log_cli_level
                    .clone()
                    .unwrap_or_else(|| "INFO".to_string()),
            )
        } else {
            None
        }
    });
    Ok(WorkerRuntimeConfig {
        python_exe,
        rootdir: config.rootdir.clone(),
        pythonpath: config.pythonpath.clone(),
        capture: cli.effective_capture(),
        tb_style: cli.tb.as_str().to_string(),
        xfail_strict: config.xfail_strict,
        rewrite: !cli.no_rewrite,
        k_expr: cli.keyword.clone(),
        m_expr: cli.mark.clone(),
        lastfailed_only,
        failed_first,
        workers: xdist_plan.workers,
        verbose: cli.verbose,
        timeout: cli.timeout.or(config.timeout),
        fail_slow: cli.fail_slow,
        fail_slow_setup: cli.fail_slow_setup,
        reruns: cli.reruns,
        maxfail: cli.effective_maxfail(),
        ipc_kind: IpcTransportKind::default_for_platform(),
        conftests,
        extra_args: cli.extra_args.clone(),
        raw_args: cli.raw_args.clone(),
        ini_values: config.ini_values.clone(),
        config_file: config
            .config_source
            .as_ref()
            .map(|p| p.to_string_lossy().to_string()),
        env_vars: config.env.clone(),
        randomly_seed,
        randomly_reorganize: !cli.randomly_dont_reorganize,
        randomly_reset_seed: !cli.randomly_dont_reset_seed,
        random_order_bucket: cli.random_order_bucket.clone(),
        random_order_seed: cli.random_order_seed.clone(),
        cov_enabled: cov_shard_dir.is_some(),
        cov_source_roots,
        cov_omit: config.coverage.omit.clone(),
        cov_include: config.coverage.include.clone(),
        cov_norecursedirs: config.norecursedirs.clone(),
        cov_shard_dir,
        cov_contexts: cli.cov_contexts(),
        testmon_shard_dir: None,
        testmon_deselect: Vec::new(),
        use_session_mode,
        import_mode,
        filterwarnings: config.filterwarnings.clone(),
        pythonwarnings: cli.pythonwarnings.clone(),
        pdb: cli.pdb,
        pdbcls: cli.pdbcls.clone(),
        trace: cli.trace,
        log_cli_level,
        log_cli_format: cli
            .log_cli_format
            .clone()
            .or_else(|| config.log_cli_format.clone()),
        log_cli_date_format: cli
            .log_cli_date_format
            .clone()
            .or_else(|| config.log_cli_date_format.clone()),
        log_level: cli.log_level.clone().or_else(|| config.log_level.clone()),
        log_format: cli.log_format.clone().or_else(|| config.log_format.clone()),
        log_date_format: cli
            .log_date_format
            .clone()
            .or_else(|| config.log_date_format.clone()),
        fallback_auto,
        suppressed_plugins,
        deselect: cli.deselect.clone(),
        strict_markers: cli.strict_markers,
        showlocals: cli.showlocals,
        setup_show: cli.setup_show,
        stepwise_start: None,
        stepwise_enabled: cli.stepwise_enabled(),
        shard: cli.resolve_shard().ok().filter(|s| s.total > 1),
        split: cli.split.clone(),
        asyncio_mode: cli
            .asyncio_mode
            .clone()
            .or_else(|| config.asyncio_mode.clone()),
        asyncio_debug: cli.asyncio_debug || config.asyncio_debug,
        asyncio_default_fixture_loop_scope: config.asyncio_default_fixture_loop_scope.clone(),
        asyncio_default_test_loop_scope: config.asyncio_default_test_loop_scope.clone(),
        anyio_mode: cli.anyio_mode.clone().or_else(|| config.anyio_mode.clone()),
        anyio_active_in_suite,
        asyncio_disabled,
        anyio_disabled,
        asyncio_explicitly_enabled,
        anyio_explicitly_enabled,
        dist_mode: xdist_plan.dist_mode,
        is_xdist_worker: xdist_plan.distributed,
        worker_count: if xdist_plan.distributed {
            xdist_plan.workers
        } else {
            0
        },
        testrun_uid: generate_testrun_uid(),
        numprocesses_opt: xdist_plan.numprocesses_opt,
        maxprocesses_opt: xdist_plan.maxprocesses_opt,
        xdist_disabled,
        doctest_modules: !doctest_disabled && cli.doctest_modules,
        doctest_glob: if doctest_disabled {
            Vec::new()
        } else {
            cli.doctest_glob.clone()
        },
        doctest_report,
        doctest_ignore_import_errors: !doctest_disabled && cli.doctest_ignore_import_errors,
        doctest_continue_on_failure: !doctest_disabled && cli.doctest_continue_on_failure,
        doctest_optionflags: config.doctest_optionflags.clone(),
        doctest_encoding: config.doctest_encoding.clone(),
        doctest_disabled,
        django,
        vcr: cli.vcr_options(),
        mock_plugins: cli.mock_plugins.clone(),
        hypothesis: cli.hypothesis_options(),
        socket: cli.socket_options(),
        override_ini: cli.override_ini.clone(),
        junitxml: cli
            .junitxml
            .as_ref()
            .map(|p| p.to_string_lossy().to_string()),
        junit_prefix: cli.junit_prefix.clone(),
        junit_family: config
            .junit_family
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .unwrap_or("xunit2")
            .to_string(),
        junitxml_disabled: false,
        has_collection_modifyitems_hook: false,
        has_ignore_collect_hook: false,
        has_scoped_parametrized_fixture: false,
        has_controller_hooks: false,
    })
}
