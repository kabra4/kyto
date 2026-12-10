//! Native `pytest-github-actions-annotate-failures`: GitHub Actions `::error` / `::warning`
//! workflow commands for failed tests and recorded warnings, printed to stderr.

use std::path::{Component, Path, PathBuf};

use crate::config::canonicalize_lossy;
use crate::protocol::{TestOutcome, TestResultRecord, WarningRecord};

/// Emits workflow commands the way the plugin does: only inside a GitHub Actions job
/// (`GITHUB_ACTIONS=true`), paths joined to `PYTEST_RUN_PATH` and made relative to
/// `GITHUB_WORKSPACE` when they sit inside it.
#[derive(Debug, Clone)]
pub struct GithubAnnotator {
    rootdir: PathBuf,
    cwd: PathBuf,
    run_path: Option<PathBuf>,
    workspace: Option<PathBuf>,
    warnings: bool,
    /// `--tb=long|short`: point at the first traceback entry. With `--tb=line|no` pytest's
    /// report has no traceback entries, so the plugin uses the test's own location.
    use_traceback: bool,
}

impl GithubAnnotator {
    /// Returns `None` unless running inside GitHub Actions.
    pub fn from_env(rootdir: &Path, exclude_warnings: bool, use_traceback: bool) -> Option<Self> {
        if std::env::var("GITHUB_ACTIONS").ok().as_deref() != Some("true") {
            return None;
        }
        let non_empty = |key: &str| {
            std::env::var_os(key)
                .filter(|v| !v.is_empty())
                .map(PathBuf::from)
        };
        Some(Self {
            rootdir: rootdir.to_path_buf(),
            // `rootdir` is canonical (`\\?\C:\...` on Windows); match it so `strip_prefix` works.
            cwd: canonicalize_lossy(
                &std::env::current_dir().unwrap_or_else(|_| rootdir.to_path_buf()),
            ),
            run_path: non_empty("PYTEST_RUN_PATH"),
            workspace: non_empty("GITHUB_WORKSPACE"),
            warnings: !exclude_warnings,
            use_traceback,
        })
    }

    /// Prints an `::error` command per test that failed in its call phase, then a `::warning`
    /// command per recorded warning (unless `--exclude-warning-annotations`). Printed after the
    /// progress line ends, so every command starts its own line as GitHub requires.
    pub fn emit(&self, results: &[TestResultRecord], warnings: &[WarningRecord]) {
        let errors = results.iter().filter_map(|r| self.error_command(r));
        let warns = warnings.iter().filter_map(|w| self.warning_command(w));
        for cmd in errors.chain(warns) {
            eprintln!("{cmd}");
        }
    }

    fn error_command(&self, rec: &TestResultRecord) -> Option<String> {
        // The plugin only handles `when == "call"` failures; setup/teardown errors are skipped.
        if rec.is_subtest || rec.outcome != TestOutcome::Failed || rec.phase != "call" {
            return None;
        }
        let (path, line) = self
            .use_traceback
            .then(|| crash_location(&rec.longrepr))
            .flatten()
            .or_else(|| rec.location.as_deref().and_then(split_path_line))
            .unwrap_or_else(|| {
                let file = rec.nodeid.split("::").next().unwrap_or(&rec.nodeid);
                (file.to_string(), None)
            });
        let mut message = head_line(&rec.nodeid);
        if !rec.message.is_empty() {
            // pytest's crash message (`exconly(tryshort=True)`) drops the prefix of rewritten asserts.
            let crash = rec
                .message
                .strip_prefix("AssertionError: ")
                .filter(|m| m.starts_with("assert "))
                .unwrap_or(&rec.message);
            message.push_str("\n\n");
            message.push_str(crash);
        }
        // kyto paths are relative to rootdir; the plugin works with cwd-relative paths.
        let file = self.compute_path(&self.rootdir.join(path));
        Some(build_command("error", &file, line, &message))
    }

    fn warning_command(&self, w: &WarningRecord) -> Option<String> {
        if !self.warnings {
            return None;
        }
        let line = (w.lineno > 0).then_some(w.lineno);
        let file = self.compute_path(&self.cwd.join(&w.filename));
        Some(build_command("warning", &file, line, &w.message))
    }

    /// The plugin's `compute_path`, applied to an absolute path.
    fn compute_path(&self, abs: &Path) -> String {
        let abs = canonicalize_lossy(&normalize(abs));
        let mut path = relative_to(&abs, &self.cwd).unwrap_or_else(|| abs.clone());
        if let Some(run_path) = &self.run_path {
            path = run_path.join(path);
        }
        if let Some(ws) = &self.workspace {
            let full = canonicalize_lossy(&normalize(&self.cwd.join(&path)));
            let ws = canonicalize_lossy(&normalize(ws));
            if let Some(rel) = full.strip_prefix(&ws).ok().map(Path::to_path_buf) {
                path = rel;
            }
        }
        to_slash(&path)
    }
}

fn build_command(kind: &str, file: &str, line: Option<usize>, message: &str) -> String {
    let mut props = format!("file={}", escape_property(file));
    if let Some(line) = line {
        props.push_str(&format!(",line={line}"));
    }
    format!("::{kind} {props}::{}", escape_data(message))
}

/// `TestReport.head_line` for Python items: the node path after the file, joined by `.`.
fn head_line(nodeid: &str) -> String {
    match nodeid.split_once("::") {
        Some((_, rest)) if !rest.is_empty() => rest.replace("::", "."),
        _ => "test".to_string(),
    }
}

/// File and line of the first traceback entry in a kyto longrepr (`path:line: in func` for
/// `--tb=long|short`, `path:line: Error` for `--tb=line`).
fn crash_location(longrepr: &str) -> Option<(String, Option<usize>)> {
    longrepr.lines().find_map(|line| {
        if line.starts_with(char::is_whitespace) || line.starts_with("E ") || line.starts_with('>')
        {
            return None;
        }
        let (path, line_no) = split_frame_header(line)?;
        Some((path.to_string(), Some(line_no)))
    })
}

/// Splits `path:123: rest` into `(path, 123)`; `path` may hold a drive letter (`C:\x.py`).
fn split_frame_header(line: &str) -> Option<(&str, usize)> {
    let bytes = line.as_bytes();
    let mut start = 0;
    while let Some(off) = line[start..].find(':') {
        let colon = start + off;
        let digits_end = bytes[colon + 1..]
            .iter()
            .position(|b| !b.is_ascii_digit())
            .map(|p| colon + 1 + p)
            .unwrap_or(bytes.len());
        if colon > 0
            && digits_end > colon + 1
            && line[digits_end..].starts_with(": ")
            && let Ok(n) = line[colon + 1..digits_end].parse::<usize>()
        {
            return Some((&line[..colon], n));
        }
        start = colon + 1;
    }
    None
}

/// Splits a record `location` (`rel_path:line`).
fn split_path_line(loc: &str) -> Option<(String, Option<usize>)> {
    let (path, line) = loc.rsplit_once(':')?;
    let line = line.parse::<usize>().ok()?;
    Some((path.to_string(), Some(line)))
}

fn escape_data(s: &str) -> String {
    s.replace('%', "%25")
        .replace('\r', "%0D")
        .replace('\n', "%0A")
}

fn escape_property(s: &str) -> String {
    escape_data(s).replace(':', "%3A").replace(',', "%2C")
}

/// Lexically resolves `.` and `..` (like `os.path.abspath`, without touching the filesystem).
fn normalize(path: &Path) -> PathBuf {
    let mut out = PathBuf::new();
    for comp in path.components() {
        match comp {
            Component::CurDir => {}
            Component::ParentDir => {
                if !out.pop() {
                    out.push("..");
                }
            }
            other => out.push(other),
        }
    }
    out
}

/// `os.path.relpath(path, base)` when `path` is inside `base`, else `None`.
fn relative_to(path: &Path, base: &Path) -> Option<PathBuf> {
    path.strip_prefix(normalize(base)).ok().map(|p| {
        if p.as_os_str().is_empty() {
            PathBuf::from(".")
        } else {
            p.to_path_buf()
        }
    })
}

fn to_slash(path: &Path) -> String {
    let s = path.to_string_lossy();
    if cfg!(windows) {
        // Drop the verbatim prefix `canonicalize` adds, as `os.path` paths never carry it.
        let s = s.strip_prefix(r"\\?\").unwrap_or(&s);
        s.replace('\\', "/")
    } else {
        s.into_owned()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn annotator(cwd: &str, run_path: Option<&str>, workspace: Option<&str>) -> GithubAnnotator {
        GithubAnnotator {
            rootdir: PathBuf::from(cwd),
            cwd: PathBuf::from(cwd),
            run_path: run_path.map(PathBuf::from),
            workspace: workspace.map(PathBuf::from),
            warnings: true,
            use_traceback: true,
        }
    }

    fn failed(nodeid: &str, longrepr: &str, message: &str) -> TestResultRecord {
        TestResultRecord {
            nodeid: nodeid.to_string(),
            outcome: TestOutcome::Failed,
            duration_ms: 0.0,
            setup_duration_ms: 0.0,
            teardown_duration_ms: 0.0,
            phase: "call".to_string(),
            message: message.to_string(),
            longrepr: longrepr.to_string(),
            stdout: String::new(),
            stderr: String::new(),
            caplog: String::new(),
            reruns: 0,
            reason: None,
            location: Some("tests/test_a.py:3".to_string()),
            is_subtest: false,
            subtest_context: None,
            subtest_passed_count: 0,
            user_properties: Vec::new(),
            xml_attributes: Vec::new(),
            sections: Vec::new(),
            report_extras: Vec::new(),
        }
    }

    #[test]
    fn escapes_like_the_plugin() {
        assert_eq!(escape_data("a%b\r\nc"), "a%25b%0D%0Ac");
        assert_eq!(escape_property("C:\\a,b"), "C%3A\\a%2Cb");
    }

    #[test]
    fn error_uses_first_traceback_entry() {
        let a = annotator("/repo", None, None);
        let rec = failed(
            "tests/test_a.py::TestX::test_y[1]",
            "tests/test_a.py:7: in test_y\n    assert 1 == 2\nE   AssertionError: assert 1 == 2",
            "AssertionError: assert 1 == 2",
        );
        assert_eq!(
            a.error_command(&rec).unwrap(),
            "::error file=tests/test_a.py,line=7::TestX.test_y[1]%0A%0Aassert 1 == 2"
        );
    }

    #[test]
    fn keeps_assertion_error_prefix_for_explicit_raises() {
        let a = annotator("/repo", None, None);
        let rec = failed("t.py::test", "", "AssertionError: custom");
        assert!(
            a.error_command(&rec)
                .unwrap()
                .ends_with("::test%0A%0AAssertionError: custom")
        );
    }

    #[test]
    fn tb_line_and_no_use_the_test_location() {
        let mut a = annotator("/repo", None, None);
        a.use_traceback = false;
        let rec = failed(
            "tests/test_a.py::test_y",
            "tests/test_a.py:9: AssertionError",
            "x",
        );
        assert!(
            a.error_command(&rec)
                .unwrap()
                .starts_with("::error file=tests/test_a.py,line=3::")
        );
    }

    #[test]
    fn error_falls_back_to_test_location_without_traceback() {
        let a = annotator("/repo", None, None);
        let rec = failed("tests/test_a.py::test_y", "", "boom");
        assert_eq!(
            a.error_command(&rec).unwrap(),
            "::error file=tests/test_a.py,line=3::test_y%0A%0Aboom"
        );
    }

    #[test]
    fn skips_non_call_failures_and_other_outcomes() {
        let a = annotator("/repo", None, None);
        let mut rec = failed("t.py::test", "", "x");
        rec.phase = "setup".to_string();
        assert!(a.error_command(&rec).is_none());
        let mut rec = failed("t.py::test", "", "x");
        rec.outcome = TestOutcome::Error;
        assert!(a.error_command(&rec).is_none());
        let mut rec = failed("t.py::test", "", "x");
        rec.outcome = TestOutcome::Passed;
        assert!(a.error_command(&rec).is_none());
    }

    #[test]
    fn applies_run_path_and_workspace() {
        let a = annotator("/ws/pkg", Some("sub"), Some("/ws"));
        let rec = failed("tests/t.py::test", "tests/t.py:2: in test", "x");
        assert!(
            a.error_command(&rec)
                .unwrap()
                .starts_with("::error file=pkg/sub/tests/t.py,line=2::")
        );
    }

    #[test]
    fn warnings_respect_exclude_flag() {
        let mut a = annotator("/repo", None, None);
        let w = WarningRecord {
            nodeid: "t.py::test".to_string(),
            filename: "/repo/t.py".to_string(),
            lineno: 5,
            category: "UserWarning".to_string(),
            message: "careful: x".to_string(),
            source_line: String::new(),
        };
        assert_eq!(
            a.warning_command(&w).unwrap(),
            "::warning file=t.py,line=5::careful: x"
        );
        a.warnings = false;
        assert!(a.warning_command(&w).is_none());
    }

    #[test]
    fn frame_header_handles_drive_letters() {
        assert_eq!(
            split_frame_header("C:\\x\\t.py:12: in f"),
            Some(("C:\\x\\t.py", 12))
        );
        assert_eq!(split_frame_header("no location here"), None);
    }
}
