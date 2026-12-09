//! `kyto doctor`: tell whether a project runs natively or falls back to pytest, and why.
//!
//! `run()` walks the same path as a real test run and stops where it would delegate to pytest
//! (or start workers). This module only formats what it found.

use std::fmt::Write as _;
use std::path::Path;

use crate::cli::FallbackMode;
use crate::config::KytoConfig;
use crate::fallback::{
    FallbackReason, PluginContext, PluginScanResult, PluginTier, classify_plugin,
};
use crate::worker::{PythonSource, ResolvedPython};

/// Exit code when kyto falls back to pytest (or would, but fallback is disabled).
pub const EXIT_FALLBACK: i32 = 1;

/// What `run()` knew when it reached a verdict.
pub struct Facts<'a> {
    pub config: &'a KytoConfig,
    pub python: Option<&'a ResolvedPython>,
    pub plugin_scan: &'a PluginScanResult,
    pub pctx: &'a PluginContext,
    pub mode: FallbackMode,
}

pub enum Verdict<'a> {
    Native { tests: usize, files: usize },
    Fallback(&'a FallbackReason),
}

/// Print the report to stdout and return the process exit code.
pub fn report(facts: &Facts, verdict: Verdict) -> i32 {
    let (text, code) = render(facts, &verdict);
    print!("{text}");
    code
}

pub fn render(facts: &Facts, verdict: &Verdict) -> (String, i32) {
    let mut out = String::new();
    let cfg = facts.config;
    let _ = writeln!(out, "kyto doctor\n");
    row(&mut out, "rootdir", &cfg.rootdir.display().to_string());
    row(
        &mut out,
        "config",
        &cfg.config_source
            .as_deref()
            .map(|p| relative(p, &cfg.rootdir))
            .unwrap_or_else(|| "none".to_string()),
    );
    row(
        &mut out,
        "python",
        &facts
            .python
            .map(|py| format!("{} ({})", py.path.display(), source_label(&py.source)))
            .unwrap_or_else(|| "not found".to_string()),
    );
    row(
        &mut out,
        "pytest",
        if facts.plugin_scan.pytest_detected {
            "installed"
        } else {
            "not found (needed only for fallback)"
        },
    );
    row(&mut out, "fallback", facts.mode.as_str());
    write_plugins(&mut out, facts);
    out.push('\n');

    let code = match verdict {
        Verdict::Native { tests, files } => {
            let _ = writeln!(
                out,
                "Result: runs natively with kyto ({} in {})",
                plural(*tests, "test"),
                plural(*files, "file")
            );
            let _ = writeln!(
                out,
                "  Note: kyto also checks conftest.py at import time (plugins registered at runtime,\n        custom hookspecs). Those can still switch a run to pytest."
            );
            0
        }
        Verdict::Fallback(reason) if facts.mode == FallbackMode::Never => {
            let _ = writeln!(
                out,
                "Result: needs pytest, but fallback is off; kyto runs natively anyway"
            );
            let _ = writeln!(out, "  Why:  {reason}");
            let _ = writeln!(
                out,
                "  Risk: tests that use this feature may fail or behave differently."
            );
            EXIT_FALLBACK
        }
        Verdict::Fallback(reason) => {
            let _ = writeln!(out, "Result: falls back to pytest");
            let _ = writeln!(out, "  Why:  {reason}");
            if facts.mode == FallbackMode::Auto {
                let _ = writeln!(
                    out,
                    "  Fix:  remove the cause above, or skip an unused plugin with `-p no:NAME` or\n        [tool.kyto] fallback_ignore_plugins = [\"NAME\"]. `--fallback=never` forces kyto."
                );
            }
            EXIT_FALLBACK
        }
    };
    (out, code)
}

fn write_plugins(out: &mut String, facts: &Facts) {
    let mut plugins: Vec<(String, &'static str)> = facts
        .plugin_scan
        .installed
        .iter()
        .map(|p| {
            let name = if p.dist_name.is_empty() {
                p.entry_point.clone()
            } else {
                p.dist_name.clone()
            };
            let status = if facts.pctx.is_suppressed(&p.entry_point, &p.dist_name) {
                "ignored"
            } else {
                match classify_plugin(&p.entry_point, &p.dist_name) {
                    PluginTier::Builtin => "built into kyto",
                    PluginTier::Dormant => "needs pytest only when tests use it",
                    PluginTier::Eager => "needs pytest",
                }
            };
            (name, status)
        })
        .collect();
    plugins.sort();
    plugins.dedup();
    if plugins.is_empty() {
        row(out, "plugins", "none");
        return;
    }
    let width = plugins.iter().map(|(n, _)| n.len()).max().unwrap_or(0);
    for (i, (name, status)) in plugins.iter().enumerate() {
        let label = if i == 0 { "plugins" } else { "" };
        row(out, label, &format!("{name:<width$}  {status}"));
    }
}

fn plural(n: usize, word: &str) -> String {
    if n == 1 {
        format!("1 {word}")
    } else {
        format!("{n} {word}s")
    }
}

fn row(out: &mut String, label: &str, value: &str) {
    let _ = writeln!(out, "  {label:<9} {value}");
}

fn relative(path: &Path, root: &Path) -> String {
    path.strip_prefix(root)
        .unwrap_or(path)
        .display()
        .to_string()
}

fn source_label(source: &PythonSource) -> &'static str {
    match source {
        PythonSource::Explicit => "--python",
        PythonSource::ActiveVenv => "active venv",
        PythonSource::LocalVenv => "project venv",
        PythonSource::SiblingVenv => "sibling venv",
        PythonSource::SystemPath => "PATH",
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::fallback::InstalledPlugin;
    use std::path::PathBuf;

    fn plugin(ep: &str, dist: &str) -> InstalledPlugin {
        InstalledPlugin {
            entry_point: ep.into(),
            value: format!("{ep}.plugin"),
            dist_name: dist.into(),
        }
    }

    fn facts<'a>(
        cfg: &'a KytoConfig,
        scan: &'a PluginScanResult,
        pctx: &'a PluginContext,
        mode: FallbackMode,
    ) -> Facts<'a> {
        Facts {
            config: cfg,
            python: None,
            plugin_scan: scan,
            pctx,
            mode,
        }
    }

    #[test]
    fn native_report_lists_plugins_and_exits_zero() {
        let cfg = KytoConfig {
            rootdir: PathBuf::from("/proj"),
            config_source: Some(PathBuf::from("/proj/pyproject.toml")),
            ..KytoConfig::default()
        };
        let scan = PluginScanResult {
            installed: vec![
                plugin("pytest_cov", "pytest-cov"),
                plugin("acme", "acme-plugin"),
            ],
            site_packages: Vec::new(),
            pytest_detected: true,
        };
        let mut pctx = PluginContext::default();
        pctx.ignored_plugins.insert("acme-plugin".into());
        let (text, code) = render(
            &facts(&cfg, &scan, &pctx, FallbackMode::Auto),
            &Verdict::Native { tests: 3, files: 2 },
        );
        assert_eq!(code, 0);
        assert!(text.contains("config    pyproject.toml"), "{text}");
        assert!(text.contains("python    not found"), "{text}");
        assert!(text.contains("pytest-cov   built into kyto"), "{text}");
        assert!(text.contains("acme-plugin  ignored"), "{text}");
        assert!(
            text.contains("runs natively with kyto (3 tests in 2 files)"),
            "{text}"
        );
    }

    #[test]
    fn fallback_report_gives_reason_and_fix() {
        let cfg = KytoConfig::default();
        let scan = PluginScanResult::default();
        let pctx = PluginContext::default();
        let reason = FallbackReason::new("unsupported pytest plugin 'acme' is installed");
        let (text, code) = render(
            &facts(&cfg, &scan, &pctx, FallbackMode::Auto),
            &Verdict::Fallback(&reason),
        );
        assert_eq!(code, EXIT_FALLBACK);
        assert!(text.contains("pytest    not found"), "{text}");
        assert!(text.contains("plugins   none"), "{text}");
        assert!(text.contains("Result: falls back to pytest"), "{text}");
        assert!(
            text.contains("Why:  unsupported pytest plugin 'acme'"),
            "{text}"
        );
        assert!(text.contains("fallback_ignore_plugins"), "{text}");
    }

    #[test]
    fn fallback_off_report_warns_of_risk() {
        let cfg = KytoConfig::default();
        let scan = PluginScanResult::default();
        let pctx = PluginContext::default();
        let reason = FallbackReason::new("--doctest-modules is not supported");
        let (text, code) = render(
            &facts(&cfg, &scan, &pctx, FallbackMode::Never),
            &Verdict::Fallback(&reason),
        );
        assert_eq!(code, EXIT_FALLBACK);
        assert!(text.contains("fallback is off"), "{text}");
        assert!(text.contains("Risk:"), "{text}");
        assert!(!text.contains("Fix:"), "{text}");
    }
}
