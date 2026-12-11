//! Warnings filters from config, CLI and marks, and the summary.

use std::fs;
use std::process::Command;

use crate::common::{kyto_bin, temp_dir};

#[test]
fn warnings_control_config_cli_mark_and_summary() {
    let tmp = temp_dir();
    fs::write(
        tmp.path().join("pyproject.toml"),
        r#"[tool.pytest.ini_options]
filterwarnings = [
    "error",
    "ignore:allowed.*:UserWarning",
]
"#,
    )
    .unwrap();

    fs::write(
        tmp.path().join("test_warnings.py"),
        r#"import warnings
import pytest

def test_ignored_by_config():
    warnings.warn("allowed message", UserWarning)

def test_turned_into_error_by_config():
    warnings.warn("disallowed message", UserWarning)

@pytest.mark.filterwarnings("default::UserWarning")
def test_mark_overrides_error_and_records_warning():
    warnings.warn("recorded warning text", UserWarning)

def test_pytest_warns_still_catches_under_error():
    with pytest.warns(DeprecationWarning, match="old api"):
        warnings.warn("old api", DeprecationWarning)
"#,
    )
    .unwrap();

    // 1. Config filterwarnings: 1 failed (error), 3 passed, 1 warning in summary!
    let out1 = Command::new(kyto_bin())
        .args(["--color=no", "--no-cache"])
        .arg(tmp.path())
        .output()
        .unwrap();
    assert_eq!(out1.status.code(), Some(1));
    let s1 = String::from_utf8_lossy(&out1.stdout);
    assert!(
        s1.contains("1 failed, 3 passed, 1 warning"),
        "stdout:\n{s1}"
    );
    assert!(s1.contains("warnings summary"), "stdout:\n{s1}");
    assert!(
        s1.contains("UserWarning: recorded warning text"),
        "stdout:\n{s1}"
    );
    assert!(
        s1.contains("UserWarning: disallowed message"),
        "stdout:\n{s1}"
    );

    // 2. CLI `-W default::UserWarning` overrides config `error` -> all 4 pass, warnings shown!
    let out2 = Command::new(kyto_bin())
        .args(["-W", "default::UserWarning", "--color=no", "--no-cache"])
        .arg(tmp.path())
        .output()
        .unwrap();
    let s2 = String::from_utf8_lossy(&out2.stdout);
    assert!(
        out2.status.success(),
        "CLI -W should override config error:\n{s2}"
    );
    assert!(s2.contains("4 passed"), "stdout:\n{s2}");
    assert!(s2.contains("warnings summary"), "stdout:\n{s2}");

    // 3. `--disable-warnings` suppresses the warnings summary block!
    let out3 = Command::new(kyto_bin())
        .args([
            "-W",
            "default::UserWarning",
            "--disable-warnings",
            "--color=no",
            "--no-cache",
        ])
        .arg(tmp.path())
        .output()
        .unwrap();
    let s3 = String::from_utf8_lossy(&out3.stdout);
    assert!(out3.status.success(), "stdout:\n{s3}");
    assert!(!s3.contains("warnings summary"), "stdout:\n{s3}");

    // 4. Invalid `-W` filter specification returns exit code 4 (USAGE_ERROR)!
    let out4 = Command::new(kyto_bin())
        .args(["-W", "not_a_real_action", "--color=no", "--no-cache"])
        .arg(tmp.path())
        .output()
        .unwrap();
    assert_eq!(out4.status.code(), Some(4));
}

#[test]
fn same_warning_line_warns_in_every_test() {
    // Python's "default" action shows a line once per filter state; pytest resets it per test.
    let tmp = temp_dir();
    fs::write(
        tmp.path().join("test_w.py"),
        "import warnings\n\n\ndef helper():\n    warnings.warn(\"same\", UserWarning)\n\n\n\
         def test_a():\n    helper()\n\n\ndef test_b():\n    helper()\n",
    )
    .unwrap();
    for extra in [&[][..], &["-n", "2", "--dist", "loadfile"][..]] {
        let out = Command::new(kyto_bin())
            .args([
                "--color=no",
                "--no-cache",
                "--fallback=never",
                "-p",
                "no:randomly",
            ])
            .args(extra)
            .arg(tmp.path())
            .output()
            .unwrap();
        let so = String::from_utf8_lossy(&out.stdout);
        assert!(so.contains("2 passed, 2 warnings"), "{extra:?}:\n{so}");
    }
}
