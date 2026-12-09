//! pytest flags kyto runs natively: `--ignore`, `--ignore-glob`, `--deselect`,
//! `--strict-markers`, `-l`, `--sw`, `--fixtures`, `--setup-show`.

use std::fs;
use std::path::Path;
use std::process::{Command, Output};

use crate::common::{kyto_bin, temp_dir};

fn kyto(dir: &Path, args: &[&str]) -> (Output, String, String) {
    let out = Command::new(kyto_bin())
        .args(["--no-fallback", "--color=no"])
        .args(args)
        .current_dir(dir)
        .output()
        .expect("failed to execute kyto");
    let stdout = String::from_utf8_lossy(&out.stdout).to_string();
    let stderr = String::from_utf8_lossy(&out.stderr).to_string();
    (out, stdout, stderr)
}

fn write(dir: &Path, rel: &str, body: &str) {
    let p = dir.join(rel);
    fs::create_dir_all(p.parent().unwrap()).unwrap();
    fs::write(p, body).unwrap();
}

#[test]
fn ignore_and_ignore_glob_skip_paths_but_not_explicit_targets() {
    let tmp = temp_dir();
    let d = tmp.path();
    write(d, "pytest.ini", "[pytest]\n");
    write(d, "tests/a/test_x.py", "def test_x(): pass\n");
    write(d, "tests/b/test_y.py", "def test_y(): pass\n");
    write(d, "tests/test_z_slow.py", "def test_z(): pass\n");

    let (out, so, se) = kyto(
        d,
        &["--co", "-q", "--ignore=tests/a", "--ignore-glob=*_slow.py"],
    );
    assert_eq!(out.status.code(), Some(0), "{so}\n{se}");
    assert!(so.contains("tests/b/test_y.py::test_y"), "{so}");
    assert!(!so.contains("test_x") && !so.contains("test_z"), "{so}");

    // A path given as a target is collected even when ignored, as in pytest.
    let (_, so, _) = kyto(
        d,
        &[
            "--co",
            "-q",
            "tests/a/test_x.py",
            "--ignore=tests/a/test_x.py",
        ],
    );
    assert!(so.contains("tests/a/test_x.py::test_x"), "{so}");

    // `--ignore` in `addopts` applies too.
    write(d, "pytest.ini", "[pytest]\naddopts = --ignore=tests/b\n");
    let (_, so, _) = kyto(d, &["--co", "-q"]);
    assert!(!so.contains("test_y") && so.contains("test_x"), "{so}");
}

#[test]
fn deselect_drops_items_by_nodeid_prefix() {
    let tmp = temp_dir();
    let d = tmp.path();
    write(d, "pytest.ini", "[pytest]\n");
    write(
        d,
        "test_d.py",
        "import pytest\n\n@pytest.mark.parametrize('n', [1, 2])\ndef test_p(n): pass\n\ndef test_a(): pass\n\ndef test_b(): pass\n",
    );
    write(d, "sub/test_s.py", "def test_s(): pass\n");

    let (out, so, se) = kyto(
        d,
        &[
            "-q",
            "--deselect",
            "test_d.py::test_p[1]",
            "--deselect=test_d.py::test_b",
            "--deselect",
            "sub",
        ],
    );
    assert_eq!(out.status.code(), Some(0), "{so}\n{se}");
    assert!(so.contains("2 passed, 3 deselected"), "{so}");

    let (_, so, _) = kyto(d, &["--co", "-q", "--deselect", "test_d.py::test_p"]);
    assert!(
        !so.contains("test_p") && so.contains("test_d.py::test_a"),
        "{so}"
    );
}

#[test]
fn strict_markers_errors_on_unregistered_marks() {
    let tmp = temp_dir();
    let d = tmp.path();
    write(
        d,
        "pytest.ini",
        "[pytest]\nmarkers =\n    slow: slow tests\n",
    );
    write(
        d,
        "conftest.py",
        "def pytest_configure(config):\n    config.addinivalue_line('markers', 'fromhook: registered in a hook')\n",
    );
    write(
        d,
        "test_ok.py",
        "import pytest\n\n@pytest.mark.slow\n@pytest.mark.fromhook\n@pytest.mark.skipif(False, reason='x')\ndef test_ok(): pass\n",
    );
    write(
        d,
        "test_bad.py",
        "import pytest\n\n@pytest.mark.typo\ndef test_bad(): pass\n",
    );

    let (out, so, se) = kyto(d, &["--strict-markers", "test_ok.py"]);
    assert_eq!(out.status.code(), Some(0), "{so}\n{se}");

    // pytest stops the session on a collection error (exit 2); kyto still runs the other
    // modules (exit 1), as for any collection error.
    let (out, so, _) = kyto(d, &["--strict-markers"]);
    assert_eq!(out.status.code(), Some(1), "{so}");
    assert!(
        so.contains("'typo' not found in `markers` configuration option"),
        "{so}"
    );
    assert!(
        so.contains("ERROR test_bad.py - Failed: 'typo' not found"),
        "{so}"
    );

    // Without the flag an unknown mark is fine.
    let (out, so, _) = kyto(d, &[]);
    assert_eq!(out.status.code(), Some(0), "{so}");

    // `strict_markers = true` in config and `--collect-only` error too.
    write(
        d,
        "pytest.ini",
        "[pytest]\nstrict_markers = true\nmarkers =\n    slow: slow tests\n",
    );
    let (out, so, se) = kyto(d, &["--co", "-q"]);
    assert_eq!(out.status.code(), Some(2), "{so}\n{se}");
    assert!(se.contains("'typo' not found"), "{se}");
}

#[test]
fn showlocals_lists_frame_locals() {
    let tmp = temp_dir();
    let d = tmp.path();
    write(d, "pytest.ini", "[pytest]\n");
    write(
        d,
        "test_l.py",
        "def test_l():\n    data = {'k': 1}\n    assert data['k'] == 2\n",
    );

    let (out, so, _) = kyto(d, &["-l"]);
    assert_eq!(out.status.code(), Some(1), "{so}");
    assert!(so.contains("        data       = {'k': 1}"), "{so}");

    let (_, so, _) = kyto(d, &["--showlocals", "--tb=long"]);
    assert!(so.contains("\ndata       = {'k': 1}"), "{so}");

    let (_, so, _) = kyto(d, &[]);
    assert!(!so.contains("data       ="), "{so}");
}

#[test]
fn stepwise_stops_at_failure_and_resumes_from_it() {
    let tmp = temp_dir();
    let d = tmp.path();
    write(d, "pytest.ini", "[pytest]\n");
    write(d, "test_a.py", "def test_1(): pass\n");
    let failing = "def test_2(): assert 0\n\ndef test_3(): pass\n\ndef test_4(): assert 0\n";
    write(d, "test_b.py", failing);

    // Run 1 stops at the first failure.
    let (out, so, _) = kyto(d, &["--sw"]);
    assert_eq!(out.status.code(), Some(1), "{so}");
    assert!(so.contains("1 failed, 1 passed"), "{so}");

    // Run 2 starts from the failed test and skips what passed before it.
    let (_, so, _) = kyto(d, &["--sw"]);
    assert!(
        so.contains("stepwise: skipping 1 already passed items."),
        "{so}"
    );
    assert!(so.contains("1 failed, 1 deselected"), "{so}");

    // --sw-skip ignores that failure and stops at the next one.
    let (_, so, _) = kyto(d, &["--sw-skip"]);
    assert!(so.contains("2 failed, 1 passed, 1 deselected"), "{so}");

    // State now points at test_4; fix it and resume from there.
    write(
        d,
        "test_b.py",
        "def test_2(): assert 0\n\ndef test_3(): pass\n\ndef test_4(): pass\n",
    );
    let (out, so, _) = kyto(d, &["--sw"]);
    assert_eq!(out.status.code(), Some(0), "{so}");
    assert!(so.contains("1 passed, 3 deselected"), "{so}");

    // --sw-reset runs everything again.
    let (_, so, _) = kyto(d, &["--sw-reset"]);
    assert!(
        so.contains("stepwise: resetting state, not skipping."),
        "{so}"
    );
    assert!(so.contains("1 failed, 1 passed"), "{so}");
}

#[test]
fn fixtures_lists_available_fixtures() {
    let tmp = temp_dir();
    let d = tmp.path();
    write(d, "pytest.ini", "[pytest]\n");
    write(
        d,
        "conftest.py",
        "import pytest\n\n@pytest.fixture(scope='session')\ndef db():\n    \"\"\"Database handle.\n\n    Long details.\"\"\"\n    return 1\n\n@pytest.fixture\ndef _private():\n    return 2\n",
    );
    write(
        d,
        "test_f.py",
        "import pytest\n\n@pytest.fixture\ndef local():\n    return 3\n\ndef test_f(db, local): pass\n",
    );

    let (out, so, se) = kyto(d, &["--fixtures"]);
    assert_eq!(out.status.code(), Some(0), "{so}\n{se}");
    assert!(so.contains("tmp_path -- kyto built-in"), "{so}");
    assert!(so.contains("fixtures defined from conftest"), "{so}");
    assert!(
        so.contains("db [session scope] -- conftest.py:3\n    Database handle.\n"),
        "{so}"
    );
    assert!(
        !so.contains("Long details") && !so.contains("_private"),
        "{so}"
    );
    assert!(so.contains("fixtures defined from test_f"), "{so}");
    assert!(
        so.contains("local -- test_f.py:3\n    no docstring available"),
        "{so}"
    );
    assert!(!so.contains("passed"), "no tests should run:\n{so}");

    let (_, so, _) = kyto(d, &["--fixtures", "-v"]);
    assert!(
        so.contains("_private -- conftest.py") && so.contains("Long details"),
        "{so}"
    );
}

#[test]
fn setup_show_prints_fixture_setup_and_teardown() {
    let tmp = temp_dir();
    let d = tmp.path();
    write(d, "pytest.ini", "[pytest]\n");
    write(
        d,
        "test_s.py",
        "import pytest\n\n@pytest.fixture(scope='session')\ndef sess():\n    yield 1\n\n@pytest.fixture(params=[1, 2])\ndef num(request, sess):\n    return request.param\n\ndef test_s(num): pass\n",
    );

    let (out, so, se) = kyto(d, &["--setup-show"]);
    assert_eq!(out.status.code(), Some(0), "{so}\n{se}");
    for line in [
        "SETUP    S sess",
        "        SETUP    F num (fixtures used: sess)[1]",
        "        test_s.py::test_s[1] (fixtures used: num, sess)",
        "        TEARDOWN F num[1]",
        "        TEARDOWN F num[2]",
        "TEARDOWN S sess",
    ] {
        assert!(so.contains(line), "missing {line:?}:\n{so}");
    }
    assert!(so.contains("2 passed"), "{so}");
}

#[test]
fn native_flags_do_not_fall_back_to_pytest() {
    let tmp = temp_dir();
    let d = tmp.path();
    write(d, "pytest.ini", "[pytest]\n");
    write(d, "test_n.py", "def test_n(): pass\n");
    for flag in [
        "--ignore=x",
        "--ignore-glob=*x*",
        "--deselect=x",
        "--strict-markers",
        "-l",
        "--sw",
        "--fixtures",
        "--setup-show",
    ] {
        let out = Command::new(kyto_bin())
            .args(["doctor", flag])
            .current_dir(d)
            .output()
            .unwrap();
        let so = String::from_utf8_lossy(&out.stdout);
        assert_eq!(out.status.code(), Some(0), "doctor {flag}:\n{so}");
    }
}
