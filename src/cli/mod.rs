use clap::{CommandFactory, Parser, ValueEnum};
use std::collections::{HashMap, HashSet};
use std::path::PathBuf;

#[derive(Debug, Clone, Copy, PartialEq, Eq, ValueEnum)]
pub enum TbStyle {
    Short,
    Long,
    Line,
    No,
}

impl TbStyle {
    pub fn as_str(&self) -> &'static str {
        match self {
            TbStyle::Short => "short",
            TbStyle::Long => "long",
            TbStyle::Line => "line",
            TbStyle::No => "no",
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, ValueEnum)]
pub enum ColorWhen {
    Auto,
    Yes,
    No,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, ValueEnum)]
pub enum CaptureMode {
    Sys,
    No,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, ValueEnum)]
pub enum ImportMode {
    Prepend,
    Append,
    Importlib,
}

impl ImportMode {
    pub fn as_str(&self) -> &'static str {
        match self {
            ImportMode::Prepend => "prepend",
            ImportMode::Append => "append",
            ImportMode::Importlib => "importlib",
        }
    }

    pub fn parse_str(s: &str) -> Option<Self> {
        match s.trim().to_ascii_lowercase().as_str() {
            "prepend" => Some(ImportMode::Prepend),
            "append" => Some(ImportMode::Append),
            "importlib" => Some(ImportMode::Importlib),
            _ => None,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, ValueEnum)]
pub enum ShowCapture {
    No,
    Stdout,
    Stderr,
    Log,
    All,
}

impl ShowCapture {
    pub fn parse_str(s: &str) -> Option<Self> {
        match s.trim().to_ascii_lowercase().as_str() {
            "no" => Some(ShowCapture::No),
            "stdout" => Some(ShowCapture::Stdout),
            "stderr" => Some(ShowCapture::Stderr),
            "log" => Some(ShowCapture::Log),
            "all" => Some(ShowCapture::All),
            _ => None,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, ValueEnum)]
pub enum FallbackMode {
    Auto,
    Always,
    Never,
}

impl FallbackMode {
    pub fn as_str(&self) -> &'static str {
        match self {
            FallbackMode::Auto => "auto",
            FallbackMode::Always => "always",
            FallbackMode::Never => "never",
        }
    }

    pub fn parse_str(s: &str) -> Option<Self> {
        match s.trim().to_ascii_lowercase().as_str() {
            "auto" | "true" | "1" | "yes" | "on" => Some(FallbackMode::Auto),
            "always" | "force" => Some(FallbackMode::Always),
            "never" | "off" | "false" | "0" | "no" => Some(FallbackMode::Never),
            _ => None,
        }
    }
}

#[derive(Debug, Parser, Clone)]
#[command(
    name = "kyto",
    version,
    about = "A fast, pytest-compatible Python test runner powered by Rust",
    after_help = "Commands:\n  kyto doctor [ARGS]  Check whether the project runs natively or falls back to pytest, and why.\n                      Takes the same arguments as a test run; runs no tests.\n                      Exit: 0 native, 1 needs pytest (falls back, or fallback is off),\n                      2 cannot run (no Python, or pytest missing), 4 usage error, 5 no tests.\n                      A test dir named `doctor` must be passed as `./doctor`."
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

    /// Number of parallel worker processes (integer or "auto")
    #[arg(short = 'n', long = "numprocesses", value_name = "NUM")]
    pub numprocesses: Option<String>,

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
    #[arg(long = "junitxml", value_name = "PATH")]
    pub junitxml: Option<PathBuf>,

    /// Show N slowest setup/test durations (0 for all)
    #[arg(long = "durations", value_name = "N")]
    pub durations: Option<usize>,

    /// Per-test wall-clock timeout in seconds
    #[arg(long = "timeout", value_name = "SECS")]
    pub timeout: Option<f64>,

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

/// Information about a known flag derived directly from `Cli::command()`.
#[derive(Debug, Clone, Copy)]
struct FlagSpec {
    takes_value: bool,
    optional_value: bool,
}

fn known_flag_specs() -> (HashMap<String, FlagSpec>, HashMap<char, FlagSpec>) {
    let cmd = Cli::command();
    let mut longs: HashMap<String, FlagSpec> = HashMap::new();
    let mut shorts: HashMap<char, FlagSpec> = HashMap::new();

    for arg in cmd.get_arguments() {
        let takes_value = arg.get_action().takes_values();
        let optional_value = takes_value
            && arg
                .get_num_args()
                .map(|r| r.min_values() == 0)
                .unwrap_or(false);
        let spec = FlagSpec {
            takes_value,
            optional_value,
        };
        if let Some(l) = arg.get_long() {
            longs.insert(l.to_string(), spec);
        }
        if let Some(aliases) = arg.get_all_aliases() {
            for a in aliases {
                longs.insert(a.to_string(), spec);
            }
        }
        if let Some(s) = arg.get_short() {
            shorts.insert(s, spec);
        }
        if let Some(saliases) = arg.get_all_short_aliases() {
            for s in saliases {
                shorts.insert(s, spec);
            }
        }
    }
    (longs, shorts)
}

/// Heuristic check for whether a CLI token looks like a filesystem path or nodeid target.
pub fn looks_like_target_path(tok: &str) -> bool {
    if tok.starts_with('-') {
        return false;
    }
    let path_part = tok.split_once("::").map(|(p, _)| p).unwrap_or(tok);
    if path_part.is_empty() {
        return false;
    }
    std::path::Path::new(path_part).exists()
}

impl Cli {
    /// Parse CLI arguments from `std::env::args()`, cleanly preserving unknown flags so
    /// `conftest.py`'s `pytest_addoption(parser)` can claim them.
    pub fn parse_with_extra_args() -> Result<Self, clap::Error> {
        let args: Vec<String> = std::env::args().collect();
        Self::parse_from_with_extra_args(&args)
    }

    pub fn parse_from_with_extra_args(raw_argv: &[String]) -> Result<Self, clap::Error> {
        // `kyto doctor [ARGS]`: same arguments as a test run. A test dir named `doctor`
        // must be passed as `./doctor`.
        if raw_argv.get(1).map(String::as_str) == Some("doctor") {
            let mut argv = raw_argv.to_vec();
            argv.remove(1);
            // Parse the rest without re-checking, so `kyto doctor doctor` targets `doctor/`.
            let mut cli = Self::parse_args(&argv)?;
            cli.doctor = true;
            return Ok(cli);
        }
        Self::parse_args(raw_argv)
    }

    fn parse_args(raw_argv: &[String]) -> Result<Self, clap::Error> {
        let raw_tail: Vec<String> = raw_argv.iter().skip(1).cloned().collect();

        // Help and version always go directly to clap.
        let mut before_dashdash = true;
        for tok in &raw_tail {
            if tok == "--" {
                before_dashdash = false;
                continue;
            }
            if before_dashdash && matches!(tok.as_str(), "-h" | "--help" | "-V" | "--version") {
                return Self::try_parse_from(raw_argv);
            }
        }

        // Fast path: if clap parses cleanly with no unknown flags, we're done!
        if let Ok(mut cli) = Self::try_parse_from(raw_argv) {
            cli.raw_args = raw_tail;
            return Ok(cli);
        }

        // Slow path: split known kyto flags from unknown flags + positionals so
        // `pytest_addoption` in conftest.py can parse custom flags accurately.
        let (known_longs, known_shorts) = known_flag_specs();
        let mut known_argv: Vec<String> = vec![raw_argv
            .first()
            .cloned()
            .unwrap_or_else(|| "kyto".to_string())];
        let mut pending_tokens: Vec<String> = Vec::new();
        let mut unknown_flags: Vec<String> = Vec::new();
        let mut candidate_targets: Vec<String> = Vec::new();
        let mut forced_targets: Vec<String> = Vec::new();

        let mut i = 1usize;
        let mut seen_dashdash = false;
        while i < raw_argv.len() {
            let tok = &raw_argv[i];
            if seen_dashdash {
                forced_targets.push(tok.clone());
                i += 1;
                continue;
            }
            if tok == "--" {
                seen_dashdash = true;
                i += 1;
                continue;
            }
            if let Some(rest) = tok.strip_prefix("--") {
                let (name, has_eq) = match rest.split_once('=') {
                    Some((n, _)) => (n, true),
                    None => (rest, false),
                };
                if let Some(spec) = known_longs.get(name) {
                    known_argv.push(tok.clone());
                    if !has_eq && spec.takes_value {
                        if !spec.optional_value {
                            if i + 1 < raw_argv.len() {
                                i += 1;
                                known_argv.push(raw_argv[i].clone());
                            }
                        } else if i + 1 < raw_argv.len() && !raw_argv[i + 1].starts_with('-') {
                            i += 1;
                            known_argv.push(raw_argv[i].clone());
                        }
                    }
                } else {
                    unknown_flags.push(tok.clone());
                    pending_tokens.push(tok.clone());
                }
                i += 1;
                continue;
            }
            if tok.starts_with('-') && tok.len() > 1 {
                let chars: Vec<char> = tok[1..].chars().collect();
                let first = chars[0];
                if let Some(spec) = known_shorts.get(&first) {
                    if spec.takes_value {
                        known_argv.push(tok.clone());
                        if chars.len() == 1 && !spec.optional_value && i + 1 < raw_argv.len() {
                            i += 1;
                            known_argv.push(raw_argv[i].clone());
                        }
                        i += 1;
                        continue;
                    }
                    // All chars must be known non-value short flags (e.g. `-vq`, `-vv`, `-xs`)
                    let all_known_bool = chars.iter().all(|c| {
                        known_shorts
                            .get(c)
                            .map(|s| !s.takes_value)
                            .unwrap_or(false)
                    });
                    if all_known_bool {
                        known_argv.push(tok.clone());
                        i += 1;
                        continue;
                    }
                }
                unknown_flags.push(tok.clone());
                pending_tokens.push(tok.clone());
                i += 1;
                continue;
            }

            // Positional token (could be either a target path or a value for a preceding unknown flag)
            if looks_like_target_path(tok) {
                candidate_targets.push(tok.clone());
            }
            pending_tokens.push(tok.clone());
            i += 1;
        }

        // If no unknown flags were actually present, re-run clap on raw_argv to surface the real error
        // (for instance, invalid enum value or missing required value on a known flag!).
        if unknown_flags.is_empty() {
            return Self::try_parse_from(raw_argv);
        }

        // Parse the known flags first so clap validates them (e.g. invalid --tb=bogus still errors).
        if !forced_targets.is_empty() {
            known_argv.push("--".to_string());
            known_argv.extend(forced_targets.iter().cloned());
        }
        let mut cli = Self::try_parse_from(&known_argv)?;

        // Seed candidate targets so config/conftest discovery can find rootdir & conftests before
        // `pytest_addoption` does exact argparse disambiguation of `pending_custom_tokens`.
        let mut seen_t: HashSet<String> = cli.targets.iter().cloned().collect();
        for t in candidate_targets {
            if seen_t.insert(t.clone()) {
                cli.targets.push(t);
            }
        }
        cli.extra_args = unknown_flags;
        cli.pending_custom_tokens = pending_tokens;
        cli.forced_targets = forced_targets;
        cli.raw_args = raw_tail;
        Ok(cli)
    }

    pub fn effective_maxfail(&self) -> Option<usize> {
        if self.exitfirst {
            Some(1)
        } else {
            self.maxfail
        }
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

    pub fn effective_workers(&self) -> usize {
        if self.pdb || self.trace {
            return 1;
        }
        match self.numprocesses.as_deref() {
            None => 1,
            Some("auto") | Some("logical") => std::thread::available_parallelism()
                .map(|n| n.get())
                .unwrap_or(1),
            Some(s) => s.parse::<usize>().unwrap_or(1).max(1),
        }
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

    pub fn randomly_enabled(&self) -> bool {
        self.randomly || self.randomly_seed.is_some()
    }

    pub fn effective_fallback_mode(&self, config_mode: Option<FallbackMode>) -> FallbackMode {
        if self.show_rewrite || self.no_fallback {
            return FallbackMode::Never;
        }
        self.fallback.or(config_mode).unwrap_or(FallbackMode::Auto)
    }
}

/// A parsed CLI target, splitting `path/to/test.py::Class::method[param]` into file path + optional selector.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TargetSpec {
    pub path: PathBuf,
    pub node_suffix: Option<String>,
}

impl TargetSpec {
    pub fn parse(raw: &str) -> Self {
        if let Some((path_part, rest)) = raw.split_once("::") {
            TargetSpec {
                path: PathBuf::from(path_part),
                node_suffix: Some(rest.to_string()),
            }
        } else {
            TargetSpec {
                path: PathBuf::from(raw),
                node_suffix: None,
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_nodeid_target() {
        let t = TargetSpec::parse("tests/test_math.py::TestAdd::test_one[1-2]");
        assert_eq!(t.path, PathBuf::from("tests/test_math.py"));
        assert_eq!(t.node_suffix.as_deref(), Some("TestAdd::test_one[1-2]"));

        let t2 = TargetSpec::parse("tests/");
        assert_eq!(t2.path, PathBuf::from("tests/"));
        assert_eq!(t2.node_suffix, None);
    }

    #[test]
    fn parses_cov_and_randomly_and_unknown_custom_flags() {
        let argv: Vec<String> = [
            "kyto",
            "-v",
            "--cov=mypkg",
            "--cov-report=term-missing",
            "--cov-fail-under=80",
            "--randomly-seed=1234",
            "--runslow",
            "--env",
            "staging",
            "tests/",
        ]
        .iter()
        .map(|s| s.to_string())
        .collect();

        let cli = Cli::parse_from_with_extra_args(&argv).unwrap();
        assert_eq!(cli.verbose, 1);
        assert_eq!(cli.cov, vec!["mypkg"]);
        assert_eq!(cli.cov_report, vec!["term-missing"]);
        assert_eq!(cli.cov_fail_under, Some(80.0));
        assert_eq!(cli.randomly_seed.as_deref(), Some("1234"));
        assert!(cli.randomly_enabled());
        assert!(cli.coverage_enabled());
        assert_eq!(cli.extra_args, vec!["--runslow", "--env"]);
        assert_eq!(
            cli.pending_custom_tokens,
            vec!["--runslow", "--env", "staging", "tests/"]
        );
    }

    #[test]
    fn doctor_subcommand_sets_flag_and_keeps_args() {
        let argv: Vec<String> = ["kyto", "doctor", "-p", "no:django", "--runslow", "tests/"]
            .iter()
            .map(|s| s.to_string())
            .collect();
        let cli = Cli::parse_from_with_extra_args(&argv).unwrap();
        assert!(cli.doctor);
        assert_eq!(cli.plugins, vec!["no:django"]);
        assert_eq!(cli.extra_args, vec!["--runslow"]);
        assert!(!cli.raw_args.contains(&"doctor".to_string()));

        // `doctor` only counts as a command in first position; `./doctor` is a path.
        let argv: Vec<String> = ["kyto", "./doctor"].iter().map(|s| s.to_string()).collect();
        let cli = Cli::parse_from_with_extra_args(&argv).unwrap();
        assert!(!cli.doctor);
        assert_eq!(cli.targets, vec!["./doctor"]);

        // `kyto doctor doctor` checks the `doctor` dir.
        let argv: Vec<String> = ["kyto", "doctor", "doctor"].iter().map(|s| s.to_string()).collect();
        let cli = Cli::parse_from_with_extra_args(&argv).unwrap();
        assert!(cli.doctor);
        assert_eq!(cli.targets, vec!["doctor"]);
    }

    #[test]
    fn bare_cov_defaults_to_dot() {
        let argv: Vec<String> = ["kyto", "tests/", "--cov"]
            .iter()
            .map(|s| s.to_string())
            .collect();
        let cli = Cli::parse_from_with_extra_args(&argv).unwrap();
        assert_eq!(cli.cov, vec!["."]);
        assert_eq!(cli.targets, vec!["tests/"]);
    }

    #[test]
    fn parses_semantic_parity_flags() {
        let argv: Vec<String> = [
            "kyto",
            "--import-mode=importlib",
            "-W",
            "error",
            "-Wignore::DeprecationWarning",
            "-ra",
            "--show-capture=log",
            "--pdb",
            "--pdbcls=pdb:Pdb",
            "--log-cli-level=INFO",
            "--disable-warnings",
            "tests/",
        ]
        .iter()
        .map(|s| s.to_string())
        .collect();
        let cli = Cli::parse_from_with_extra_args(&argv).unwrap();
        assert_eq!(cli.import_mode, Some(ImportMode::Importlib));
        assert_eq!(
            cli.pythonwarnings,
            vec!["error", "ignore::DeprecationWarning"]
        );
        assert_eq!(cli.report_chars.as_deref(), Some("a"));
        assert_eq!(cli.effective_show_capture(), ShowCapture::Log);
        assert!(cli.pdb);
        assert_eq!(cli.pdbcls.as_deref(), Some("pdb:Pdb"));
        assert_eq!(cli.effective_workers(), 1);
        assert_eq!(cli.log_cli_level.as_deref(), Some("INFO"));
        assert!(cli.disable_warnings);
    }

    #[test]
    fn parses_fallback_and_plugin_flags() {
        let argv: Vec<String> = [
            "kyto",
            "-p",
            "no:django",
            "-pmy_plugin",
            "--fallback=never",
            "tests/",
        ]
        .iter()
        .map(|s| s.to_string())
        .collect();
        let cli = Cli::parse_from_with_extra_args(&argv).unwrap();
        assert_eq!(cli.plugins, vec!["no:django", "my_plugin"]);
        assert_eq!(cli.fallback, Some(FallbackMode::Never));
        assert_eq!(
            cli.effective_fallback_mode(Some(FallbackMode::Always)),
            FallbackMode::Never
        );

        let argv2: Vec<String> = ["kyto", "--no-fallback", "tests/"]
            .iter()
            .map(|s| s.to_string())
            .collect();
        let cli2 = Cli::parse_from_with_extra_args(&argv2).unwrap();
        assert!(cli2.no_fallback);
        assert_eq!(
            cli2.effective_fallback_mode(Some(FallbackMode::Always)),
            FallbackMode::Never
        );
    }
}
