//! pdb, report chars, live logs and captured output.

use std::fs;
use std::process::Command;

use crate::common::{kyto_bin, temp_dir};

#[test]
fn interactive_pdb_breakpoint_report_chars_live_logs_and_show_capture() {
    use std::io::Write;
    use std::process::Stdio;

    // 1. `-r` summary flags (`-ra`, `-rP`, `-rN`), `--log-cli-level`, and `--show-capture`
    let tmp = temp_dir();
    fs::write(
        tmp.path().join("test_reporting.py"),
        r#"import logging
import sys
import pytest

log = logging.getLogger("demo.app")

def test_pass_with_output():
    print("PASS_STDOUT_MARKER")
    log.info("LIVE_INFO_PASS_MARKER")
    assert True

def test_fail_with_all_captures():
    print("FAIL_STDOUT_MARKER")
    print("FAIL_STDERR_MARKER", file=sys.stderr)
    log.warning("FAIL_LOG_MARKER")
    assert 1 == 2

@pytest.mark.skip(reason="skip_reason_abc")
def test_skipped_case():
    pass

@pytest.mark.xfail(reason="xfail_reason_xyz")
def test_xfail_case():
    assert False

@pytest.mark.xfail(reason="xpass_reason_123")
def test_xpass_case():
    assert True
"#,
    )
    .unwrap();

    // `-ra` shows FAILED, SKIPPED (with reason), XFAIL (with reason), XPASS (with reason)
    let out_ra = Command::new(kyto_bin())
        .args(["-ra", "--color=no", "--no-cache"])
        .arg(tmp.path())
        .output()
        .unwrap();
    assert_eq!(out_ra.status.code(), Some(1));
    let s_ra = String::from_utf8_lossy(&out_ra.stdout);
    assert!(
        s_ra.contains("FAILED test_reporting.py::test_fail_with_all_captures"),
        "stdout:\n{s_ra}"
    );
    assert!(
        s_ra.contains("SKIPPED test_reporting.py:"),
        "stdout:\n{s_ra}"
    );
    assert!(s_ra.contains("skip_reason_abc"), "stdout:\n{s_ra}");
    assert!(
        s_ra.contains("XFAIL test_reporting.py::test_xfail_case - xfail_reason_xyz"),
        "stdout:\n{s_ra}"
    );
    assert!(
        s_ra.contains("XPASS test_reporting.py::test_xpass_case - xpass_reason_123"),
        "stdout:\n{s_ra}"
    );
    // Default `--show-capture=all` includes stdout, stderr, AND caplog!
    assert!(s_ra.contains("FAIL_STDOUT_MARKER"), "stdout:\n{s_ra}");
    assert!(s_ra.contains("FAIL_STDERR_MARKER"), "stdout:\n{s_ra}");
    assert!(s_ra.contains("FAIL_LOG_MARKER"), "stdout:\n{s_ra}");

    // `-rP` prints PASSES section with captured stdout for passing test!
    let out_rp = Command::new(kyto_bin())
        .args(["-rP", "--color=no", "--no-cache"])
        .arg(tmp.path())
        .output()
        .unwrap();
    let s_rp = String::from_utf8_lossy(&out_rp.stdout);
    assert!(s_rp.contains("PASSES"), "stdout:\n{s_rp}");
    assert!(s_rp.contains("PASS_STDOUT_MARKER"), "stdout:\n{s_rp}");
    assert!(
        s_rp.contains("PASSED test_reporting.py::test_pass_with_output"),
        "stdout:\n{s_rp}"
    );

    // `-rN` suppresses short test summary info completely!
    let out_rn = Command::new(kyto_bin())
        .args(["-rN", "--color=no", "--no-cache"])
        .arg(tmp.path())
        .output()
        .unwrap();
    let s_rn = String::from_utf8_lossy(&out_rn.stdout);
    assert!(!s_rn.contains("short test summary info"), "stdout:\n{s_rn}");

    // `--show-capture=log` shows ONLY captured log, hiding stdout and stderr!
    let out_log = Command::new(kyto_bin())
        .args(["--show-capture=log", "--color=no", "--no-cache"])
        .arg(tmp.path())
        .output()
        .unwrap();
    let s_log = String::from_utf8_lossy(&out_log.stdout);
    assert!(s_log.contains("FAIL_LOG_MARKER"), "stdout:\n{s_log}");
    assert!(!s_log.contains("FAIL_STDOUT_MARKER"), "stdout:\n{s_log}");
    assert!(!s_log.contains("FAIL_STDERR_MARKER"), "stdout:\n{s_log}");

    // `--show-capture=no` hides all three!
    let out_nocap = Command::new(kyto_bin())
        .args(["--show-capture=no", "--color=no", "--no-cache"])
        .arg(tmp.path())
        .output()
        .unwrap();
    let s_nocap = String::from_utf8_lossy(&out_nocap.stdout);
    assert!(!s_nocap.contains("FAIL_LOG_MARKER"), "stdout:\n{s_nocap}");
    assert!(
        !s_nocap.contains("FAIL_STDOUT_MARKER"),
        "stdout:\n{s_nocap}"
    );
    assert!(
        !s_nocap.contains("FAIL_STDERR_MARKER"),
        "stdout:\n{s_nocap}"
    );

    // `--log-cli-level=INFO` streams live INFO logs even for passing tests!
    let out_live = Command::new(kyto_bin())
        .args([
            "--log-cli-level=INFO",
            "-k",
            "test_pass_with_output",
            "--color=no",
            "--no-cache",
        ])
        .arg(tmp.path())
        .output()
        .unwrap();
    let s_live = String::from_utf8_lossy(&out_live.stdout);
    assert!(out_live.status.success(), "stdout:\n{s_live}");
    assert!(s_live.contains("live log call"), "stdout:\n{s_live}");
    assert!(
        s_live.contains("LIVE_INFO_PASS_MARKER"),
        "stdout:\n{s_live}"
    );

    // 2. Interactive `--pdb` post-mortem with piped commands (`p secret_val` + `q` stopping next test!)
    let tmp_pdb = temp_dir();
    fs::write(
        tmp_pdb.path().join("test_pdb_demo.py"),
        r#"def test_fails_into_pdb():
    secret_val = "KYTO_PDB_INSPECTED_42"
    assert secret_val == "other"

def test_should_not_run_after_pdb_quit():
    assert True
"#,
    )
    .unwrap();

    let mut child_pdb = Command::new(kyto_bin())
        .args(["--pdb", "--color=no", "--no-cache"])
        .arg(tmp_pdb.path())
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    {
        let stdin = child_pdb.stdin.as_mut().unwrap();
        stdin.write_all(b"p secret_val\nq\n").unwrap();
    }
    let out_pdb = child_pdb.wait_with_output().unwrap();
    let s_pdb = String::from_utf8_lossy(&out_pdb.stdout);
    assert_eq!(out_pdb.status.code(), Some(1), "stdout:\n{s_pdb}");
    assert!(s_pdb.contains("PDB post_mortem"), "stdout:\n{s_pdb}");
    assert!(s_pdb.contains("KYTO_PDB_INSPECTED_42"), "stdout:\n{s_pdb}");
    assert!(s_pdb.contains("1 failed"), "stdout:\n{s_pdb}");
    assert!(
        !s_pdb.contains("1 passed"),
        "typing q in --pdb should stop remaining tests!\n{s_pdb}"
    );

    // 3. Interactive `breakpoint()` inside a passing test (even with default capture enabled!)
    let tmp_bp = temp_dir();
    fs::write(
        tmp_bp.path().join("test_bp.py"),
        r#"def test_hits_breakpoint():
    local_token = "KYTO_BP_TOKEN_99"
    breakpoint()
    assert local_token.endswith("99")
"#,
    )
    .unwrap();

    let mut child_bp = Command::new(kyto_bin())
        .args(["--color=no", "--no-cache"])
        .arg(tmp_bp.path())
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    {
        let stdin = child_bp.stdin.as_mut().unwrap();
        stdin.write_all(b"p local_token\nc\n").unwrap();
    }
    let out_bp = child_bp.wait_with_output().unwrap();
    let s_bp = String::from_utf8_lossy(&out_bp.stdout);
    let e_bp = String::from_utf8_lossy(&out_bp.stderr);
    assert!(
        out_bp.status.success(),
        "breakpoint() + continue should pass!\nSTDOUT:\n{s_bp}\nSTDERR:\n{e_bp}"
    );
    assert!(s_bp.contains("KYTO_BP_TOKEN_99"), "stdout:\n{s_bp}");
    assert!(s_bp.contains("1 passed"), "stdout:\n{s_bp}");
}
