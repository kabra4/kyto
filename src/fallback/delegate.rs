//! Delegation to `pytest`: argument filtering, invocation lookup, and child process run.

use anyhow::Result;
use owo_colors::OwoColorize;
use std::fs;
use std::io::{self, IsTerminal};
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};

use super::{FallbackReason, IN_FALLBACK_ENV};
use crate::cli::{Cli, ColorWhen};
use crate::exit_code;
use crate::worker::{ResolvedPython, find_in_path};

/// Filter `cli.raw_args` into arguments safe to forward verbatim to `pytest`.
/// Strips kyto-only flags (`--python`, `--no-cache`, `--static-collect`, `--randomly`,
/// `--fallback`, `--no-fallback`, `--verify`) and translates `--no-rewrite` to `--assert=plain`.
pub fn build_pytest_args(raw_args: &[String]) -> Vec<String> {
    let mut out = Vec::with_capacity(raw_args.len());
    let mut i = 0usize;
    let mut after_dashdash = false;

    while i < raw_args.len() {
        let tok = &raw_args[i];
        if after_dashdash {
            out.push(tok.clone());
            i += 1;
            continue;
        }
        if tok == "--" {
            after_dashdash = true;
            out.push(tok.clone());
            i += 1;
            continue;
        }
        match tok.as_str() {
            "--python" | "--fallback" => {
                // Skip flag + its value token
                i += 2;
                continue;
            }
            "--no-cache" | "--static-collect" | "--randomly" | "--no-fallback"
            | "--show-rewrite" | "--verify" | "--fast-db" | "--no-fast-db" | "--fast-pg"
            | "--no-fast-pg" => {
                i += 1;
                continue;
            }
            "--no-rewrite" => {
                out.push("--assert=plain".to_string());
                i += 1;
                continue;
            }
            _ => {
                if tok.starts_with("--python=") || tok.starts_with("--fallback=") {
                    i += 1;
                    continue;
                }
                out.push(tok.clone());
                i += 1;
            }
        }
    }

    out
}

/// RAII guard to keep `SIGINT` passthrough enabled while waiting on the delegated `pytest` child.
struct PassthroughGuard {
    flag: Arc<AtomicBool>,
    prev: bool,
}

impl PassthroughGuard {
    fn new(flag: &Arc<AtomicBool>) -> Self {
        let prev = flag.swap(true, Ordering::SeqCst);
        Self {
            flag: Arc::clone(flag),
            prev,
        }
    }
}

impl Drop for PassthroughGuard {
    fn drop(&mut self) {
        self.flag.store(self.prev, Ordering::SeqCst);
    }
}

pub enum PytestInvocation {
    PythonModule(PathBuf),
    Executable(PathBuf),
}

fn python_has_pytest(python_exe: &Path) -> bool {
    Command::new(python_exe)
        .args(["-c", "import pytest"])
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .status()
        .map(|s| s.success())
        .unwrap_or(false)
}

fn same_executable(a: &Path, b: &Path) -> bool {
    match (fs::canonicalize(a), fs::canonicalize(b)) {
        (Ok(ca), Ok(cb)) => ca == cb,
        _ => a == b,
    }
}

pub fn resolve_pytest_invocation(
    resolved_py: Option<&ResolvedPython>,
    pytest_detected_in_env: bool,
) -> std::result::Result<PytestInvocation, String> {
    if let Some(py) = resolved_py {
        if pytest_detected_in_env || python_has_pytest(&py.path) {
            return Ok(PytestInvocation::PythonModule(py.path.clone()));
        }
        // If user explicitly chose a Python or a project venv was active, never silently
        // jump to an unrelated global `pytest` from PATH.
        if py.is_explicit_or_venv() {
            return Err(format!(
                "'pytest' is not installed in {} (install pytest in that environment or re-run with --no-fallback)",
                py.path.display()
            ));
        }
    }

    // For generic system PATH python without pytest (e.g. Homebrew python3 != pytest python),
    // try locating the `pytest` executable on PATH.
    let pytest_name = if cfg!(windows) {
        Path::new("pytest.exe")
    } else {
        Path::new("pytest")
    };
    if let Some(pytest_bin) = find_in_path(pytest_name) {
        if let Ok(self_exe) = std::env::current_exe() {
            if same_executable(&pytest_bin, &self_exe) {
                return Err(
                    "resolved 'pytest' executable points to kyto itself; refusing recursive fallback"
                        .to_string(),
                );
            }
        }
        return Ok(PytestInvocation::Executable(pytest_bin));
    }

    Err(
        "could not find 'pytest' in the target Python environment or PATH (install pytest or re-run with --no-fallback)"
            .to_string(),
    )
}

/// Print a concise diagnostic to stderr and delegate execution cleanly to `pytest`,
/// preserving stdio/TTY, Ctrl+C handling, working directory, and exact exit code.
pub fn delegate_to_pytest(
    cli: &Cli,
    resolved_py: Option<&ResolvedPython>,
    pytest_detected_in_env: bool,
    reason: &FallbackReason,
    in_passthrough: &Arc<AtomicBool>,
) -> Result<i32> {
    if std::env::var(IN_FALLBACK_ENV)
        .map(|v| !v.is_empty())
        .unwrap_or(false)
    {
        eprintln!(
            "kyto: error: recursive fallback detected ({IN_FALLBACK_ENV} is already set); refusing to loop"
        );
        return Ok(exit_code::INTERRUPTED_OR_ERROR);
    }

    let use_color = match cli.color {
        ColorWhen::Yes => true,
        ColorWhen::No => false,
        ColorWhen::Auto => std::env::var_os("NO_COLOR").is_none() && io::stderr().is_terminal(),
    };

    if cli.quiet < 2 {
        let msg = format!("kyto: falling back to pytest ({reason})");
        if use_color {
            eprintln!("{}", msg.yellow());
        } else {
            eprintln!("{msg}");
        }
    }

    let invocation = match resolve_pytest_invocation(resolved_py, pytest_detected_in_env) {
        Ok(inv) => inv,
        Err(err_msg) => {
            eprintln!("kyto: error: {err_msg}");
            return Ok(exit_code::INTERRUPTED_OR_ERROR);
        }
    };

    let forwarded_args = build_pytest_args(&cli.raw_args);
    let mut cmd = match invocation {
        PytestInvocation::PythonModule(ref py_path) => {
            let mut c = Command::new(py_path);
            c.arg("-m").arg("pytest");
            c
        }
        PytestInvocation::Executable(ref pytest_path) => Command::new(pytest_path),
    };

    cmd.args(&forwarded_args)
        .env(IN_FALLBACK_ENV, "1")
        .stdin(Stdio::inherit())
        .stdout(Stdio::inherit())
        .stderr(Stdio::inherit());

    let _guard = PassthroughGuard::new(in_passthrough);
    let mut child = match cmd.spawn() {
        Ok(c) => c,
        Err(err) => {
            eprintln!("kyto: error: failed to launch pytest: {err}");
            return Ok(exit_code::INTERRUPTED_OR_ERROR);
        }
    };

    let status = child.wait()?;
    if let Some(code) = status.code() {
        return Ok(code);
    }

    #[cfg(unix)]
    {
        use std::os::unix::process::ExitStatusExt;
        if let Some(sig) = status.signal() {
            return Ok(128 + sig);
        }
    }

    Ok(exit_code::INTERRUPTED_OR_ERROR)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn strips_kyto_only_flags_and_preserves_pytest_args() {
        let raw: Vec<String> = [
            "-v",
            "--python",
            "/tmp/venv/bin/python",
            "--python=/other/py",
            "--no-cache",
            "--static-collect",
            "--randomly",
            "--no-fallback",
            "--verify",
            "--fast-db",
            "--no-fast-db",
            "--fast-pg",
            "--no-fast-pg",
            "--fallback=always",
            "--fallback",
            "auto",
            "--no-rewrite",
            "-k",
            "test_foo",
            "--ds=myproj.settings",
            "--",
            "--no-cache",
            "tests/test_a.py",
        ]
        .iter()
        .map(|s| s.to_string())
        .collect();

        let forwarded = build_pytest_args(&raw);
        assert_eq!(
            forwarded,
            vec![
                "-v",
                "--assert=plain",
                "-k",
                "test_foo",
                "--ds=myproj.settings",
                "--",
                "--no-cache",
                "tests/test_a.py",
            ]
        );
    }
}
