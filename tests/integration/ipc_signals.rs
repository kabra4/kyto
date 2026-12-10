//! TCP IPC transport and SIGINT handling.

use std::fs;
use std::process::Command;

use crate::common::{fixture_suite_dir, kyto_bin, temp_dir};

#[test]
fn runs_full_suite_over_authenticated_tcp_ipc() {
    let out = Command::new(kyto_bin())
        .env("KYTO_IPC", "tcp")
        .args(["-n", "4", "-v", "--no-cache"])
        .arg(fixture_suite_dir())
        .output()
        .expect("failed to execute kyto over TCP IPC");

    let stdout = String::from_utf8_lossy(&out.stdout);
    let stderr = String::from_utf8_lossy(&out.stderr);
    assert!(
        out.status.success(),
        "kyto over TCP IPC failed (code={:?}):\nSTDOUT:\n{}\nSTDERR:\n{}",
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

    let tmp = temp_dir();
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

    let child = Command::new(kyto_bin())
        .args(["-v", "--color=no", "--no-cache"])
        .arg(&test_file)
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .expect("failed to spawn kyto");

    let kyto_pid = child.id();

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

    // Send SIGINT directly to kyto (simulating Ctrl+C).
    let sig_start = Instant::now();
    let kill_status = Command::new("kill")
        .args(["-INT", &kyto_pid.to_string()])
        .status()
        .expect("failed to run kill -INT");
    assert!(kill_status.success());

    let output = child.wait_with_output().expect("failed to wait for kyto");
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
    assert!(
        stdout.contains("test_fast_first PASSED"),
        "stdout:\n{stdout}"
    );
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
