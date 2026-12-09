//! `kyto --verify`: compare kyto's and pytest's outcome for every test.

use std::fs;
use std::path::Path;
use std::process::{Command, Output};

use crate::common::{find_pytest_python, kyto_bin, temp_dir};

fn verify(py: &str, project: &Path, extra: &[&str]) -> (Output, String) {
    let out = Command::new(kyto_bin())
        .args(["--verify", "--no-cache", "--python", py])
        .args(extra)
        .arg(project)
        .env_remove("KYTO_FALLBACK")
        .output()
        .unwrap();
    let text = format!(
        "STDOUT:\n{}\nSTDERR:\n{}",
        String::from_utf8_lossy(&out.stdout),
        String::from_utf8_lossy(&out.stderr)
    );
    (out, text)
}

#[test]
fn verify_matches_reports_differences_and_skips_fallback() {
    let Some(py) = find_pytest_python() else {
        return;
    };
    let tmp = temp_dir();
    let project = tmp.path().join("project");
    fs::create_dir_all(&project).unwrap();
    fs::write(
        project.join("test_same.py"),
        r#"import pytest

def test_pass():
    assert 1

def test_fail():
    assert 0

@pytest.mark.skip(reason="no")
def test_skip():
    pass

@pytest.mark.xfail
def test_xfail():
    assert 0

@pytest.mark.parametrize("n", [1, 2])
def test_param(n):
    assert n
"#,
    )
    .unwrap();

    // 1. Same outcomes in both runners (a failing test is still a match); --junitxml is not
    //    passed through twice.
    let user_xml = tmp.path().join("user.xml");
    let (out, text) = verify(&py, &project, &["--junitxml", user_xml.to_str().unwrap()]);
    assert_eq!(out.status.code(), Some(0), "{text}");
    assert!(text.contains("Result: all 6 test outcomes match"), "{text}");
    assert!(text.contains("kyto ") && text.contains("pytest "), "{text}");

    // 2. A test that only passes under kyto (pytest children run with KYTO_IN_FALLBACK=1).
    fs::write(
        project.join("test_diff.py"),
        "import os\n\ndef test_env():\n    assert os.environ.get('KYTO_IN_FALLBACK') != '1'\n",
    )
    .unwrap();
    let (out, text) = verify(&py, &project, &[]);
    assert_eq!(out.status.code(), Some(1), "{text}");
    assert!(
        text.contains("test_diff::test_env  kyto: passed   pytest: failed"),
        "{text}"
    );
    assert!(text.contains("Result: 1 of 7 tests differ"), "{text}");
    assert!(text.contains("Logs: "), "{text}");

    // 3. kyto hands the project to pytest: nothing to compare.
    fs::write(
        project.join("conftest.py"),
        "pytest_plugins = ['helper_plugin']\n",
    )
    .unwrap();
    fs::write(project.join("helper_plugin.py"), "").unwrap();
    let (out, text) = verify(&py, &project, &[]);
    assert_eq!(out.status.code(), Some(0), "{text}");
    assert!(text.contains("falls back to pytest here"), "{text}");
    assert!(
        text.contains("pytest_plugins"),
        "reason should be shown:\n{text}"
    );

    // 4. --no-fallback compares kyto's native run anyway.
    let (out, text) = verify(&py, &project, &["--no-fallback"]);
    assert_eq!(out.status.code(), Some(1), "{text}");
    assert!(text.contains("test_diff::test_env"), "{text}");
}
