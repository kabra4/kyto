//! Built-in HTTP and time mocking plugins: pytest-responses, requests-mock, respx, time-machine,
//! pytest-freezer and pytest-freezegun run natively, with `--verify` parity against pytest.
//!
//! Needs a Python with pytest, and `$KYTO_TEST_MOCK_PLUGINS_DIR` with `libs/` (responses,
//! requests-mock, respx, httpx, time-machine, freezegun) and one dir per separate plugin
//! (`pytest-responses/`, `pytest-freezer/`, `pytest-freezegun/`). CI installs them there so other
//! suites don't run with them active. Tests skip otherwise. No test touches the network.

use std::ffi::OsString;
use std::fs;
use std::path::{Path, PathBuf};
use std::process::{Command, Output};

use crate::common::{find_pytest_python, kyto_bin, temp_dir};

const PLUGINS_DIR_ENV: &str = "KYTO_TEST_MOCK_PLUGINS_DIR";

const ALL_TESTS: &str = r#"import datetime
import time

import httpx
import pytest
import requests
import responses as responses_lib


def test_responses_fixture(responses):
    responses.add(responses_lib.GET, "http://x.test/a", body="hi")
    assert requests.get("http://x.test/a").text == "hi"


def test_every_test_runs_under_responses():
    with pytest.raises(requests.ConnectionError):
        requests.get("http://nothing.test/")


@pytest.mark.withoutresponses
def test_withoutresponses():
    assert responses_lib.mock._patcher is None


def test_with_responses():
    assert responses_lib.mock._patcher is not None


def test_requests_mock(requests_mock):
    requests_mock.get("http://x.test/B", text="b")
    assert requests.get("http://x.test/b").text == "b"


def test_respx(respx_mock):
    respx_mock.get("http://x.test/r").respond(200, text="r")
    assert httpx.get("http://x.test/r").text == "r"


@pytest.mark.respx(base_url="http://base.test")
def test_respx_mark(respx_mock):
    respx_mock.get("/p").respond(text="p")
    assert httpx.get("http://base.test/p").text == "p"


@pytest.mark.respx(assert_all_called=True)
def test_respx_unused_route_fails(respx_mock):
    respx_mock.get("http://x.test/never")


def test_time_machine(time_machine):
    time_machine.move_to(datetime.datetime(2020, 1, 1, tzinfo=datetime.timezone.utc), tick=False)
    assert datetime.datetime.now(datetime.timezone.utc).year == 2020


@pytest.mark.time_machine(datetime.datetime(2001, 1, 1, tzinfo=datetime.timezone.utc))
def test_time_machine_mark():
    assert datetime.date.today().year == 2001


def test_freezer(freezer):
    freezer.move_to("2015-03-04")
    assert datetime.date.today() == datetime.date(2015, 3, 4)


@pytest.mark.freeze_time("2012-01-14")
def test_freeze_time_mark(request):
    assert datetime.date.today() == datetime.date(2012, 1, 14)
    assert request.fixturenames[0] == "freezer"
    time.sleep(0.01)
"#;

const REQUESTS_MOCK_CASE: &str = r#"import requests


def test_case_sensitive(requests_mock):
    requests_mock.get("http://x.test/B", text="b")
    assert requests.get("http://x.test/B").text == "b"
    assert requests_mock.case_sensitive
"#;

const FREEZEGUN_TESTS: &str = r#"import datetime

import pytest

pytestmark = pytest.mark.freeze_time("2010-05-06", ignore=["threading"])


def test_module_mark(freezer):
    assert datetime.date.today() == datetime.date(2010, 5, 6)
    freezer.tick(datetime.timedelta(days=1))
    assert datetime.date.today() == datetime.date(2010, 5, 7)


def test_mark_kept_for_the_next_test():
    assert datetime.date.today() == datetime.date(2010, 5, 6)
"#;

/// Python with pytest, plus `PYTHONPATH` with `libs/` and the given plugin dirs.
fn mock_python(plugins: &[&str]) -> Option<(String, OsString)> {
    let py = find_pytest_python()?;
    let Some(root) = std::env::var_os(PLUGINS_DIR_ENV).map(PathBuf::from) else {
        eprintln!("skipping: {PLUGINS_DIR_ENV} not set");
        return None;
    };
    let dirs: Vec<PathBuf> = std::iter::once("libs")
        .chain(plugins.iter().copied())
        .map(|d| root.join(d))
        .collect();
    if let Some(missing) = dirs.iter().find(|d| !d.is_dir()) {
        eprintln!("skipping: {} missing", missing.display());
        return None;
    }
    Some((py, std::env::join_paths(dirs).unwrap()))
}

fn run_kyto(
    dir: &Path,
    py: &str,
    pythonpath: &OsString,
    args: &[&str],
) -> (Output, String, String) {
    let out = Command::new(kyto_bin())
        .args([
            "--no-cache",
            "--color=no",
            "--python",
            py,
            "-p",
            "no:randomly",
        ])
        .args(args)
        .current_dir(dir)
        .env("PYTHONPATH", pythonpath)
        .env_remove("PYTEST_ADDOPTS")
        .output()
        .expect("failed to execute kyto");
    let so = String::from_utf8_lossy(&out.stdout).to_string();
    let se = String::from_utf8_lossy(&out.stderr).to_string();
    (out, so, se)
}

fn write(dir: &Path, rel: &str, body: &str) {
    fs::write(dir.join(rel), body).unwrap();
}

fn assert_native(out: &Output, so: &str, se: &str, code: i32) {
    assert_eq!(
        out.status.code(),
        Some(code),
        "STDOUT:\n{so}\nSTDERR:\n{se}"
    );
    assert!(
        so.contains("kyto test session"),
        "must run natively:\n{so}\n{se}"
    );
    assert!(!se.contains("falling back to pytest"), "STDERR:\n{se}");
}

#[test]
fn mocking_plugins_run_natively_and_match_pytest() {
    let Some((py, pp)) = mock_python(&["pytest-responses", "pytest-freezer"]) else {
        return;
    };
    let tmp = temp_dir();
    let d = tmp.path();
    write(d, "test_mocks.py", ALL_TESTS);

    let (out, so, se) = run_kyto(d, &py, &pp, &["--fallback=never", "--strict-markers"]);
    assert_native(&out, &so, &se, 1);
    assert!(so.contains("11 passed") && so.contains("1 error"), "{so}");
    assert!(so.contains("RESPX: some routes were not called"), "{so}");

    let (out, so, se) = run_kyto(d, &py, &pp, &["--fallback=never", "-n", "2"]);
    assert_native(&out, &so, &se, 1);
    assert!(so.contains("11 passed"), "{so}");

    let (out, so, se) = run_kyto(d, &py, &pp, &["--verify"]);
    assert_eq!(out.status.code(), Some(0), "STDOUT:\n{so}\nSTDERR:\n{se}");
    assert!(
        so.contains("all 12 test outcomes match"),
        "kyto --verify mismatch against the real plugins:\nSTDOUT:\n{so}\nSTDERR:\n{se}"
    );

    // The `requests_mock_case_sensitive` ini key reaches the fixture.
    write(
        d,
        "pytest.ini",
        "[pytest]\nrequests_mock_case_sensitive = true\n",
    );
    write(d, "test_case.py", REQUESTS_MOCK_CASE);
    let (out, so, se) = run_kyto(d, &py, &pp, &["--fallback=never", "test_case.py"]);
    assert_native(&out, &so, &se, 0);
}

#[test]
fn pytest_freezegun_freezer_runs_natively() {
    // pytest-freezegun imports `distutils`, so pytest itself can't load it on Python 3.12+: no
    // `--verify` here.
    let Some((py, pp)) = mock_python(&["pytest-freezegun"]) else {
        return;
    };
    let tmp = temp_dir();
    let d = tmp.path();
    write(d, "test_fg.py", FREEZEGUN_TESTS);
    let (out, so, se) = run_kyto(d, &py, &pp, &["--fallback=never", "--strict-markers"]);
    assert_native(&out, &so, &se, 0);
    assert!(so.contains("2 passed"), "{so}");

    // With pytest-freezer installed too, its `freezer` wins and nothing conflicts.
    let Some((py, pp)) = mock_python(&["pytest-freezegun", "pytest-freezer"]) else {
        return;
    };
    let (out, so, se) = run_kyto(d, &py, &pp, &["--fallback=never"]);
    assert_native(&out, &so, &se, 0);
}

#[test]
fn missing_or_disabled_mocking_plugins_drop_fixtures_and_marks() {
    let Some((py, pp)) = mock_python(&[]) else {
        return;
    };
    let tmp = temp_dir();
    let d = tmp.path();
    write(
        d,
        "test_x.py",
        "import pytest\n\n\ndef test_responses(responses):\n    pass\n\n\n\
         @pytest.mark.respx\ndef test_respx(respx_mock):\n    pass\n",
    );

    // pytest-responses is not installed: no `responses` fixture.
    let (out, so, se) = run_kyto(d, &py, &pp, &["--fallback=never", "-rA"]);
    assert_native(&out, &so, &se, 1);
    assert!(so.contains("fixture 'responses' not found"), "{so}");
    assert!(so.contains("1 passed"), "{so}");

    // `-p no:respx` drops its fixture and mark.
    let (out, so, se) = run_kyto(
        d,
        &py,
        &pp,
        &["--fallback=never", "-p", "no:respx", "-k", "respx"],
    );
    assert_native(&out, &so, &se, 1);
    assert!(so.contains("fixture 'respx_mock' not found"), "{so}");
    let (out, so, se) = run_kyto(
        d,
        &py,
        &pp,
        &["--fallback=never", "-p", "no:respx", "--strict-markers"],
    );
    assert_native(&out, &so, &se, 2);
    assert!(
        so.contains("'respx' not found in `markers` configuration option"),
        "{so}"
    );
}
