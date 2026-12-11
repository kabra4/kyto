//! Config option types (`KytoConfig`, `CoverageFileConfig`), defaults, and glob builders.

use anyhow::{Context, Result};
use globset::{Glob, GlobSet, GlobSetBuilder};
use std::collections::HashMap;
use std::path::PathBuf;

use super::EnvRule;
use crate::cli::FallbackMode;

#[derive(Debug, Clone, Default)]
pub struct CoverageFileConfig {
    pub source: Vec<String>,
    pub omit: Vec<String>,
    pub include: Vec<String>,
    pub branch: bool,
    pub fail_under: Option<f64>,
    pub show_missing: bool,
    pub skip_covered: bool,
    pub exclude_lines: Vec<String>,
}

#[derive(Debug, Clone)]
pub struct KytoConfig {
    pub rootdir: PathBuf,
    pub config_source: Option<PathBuf>,
    pub testpaths: Vec<String>,
    pub python_files: Vec<String>,
    pub python_classes: Vec<String>,
    pub python_functions: Vec<String>,
    pub norecursedirs: Vec<String>,
    pub pythonpath: Vec<String>,
    pub markers: Vec<String>,
    pub xfail_strict: bool,
    pub timeout: Option<f64>,
    pub addopts: Vec<String>,
    pub env: Vec<EnvRule>,
    pub randomly: bool,
    pub randomly_seed: Option<String>,
    pub filterwarnings: Vec<String>,
    pub import_mode: Option<String>,
    pub log_cli: bool,
    pub log_cli_level: Option<String>,
    pub log_cli_format: Option<String>,
    pub log_cli_date_format: Option<String>,
    pub log_level: Option<String>,
    pub log_format: Option<String>,
    pub log_date_format: Option<String>,
    pub required_plugins: Vec<String>,
    pub fallback: Option<FallbackMode>,
    pub fallback_ignore_plugins: Vec<String>,
    pub asyncio_mode: Option<String>,
    pub asyncio_debug: bool,
    pub asyncio_default_fixture_loop_scope: Option<String>,
    pub asyncio_default_test_loop_scope: Option<String>,
    pub anyio_mode: Option<String>,
    pub doctest_optionflags: Vec<String>,
    pub doctest_encoding: String,
    pub junit_family: Option<String>,
    pub junit_suite_name: Option<String>,
    pub junit_logging: Option<String>,
    pub junit_log_passing_tests: bool,
    pub junit_duration_report: Option<String>,
    pub fast_db: bool,
    pub fast_pg: bool,
    pub ini_values: HashMap<String, serde_json::Value>,
    pub coverage: CoverageFileConfig,
}

impl Default for KytoConfig {
    fn default() -> Self {
        Self {
            rootdir: std::env::current_dir().unwrap_or_else(|_| PathBuf::from(".")),
            config_source: None,
            testpaths: Vec::new(),
            python_files: vec!["test_*.py".into(), "*_test.py".into()],
            python_classes: vec!["Test*".into()],
            python_functions: vec!["test_*".into()],
            norecursedirs: vec![
                ".git".into(),
                ".hg".into(),
                ".svn".into(),
                ".venv".into(),
                "venv".into(),
                "env".into(),
                ".tox".into(),
                ".nox".into(),
                ".mypy_cache".into(),
                ".ruff_cache".into(),
                ".pytest_cache".into(),
                ".kyto_cache".into(),
                "__pycache__".into(),
                "node_modules".into(),
                "build".into(),
                "dist".into(),
                "target".into(),
                "*.egg".into(),
                "*.egg-info".into(),
            ],
            pythonpath: Vec::new(),
            markers: Vec::new(),
            xfail_strict: false,
            timeout: None,
            addopts: Vec::new(),
            env: Vec::new(),
            randomly: false,
            randomly_seed: None,
            filterwarnings: Vec::new(),
            import_mode: None,
            log_cli: false,
            log_cli_level: None,
            log_cli_format: None,
            log_cli_date_format: None,
            log_level: None,
            log_format: None,
            log_date_format: None,
            required_plugins: Vec::new(),
            fallback: None,
            fallback_ignore_plugins: Vec::new(),
            asyncio_mode: None,
            asyncio_debug: false,
            asyncio_default_fixture_loop_scope: None,
            asyncio_default_test_loop_scope: None,
            anyio_mode: None,
            doctest_optionflags: vec!["ELLIPSIS".into()],
            doctest_encoding: "utf-8".into(),
            junit_family: None,
            junit_suite_name: None,
            junit_logging: None,
            junit_log_passing_tests: true,
            junit_duration_report: None,
            fast_db: false,
            fast_pg: false,
            ini_values: HashMap::new(),
            coverage: CoverageFileConfig::default(),
        }
    }
}

impl KytoConfig {
    pub fn build_file_globset(&self) -> Result<GlobSet> {
        build_globset(&self.python_files)
    }

    pub fn build_class_globset(&self) -> Result<GlobSet> {
        build_globset(&self.python_classes)
    }

    pub fn build_function_globset(&self) -> Result<GlobSet> {
        build_globset(&self.python_functions)
    }

    pub fn build_norecurse_globset(&self) -> Result<GlobSet> {
        build_globset(&self.norecursedirs)
    }
}

fn build_globset(patterns: &[String]) -> Result<GlobSet> {
    let mut b = GlobSetBuilder::new();
    for pat in patterns {
        b.add(Glob::new(pat).with_context(|| format!("invalid glob pattern: {pat}"))?);
    }
    Ok(b.build()?)
}
