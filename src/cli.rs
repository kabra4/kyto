use clap::{Parser, ValueEnum};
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

#[derive(Debug, Parser, Clone)]
#[command(
    name = "amerim",
    version,
    about = "A fast, pytest-compatible Python test runner powered by Rust"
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

    /// Path to Python interpreter to use for test workers
    #[arg(long = "python", value_name = "PATH", env = "AMERIM_PYTHON")]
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

    /// Color terminal output
    #[arg(long = "color", value_enum, default_value_t = ColorWhen::Auto)]
    pub color: ColorWhen,
}

impl Cli {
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
        match self.numprocesses.as_deref() {
            None => 1,
            Some("auto") | Some("logical") => std::thread::available_parallelism()
                .map(|n| n.get())
                .unwrap_or(1),
            Some(s) => s.parse::<usize>().unwrap_or(1).max(1),
        }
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
}
