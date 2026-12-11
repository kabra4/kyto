//! The `Cli` argument definition and its derived "effective" settings.

use clap::Parser;
use std::path::PathBuf;

use crate::protocol::{DjangoOptions, HypothesisOptions, SocketOptions, VcrOptions};

use super::options::{
    CaptureMode, ColorWhen, DistMode, DoctestReport, FallbackMode, ImportMode, ShowCapture,
    TbStyle, parse_fail_slow_duration,
};

/// Resolved pytest-xdist execution plan after validating `-n`, `--dist`, and `--maxprocesses`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct XdistPlan {
    /// True when xdist distributed mode is active (`-n >= 1 | auto | logical` and `--dist != no`).
    pub distributed: bool,
    /// Configured worker count (>= 1). For sequential runs this is 1.
    pub workers: usize,
    /// True when `-n auto` or `-n logical` was requested (eligible for adaptive small-suite capping).
    pub is_auto: bool,
    /// Effective distribution strategy (`DistMode::No` when sequential).
    pub dist_mode: DistMode,
    /// Value exposed via `config.option.numprocesses`.
    pub numprocesses_opt: Option<usize>,
    /// Value exposed via `config.option.maxprocesses`.
    pub maxprocesses_opt: Option<usize>,
}

/// pytest-shard split: run only items whose node id hash lands in shard `id` of `total`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ShardPlan {
    pub id: u64,
    pub total: u64,
}

#[derive(Debug, Parser, Clone)]
#[command(
    name = "kyto",
    version,
    about = "A fast, pytest-compatible Python test runner powered by Rust",
    after_help = "Commands:\n  kyto doctor [ARGS]  Check whether the project runs natively or falls back to pytest, and why.\n                      Takes the same arguments as a test run; runs no tests.\n                      Exit: 0 native, 1 needs pytest (falls back, or fallback is off),\n                      2 cannot run (no Python, or pytest missing), 4 usage error, 5 no tests.\n                      A test dir named `doctor` must be passed as `./doctor`.\n  kyto --verify [ARGS] Run the tests with kyto, then with pytest, and compare every outcome.\n                      Exit: 0 all match, 1 outcomes differ, 2 a run failed to report."
)]
pub struct Cli {
    /// Files, directories, or pytest node IDs (e.g., tests/test_a.py::TestCls::test_fn)
    pub targets: Vec<String>,

    /// Only run tests which match the given substring expression
    #[arg(short = 'k', value_name = "EXPRESSION")]
    pub keyword: Option<String>,

    /// Only run tests matching given mark expression
    #[arg(short = 'm', value_name = "MARKEXPR")]
    pub mark: Option<String>,

    /// Exit instantly on first error or failed test
    #[arg(short = 'x', long = "exitfirst")]
    pub exitfirst: bool,

    /// Exit after first N failures or errors
    #[arg(long = "maxfail", value_name = "NUM")]
    pub maxfail: Option<usize>,

    /// Ignore path during collection (repeatable)
    #[arg(long = "ignore", value_name = "PATH", action = clap::ArgAction::Append)]
    pub ignore: Vec<PathBuf>,

    /// Ignore paths matching a glob during collection (repeatable)
    #[arg(long = "ignore-glob", value_name = "PATTERN", action = clap::ArgAction::Append)]
    pub ignore_glob: Vec<String>,

    /// Deselect items by node id prefix (repeatable)
    #[arg(long = "deselect", value_name = "NODEID_PREFIX", action = clap::ArgAction::Append)]
    pub deselect: Vec<String>,

    /// Markers not registered in the `markers` config option raise errors
    #[arg(long = "strict-markers")]
    pub strict_markers: bool,

    /// Show local variables in tracebacks
    #[arg(short = 'l', long = "showlocals")]
    pub showlocals: bool,

    /// Exit on test failure and continue from last failing test next time
    #[arg(long = "sw", visible_alias = "stepwise")]
    pub stepwise: bool,

    /// Ignore the first failing test but stop on the next one (implies --sw)
    #[arg(long = "sw-skip", visible_alias = "stepwise-skip")]
    pub stepwise_skip: bool,

    /// Reset stepwise state (implies --sw)
    #[arg(long = "sw-reset", visible_alias = "stepwise-reset")]
    pub stepwise_reset: bool,

    /// Show available fixtures (fixtures starting with '_' only with -v)
    #[arg(long = "fixtures", visible_alias = "funcargs")]
    pub fixtures: bool,

    /// Show setup and teardown of fixtures while running tests
    #[arg(long = "setup-show")]
    pub setup_show: bool,

    /// pytest-asyncio mode: auto or strict
    #[arg(long = "asyncio-mode", value_name = "MODE")]
    pub asyncio_mode: Option<String>,

    /// Enable asyncio debug mode for the default event loop
    #[arg(long = "asyncio-debug")]
    pub asyncio_debug: bool,

    /// AnyIO plugin mode: auto or strict
    #[arg(long = "anyio-mode", value_name = "MODE")]
    pub anyio_mode: Option<String>,

    /// pytest-django: re-use the test database if it exists, and keep it after the run
    #[arg(long = "reuse-db")]
    pub reuse_db: bool,

    /// pytest-django: re-create the test database, even with --reuse-db
    #[arg(long = "create-db")]
    pub create_db: bool,

    /// pytest-django: set DJANGO_SETTINGS_MODULE
    #[arg(long = "ds", value_name = "SETTINGS")]
    pub ds: Option<String>,

    /// pytest-django: set DJANGO_CONFIGURATION (django-configurations)
    #[arg(long = "dc", value_name = "CONFIGURATION")]
    pub dc: Option<String>,

    /// pytest-django: create test databases without running migrations
    #[arg(
        long = "nomigrations",
        visible_alias = "no-migrations",
        overrides_with = "migrations"
    )]
    pub nomigrations: bool,

    /// pytest-django: run migrations to create test databases (default)
    #[arg(long = "migrations", overrides_with = "nomigrations")]
    pub migrations: bool,

    /// pytest-django: address and port for the live_server fixture
    #[arg(long = "liveserver", value_name = "ADDR")]
    pub liveserver: Option<String>,

    /// pytest-django: fail on invalid variables in templates
    #[arg(long = "fail-on-template-vars")]
    pub fail_on_template_vars: bool,

    /// Django turbo DB mode: schema-hash template DB pool, zero-wait teardown, dirty-table flush,
    /// PostgreSQL per-session fast options, and UNLOGGED tables
    #[arg(long = "fast-db", overrides_with = "no_fast_db")]
    pub fast_db: bool,

    /// Disable `--fast-db` even if enabled in project config or addopts
    #[arg(long = "no-fast-db", overrides_with = "fast_db")]
    pub no_fast_db: bool,

    /// Spawn/reuse a managed ephemeral RAM/Unix-socket PostgreSQL sidecar tuned for tests
    #[arg(long = "fast-pg", overrides_with = "no_fast_pg")]
    pub fast_pg: bool,

    /// Disable `--fast-pg` even if enabled in project config or addopts
    #[arg(long = "no-fast-pg", overrides_with = "fast_pg")]
    pub no_fast_pg: bool,

    /// Run doctests in all .py modules
    #[arg(long = "doctest-modules")]
    pub doctest_modules: bool,

    /// Doctests file matching pattern, default: test*.txt (repeatable)
    #[arg(long = "doctest-glob", value_name = "PAT", action = clap::ArgAction::Append)]
    pub doctest_glob: Vec<String>,

    /// Output format for diffs on doctest failure: none, cdiff, ndiff, udiff, only_first_failure
    #[arg(long = "doctest-report", value_name = "FORMAT")]
    pub doctest_report: Option<String>,

    /// Ignore doctest collection import errors
    #[arg(long = "doctest-ignore-import-errors")]
    pub doctest_ignore_import_errors: bool,

    /// For a given doctest, continue to run after the first failure
    #[arg(long = "doctest-continue-on-failure")]
    pub doctest_continue_on_failure: bool,

    /// Increase verbosity (-v, -vv)
    #[arg(short = 'v', long = "verbose", action = clap::ArgAction::Count)]
    pub verbose: u8,

    /// Decrease verbosity (-q)
    #[arg(short = 'q', long = "quiet", action = clap::ArgAction::Count)]
    pub quiet: u8,

    /// Shortcut for --capture=no (do not capture stdout/stderr)
    #[arg(short = 's')]
    pub no_capture: bool,

    /// Per-test capturing method: sys or no
    #[arg(long = "capture", value_enum)]
    pub capture: Option<CaptureMode>,

    /// Controls how captured stdout/stderr/log is shown on failed tests
    #[arg(long = "show-capture", value_enum)]
    pub show_capture: Option<ShowCapture>,

    /// Show extra test summary info (f, E, s, x, X, p, P, a, A, w, N)
    #[arg(short = 'r', value_name = "CHARS")]
    pub report_chars: Option<String>,

    /// Start the interactive Python debugger on errors or KeyboardInterrupt
    #[arg(long = "pdb")]
    pub pdb: bool,

    /// Specify custom interactive debugger class as module.name:ClassName
    #[arg(long = "pdbcls", value_name = "MODULENAME:CLASSNAME")]
    pub pdbcls: Option<String>,

    /// Immediately break when running each test
    #[arg(long = "trace")]
    pub trace: bool,

    /// Module import mode: prepend, append, or importlib
    #[arg(long = "import-mode", value_enum)]
    pub import_mode: Option<ImportMode>,

    /// Set warning filters (repeatable, e.g., -W error, -W ignore::DeprecationWarning)
    #[arg(short = 'W', long = "pythonwarnings", value_name = "ACTION", action = clap::ArgAction::Append)]
    pub pythonwarnings: Vec<String>,

    /// Disable warnings summary
    #[arg(long = "disable-warnings", visible_alias = "disable-pytest-warnings")]
    pub disable_warnings: bool,

    /// Enable live logging at the given level (e.g., INFO, DEBUG, WARNING, or integer)
    #[arg(long = "log-cli-level", value_name = "LEVEL")]
    pub log_cli_level: Option<String>,

    /// Log format for live CLI logging
    #[arg(long = "log-cli-format", value_name = "FORMAT")]
    pub log_cli_format: Option<String>,

    /// Date format for live CLI logging
    #[arg(long = "log-cli-date-format", value_name = "FORMAT")]
    pub log_cli_date_format: Option<String>,

    /// Minimum level of captured logs shown on failures
    #[arg(long = "log-level", value_name = "LEVEL")]
    pub log_level: Option<String>,

    /// Log format for captured logs
    #[arg(long = "log-format", value_name = "FORMAT")]
    pub log_format: Option<String>,

    /// Date format for captured logs
    #[arg(long = "log-date-format", value_name = "FORMAT")]
    pub log_date_format: Option<String>,

    /// Number of parallel worker processes (integer, 0 to disable, "auto", or "logical")
    #[arg(short = 'n', long = "numprocesses", value_name = "NUM")]
    pub numprocesses: Option<String>,

    /// Distribution mode for parallel runs: load, loadscope, loadfile, loadgroup, worksteal, each, no
    #[arg(long = "dist", value_name = "MODE")]
    pub dist: Option<String>,

    /// Cap maximum number of parallel worker processes (useful with -n auto)
    #[arg(long = "maxprocesses", value_name = "NUM")]
    pub maxprocesses: Option<String>,

    /// Only collect tests, don't execute them
    #[arg(long = "collect-only", visible_alias = "co")]
    pub collect_only: bool,

    /// Force pure static AST collection without spawning Python for dynamic parametrize
    #[arg(long = "static-collect")]
    pub static_collect: bool,

    /// Rerun only the tests that failed at the last run
    #[arg(long = "lf", visible_alias = "last-failed")]
    pub last_failed: bool,

    /// Run all tests, but run the last failures first
    #[arg(long = "ff", visible_alias = "failed-first")]
    pub failed_first: bool,

    /// Traceback print mode
    #[arg(long = "tb", value_enum, default_value_t = TbStyle::Short)]
    pub tb: TbStyle,

    /// Create JUnit-XML style report file at given path
    #[arg(long = "junitxml", visible_alias = "junit-xml", value_name = "PATH")]
    pub junitxml: Option<PathBuf>,

    /// Prepend prefix to classnames in JUnit-XML output
    #[arg(
        long = "junitprefix",
        visible_alias = "junit-prefix",
        value_name = "STR"
    )]
    pub junit_prefix: Option<String>,

    /// Override configuration option with "option=value" style (repeatable)
    #[arg(
        short = 'o',
        long = "override-ini",
        value_name = "OPTION",
        action = clap::ArgAction::Append
    )]
    pub override_ini: Vec<String>,

    /// Show N slowest setup/test durations (0 for all)
    #[arg(long = "durations", value_name = "N")]
    pub durations: Option<usize>,

    /// Per-test wall-clock timeout in seconds
    #[arg(long = "timeout", value_name = "SECS")]
    pub timeout: Option<f64>,

    /// Fail tests that take more than this long to run (pytest-fail-slow)
    #[arg(long = "fail-slow", value_name = "DURATION", value_parser = parse_fail_slow_duration)]
    pub fail_slow: Option<f64>,

    /// Fail tests that take more than this long to set up (pytest-fail-slow)
    #[arg(long = "fail-slow-setup", value_name = "DURATION", value_parser = parse_fail_slow_duration)]
    pub fail_slow_setup: Option<f64>,

    /// Number of times to rerun failing tests
    #[arg(long = "reruns", value_name = "N", default_value_t = 0)]
    pub reruns: usize,

    /// Measure coverage for filesystem path or module (repeatable; bare --cov covers rootdir)
    #[arg(
        long = "cov",
        value_name = "PATH",
        num_args = 0..=1,
        default_missing_value = ".",
        action = clap::ArgAction::Append
    )]
    pub cov: Vec<String>,

    /// Coverage report format: term, term-missing, xml[:PATH], json[:PATH], lcov[:PATH], html[:DIR], none
    #[arg(long = "cov-report", value_name = "TYPE", action = clap::ArgAction::Append)]
    pub cov_report: Vec<String>,

    /// Fail if total coverage percentage is under MIN
    #[arg(long = "cov-fail-under", value_name = "MIN")]
    pub cov_fail_under: Option<f64>,

    /// Enable branch coverage tracking
    #[arg(long = "cov-branch")]
    pub cov_branch: bool,

    /// Path to coverage config file (.coveragerc or pyproject.toml)
    #[arg(long = "cov-config", value_name = "PATH")]
    pub cov_config: Option<PathBuf>,

    /// Disable coverage even if enabled via addopts
    #[arg(long = "no-cov")]
    pub no_cov: bool,

    /// Dynamic coverage contexts: "test" records which test phase ran each line (pytest-cov)
    #[arg(long = "cov-context", value_name = "CONTEXT")]
    pub cov_context: Option<String>,

    /// Select tests affected by changes and record new dependency data (pytest-testmon)
    #[arg(long = "testmon")]
    pub testmon: bool,

    /// testmon: record dependency data and run affected tests first, deselecting nothing
    #[arg(long = "testmon-noselect")]
    pub testmon_noselect: bool,

    /// testmon: select affected tests without recording new data
    #[arg(long = "testmon-nocollect")]
    pub testmon_nocollect: bool,

    /// testmon: select affected tests even with -k, -m, --lf or node ids
    #[arg(long = "testmon-forceselect")]
    pub testmon_forceselect: bool,

    /// Turn testmon off, even when enabled from config
    #[arg(long = "no-testmon")]
    pub no_testmon: bool,

    /// testmon: keep separate dependency data per environment name
    #[arg(long = "testmon-env", value_name = "ENV")]
    pub testmon_env: Option<String>,

    /// testmon: don't track subprocesses (kyto never does; accepted for compatibility)
    #[arg(long = "testmon-singleprocess")]
    pub testmon_singleprocess: bool,

    /// Randomize test order and reseed RNGs per test (pytest-randomly compatibility)
    #[arg(long = "randomly")]
    pub randomly: bool,

    /// Seed for test randomization (integer, "default", "last", or string)
    #[arg(long = "randomly-seed", value_name = "SEED")]
    pub randomly_seed: Option<String>,

    /// Do not reorder tests when --randomly / --randomly-seed is active
    #[arg(long = "randomly-dont-reorganize")]
    pub randomly_dont_reorganize: bool,

    /// Do not reset random seeds before each test when --randomly / --randomly-seed is active
    #[arg(long = "randomly-dont-reset-seed")]
    pub randomly_dont_reset_seed: bool,

    /// Randomise test order within buckets (pytest-random-order compatibility)
    #[arg(long = "random-order")]
    pub random_order: bool,

    /// Bucket to shuffle tests within: global, package, module (default), class, parent,
    /// grandparent, none. Turns random order on.
    #[arg(long = "random-order-bucket", value_name = "BUCKET")]
    pub random_order_bucket: Option<String>,

    /// Seed for --random-order. Turns random order on.
    #[arg(long = "random-order-seed", value_name = "SEED")]
    pub random_order_seed: Option<String>,

    /// Path to Python interpreter to use for test workers
    #[arg(long = "python", value_name = "PATH", env = "KYTO_PYTHON")]
    pub python: Option<PathBuf>,

    /// Define root directory for tests
    #[arg(long = "rootdir", value_name = "PATH")]
    pub rootdir: Option<PathBuf>,

    /// Load configuration from specified file
    #[arg(short = 'c', value_name = "FILE")]
    pub config_file: Option<PathBuf>,

    /// Disable discovery and assertion-rewrite caching
    #[arg(long = "no-cache")]
    pub no_cache: bool,

    /// Disable Rust assertion rewriting
    #[arg(long = "no-rewrite")]
    pub no_rewrite: bool,

    /// Print Rust-rewritten Python source for discovered test files and exit
    #[arg(long = "show-rewrite")]
    pub show_rewrite: bool,

    /// Early-load or disable pytest plugins (e.g. -p myplugin, -p no:django)
    #[arg(short = 'p', value_name = "NAME", action = clap::ArgAction::Append)]
    pub plugins: Vec<String>,

    /// Automatic pytest fallback mode: auto, always, or never
    #[arg(long = "fallback", value_enum, env = "KYTO_FALLBACK")]
    pub fallback: Option<FallbackMode>,

    /// Disable automatic fallback to pytest (alias for --fallback=never)
    #[arg(long = "no-fallback")]
    pub no_fallback: bool,

    /// Run the tests with kyto and with pytest, then compare every test outcome
    #[arg(long = "verify")]
    pub verify: bool,

    /// pytest-sugar option, accepted and ignored (kyto keeps its own reporter)
    #[arg(long = "old-summary", hide = true)]
    pub old_summary: bool,

    /// pytest-sugar option, accepted and ignored (kyto keeps its own reporter)
    #[arg(long = "force-sugar", hide = true)]
    pub force_sugar: bool,

    /// pytest-sugar option, accepted and ignored (kyto keeps its own reporter)
    #[arg(long = "sugar-trace-dir", value_name = "DIR", hide = true)]
    pub sugar_trace_dir: Option<String>,

    /// pytest-sugar option, accepted and ignored (kyto keeps its own reporter)
    #[arg(long = "sugar-no-trace", hide = true)]
    pub sugar_no_trace: bool,

    /// pytest-rich option, accepted and ignored (kyto keeps its own reporter)
    #[arg(long = "rich", hide = true)]
    pub rich: bool,

    /// Do not emit GitHub Actions warning annotations (pytest-github-actions-annotate-failures)
    #[arg(long = "exclude-warning-annotations")]
    pub exclude_warning_annotations: bool,

    /// Number of this shard (pytest-shard)
    #[arg(long = "shard-id", value_name = "N", allow_negative_numbers = true)]
    pub shard_id: Option<String>,

    /// Total number of shards (pytest-shard)
    #[arg(long = "num-shards", value_name = "N", allow_negative_numbers = true)]
    pub num_shards: Option<String>,

    /// pytest-split: number of duration-balanced groups
    #[arg(long, value_name = "N", allow_negative_numbers = true)]
    pub splits: Option<String>,

    /// pytest-split: group to execute (one-based)
    #[arg(long = "group", value_name = "N", allow_negative_numbers = true)]
    pub split_group: Option<String>,

    /// pytest-split: duration_based_chunks (default) or least_duration
    #[arg(long, value_name = "ALGORITHM")]
    pub splitting_algorithm: Option<String>,

    /// pytest-split: read/write timings here (default: .test_durations in invocation cwd)
    #[arg(long, value_name = "PATH")]
    pub durations_path: Option<PathBuf>,

    /// pytest-split: store test setup, call and teardown durations
    #[arg(long)]
    pub store_durations: bool,

    /// pytest-split: replace existing timings when storing durations
    #[arg(long)]
    pub clean_durations: bool,

    #[arg(skip)]
    pub split: crate::split::SplitOptions,

    /// Load this .env file, overriding existing environment variables (pytest-dotenv)
    #[arg(long = "envfile", value_name = "PATH")]
    pub envfile: Option<String>,

    /// pytest-recording: VCR.py record mode (default "none")
    #[arg(long = "record-mode", value_name = "MODE", value_parser = ["once", "new_episodes", "none", "all", "rewrite"])]
    pub record_mode: Option<String>,

    /// pytest-recording: block network access except for VCR recording
    #[arg(long = "block-network")]
    pub block_network: bool,

    /// pytest-recording: comma-separated regexes of hosts allowed while the network is blocked
    #[arg(long = "allowed-hosts", value_name = "HOSTS")]
    pub allowed_hosts: Option<String>,

    /// pytest-recording: allow private IP addresses while the network is blocked
    #[arg(long = "allow-private-ips")]
    pub allow_private_ips: bool,

    /// pytest-recording: disable VCR.py integration
    #[arg(long = "disable-recording")]
    pub disable_recording: bool,

    /// pytest-vcr: VCR.py record mode
    #[arg(long = "vcr-record", value_name = "MODE", value_parser = ["once", "new_episodes", "none", "all"])]
    pub vcr_record: Option<String>,

    /// pytest-vcr: deprecated alias of --vcr-record
    #[arg(long = "vcr-record-mode", value_name = "MODE", value_parser = ["once", "new_episodes", "none", "all"])]
    pub vcr_record_mode: Option<String>,

    /// pytest-vcr: run tests without playing back from VCR.py cassettes
    #[arg(long = "disable-vcr")]
    pub disable_vcr: bool,

    /// Active built-in VCR plugin (`recording` or `vcr`), set after the plugin scan.
    #[arg(skip)]
    pub vcr_plugin: Option<String>,

    /// Hypothesis: load in a registered hypothesis.settings profile
    #[arg(long = "hypothesis-profile", value_name = "PROFILE")]
    pub hypothesis_profile: Option<String>,

    /// Hypothesis: override profile with verbosity setting specified
    #[arg(long = "hypothesis-verbosity", value_name = "LEVEL", value_parser = ["quiet", "normal", "verbose", "debug"])]
    pub hypothesis_verbosity: Option<String>,

    /// Hypothesis: print statistics after the test run
    #[arg(long = "hypothesis-show-statistics")]
    pub hypothesis_show_statistics: bool,

    /// Hypothesis: set a seed to use for all Hypothesis tests
    #[arg(long = "hypothesis-seed", value_name = "SEED")]
    pub hypothesis_seed: Option<String>,

    /// Hypothesis: enable the `explain` phase for failing Hypothesis tests
    #[arg(long = "hypothesis-explain")]
    pub hypothesis_explain: bool,

    /// True when the built-in Hypothesis plugin runs, set after the plugin scan.
    #[arg(skip)]
    pub hypothesis_active: bool,

    /// pytest-socket: disable socket.socket by default to block network calls
    #[arg(long = "disable-socket")]
    pub disable_socket: bool,

    /// pytest-socket: force enable socket.socket network calls (override --disable-socket)
    #[arg(long = "force-enable-socket")]
    pub force_enable_socket: bool,

    /// pytest-socket: only allow these comma-separated hosts through socket.socket.connect()
    #[arg(long = "allow-hosts", value_name = "ALLOWED_HOSTS_CSV")]
    pub allow_hosts: Option<String>,

    /// pytest-socket: allow calls to Unix domain sockets
    #[arg(long = "allow-unix-socket")]
    pub allow_unix_socket: bool,

    /// True when the built-in pytest-socket plugin runs, set after the plugin scan.
    #[arg(skip)]
    pub socket_active: bool,

    /// Active built-in HTTP / time mocking plugins (normalized distribution names), set after
    /// the plugin scan.
    #[arg(skip)]
    pub mock_plugins: Vec<String>,

    /// Color terminal output
    #[arg(long = "color", value_enum, default_value_t = ColorWhen::Auto)]
    pub color: ColorWhen,

    /// Custom CLI options not recognized by kyto itself (forwarded to `pytest_addoption`)
    #[arg(skip)]
    pub extra_args: Vec<String>,

    /// Raw unparsed tokens (unknown flags + positionals) when unknown flags were present,
    /// resolved accurately against `pytest_addoption` before test discovery.
    #[arg(skip)]
    pub pending_custom_tokens: Vec<String>,

    /// Explicit targets passed after `--` when unknown flags were also present.
    #[arg(skip)]
    pub forced_targets: Vec<String>,

    /// Full raw CLI arguments (excluding argv[0]), exposed via `config.invocation_params.args`
    #[arg(skip)]
    pub raw_args: Vec<String>,

    /// Set by `kyto doctor`: run every fallback check, print a report, and run no tests.
    #[arg(skip)]
    pub doctor: bool,
}

impl Cli {
    /// Built-in `pytest-recording` / `pytest-vcr` plugin and flags for the worker.
    pub fn vcr_options(&self) -> VcrOptions {
        VcrOptions {
            plugin: self.vcr_plugin.clone(),
            record_mode: self.record_mode.clone(),
            block_network: self.block_network,
            allowed_hosts: self.allowed_hosts.clone(),
            allow_private_ips: self.allow_private_ips,
            disable_recording: self.disable_recording,
            vcr_record: self.vcr_record.clone(),
            vcr_record_mode: self.vcr_record_mode.clone(),
            disable_vcr: self.disable_vcr,
        }
    }

    /// Built-in pytest-socket plugin and flags for the worker.
    pub fn socket_options(&self) -> SocketOptions {
        SocketOptions {
            active: self.socket_active,
            disable_socket: self.disable_socket,
            force_enable_socket: self.force_enable_socket,
            allow_hosts: self.allow_hosts.clone(),
            allow_unix_socket: self.allow_unix_socket,
        }
    }

    /// pytest-socket flags given on the CLI or in addopts.
    pub fn socket_flags(&self) -> Vec<&'static str> {
        let mut out = Vec::new();
        if self.disable_socket {
            out.push("--disable-socket");
        }
        if self.force_enable_socket {
            out.push("--force-enable-socket");
        }
        if self.allow_hosts.is_some() {
            out.push("--allow-hosts");
        }
        if self.allow_unix_socket {
            out.push("--allow-unix-socket");
        }
        out
    }

    /// Built-in Hypothesis plugin and flags for the worker.
    pub fn hypothesis_options(&self) -> HypothesisOptions {
        HypothesisOptions {
            active: self.hypothesis_active,
            profile: self.hypothesis_profile.clone(),
            verbosity: self.hypothesis_verbosity.clone(),
            show_statistics: self.hypothesis_show_statistics,
            seed: self.hypothesis_seed.clone(),
            explain: self.hypothesis_explain,
            verbose: self.verbose,
        }
    }

    /// Hypothesis flags given on the CLI or in addopts.
    pub fn hypothesis_flags(&self) -> Vec<&'static str> {
        let mut out = Vec::new();
        if self.hypothesis_profile.is_some() {
            out.push("--hypothesis-profile");
        }
        if self.hypothesis_verbosity.is_some() {
            out.push("--hypothesis-verbosity");
        }
        if self.hypothesis_show_statistics {
            out.push("--hypothesis-show-statistics");
        }
        if self.hypothesis_seed.is_some() {
            out.push("--hypothesis-seed");
        }
        if self.hypothesis_explain {
            out.push("--hypothesis-explain");
        }
        out
    }

    /// pytest-recording flags given on the CLI or in addopts.
    pub fn recording_flags(&self) -> Vec<&'static str> {
        let mut out = Vec::new();
        if self.record_mode.is_some() {
            out.push("--record-mode");
        }
        if self.block_network {
            out.push("--block-network");
        }
        if self.allowed_hosts.is_some() {
            out.push("--allowed-hosts");
        }
        if self.allow_private_ips {
            out.push("--allow-private-ips");
        }
        if self.disable_recording {
            out.push("--disable-recording");
        }
        out
    }

    /// pytest-vcr flags given on the CLI or in addopts.
    pub fn pytest_vcr_flags(&self) -> Vec<&'static str> {
        let mut out = Vec::new();
        if self.vcr_record.is_some() {
            out.push("--vcr-record");
        }
        if self.vcr_record_mode.is_some() {
            out.push("--vcr-record-mode");
        }
        if self.disable_vcr {
            out.push("--disable-vcr");
        }
        out
    }

    /// Built-in `pytest-django` flags for the worker.
    pub fn django_options(
        &self,
        disabled: bool,
        explicitly_enabled: bool,
        config_fast_db: bool,
        config_fast_pg: bool,
    ) -> DjangoOptions {
        DjangoOptions {
            disabled,
            explicitly_enabled,
            ds: self.ds.clone(),
            dc: self.dc.clone(),
            reuse_db: self.reuse_db,
            create_db: self.create_db,
            nomigrations: self.nomigrations && !self.migrations,
            liveserver: self.liveserver.clone(),
            fail_on_template_vars: self.fail_on_template_vars,
            fast_db: (self.fast_db || config_fast_db) && !self.no_fast_db,
            fast_pg: (self.fast_pg || config_fast_pg) && !self.no_fast_pg,
            fast_pg_socket_dir: None,
            fast_pg_port: None,
            fast_pg_user: None,
            schema_hash: None,
        }
    }

    pub fn effective_maxfail(&self) -> Option<usize> {
        let user = if self.exitfirst {
            Some(1)
        } else {
            self.maxfail
        };
        // Stepwise stops at the first failure, or at the second one with --sw-skip.
        let sw = if !self.stepwise_enabled() {
            None
        } else if self.stepwise_skip {
            Some(2)
        } else {
            Some(1)
        };
        match (user, sw) {
            (Some(a), Some(b)) => Some(a.min(b)),
            (a, b) => a.or(b),
        }
    }

    pub fn stepwise_enabled(&self) -> bool {
        self.stepwise || self.stepwise_skip || self.stepwise_reset
    }

    pub fn effective_capture(&self) -> bool {
        if self.no_capture {
            return false;
        }
        match self.capture {
            Some(CaptureMode::No) => false,
            Some(CaptureMode::Sys) | None => true,
        }
    }

    pub fn resolve_xdist_plan(&self, xdist_disabled: bool) -> Result<XdistPlan, String> {
        if xdist_disabled {
            return Ok(XdistPlan {
                distributed: false,
                workers: 1,
                is_auto: false,
                dist_mode: DistMode::No,
                numprocesses_opt: None,
                maxprocesses_opt: None,
            });
        }

        let parsed_dist = match self.dist.as_deref() {
            Some(raw) => match DistMode::parse_str(raw) {
                Some(m) => Some(m),
                None => {
                    return Err(format!(
                        "argument --dist: invalid choice: {raw:?} (choose from {})",
                        DistMode::VALID_NAMES.join(", ")
                    ));
                }
            },
            None => None,
        };

        let maxprocesses_opt = match self.maxprocesses.as_deref() {
            Some(raw) => {
                let trimmed = raw.trim();
                match trimmed.parse::<usize>() {
                    Ok(n) if n >= 1 => Some(n),
                    _ => {
                        return Err(format!(
                            "argument --maxprocesses: invalid positive integer value: {raw:?}"
                        ));
                    }
                }
            }
            None => None,
        };

        let mut is_auto = false;
        let raw_numprocesses = match self.numprocesses.as_deref() {
            None => None,
            Some(raw) => {
                let trimmed = raw.trim();
                if trimmed.eq_ignore_ascii_case("auto") || trimmed.eq_ignore_ascii_case("logical") {
                    is_auto = true;
                    let cpus = std::thread::available_parallelism()
                        .map(|n| n.get())
                        .unwrap_or(1);
                    Some(cpus.max(1))
                } else {
                    match trimmed.parse::<usize>() {
                        Ok(n) => Some(n),
                        Err(_) => {
                            return Err(format!(
                                "argument -n/--numprocesses: invalid value {raw:?} (expected non-negative integer, 'auto', or 'logical')"
                            ));
                        }
                    }
                }
            }
        };

        if self.pdb || self.trace || parsed_dist == Some(DistMode::No) {
            return Ok(XdistPlan {
                distributed: false,
                workers: 1,
                is_auto: false,
                dist_mode: DistMode::No,
                numprocesses_opt: if raw_numprocesses == Some(0) {
                    Some(0)
                } else {
                    None
                },
                maxprocesses_opt,
            });
        }

        match raw_numprocesses {
            None => Ok(XdistPlan {
                distributed: false,
                workers: 1,
                is_auto: false,
                dist_mode: DistMode::No,
                numprocesses_opt: None,
                maxprocesses_opt,
            }),
            Some(0) => Ok(XdistPlan {
                distributed: false,
                workers: 1,
                is_auto: false,
                dist_mode: DistMode::No,
                numprocesses_opt: Some(0),
                maxprocesses_opt,
            }),
            Some(n) => {
                let workers = maxprocesses_opt.map_or(n, |cap| n.min(cap)).max(1);
                Ok(XdistPlan {
                    distributed: true,
                    workers,
                    is_auto,
                    dist_mode: parsed_dist.unwrap_or(DistMode::Load),
                    numprocesses_opt: Some(workers),
                    maxprocesses_opt,
                })
            }
        }
    }

    pub fn effective_workers(&self) -> usize {
        self.resolve_xdist_plan(false)
            .map(|p| p.workers)
            .unwrap_or(1)
    }

    pub fn effective_show_capture(&self) -> ShowCapture {
        self.show_capture.unwrap_or(ShowCapture::All)
    }

    pub fn interactive_debugger_enabled(&self) -> bool {
        self.pdb || self.trace
    }

    pub fn coverage_enabled(&self) -> bool {
        !self.no_cov && !self.cov.is_empty()
    }

    /// `--cov-context=test` with coverage on.
    pub fn cov_contexts(&self) -> bool {
        self.coverage_enabled() && self.cov_context.as_deref() == Some("test")
    }

    /// pytest-testmon is asked for (and not turned off by `--no-testmon`).
    pub fn testmon_requested(&self) -> bool {
        !self.no_testmon
            && (self.testmon
                || self.testmon_noselect
                || self.testmon_nocollect
                || self.testmon_forceselect)
    }

    pub fn randomly_enabled(&self) -> bool {
        self.randomly || self.randomly_seed.is_some()
    }

    /// pytest-random-order is on with `--random-order` or an explicit bucket or seed.
    pub fn random_order_enabled(&self) -> bool {
        self.random_order || self.random_order_bucket.is_some() || self.random_order_seed.is_some()
    }

    /// True when resolved pytest-random-order options reorder tests (`--random-order-bucket=none`
    /// keeps the order).
    pub fn random_order_shuffles(&self) -> bool {
        self.random_order_seed.is_some()
            && self
                .random_order_bucket
                .as_deref()
                .is_some_and(|b| b != "none")
    }

    pub fn resolve_doctest_report(&self) -> Result<DoctestReport, String> {
        match self.doctest_report.as_deref() {
            None => Ok(DoctestReport::Udiff),
            Some(raw) => DoctestReport::parse_str(raw).ok_or_else(|| {
                format!(
                    "argument --doctest-report: invalid choice: {raw:?} (choose from {})",
                    DoctestReport::VALID_NAMES.join(", ")
                )
            }),
        }
    }

    /// `--shard-id` / `--num-shards` (defaults `0` / `1`). A bad value is a usage error, as with
    /// pytest-shard's `positive_int` argument type; `id >= total` is checked by the caller.
    pub fn resolve_shard(&self) -> Result<ShardPlan, String> {
        Ok(ShardPlan {
            id: parse_positive_int("--shard-id", self.shard_id.as_deref(), 0)?,
            total: parse_positive_int("--num-shards", self.num_shards.as_deref(), 1)?,
        })
    }

    pub fn effective_fallback_mode(&self, config_mode: Option<FallbackMode>) -> FallbackMode {
        if self.show_rewrite || self.no_fallback {
            return FallbackMode::Never;
        }
        self.fallback.or(config_mode).unwrap_or(FallbackMode::Auto)
    }
}

/// pytest-shard's `positive_int`: a non-negative integer, or argparse's usage error text.
fn parse_positive_int(flag: &str, raw: Option<&str>, default: u64) -> Result<u64, String> {
    match raw {
        None => Ok(default),
        Some(s) => s
            .trim()
            .parse::<u64>()
            .map_err(|_| format!("argument {flag}: invalid positive_int value: '{s}'")),
    }
}
