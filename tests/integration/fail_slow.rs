//! Built-in `pytest-fail-slow`: `--fail-slow` / `--fail-slow-setup` and the `fail_slow` /
//! `fail_slow_setup` marks turn passed but slow phases into failures.

use std::fs;
use std::path::Path;
use std::process::{Command, Output};

use crate::common::{find_pytest_python, kyto_bin, temp_dir};

const SLOW_TESTS: &str = r#"import time
import pytest


@pytest.fixture
def slow_fixture():
    time.sleep(0.3)


def test_fast():
    pass


def test_slow():
    time.sleep(0.3)


def test_slow_and_failing():
    time.sleep(0.3)
    assert 1 == 2


@pytest.mark.fail_slow("50ms")
def test_mark_tighter():
    time.sleep(0.15)


@pytest.mark.fail_slow(10)
def test_mark_looser():
    time.sleep(0.3)


@pytest.mark.fail_slow(0.1, enabled=False)
def test_mark_disabled():
    time.sleep(0.3)


@pytest.mark.fail_slow_setup(0.1)
def test_slow_setup(slow_fixture):
    print("BODY RAN")
"#;

#[test]
fn slow_passed_phases_fail_in_report_junit_lastfailed_and_exit_code() {
    let tmp = temp_dir();
    fs::write(tmp.path().join("test_slow.py"), SLOW_TESTS).unwrap();
    let xml = tmp.path().join("report.xml");

    let out = run(
        tmp.path(),
        &[
            "--fail-slow",
            "0.2",
            "-rA",
            "-s",
            "--junitxml",
            xml.to_str().unwrap(),
        ],
    );
    let (stdout, stderr) = texts(&out);
    assert_eq!(
        out.status.code(),
        Some(1),
        "STDOUT:\n{stdout}\nSTDERR:\n{stderr}"
    );
    assert!(
        stdout.contains("3 failed, 1 error, 3 passed"),
        "STDOUT:\n{stdout}"
    );
    for line in [
        "PASSED test_slow.py::test_fast",
        "PASSED test_slow.py::test_mark_looser",
        "PASSED test_slow.py::test_mark_disabled",
        "FAILED test_slow.py::test_slow - Test passed but took too long to run: Duration 0.",
        "FAILED test_slow.py::test_mark_tighter - Test passed but took too long to run: Duration 0.",
        "FAILED test_slow.py::test_slow_and_failing - AssertionError",
        "ERROR test_slow.py::test_slow_setup - Setup passed but took too long to run: Duration 0.",
    ] {
        assert!(stdout.contains(line), "missing {line:?}\nSTDOUT:\n{stdout}");
    }
    assert!(stdout.contains("s > 0.2s"), "STDOUT:\n{stdout}");
    assert!(stdout.contains("s > 0.05s"), "STDOUT:\n{stdout}");
    assert!(stdout.contains("s > 0.1s"), "STDOUT:\n{stdout}");
    // A slow setup is an error and the test body does not run.
    assert!(!stdout.contains("BODY RAN"), "STDOUT:\n{stdout}");

    let report = fs::read_to_string(&xml).unwrap();
    assert!(
        report.contains("errors=\"1\"") && report.contains("failures=\"3\""),
        "{report}"
    );
    assert!(
        report.contains("<failure message=\"Test passed but took too long to run: Duration 0."),
        "{report}"
    );
    assert!(
        report.contains("<error message=\"Setup passed but took too long to run: Duration 0."),
        "{report}"
    );

    // `--lf` reruns exactly the slow and failing tests.
    let out = run(tmp.path(), &["--lf", "-v"]);
    let (stdout, _) = texts(&out);
    assert!(
        stdout.contains("2 failed, 1 error, 1 passed"),
        "STDOUT:\n{stdout}"
    );
    for name in [
        "::test_slow ",
        "::test_mark_tighter ",
        "::test_slow_and_failing ",
        "::test_slow_setup ",
    ] {
        assert!(stdout.contains(name), "missing {name}\nSTDOUT:\n{stdout}");
    }
    assert!(!stdout.contains("test_fast"), "STDOUT:\n{stdout}");
}

#[test]
fn durations_units_addopts_and_usage_errors() {
    let tmp = temp_dir();
    fs::write(
        tmp.path().join("test_units.py"),
        r#"import time
import pytest


def test_slow():
    time.sleep(0.3)


@pytest.mark.fail_slow()
def test_bad_mark():
    pass


@pytest.mark.fail_slow_setup("1 min", enabled="sys.platform == 'nope'")
def test_setup_mark_disabled_by_condition():
    pass
"#,
    )
    .unwrap();

    // Units and the `--opt=value` form; the slow test fails, the bad mark is a setup error.
    let out = run(
        tmp.path(),
        &["--fail-slow=100 ms", "--fail-slow-setup", "1h"],
    );
    let (stdout, stderr) = texts(&out);
    assert_eq!(
        out.status.code(),
        Some(1),
        "STDOUT:\n{stdout}\nSTDERR:\n{stderr}"
    );
    assert!(
        stdout.contains("1 failed, 1 error, 1 passed"),
        "STDOUT:\n{stdout}"
    );
    assert!(stdout.contains("s > 0.1s"), "STDOUT:\n{stdout}");
    assert!(
        stdout
            .contains("UsageError: @pytest.mark.fail_slow() takes exactly one positional argument"),
        "STDOUT:\n{stdout}"
    );

    // From `addopts`; the CLI value wins.
    fs::write(
        tmp.path().join("pytest.ini"),
        "[pytest]\naddopts = --fail-slow 10\n",
    )
    .unwrap();
    let out = run(tmp.path(), &["-k", "test_slow"]);
    let (stdout, _) = texts(&out);
    assert!(stdout.contains("1 passed"), "STDOUT:\n{stdout}");
    fs::write(
        tmp.path().join("pytest.ini"),
        "[pytest]\naddopts = --fail-slow=0.1\n",
    )
    .unwrap();
    let out = run(tmp.path(), &["-k", "test_slow"]);
    let (stdout, _) = texts(&out);
    assert!(stdout.contains("1 failed"), "STDOUT:\n{stdout}");
    let out = run(tmp.path(), &["-k", "test_slow", "--fail-slow", "10s"]);
    let (stdout, _) = texts(&out);
    assert!(stdout.contains("1 passed"), "STDOUT:\n{stdout}");

    // An invalid duration is a usage error.
    let out = run(tmp.path(), &["--fail-slow", "soon"]);
    let (_, stderr) = texts(&out);
    assert_eq!(out.status.code(), Some(4), "STDERR:\n{stderr}");
    assert!(stderr.contains("--fail-slow"), "STDERR:\n{stderr}");
}

#[test]
fn installed_plugin_runs_natively_with_strict_markers() {
    let Some(py) = find_pytest_python() else {
        return;
    };
    let tmp = temp_dir();
    let site = tmp.path().join("site");
    let project = tmp.path().join("project");
    fs::create_dir_all(&site).unwrap();
    fs::create_dir_all(&project).unwrap();
    install_fake_plugin(&site);
    fs::write(
        project.join("test_a.py"),
        r#"import time
import pytest


@pytest.mark.fail_slow(0.1)
def test_slow():
    time.sleep(0.3)


@pytest.mark.fail_slow_setup("1s")
def test_ok():
    pass
"#,
    )
    .unwrap();

    let out = Command::new(kyto_bin())
        .args([
            "--python",
            &py,
            "--no-cache",
            "--color=no",
            "--strict-markers",
        ])
        .arg(&project)
        .current_dir(&project)
        .env("PYTHONPATH", &site)
        .env_remove("PYTEST_ADDOPTS")
        .env_remove("KYTO_FALLBACK")
        .output()
        .unwrap();
    let (stdout, stderr) = texts(&out);
    assert_eq!(
        out.status.code(),
        Some(1),
        "STDOUT:\n{stdout}\nSTDERR:\n{stderr}"
    );
    assert!(!stderr.contains("falling back"), "STDERR:\n{stderr}");
    assert!(
        stdout.contains("kyto test session") && stdout.contains("1 failed, 1 passed"),
        "STDOUT:\n{stdout}"
    );
}

fn run(project: &Path, args: &[&str]) -> Output {
    Command::new(kyto_bin())
        .args(["--color=no"])
        .args(args)
        .current_dir(project)
        .env_remove("PYTEST_ADDOPTS")
        .env_remove("KYTO_FALLBACK")
        .output()
        .unwrap()
}

fn texts(out: &Output) -> (String, String) {
    (
        String::from_utf8_lossy(&out.stdout).into_owned(),
        String::from_utf8_lossy(&out.stderr).into_owned(),
    )
}

/// A stand-in `pytest-fail-slow` distribution (module + `.dist-info` with its `pytest11` entry).
fn install_fake_plugin(site: &Path) {
    fs::write(
        site.join("pytest_fail_slow.py"),
        "def pytest_addoption(parser):\n    parser.addoption('--fail-slow')\n    parser.addoption('--fail-slow-setup')\n",
    )
    .unwrap();
    let dist_info = site.join("pytest_fail_slow-0.6.0.dist-info");
    fs::create_dir_all(&dist_info).unwrap();
    fs::write(
        dist_info.join("entry_points.txt"),
        "[pytest11]\nfail-slow = pytest_fail_slow\n",
    )
    .unwrap();
    fs::write(
        dist_info.join("METADATA"),
        "Metadata-Version: 2.1\nName: pytest-fail-slow\nVersion: 0.6.0\n",
    )
    .unwrap();
}
