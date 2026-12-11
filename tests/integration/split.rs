//! Native pytest-split: global, duration-balanced groups and interoperable duration files.
use std::fs;
use std::path::Path;
use std::process::{Command, Output};

use crate::common::{find_pytest_python, kyto_bin, temp_dir};

fn suite(project: &Path) {
    fs::write(project.join("test_a.py"), "import pytest\ndef test_z(): pass\ndef test_a(): pass\n@pytest.mark.parametrize('x', [1, 2])\ndef test_p(x): pass\n").unwrap();
    fs::write(
        project.join("test_b.py"),
        "def test_c(): pass\nclass TestK:\n    def test_m(self): pass\n",
    )
    .unwrap();
}

fn run(py: &str, project: &Path, args: &[&str]) -> (Output, String, String) {
    let out = Command::new(kyto_bin())
        .args(["--python", py, "--no-cache", "--color=no"])
        .args(args)
        .current_dir(project)
        .env_remove("PYTEST_ADDOPTS")
        .env_remove("KYTO_FALLBACK")
        .output()
        .unwrap();
    let stdout = String::from_utf8_lossy(&out.stdout).into_owned();
    let stderr = String::from_utf8_lossy(&out.stderr).into_owned();
    (out, stdout, stderr)
}

fn passed(stdout: &str) -> Vec<&str> {
    stdout
        .lines()
        .filter(|l| l.contains(" PASSED"))
        .filter_map(|l| l.split_whitespace().find(|w| w.contains("::")))
        .collect()
}

#[test]
fn split_groups_match_upstream_with_and_without_durations() {
    let Some(py) = find_pytest_python() else {
        return;
    };
    let tmp = temp_dir();
    let p = tmp.path();
    suite(p);
    // Literal memberships independently checked with pytest-split 0.11.0.
    for (durations, algorithm, expected) in [
        (
            false,
            "duration_based_chunks",
            vec![
                vec!["test_a.py::test_z", "test_a.py::test_a"],
                vec!["test_a.py::test_p[1]", "test_a.py::test_p[2]"],
                vec!["test_b.py::test_c", "test_b.py::TestK::test_m"],
            ],
        ),
        (
            false,
            "least_duration",
            vec![
                vec!["test_a.py::test_a", "test_a.py::test_p[1]"],
                vec!["test_a.py::test_p[2]", "test_b.py::test_c"],
                vec!["test_a.py::test_z", "test_b.py::TestK::test_m"],
            ],
        ),
        (
            true,
            "duration_based_chunks",
            vec![
                vec!["test_a.py::test_z"],
                vec![
                    "test_a.py::test_a",
                    "test_a.py::test_p[1]",
                    "test_a.py::test_p[2]",
                    "test_b.py::test_c",
                ],
                vec!["test_b.py::TestK::test_m"],
            ],
        ),
        (
            true,
            "least_duration",
            vec![
                vec!["test_a.py::test_z"],
                vec![
                    "test_a.py::test_a",
                    "test_a.py::test_p[1]",
                    "test_b.py::test_c",
                ],
                vec!["test_a.py::test_p[2]", "test_b.py::TestK::test_m"],
            ],
        ),
    ] {
        if durations {
            fs::write(p.join(".test_durations"), r#"{"test_a.py::test_z":8,"test_a.py::test_a":1,"test_a.py::test_p[1]":2,"test_a.py::test_p[2]":3,"test_b.py::test_c":4,"stale":999}"#).unwrap();
        }
        for (idx, want) in expected.iter().enumerate() {
            let group = (idx + 1).to_string();
            for mode in [
                &["-v"][..],
                &["-v", "-n", "2"][..],
                &["--collect-only", "-q"][..],
            ] {
                let mut args = vec![
                    "--splits=3",
                    "--group",
                    &group,
                    "--splitting-algorithm",
                    algorithm,
                ];
                args.extend_from_slice(mode);
                let (out, stdout, stderr) = run(&py, p, &args);
                assert!(out.status.success(), "{args:?}\n{stdout}\n{stderr}");
                assert!(!stderr.contains("falling back"), "{stderr}");
                let mut got = if mode.contains(&"--collect-only") {
                    stdout
                        .lines()
                        .filter(|l| l.starts_with("test_") && l.contains("::"))
                        .collect()
                } else {
                    passed(&stdout)
                };
                let mut want = want.clone();
                if mode.contains(&"-n") {
                    got.sort_unstable();
                    want.sort_unstable();
                }
                assert_eq!(got, want, "{args:?}\n{stdout}");
                if !mode.contains(&"--collect-only") {
                    assert!(
                        stdout.contains(&format!("{} deselected", 6 - want.len())),
                        "{stdout}"
                    );
                }
            }
        }
    }
}

#[test]
fn split_uses_final_dynamic_ids_after_filters_and_collection_hooks() {
    let Some(py) = find_pytest_python() else {
        return;
    };
    let tmp = temp_dir();
    let p = tmp.path();
    fs::write(
        p.join("test_s.py"),
        "def test_p(x): pass\ndef test_other(): pass\n",
    )
    .unwrap();
    fs::write(p.join("conftest.py"), "def pytest_generate_tests(metafunc):\n    if 'x' in metafunc.fixturenames:\n        metafunc.parametrize('x', range(6), ids=lambda x: 'id' + str(x))\ndef pytest_collection_modifyitems(items):\n    items.reverse()\n").unwrap();
    let (out, stdout, stderr) = run(
        &py,
        p,
        &[
            "-v",
            "-k",
            "test_p",
            "--deselect=test_s.py::test_p[id0]",
            "--splits=2",
            "--group=2",
        ],
    );
    assert!(out.status.success(), "{stdout}\n{stderr}");
    assert_eq!(
        passed(&stdout),
        ["test_s.py::test_p[id2]", "test_s.py::test_p[id1]"],
        "{stdout}"
    );
    assert!(stdout.contains("2 passed, 5 deselected"), "{stdout}");
}

#[test]
fn split_addopts_cli_precedence_and_plugin_recognition() {
    let Some(py) = find_pytest_python() else {
        return;
    };
    let tmp = temp_dir();
    let p = tmp.path();
    suite(p);
    fs::write(p.join("pytest.ini"), "[pytest]\naddopts = --splits 3 --group=1 --splitting-algorithm=least_duration --durations-path times.json\nrequired_plugins = pytest-split\n").unwrap();
    // The package need not be installed: split is built in, including explicit -p requests.
    fs::write(p.join("conftest.py"), "pytest_plugins = ['pytest_split.plugin']\ndef pytest_configure(config):\n    assert config.getoption('splits') == 3\n    assert config.getoption('group') == 2\n    assert config.getoption('splitting_algorithm') == 'least_duration'\n").unwrap();
    let (out, stdout, stderr) = run(&py, p, &["-v", "--group=2", "-p", "pytest_split.plugin"]);
    assert!(out.status.success(), "{stdout}\n{stderr}");
    assert!(!stderr.contains("falling back"), "{stderr}");
    assert_eq!(
        passed(&stdout),
        ["test_a.py::test_p[2]", "test_b.py::test_c"],
        "{stdout}"
    );
}

#[test]
fn split_stores_merges_and_cleans_phase_durations_in_seconds() {
    let Some(py) = find_pytest_python() else {
        return;
    };
    let tmp = temp_dir();
    let p = tmp.path();
    fs::create_dir(p.join("project")).unwrap();
    fs::write(p.join("project/pytest.ini"), "[pytest]\n").unwrap();
    fs::write(p.join("project/test_s.py"), "import pytest, time\n@pytest.fixture\ndef slow():\n    time.sleep(.04)\n    yield\n    time.sleep(.04)\ndef test_a(slow):\n    time.sleep(.04)\ndef test_b(): pass\ndef test_failed(): assert False\n").unwrap();
    // Legacy list-of-pairs input, relative to invocation cwd rather than detected rootdir.
    fs::write(
        p.join("times.json"),
        r#"[["old::test",10],["test_s.py::test_b",99]]"#,
    )
    .unwrap();
    let (out, stdout, stderr) = run(
        &py,
        p,
        &[
            "project",
            "-n",
            "2",
            "--store-durations",
            "--durations-path=times.json",
        ],
    );
    assert_eq!(out.status.code(), Some(1), "{stdout}\n{stderr}");
    assert!(
        stdout.contains("[pytest-split] Stored test durations in times.json"),
        "{stdout}"
    );
    let data: serde_json::Value =
        serde_json::from_slice(&fs::read(p.join("times.json")).unwrap()).unwrap();
    assert_eq!(data["old::test"].as_f64(), Some(10.0));
    let slow = data["test_s.py::test_a"].as_f64().unwrap();
    assert!(slow >= 0.1 && slow < 10., "{data}");
    assert!(data["test_s.py::test_b"].as_f64().unwrap() < 10., "{data}");
    assert!(data["test_s.py::test_failed"].is_number(), "{data}");
    let (out, stdout, stderr) = run(
        &py,
        p,
        &[
            "project",
            "-k",
            "test_b",
            "--store-durations",
            "--clean-durations",
            "--durations-path",
            "times.json",
        ],
    );
    assert!(out.status.success(), "{stdout}\n{stderr}");
    let data: serde_json::Value =
        serde_json::from_slice(&fs::read(p.join("times.json")).unwrap()).unwrap();
    assert_eq!(data.as_object().unwrap().len(), 1, "{data}");
    assert!(data["test_s.py::test_b"].is_number(), "{data}");
}

#[test]
fn split_validates_options_and_handles_empty_groups() {
    let Some(py) = find_pytest_python() else {
        return;
    };
    let tmp = temp_dir();
    let p = tmp.path();
    suite(p);
    for (args, message) in [
        (vec!["--splits=2"], "--group"),
        (vec!["--group=1"], "--splits"),
        (vec!["--splits=0", "--group=1"], "must be >= 1"),
        (vec!["--splits=-1", "--group=1"], "must be >= 1"),
        (vec!["--splits=2", "--group=0"], "--group"),
        (vec!["--splits=2", "--group=3"], "--group"),
        (vec!["--splits=no", "--group=1"], "--splits"),
        (vec!["--splitting-algorithm=no"], "--splitting-algorithm"),
        (
            vec!["-p", "no:pytest-split", "--splits=2", "--group=1"],
            "--splits",
        ),
    ] {
        let (out, stdout, stderr) = run(&py, p, &args);
        assert_eq!(out.status.code(), Some(4), "{args:?}\n{stdout}\n{stderr}");
        assert!(stderr.contains(message), "{args:?}\n{stderr}");
    }
    for algorithm in ["duration_based_chunks", "least_duration"] {
        let (out, stdout, stderr) = run(
            &py,
            p,
            &[
                "--splits=8",
                "--group=8",
                "--splitting-algorithm",
                algorithm,
            ],
        );
        assert_eq!(out.status.code(), Some(5), "{stdout}\n{stderr}");
        assert!(stdout.contains("6 deselected"), "{stdout}");
    }
    fs::write(p.join(".test_durations"), "not json").unwrap();
    let (out, stdout, stderr) = run(&py, p, &["--splits=2", "--group=1"]);
    assert!(!out.status.success(), "{stdout}");
    assert!(stderr.contains(".test_durations"), "{stderr}");
}

#[test]
fn split_installed_plugin_matches_pytest_collection() {
    let Some(py) = find_pytest_python() else {
        return;
    };
    let Ok(site) = std::env::var("KYTO_TEST_PYTEST_SPLIT_DIR") else {
        return;
    };
    let tmp = temp_dir();
    let p = tmp.path();
    suite(p);
    fs::write(p.join("test_c.py"), "import unittest\nclass TestU(unittest.TestCase):\n    def test_a(self): pass\n    def test_z(self): pass\n").unwrap();
    fs::write(
        p.join(".test_durations"),
        r#"{"test_a.py::test_z":8,"test_b.py::test_c":4,"test_c.py::TestU::test_a":2,"stale":999}"#,
    )
    .unwrap();
    for algorithm in ["duration_based_chunks", "least_duration"] {
        for group in ["1", "2", "3"] {
            let args = [
                "--collect-only",
                "-q",
                "--splits=3",
                "--group",
                group,
                "--splitting-algorithm",
                algorithm,
            ];
            let expected = Command::new(&py)
                .args(["-m", "pytest"])
                .args(args)
                .current_dir(p)
                .env("PYTHONPATH", &site)
                .env_remove("PYTEST_ADDOPTS")
                .env_remove("PYTEST_DISABLE_PLUGIN_AUTOLOAD")
                .output()
                .unwrap();
            assert!(expected.status.success(), "{expected:?}");
            let actual = Command::new(kyto_bin())
                .args(["--python", &py])
                .args(args)
                .current_dir(p)
                .env("PYTHONPATH", &site)
                .env_remove("PYTEST_ADDOPTS")
                .env_remove("PYTEST_DISABLE_PLUGIN_AUTOLOAD")
                .output()
                .unwrap();
            assert!(actual.status.success(), "{actual:?}");
            let err = String::from_utf8_lossy(&actual.stderr);
            assert!(!err.contains("falling back"), "{err}");
            let ids = |out: &Output| {
                String::from_utf8_lossy(&out.stdout)
                    .lines()
                    .filter(|l| l.starts_with("test_") && l.contains("::"))
                    .map(str::to_owned)
                    .collect::<Vec<_>>()
            };
            assert_eq!(ids(&actual), ids(&expected), "{algorithm} group {group}");
        }
    }
}

#[test]
fn split_last_addopts_value_wins_and_cli_overrides_it() {
    let Some(py) = find_pytest_python() else {
        return;
    };
    let tmp = temp_dir();
    let p = tmp.path();
    suite(p);
    fs::write(
        p.join("pytest.ini"),
        "[pytest]\naddopts = --splits=2 --splits 3 --group=1 --group 2\n",
    )
    .unwrap();
    let (out, stdout, stderr) = run(&py, p, &["-v"]);
    assert!(out.status.success(), "{stdout}\n{stderr}");
    assert_eq!(
        passed(&stdout),
        ["test_a.py::test_p[1]", "test_a.py::test_p[2]"],
        "{stdout}"
    );
    let (out, stdout, stderr) = run(&py, p, &["-v", "--splits=2", "--group=1"]);
    assert!(out.status.success(), "{stdout}\n{stderr}");
    assert_eq!(
        passed(&stdout),
        [
            "test_a.py::test_z",
            "test_a.py::test_a",
            "test_a.py::test_p[1]"
        ],
        "{stdout}"
    );
}

#[test]
fn split_duration_storage_addopts_and_collect_only() {
    let Some(py) = find_pytest_python() else {
        return;
    };
    let tmp = temp_dir();
    let p = tmp.path();
    suite(p);
    fs::write(
        p.join("pytest.ini"),
        "[pytest]\naddopts = --store-durations --clean-durations --durations-path=times.json\n",
    )
    .unwrap();
    fs::write(p.join("times.json"), r#"{"old":999}"#).unwrap();
    let (out, stdout, stderr) = run(&py, p, &["-k", "test_c", "--durations-path=override.json"]);
    assert!(out.status.success(), "{stdout}\n{stderr}");
    let data: serde_json::Value =
        serde_json::from_slice(&fs::read(p.join("override.json")).unwrap()).unwrap();
    assert_eq!(data.as_object().unwrap().len(), 1, "{data}");
    assert!(data["test_b.py::test_c"].is_number(), "{data}");
    let (out, stdout, stderr) = run(&py, p, &["--collect-only"]);
    assert!(out.status.success(), "{stdout}\n{stderr}");
    let data: serde_json::Value =
        serde_json::from_slice(&fs::read(p.join("times.json")).unwrap()).unwrap();
    assert_eq!(data, serde_json::json!({}));
}

#[test]
fn split_preserves_other_groups_in_scheduler_timing_cache() {
    let Some(py) = find_pytest_python() else {
        return;
    };
    let tmp = temp_dir();
    let p = tmp.path();
    fs::write(p.join("test_s.py"), "import time\ndef test_a(): time.sleep(.02)\ndef test_b(): time.sleep(.02)\ndef test_c(): time.sleep(.02)\ndef test_d(): time.sleep(.02)\n").unwrap();
    let cached_run = |args: &[&str]| {
        let out = Command::new(kyto_bin())
            .args(["--python", &py])
            .args(args)
            .current_dir(p)
            .env_remove("PYTEST_ADDOPTS")
            .env_remove("KYTO_FALLBACK")
            .output()
            .unwrap();
        assert!(out.status.success(), "{out:?}");
        serde_json::from_slice::<serde_json::Value>(
            &fs::read(p.join(".kyto_cache/timings.json")).unwrap(),
        )
        .unwrap()
    };
    let before = cached_run(&[]);
    let after = cached_run(&["--splits=4", "--group=1"]);
    assert_eq!(after["tests"].as_object().unwrap().len(), 4, "{after}");
    for name in ["test_b", "test_c", "test_d"] {
        let id = format!("test_s.py::{name}");
        assert_eq!(before["tests"][&id], after["tests"][&id], "{after}");
    }
    assert!(
        after["files"]["test_s.py"].as_f64().unwrap()
            >= before["files"]["test_s.py"].as_f64().unwrap(),
        "{after}"
    );
}

#[test]
fn split_does_not_overwrite_conftest_options_with_shared_destination_names() {
    let Some(py) = find_pytest_python() else {
        return;
    };
    let tmp = temp_dir();
    let p = tmp.path();
    fs::write(
        p.join("test_s.py"),
        "def test_group(pytestconfig):\n    assert pytestconfig.getoption('group') == 'staging'\n",
    )
    .unwrap();
    fs::write(p.join("conftest.py"), "def pytest_addoption(parser):\n    parser.addoption('--service-group', dest='group', default='none')\n").unwrap();
    for args in [
        &["--service-group=staging"][..],
        &["--service-group=staging", "--store-durations"][..],
    ] {
        let (out, stdout, stderr) = run(&py, p, args);
        assert!(out.status.success(), "{stdout}\n{stderr}");
    }
}

#[test]
fn split_chunks_partition_the_randomized_collection() {
    let Some(py) = find_pytest_python() else {
        return;
    };
    let tmp = temp_dir();
    let p = tmp.path();
    suite(p);
    let ids = |stdout: &str| {
        stdout
            .lines()
            .filter(|l| l.starts_with("test_") && l.contains("::"))
            .map(str::to_owned)
            .collect::<Vec<_>>()
    };
    for random in [
        &["--randomly", "--randomly-seed=5"][..],
        &["--random-order-bucket=global", "--random-order-seed=42"][..],
    ] {
        let mut args = vec!["--collect-only", "-q"];
        args.extend_from_slice(random);
        let (out, stdout, stderr) = run(&py, p, &args);
        assert!(out.status.success(), "{stdout}\n{stderr}");
        let all = ids(&stdout);
        let mut joined = Vec::new();
        for group in ["1", "2", "3"] {
            let mut args = args.clone();
            args.extend_from_slice(&["--splits=3", "--group", group]);
            let (out, stdout, stderr) = run(&py, p, &args);
            assert!(out.status.success(), "{stdout}\n{stderr}");
            joined.extend(ids(&stdout));
        }
        assert_eq!(joined, all, "random flags: {random:?}");
    }
}

#[test]
fn split_reports_group_algorithm_and_estimated_duration_once() {
    let Some(py) = find_pytest_python() else {
        return;
    };
    let tmp = temp_dir();
    let p = tmp.path();
    suite(p);
    for mode in [&["-v"][..], &["--collect-only", "-q"][..], &["-n", "2"][..]] {
        let mut args = mode.to_vec();
        args.extend_from_slice(&["--splits=3", "--group=2"]);
        let (out, stdout, stderr) = run(&py, p, &args);
        assert!(out.status.success(), "{stdout}\n{stderr}");
        assert!(
            stdout.contains("[pytest-split] No test durations found."),
            "{stdout}"
        );
        assert_eq!(
            stdout
                .matches("[pytest-split] Splitting tests with algorithm: duration_based_chunks")
                .count(),
            1,
            "{stdout}"
        );
        assert_eq!(
            stdout
                .matches("[pytest-split] Running group 2/3 (estimated duration: 2.00s)")
                .count(),
            1,
            "{stdout}"
        );
    }
}
