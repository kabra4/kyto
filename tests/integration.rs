use std::fs;
use std::path::PathBuf;
use std::process::Command;
use tempfile::TempDir;

fn amerim_bin() -> PathBuf {
    PathBuf::from(env!("CARGO_BIN_EXE_amerim"))
}

fn fixture_suite_dir() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/suite")
}

#[test]
fn runs_full_fixture_suite_with_default_python() {
    let out = Command::new(amerim_bin())
        .args(["-v", "--no-cache"])
        .arg(fixture_suite_dir())
        .output()
        .expect("failed to execute amerim");

    let stdout = String::from_utf8_lossy(&out.stdout);
    let stderr = String::from_utf8_lossy(&out.stderr);
    assert!(
        out.status.success(),
        "amerim failed (code={:?}):\nSTDOUT:\n{}\nSTDERR:\n{}",
        out.status.code(),
        stdout,
        stderr
    );
    assert!(stdout.contains("39 passed"), "stdout:\n{stdout}");
    assert!(stdout.contains("5 skipped"), "stdout:\n{stdout}");
    assert!(stdout.contains("4 xfailed"), "stdout:\n{stdout}");
    assert!(stdout.contains("1 xpassed"), "stdout:\n{stdout}");
}

#[test]
fn runs_parallel_workers_across_modules() {
    let out = Command::new(amerim_bin())
        .args(["-n", "4", "--no-cache"])
        .arg(fixture_suite_dir())
        .output()
        .expect("failed to execute amerim");

    let stdout = String::from_utf8_lossy(&out.stdout);
    assert!(out.status.success(), "parallel run failed:\n{stdout}");
    assert!(stdout.contains("39 passed"), "stdout:\n{stdout}");
    assert!(stdout.contains("5 skipped"), "stdout:\n{stdout}");
}

#[test]
fn filters_by_keyword_and_marker_expressions() {
    // -m "slow or db"
    let out_m = Command::new(amerim_bin())
        .args(["-m", "slow or db", "-v", "--no-cache"])
        .arg(fixture_suite_dir())
        .output()
        .unwrap();
    let stdout_m = String::from_utf8_lossy(&out_m.stdout);
    assert!(out_m.status.success(), "stdout:\n{stdout_m}");
    assert!(stdout_m.contains("2 passed"), "stdout:\n{stdout_m}");
    assert!(stdout_m.contains("test_marked_slow"), "stdout:\n{stdout_m}");
    assert!(stdout_m.contains("test_marked_db"), "stdout:\n{stdout_m}");

    // -k "cancel_out or alpha"
    let out_k = Command::new(amerim_bin())
        .args(["-k", "cancel_out or alpha", "-v", "--no-cache"])
        .arg(fixture_suite_dir())
        .output()
        .unwrap();
    let stdout_k = String::from_utf8_lossy(&out_k.stdout);
    assert!(out_k.status.success(), "stdout:\n{stdout_k}");
    assert!(stdout_k.contains("2 passed"), "stdout:\n{stdout_k}");
    assert!(stdout_k.contains("test_add[cancel_out]"), "stdout:\n{stdout_k}");
    assert!(
        stdout_k.contains("test_parametrized_fixture[alpha]"),
        "stdout:\n{stdout_k}"
    );
}

#[test]
fn rich_assertion_failure_diffs_and_exact_line_numbers() {
    let tmp = TempDir::new().unwrap();
    let test_file = tmp.path().join("test_diffs.py");
    fs::write(
        &test_file,
        r#"def test_dict_diff():
    left = {"a": 1, "b": 2, "only_left": True}
    right = {"a": 1, "b": 99, "only_right": False}
    assert left == right


def test_list_diff():
    xs = [1, 2, 3]
    ys = [1, 4, 3]
    assert xs == ys


def test_multiline_line_number():
    a = 10
    assert (
        a
        == 20
    )
    x = 1  # line 19


def test_after_multiline_line_number():
    val = 42
    assert val == 99  # exact line 24!
"#,
    )
    .unwrap();

    let out = Command::new(amerim_bin())
        .args(["--color=no", "--no-cache"])
        .arg(&test_file)
        .output()
        .unwrap();

    assert_eq!(out.status.code(), Some(1));
    let stdout = String::from_utf8_lossy(&out.stdout);
    assert!(stdout.contains("4 failed"), "stdout:\n{stdout}");
    assert!(stdout.contains("Differing items:"), "stdout:\n{stdout}");
    assert!(stdout.contains("Left contains more items:"), "stdout:\n{stdout}");
    assert!(stdout.contains("At index 1 diff: 2 != 4"), "stdout:\n{stdout}");
    // Exact line number preservation AFTER a multiline assert!
    assert!(
        stdout.contains("test_diffs.py:24: in test_after_multiline_line_number"),
        "line number shifted after multiline assert!\n{stdout}"
    );
    // Original source line shown in traceback (not rewritten internal helper)!
    assert!(stdout.contains("assert val == 99"), "stdout:\n{stdout}");
    assert!(!stdout.contains("__amerim_rt__"), "internal runtime leaked into traceback!\n{stdout}");
}

#[test]
fn timeout_kills_hung_worker_and_continues_remaining_tests() {
    let tmp = TempDir::new().unwrap();
    let test_file = tmp.path().join("test_timeout.py");
    fs::write(
        &test_file,
        r#"import time

def test_fast_before():
    assert 1 + 1 == 2

def test_hangs():
    time.sleep(10)

def test_fast_after():
    assert 2 + 2 == 4
"#,
    )
    .unwrap();

    let out = Command::new(amerim_bin())
        .args(["--timeout", "0.4", "-v", "--color=no", "--no-cache"])
        .arg(&test_file)
        .output()
        .unwrap();

    assert_eq!(out.status.code(), Some(1));
    let stdout = String::from_utf8_lossy(&out.stdout);
    assert!(stdout.contains("test_fast_before PASSED"), "stdout:\n{stdout}");
    assert!(stdout.contains("test_hangs FAILED"), "stdout:\n{stdout}");
    assert!(stdout.contains("TimeoutError"), "stdout:\n{stdout}");
    assert!(stdout.contains("test_fast_after PASSED"), "stdout:\n{stdout}");
    assert!(stdout.contains("1 failed, 2 passed"), "stdout:\n{stdout}");
}

#[test]
fn reruns_recovers_flaky_test() {
    let tmp = TempDir::new().unwrap();
    let counter_file = tmp.path().join("count.txt");
    let test_file = tmp.path().join("test_flaky.py");
    fs::write(
        &test_file,
        format!(
            r#"from pathlib import Path

def test_passes_on_third_try():
    p = Path({:?})
    n = int(p.read_text()) if p.exists() else 0
    n += 1
    p.write_text(str(n))
    assert n >= 3
"#,
            counter_file.to_string_lossy()
        ),
    )
    .unwrap();

    let out = Command::new(amerim_bin())
        .args(["--reruns", "2", "-v", "--color=no", "--no-cache"])
        .arg(&test_file)
        .output()
        .unwrap();

    let stdout = String::from_utf8_lossy(&out.stdout);
    assert!(out.status.success(), "flaky test should pass with --reruns 2:\n{stdout}");
    assert!(stdout.contains("1 passed"), "stdout:\n{stdout}");
    assert!(stdout.contains("2 reruns"), "stdout:\n{stdout}");
}

#[test]
fn exitfirst_and_lastfailed_and_junitxml_and_exit_codes() {
    let tmp = TempDir::new().unwrap();
    let test_file = tmp.path().join("test_flow.py");
    let xml_file = tmp.path().join("report.xml");
    fs::write(
        &test_file,
        r#"def test_ok_1():
    assert True

def test_bad_1():
    assert 1 == 2

def test_bad_2():
    assert 3 == 4
"#,
    )
    .unwrap();

    // 1. -x stops on first failure
    let out_x = Command::new(amerim_bin())
        .args(["-x", "--color=no"])
        .arg(&test_file)
        .output()
        .unwrap();
    assert_eq!(out_x.status.code(), Some(1));
    let stdout_x = String::from_utf8_lossy(&out_x.stdout);
    assert!(stdout_x.contains("1 failed, 1 passed"), "stdout:\n{stdout_x}");

    // 2. Full run with --junitxml populates lastfailed cache
    let out_full = Command::new(amerim_bin())
        .args(["--color=no", "--junitxml"])
        .arg(&xml_file)
        .arg(&test_file)
        .output()
        .unwrap();
    assert_eq!(out_full.status.code(), Some(1));
    let xml = fs::read_to_string(&xml_file).unwrap();
    assert!(xml.contains("<testsuite name=\"amerim\" tests=\"3\""));
    assert!(xml.contains("failures=\"2\""));
    assert!(xml.contains("test_bad_1"));

    // 3. --lf reruns ONLY the 2 failed tests!
    let out_lf = Command::new(amerim_bin())
        .args(["--lf", "-v", "--color=no"])
        .arg(&test_file)
        .output()
        .unwrap();
    assert_eq!(out_lf.status.code(), Some(1));
    let stdout_lf = String::from_utf8_lossy(&out_lf.stdout);
    assert!(stdout_lf.contains("2 failed"), "stdout:\n{stdout_lf}");
    assert!(!stdout_lf.contains("test_ok_1"), "stdout:\n{stdout_lf}");

    // 4. Exit code 5 when 0 tests collected
    let out_empty = Command::new(amerim_bin())
        .args(["-k", "does_not_match_anything", "--no-cache"])
        .arg(&test_file)
        .output()
        .unwrap();
    assert_eq!(out_empty.status.code(), Some(5));

    // 5. Exit code 4 on invalid -k expression
    let out_bad_expr = Command::new(amerim_bin())
        .args(["-k", "(unclosed", "--no-cache"])
        .arg(&test_file)
        .output()
        .unwrap();
    assert_eq!(out_bad_expr.status.code(), Some(4));
}

#[test]
fn exact_nodeid_parity_with_installed_pytest_if_available() {
    let pytest_check = Command::new("pytest").arg("--version").output();
    if pytest_check.is_err() || !pytest_check.unwrap().status.success() {
        return;
    }

    // Use python3.14 if pytest's shebang points there, otherwise default.
    let suite = fixture_suite_dir();
    let py_out = Command::new("pytest")
        .args(["--collect-only", "-q"])
        .current_dir(&suite)
        .output()
        .unwrap();
    let mut pytest_ids: Vec<String> = String::from_utf8_lossy(&py_out.stdout)
        .lines()
        .filter(|l| l.contains("::"))
        .map(|l| l.trim().to_string())
        .collect();
    pytest_ids.sort();

    let am_out = Command::new(amerim_bin())
        .args(["--collect-only", "-q", "--no-cache"])
        .arg(&suite)
        .output()
        .unwrap();
    let mut amerim_ids: Vec<String> = String::from_utf8_lossy(&am_out.stdout)
        .lines()
        .filter(|l| l.contains("::"))
        .map(|l| l.trim().to_string())
        .collect();
    amerim_ids.sort();

    assert_eq!(
        amerim_ids, pytest_ids,
        "collected nodeids diverged from pytest!"
    );
}

#[test]
fn runs_full_suite_over_authenticated_tcp_ipc() {
    let out = Command::new(amerim_bin())
        .env("AMERIM_IPC", "tcp")
        .args(["-n", "4", "-v", "--no-cache"])
        .arg(fixture_suite_dir())
        .output()
        .expect("failed to execute amerim over TCP IPC");

    let stdout = String::from_utf8_lossy(&out.stdout);
    let stderr = String::from_utf8_lossy(&out.stderr);
    assert!(
        out.status.success(),
        "amerim over TCP IPC failed (code={:?}):\nSTDOUT:\n{}\nSTDERR:\n{}",
        out.status.code(),
        stdout,
        stderr
    );
    assert!(stdout.contains("39 passed"), "stdout:\n{stdout}");
    assert!(stdout.contains("5 skipped"), "stdout:\n{stdout}");
    assert!(stdout.contains("4 xfailed"), "stdout:\n{stdout}");
    assert!(stdout.contains("1 xpassed"), "stdout:\n{stdout}");
}

#[cfg(unix)]
#[test]
fn sigint_stops_workers_cleanly_with_partial_summary_and_exit_code_2() {
    use std::process::Stdio;
    use std::time::{Duration, Instant};

    let tmp = TempDir::new().unwrap();
    let worker_pid_file = tmp.path().join("worker.pid");
    let test_file = tmp.path().join("test_interrupt.py");
    fs::write(
        &test_file,
        format!(
            r#"import os, time
from pathlib import Path

def test_fast_first():
    assert 1 + 1 == 2

def test_blocks_forever():
    Path({:?}).write_text(str(os.getpid()))
    time.sleep(30)

def test_never_reached():
    assert False
"#,
            worker_pid_file.to_string_lossy()
        ),
    )
    .unwrap();

    let child = Command::new(amerim_bin())
        .args(["-v", "--color=no", "--no-cache"])
        .arg(&test_file)
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .expect("failed to spawn amerim");

    let amerim_pid = child.id();

    // Wait until test_blocks_forever has written the worker PID (up to 5s).
    let wait_deadline = Instant::now() + Duration::from_secs(5);
    while !worker_pid_file.exists() {
        assert!(
            Instant::now() < wait_deadline,
            "timed out waiting for test_blocks_forever to start"
        );
        std::thread::sleep(Duration::from_millis(20));
    }
    let worker_pid: String = fs::read_to_string(&worker_pid_file)
        .unwrap()
        .trim()
        .to_string();

    // Send SIGINT directly to amerim (simulating Ctrl+C).
    let sig_start = Instant::now();
    let kill_status = Command::new("kill")
        .args(["-INT", &amerim_pid.to_string()])
        .status()
        .expect("failed to run kill -INT");
    assert!(kill_status.success());

    let output = child.wait_with_output().expect("failed to wait for amerim");
    let shutdown_elapsed = sig_start.elapsed();

    let stdout = String::from_utf8_lossy(&output.stdout);
    let stderr = String::from_utf8_lossy(&output.stderr);

    assert!(
        shutdown_elapsed < Duration::from_secs(3),
        "SIGINT shutdown took too long ({:?}):\nSTDOUT:\n{}\nSTDERR:\n{}",
        shutdown_elapsed,
        stdout,
        stderr
    );
    assert_eq!(
        output.status.code(),
        Some(2),
        "expected pytest interrupt exit code 2, got {:?}:\nSTDOUT:\n{}\nSTDERR:\n{}",
        output.status.code(),
        stdout,
        stderr
    );
    assert!(stdout.contains("test_fast_first PASSED"), "stdout:\n{stdout}");
    assert!(stdout.contains("KeyboardInterrupt"), "stdout:\n{stdout}");
    assert!(stdout.contains("(interrupted)"), "stdout:\n{stdout}");
    assert!(stdout.contains("1 passed"), "stdout:\n{stdout}");
    assert!(!stdout.contains("test_never_reached"), "stdout:\n{stdout}");
    assert!(!stdout.contains("WorkerCrashed"), "stdout:\n{stdout}");

    // Verify the child Python worker process is dead (no orphaned processes!).
    std::thread::sleep(Duration::from_millis(50));
    let alive = Command::new("kill")
        .args(["-0", &worker_pid])
        .stderr(Stdio::null())
        .status()
        .map(|s| s.success())
        .unwrap_or(false);
    assert!(
        !alive,
        "orphaned Python worker process (pid={worker_pid}) was left alive after SIGINT!"
    );
}

