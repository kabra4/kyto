//! Built-in Hypothesis plugin: `@given` tests run natively, with `--verify` parity against pytest.
//!
//! Needs a Python with pytest, and `$KYTO_TEST_HYPOTHESIS_DIR` with `hypothesis` installed into it
//! (`pip install --target`). CI installs it there so other suites don't run with it active. Tests
//! skip otherwise.

use std::ffi::OsString;
use std::fs;
use std::path::{Path, PathBuf};
use std::process::{Command, Output};

use crate::common::{find_pytest_python, kyto_bin, temp_dir};

const HYPOTHESIS_DIR_ENV: &str = "KYTO_TEST_HYPOTHESIS_DIR";

const TESTS: &str = r#"import unittest

import pytest
from hypothesis import HealthCheck, example, given, seed, settings, strategies as st


@given(st.integers())
def test_ok(x):
    assert x == x


@given(x=st.integers())
@example(x=0)
def test_kwargs_and_example(x):
    assert isinstance(x, int)


@given(st.integers())
def test_fails(x):
    assert x < 100


@pytest.fixture
def fx():
    return 5


@given(st.integers())
def test_function_scoped_fixture(fx, x):
    pass


@settings(suppress_health_check=[HealthCheck.function_scoped_fixture])
@given(st.integers())
def test_fixture_check_suppressed(fx, x):
    assert fx == 5


@pytest.mark.parametrize("p", [1, 2])
@given(st.integers())
def test_parametrized(p, x):
    assert p in (1, 2)


class TestClass:
    @given(st.text())
    def test_method(self, s):
        assert isinstance(s, str)


class TestUnit(unittest.TestCase):
    @given(st.booleans())
    def test_unittest(self, b):
        self.assertIn(b, (True, False))


@seed(3)
def test_pointless_seed():
    pass


def test_plain():
    pass
"#;

const PROFILE_CONFTEST: &str = r#"from hypothesis import settings

settings.register_profile("tiny", max_examples=7)
"#;

const COUNTING_TESTS: &str = r#"from hypothesis import given, strategies as st

CALLS = []


@given(st.integers())
def test_count(x):
    CALLS.append(x)


def test_report():
    print(f"calls={len(CALLS)}")
"#;

/// Python with pytest, plus `PYTHONPATH` with Hypothesis.
fn hypothesis_python() -> Option<(String, OsString)> {
    let py = find_pytest_python()?;
    let Some(dir) = std::env::var_os(HYPOTHESIS_DIR_ENV).map(PathBuf::from) else {
        eprintln!("skipping: {HYPOTHESIS_DIR_ENV} not set");
        return None;
    };
    if !dir.join("hypothesis").is_dir() {
        eprintln!("skipping: {} has no hypothesis", dir.display());
        return None;
    }
    Some((py, dir.into_os_string()))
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
    let so = String::from_utf8_lossy(&out.stdout).replace("\r\n", "\n");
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
fn hypothesis_tests_run_natively_and_match_pytest() {
    let Some((py, pp)) = hypothesis_python() else {
        return;
    };
    let tmp = temp_dir();
    let d = tmp.path();
    write(d, "test_h.py", TESTS);

    // Without `--fallback=never` too: importing Hypothesis no longer falls back.
    let (out, so, se) = run_kyto(d, &py, &pp, &["--strict-markers"]);
    assert_native(&out, &so, &se, 1);
    assert!(so.contains("3 failed, 8 passed"), "{so}");
    // The failing example is an exception note, shown as pytest does.
    assert!(so.contains("E   Failing test case: test_fails("), "{so}");
    assert!(so.contains("E       x=100,"), "{so}");
    // The function-scoped fixture health check; its frames all hide themselves.
    assert!(
        so.contains("E   FailedHealthCheck: 'test_h.py::test_function_scoped_fixture' uses a function-scoped fixture 'fx'."),
        "{so}"
    );
    assert!(so.contains("All traceback entries are hidden."), "{so}");
    assert!(
        so.contains("Using `@seed` on a test without `@given` is completely pointless."),
        "{so}"
    );

    // Every `@given` test gains the `hypothesis` mark (unittest ones too).
    let (out, so, se) = run_kyto(d, &py, &pp, &["--fallback=never", "-m", "hypothesis"]);
    assert_native(&out, &so, &se, 1);
    assert!(so.contains("2 failed, 7 passed, 2 deselected"), "{so}");
    let (out, so, se) = run_kyto(d, &py, &pp, &["--fallback=never", "-m", "not hypothesis"]);
    assert_native(&out, &so, &se, 1);
    assert!(so.contains("1 failed, 1 passed, 9 deselected"), "{so}");

    let (out, so, se) = run_kyto(d, &py, &pp, &["--fallback=never", "-n", "2"]);
    assert_native(&out, &so, &se, 1);
    assert!(so.contains("3 failed, 8 passed"), "{so}");

    let (out, so, se) = run_kyto(d, &py, &pp, &["--verify"]);
    assert_eq!(out.status.code(), Some(0), "STDOUT:\n{so}\nSTDERR:\n{se}");
    assert!(
        so.contains("all 11 test outcomes match"),
        "kyto --verify mismatch against Hypothesis' plugin:\nSTDOUT:\n{so}\nSTDERR:\n{se}"
    );
}

#[test]
fn hypothesis_flags_profile_seed_statistics_and_verbosity() {
    let Some((py, pp)) = hypothesis_python() else {
        return;
    };
    let tmp = temp_dir();
    let d = tmp.path();
    write(d, "conftest.py", PROFILE_CONFTEST);
    write(d, "test_count.py", COUNTING_TESTS);

    // A profile registered in conftest.py loads before the tests run.
    let (out, so, se) = run_kyto(
        d,
        &py,
        &pp,
        &["--fallback=never", "-s", "--hypothesis-profile=tiny"],
    );
    assert_native(&out, &so, &se, 0);
    assert!(so.contains("calls=7"), "{so}");

    // The same from addopts; `-v` shows the profile in the header.
    write(
        d,
        "pytest.ini",
        "[pytest]\naddopts = --hypothesis-profile tiny\n",
    );
    let (out, so, se) = run_kyto(d, &py, &pp, &["--fallback=never", "-s", "-v"]);
    assert_native(&out, &so, &se, 0);
    assert!(so.contains("calls=7"), "{so}");
    // Hypothesis lists every changed setting; under `CI=true` its `ci` profile adds
    // `database=None, deadline=None, ...` before `max_examples=7`.
    let header = so
        .lines()
        .find(|l| l.starts_with("hypothesis profile 'tiny' -> "))
        .unwrap_or_else(|| panic!("no profile header:\n{so}"));
    assert!(header.contains("max_examples=7"), "{so}");
    fs::remove_file(d.join("pytest.ini")).unwrap();

    // Statistics come from every worker.
    let (out, so, se) = run_kyto(
        d,
        &py,
        &pp,
        &[
            "--fallback=never",
            "-n",
            "2",
            "--hypothesis-show-statistics",
            "--hypothesis-seed=1",
        ],
    );
    assert_native(&out, &so, &se, 0);
    assert!(so.contains("Hypothesis Statistics"), "{so}");
    assert!(so.contains("test_count.py::test_count:"), "{so}");
    assert!(so.contains("100 passing, 0 failing"), "{so}");

    // Verbose Hypothesis output goes to the `Hypothesis` report section of a failure.
    write(
        d,
        "test_fail.py",
        "from hypothesis import given, strategies as st\n\n\n\
         @given(st.integers())\ndef test_fail(x):\n    assert x < 10\n",
    );
    let (out, so, se) = run_kyto(
        d,
        &py,
        &pp,
        &[
            "--fallback=never",
            "--hypothesis-verbosity=verbose",
            "test_fail.py",
        ],
    );
    assert_native(&out, &so, &se, 1);
    assert!(
        so.contains("---------------------------------- Hypothesis ----------------------------------\nTest case: test_fail("),
        "{so}"
    );
    let (out, so, se) = run_kyto(
        d,
        &py,
        &pp,
        &[
            "--fallback=never",
            "--hypothesis-verbosity=verbose",
            "--show-capture=no",
            "test_fail.py",
        ],
    );
    assert_native(&out, &so, &se, 1);
    assert!(!so.contains("- Hypothesis -"), "{so}");
}

#[test]
fn hypothesis_flags_need_the_plugin() {
    let Some((py, pp)) = hypothesis_python() else {
        return;
    };
    let tmp = temp_dir();
    let d = tmp.path();
    write(d, "test_x.py", "def test_x():\n    pass\n");

    // `-p no:hypothesispytest` drops the plugin and its flags.
    let (out, so, se) = run_kyto(
        d,
        &py,
        &pp,
        &[
            "--fallback=never",
            "-p",
            "no:hypothesispytest",
            "--hypothesis-seed=1",
        ],
    );
    assert_eq!(out.status.code(), Some(4), "STDOUT:\n{so}\nSTDERR:\n{se}");
    assert!(
        se.contains("unrecognized arguments: --hypothesis-seed"),
        "{se}"
    );

    // Without Hypothesis installed too (when the bare Python lacks it).
    let bare_has_hypothesis = Command::new(&py)
        .args(["-c", "import hypothesis"])
        .env_remove("PYTHONPATH")
        .output()
        .is_ok_and(|o| o.status.success());
    if bare_has_hypothesis {
        return;
    }
    let out = Command::new(kyto_bin())
        .args([
            "--no-cache",
            "--color=no",
            "--python",
            &py,
            "--fallback=never",
        ])
        .arg("--hypothesis-show-statistics")
        .current_dir(d)
        .env_remove("PYTHONPATH")
        .env_remove("PYTEST_ADDOPTS")
        .output()
        .unwrap();
    let se = String::from_utf8_lossy(&out.stderr);
    assert_eq!(out.status.code(), Some(4), "{se}");
    assert!(
        se.contains("unrecognized arguments: --hypothesis-show-statistics"),
        "{se}"
    );
}
