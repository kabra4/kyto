//! Native `pytest-shard`: `--shard-id` / `--num-shards` keep the items whose node id hash
//! (`int.from_bytes(sha256(nodeid), "little") % num_shards`) equals the shard id.

use std::fs;
use std::path::Path;
use std::process::{Command, Output};

use crate::common::{find_pytest_python, kyto_bin, temp_dir};

const TESTS: &str = r#"import pytest

def test_a(): pass
def test_b(): pass
def test_c(): pass
def test_d(): pass

@pytest.mark.parametrize("x", [1, 2, 3])
def test_p(x): pass

class TestK:
    def test_m(self): pass
"#;

/// Split computed once with the real plugin (`pytest_shard.pytest_shard.sha256hash`, 0.1.2).
const EXPECTED: &[(u64, &[&[&str]])] = &[
    (
        2,
        &[
            &[
                "test_s.py::test_a",
                "test_s.py::test_b",
                "test_s.py::test_c",
                "test_s.py::test_p[1]",
                "test_s.py::test_p[3]",
            ],
            &[
                "test_s.py::test_d",
                "test_s.py::test_p[2]",
                "test_s.py::TestK::test_m",
            ],
        ],
    ),
    (
        3,
        &[
            &[
                "test_s.py::test_a",
                "test_s.py::test_p[2]",
                "test_s.py::test_p[3]",
            ],
            &[
                "test_s.py::test_d",
                "test_s.py::test_p[1]",
                "test_s.py::TestK::test_m",
            ],
            &["test_s.py::test_b", "test_s.py::test_c"],
        ],
    ),
    (
        4,
        &[
            &["test_s.py::test_c", "test_s.py::test_p[1]"],
            &["test_s.py::test_d"],
            &[
                "test_s.py::test_a",
                "test_s.py::test_b",
                "test_s.py::test_p[3]",
            ],
            &["test_s.py::test_p[2]", "test_s.py::TestK::test_m"],
        ],
    ),
];

#[test]
fn shard_split_matches_pytest_shard_hash() {
    let Some(py) = find_pytest_python() else {
        return;
    };
    let tmp = temp_dir();
    let project = tmp.path();
    fs::write(project.join("test_s.py"), TESTS).unwrap();

    for (total, shards) in EXPECTED {
        for (id, expected) in shards.iter().enumerate() {
            let (id, total) = (id.to_string(), total.to_string());
            let args = ["-v", "--shard-id", &id, "--num-shards", &total];
            let (out, stdout, stderr) = run(&py, project, &args, &[]);
            assert!(out.status.success(), "STDOUT:\n{stdout}\nSTDERR:\n{stderr}");
            assert_eq!(passed(&stdout), *expected, "shard {id}/{total}:\n{stdout}");

            // `--collect-only` and xdist give the same split.
            let args = [
                "--collect-only",
                "-q",
                "--shard-id",
                &id,
                "--num-shards",
                &total,
            ];
            let (_, stdout, stderr) = run(&py, project, &args, &[]);
            let listed: Vec<&str> = stdout.lines().filter(|l| l.contains("::")).collect();
            assert_eq!(
                listed, *expected,
                "collect {id}/{total}:\n{stdout}\n{stderr}"
            );

            let args = ["-v", "-n", "2", "--shard-id", &id, "--num-shards", &total];
            let (out, stdout, stderr) = run(&py, project, &args, &[]);
            assert!(out.status.success(), "STDOUT:\n{stdout}\nSTDERR:\n{stderr}");
            let mut got = passed(&stdout);
            let mut want = expected.to_vec();
            got.sort_unstable();
            want.sort_unstable();
            assert_eq!(got, want, "xdist shard {id}/{total}:\n{stdout}");
        }
    }
}

#[test]
fn shard_runs_natively_with_plugin_installed_and_addopts() {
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
        project.join("pytest.ini"),
        "[pytest]\naddopts = --shard-id=1 --num-shards 2\n",
    )
    .unwrap();
    fs::write(project.join("test_s.py"), TESTS).unwrap();
    let pythonpath = site.to_string_lossy().into_owned();
    let env = [("PYTHONPATH", pythonpath.as_str())];

    let (out, stdout, stderr) = run(&py, &project, &["-v"], &env);
    assert!(out.status.success(), "STDOUT:\n{stdout}\nSTDERR:\n{stderr}");
    assert!(!stderr.contains("falling back"), "STDERR:\n{stderr}");
    assert_eq!(passed(&stdout), EXPECTED[0].1[1], "{stdout}");

    // CLI flags win over addopts.
    let (out, stdout, stderr) = run(&py, &project, &["-v", "--shard-id", "0"], &env);
    assert!(out.status.success(), "STDOUT:\n{stdout}\nSTDERR:\n{stderr}");
    assert_eq!(passed(&stdout), EXPECTED[0].1[0], "{stdout}");
}

#[test]
fn shard_filters_before_deselection_like_pytest() {
    let Some(py) = find_pytest_python() else {
        return;
    };
    let tmp = temp_dir();
    let project = tmp.path();
    fs::write(project.join("test_s.py"), TESTS).unwrap();

    // pytest-shard drops items silently, then `-k` deselects inside the shard only:
    // pytest reports `1 passed, 2 deselected` for shard 1 of 3.
    let args = ["-v", "-k", "test_p", "--shard-id=1", "--num-shards=3"];
    let (out, stdout, stderr) = run(&py, project, &args, &[]);
    assert!(out.status.success(), "STDOUT:\n{stdout}\nSTDERR:\n{stderr}");
    assert_eq!(passed(&stdout), ["test_s.py::test_p[1]"], "{stdout}");
    assert!(stdout.contains("1 passed, 2 deselected"), "{stdout}");

    let args = [
        "--deselect",
        "test_s.py::test_b",
        "--shard-id=2",
        "--num-shards=3",
    ];
    let (out, stdout, stderr) = run(&py, project, &args, &[]);
    assert!(out.status.success(), "STDOUT:\n{stdout}\nSTDERR:\n{stderr}");
    assert!(stdout.contains("1 passed, 1 deselected"), "{stdout}");
}

#[test]
fn shard_rejects_bad_values_like_pytest_shard() {
    let Some(py) = find_pytest_python() else {
        return;
    };
    let tmp = temp_dir();
    let project = tmp.path();
    fs::write(project.join("test_s.py"), TESTS).unwrap();

    // `positive_int` rejects the value: usage error.
    let (out, _, stderr) = run(&py, project, &["--shard-id=-1", "--num-shards=2"], &[]);
    assert_eq!(out.status.code(), Some(4), "STDERR:\n{stderr}");
    assert!(
        stderr.contains("argument --shard-id: invalid positive_int value: '-1'"),
        "STDERR:\n{stderr}"
    );

    // `shard_id >= num_shards` raises in `pytest_collection_modifyitems`: internal error.
    for args in [&["--shard-id=2", "--num-shards=2"][..], &["--num-shards=0"]] {
        let (out, _, stderr) = run(&py, project, args, &[]);
        assert_eq!(out.status.code(), Some(3), "{args:?} STDERR:\n{stderr}");
        assert!(stderr.contains("must be less than"), "STDERR:\n{stderr}");
    }

    // kyto does not apply `PYTEST_ADDOPTS`, so shard flags there need pytest.
    let env = [("PYTEST_ADDOPTS", "--shard-id=1 --num-shards=2")];
    let (_, _, stderr) = run(&py, project, &[], &env);
    assert!(
        stderr.contains("falling back to pytest") && stderr.contains("pytest-shard"),
        "STDERR:\n{stderr}"
    );
}

fn run(py: &str, project: &Path, args: &[&str], envs: &[(&str, &str)]) -> (Output, String, String) {
    let mut cmd = Command::new(kyto_bin());
    cmd.args(["--python", py, "--no-cache", "--color=no"])
        .args(args)
        .current_dir(project)
        .env_remove("PYTEST_ADDOPTS")
        .env_remove("KYTO_FALLBACK");
    for (k, v) in envs {
        cmd.env(k, v);
    }
    let out = cmd.output().unwrap();
    let stdout = String::from_utf8_lossy(&out.stdout).into_owned();
    let stderr = String::from_utf8_lossy(&out.stderr).into_owned();
    (out, stdout, stderr)
}

/// Node ids of `PASSED` lines from `-v` output, in report order.
fn passed(stdout: &str) -> Vec<&str> {
    stdout
        .lines()
        .filter(|l| l.contains(" PASSED"))
        .filter_map(|l| l.split_whitespace().find(|w| w.contains("::")))
        .collect()
}

/// A fake `pytest-shard` distribution: its `pytest11` entry point must not force a fallback.
fn install_fake_plugin(site: &Path) {
    fs::write(
        site.join("pytest_shard.py"),
        "def pytest_addoption(parser):\n    \
         parser.addoption(\"--shard-id\", type=int, default=0)\n    \
         parser.addoption(\"--num-shards\", type=int, default=1)\n",
    )
    .unwrap();
    let dist_info = site.join("pytest_shard-0.1.2.dist-info");
    fs::create_dir_all(&dist_info).unwrap();
    fs::write(
        dist_info.join("entry_points.txt"),
        "[pytest11]\npytest-shard = pytest_shard\n",
    )
    .unwrap();
    fs::write(
        dist_info.join("METADATA"),
        "Metadata-Version: 2.1\nName: pytest-shard\nVersion: 0.1.2\n",
    )
    .unwrap();
}
