//! Shared helpers: kyto binary, temp dirs, fixture suite, pytest lookup.

use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;
use tempfile::TempDir;

pub(crate) fn kyto_bin() -> PathBuf {
    PathBuf::from(env!("CARGO_BIN_EXE_kyto"))
}

/// Test temp dir. Two Windows CI quirks:
/// - `%TEMP%` is an 8.3 short path (`C:\Users\RUNNER~1\...`) that pytest can't match
///   against its collected `Dir` nodes, so use the canonical long path.
/// - pytest lists the target's parent dir while collecting; a shared `%TEMP%` has entries
///   that parallel tests delete mid-scan (`FileNotFoundError`). So each dir gets its own
///   private parent.
pub(crate) struct TestDir {
    // Fields drop in order: the dir goes before its parent.
    dir: TempDir,
    _parent: TempDir,
}

impl TestDir {
    pub(crate) fn path(&self) -> &std::path::Path {
        self.dir.path()
    }
}

pub(crate) fn temp_dir() -> TestDir {
    let base = std::env::temp_dir();
    let base = fs::canonicalize(&base).unwrap_or(base);
    #[cfg(windows)]
    let base = match base.to_str().and_then(|s| s.strip_prefix(r"\\?\")) {
        Some(stripped) => PathBuf::from(stripped),
        None => base,
    };
    let parent = tempfile::Builder::new()
        .prefix("kyto-it-")
        .tempdir_in(base)
        .unwrap();
    let dir = TempDir::new_in(parent.path()).unwrap();
    TestDir {
        dir,
        _parent: parent,
    }
}

pub(crate) fn fixture_suite_dir() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/suite")
}

/// Cross-platform helper to find a Python interpreter that has real `pytest` installed.
pub(crate) fn find_pytest_python() -> Option<String> {
    let candidates: &[&str] = if cfg!(windows) {
        &["python", "python3", "py"]
    } else {
        &["python3", "python"]
    };
    for cand in candidates {
        if let Ok(out) = Command::new(cand)
            .args(["-c", "import sys, pytest; print(sys.executable)"])
            .output()
        {
            if out.status.success() {
                let p = String::from_utf8_lossy(&out.stdout).trim().to_string();
                if !p.is_empty() && std::path::Path::new(&p).is_file() {
                    return Some(p);
                }
            }
        }
    }
    #[cfg(unix)]
    {
        if let Ok(wout) = Command::new("which").arg("pytest").output() {
            if wout.status.success() {
                let pytest_script = String::from_utf8_lossy(&wout.stdout).trim().to_string();
                if let Ok(contents) = fs::read_to_string(&pytest_script) {
                    if let Some(first_line) = contents.lines().next() {
                        if let Some(shebang_py) = first_line.strip_prefix("#!") {
                            let py_exe = shebang_py.split_whitespace().next().unwrap_or("");
                            if !py_exe.is_empty() && std::path::Path::new(py_exe).is_file() {
                                return Some(py_exe.to_string());
                            }
                        }
                    }
                }
            }
        }
    }
    None
}

/// kyto run with `dir` as cwd. On Windows CI the repo is on D: and %TEMP% on C:, so with the
/// repo as cwd a delegated pytest picks the repo as rootdir and walks C:\...\Temp, where
/// parallel tests delete dirs (`FileNotFoundError` during collection).
pub(crate) fn kyto_in(dir: &Path) -> Command {
    let mut cmd = Command::new(kyto_bin());
    cmd.current_dir(dir);
    cmd
}
