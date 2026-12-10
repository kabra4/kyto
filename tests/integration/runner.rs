//! Core runs: fixture suite, workers, filters, timeout, reruns, exit codes, nodeid parity.

use std::fs;
use std::process::Command;

use crate::common::{fixture_suite_dir, kyto_bin, temp_dir};

#[test]
fn runs_full_fixture_suite_with_default_python() {
    let out = Command::new(kyto_bin())
        .args(["-v", "--no-cache"])
        .arg(fixture_suite_dir())
        .output()
        .expect("failed to execute kyto");

    let stdout = String::from_utf8_lossy(&out.stdout);
    let stderr = String::from_utf8_lossy(&out.stderr);
    assert!(
        out.status.success(),
        "kyto failed (code={:?}):\nSTDOUT:\n{}\nSTDERR:\n{}",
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
    let out = Command::new(kyto_bin())
        .args(["-n", "4", "--no-cache"])
        .arg(fixture_suite_dir())
        .output()
        .expect("failed to execute kyto");

    let stdout = String::from_utf8_lossy(&out.stdout);
    assert!(out.status.success(), "parallel run failed:\n{stdout}");
    assert!(stdout.contains("39 passed"), "stdout:\n{stdout}");
    assert!(stdout.contains("5 skipped"), "stdout:\n{stdout}");
}

#[test]
fn filters_by_keyword_and_marker_expressions() {
    // -m "slow or db"
    let out_m = Command::new(kyto_bin())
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
    let out_k = Command::new(kyto_bin())
        .args(["-k", "cancel_out or alpha", "-v", "--no-cache"])
        .arg(fixture_suite_dir())
        .output()
        .unwrap();
    let stdout_k = String::from_utf8_lossy(&out_k.stdout);
    assert!(out_k.status.success(), "stdout:\n{stdout_k}");
    assert!(stdout_k.contains("2 passed"), "stdout:\n{stdout_k}");
    assert!(
        stdout_k.contains("test_add[cancel_out]"),
        "stdout:\n{stdout_k}"
    );
    assert!(
        stdout_k.contains("test_parametrized_fixture[alpha]"),
        "stdout:\n{stdout_k}"
    );
}

#[test]
fn timeout_kills_hung_worker_and_continues_remaining_tests() {
    let tmp = temp_dir();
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

    let out = Command::new(kyto_bin())
        .args(["--timeout", "0.4", "-v", "--color=no", "--no-cache"])
        .arg(&test_file)
        .output()
        .unwrap();

    assert_eq!(out.status.code(), Some(1));
    let stdout = String::from_utf8_lossy(&out.stdout);
    assert!(
        stdout.contains("test_fast_before PASSED"),
        "stdout:\n{stdout}"
    );
    assert!(stdout.contains("test_hangs FAILED"), "stdout:\n{stdout}");
    assert!(stdout.contains("TimeoutError"), "stdout:\n{stdout}");
    assert!(
        stdout.contains("test_fast_after PASSED"),
        "stdout:\n{stdout}"
    );
    assert!(stdout.contains("1 failed, 2 passed"), "stdout:\n{stdout}");
}

#[test]
fn reruns_recovers_flaky_test() {
    let tmp = temp_dir();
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

    let out = Command::new(kyto_bin())
        .args(["--reruns", "2", "-v", "--color=no", "--no-cache"])
        .arg(&test_file)
        .output()
        .unwrap();

    let stdout = String::from_utf8_lossy(&out.stdout);
    assert!(
        out.status.success(),
        "flaky test should pass with --reruns 2:\n{stdout}"
    );
    assert!(stdout.contains("1 passed"), "stdout:\n{stdout}");
    assert!(stdout.contains("2 reruns"), "stdout:\n{stdout}");
}

#[test]
fn exitfirst_and_lastfailed_and_junitxml_and_exit_codes() {
    let tmp = temp_dir();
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
    let out_x = Command::new(kyto_bin())
        .args(["-x", "--color=no"])
        .arg(&test_file)
        .output()
        .unwrap();
    assert_eq!(out_x.status.code(), Some(1));
    let stdout_x = String::from_utf8_lossy(&out_x.stdout);
    assert!(
        stdout_x.contains("1 failed, 1 passed"),
        "stdout:\n{stdout_x}"
    );

    // 2. Full run with --junitxml populates lastfailed cache
    let out_full = Command::new(kyto_bin())
        .args(["--color=no", "--junitxml"])
        .arg(&xml_file)
        .arg(&test_file)
        .output()
        .unwrap();
    assert_eq!(out_full.status.code(), Some(1));
    let xml = fs::read_to_string(&xml_file).unwrap();
    assert!(xml.contains("<testsuite name=\"kyto\" tests=\"3\""));
    assert!(xml.contains("failures=\"2\""));
    assert!(xml.contains("test_bad_1"));

    // 3. --lf reruns ONLY the 2 failed tests!
    let out_lf = Command::new(kyto_bin())
        .args(["--lf", "-v", "--color=no"])
        .arg(&test_file)
        .output()
        .unwrap();
    assert_eq!(out_lf.status.code(), Some(1));
    let stdout_lf = String::from_utf8_lossy(&out_lf.stdout);
    assert!(stdout_lf.contains("2 failed"), "stdout:\n{stdout_lf}");
    assert!(!stdout_lf.contains("test_ok_1"), "stdout:\n{stdout_lf}");

    // 4. Exit code 5 when 0 tests collected
    let out_empty = Command::new(kyto_bin())
        .args(["-k", "does_not_match_anything", "--no-cache"])
        .arg(&test_file)
        .output()
        .unwrap();
    assert_eq!(out_empty.status.code(), Some(5));

    // 5. Exit code 4 on invalid -k expression
    let out_bad_expr = Command::new(kyto_bin())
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

    let am_out = Command::new(kyto_bin())
        .args(["--collect-only", "-q", "--no-cache"])
        .arg(&suite)
        .output()
        .unwrap();
    let mut kyto_ids: Vec<String> = String::from_utf8_lossy(&am_out.stdout)
        .lines()
        .filter(|l| l.contains("::"))
        .map(|l| l.trim().to_string())
        .collect();
    kyto_ids.sort();

    assert_eq!(
        kyto_ids, pytest_ids,
        "collected nodeids diverged from pytest!"
    );
}
