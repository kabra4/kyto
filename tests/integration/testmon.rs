//! Built-in pytest-testmon (`--testmon`) and per-test coverage contexts (`--cov-context=test`).

use std::fs;
use std::path::Path;
use std::process::{Command, Output};

use crate::common::{kyto_bin, temp_dir};

const CALC: &str = r#"FACTOR = 2


def add(a, b):
    return a + b


def mul(a, b):
    return a * b * FACTOR // 2


class Box:
    def size(self):
        return 3
"#;

const TEST_ADD: &str = r#"from pkg.calc import add


def test_add():
    assert add(1, 2) == 3


def test_add_zero():
    assert add(0, 0) == 0
"#;

const TEST_MUL: &str = r#"import pytest

from pkg.calc import Box, mul


@pytest.mark.parametrize("a", [1, 2])
def test_mul(a):
    assert mul(a, 1) == a


def test_box():
    assert Box().size() == 3
"#;

fn write_project(root: &Path) {
    fs::create_dir_all(root.join("pkg")).unwrap();
    fs::write(root.join("pkg/__init__.py"), "").unwrap();
    fs::write(root.join("pkg/calc.py"), CALC).unwrap();
    fs::write(root.join("test_add.py"), TEST_ADD).unwrap();
    fs::write(root.join("test_mul.py"), TEST_MUL).unwrap();
}

fn kyto(root: &Path, args: &[&str]) -> (Output, String) {
    let out = Command::new(kyto_bin())
        .args(["--color=no", "-p", "no:randomly"])
        .args(args)
        .current_dir(root)
        .output()
        .unwrap();
    let text = format!(
        "{}\n{}",
        String::from_utf8_lossy(&out.stdout),
        String::from_utf8_lossy(&out.stderr)
    );
    (out, text)
}

/// Run and return the node ids that ran (`-v` lines).
fn ran(root: &Path, args: &[&str]) -> (Vec<String>, String) {
    let mut all = vec!["-v"];
    all.extend_from_slice(args);
    let (out, text) = kyto(root, &all);
    assert!(
        out.status.code() == Some(0) || out.status.code() == Some(1),
        "kyto {args:?} crashed:\n{text}"
    );
    let mut ids: Vec<String> = text
        .lines()
        .filter(|l| l.contains(" PASSED") || l.contains(" FAILED"))
        .filter_map(|l| l.split_whitespace().next().map(str::to_string))
        .collect();
    ids.sort();
    (ids, text)
}

fn edit(path: &Path, from: &str, to: &str) {
    let s = fs::read_to_string(path).unwrap();
    assert!(s.contains(from), "{from:?} not in {}", path.display());
    fs::write(path, s.replacen(from, to, 1)).unwrap();
}

#[test]
fn testmon_runs_only_tests_affected_by_changes() {
    let tmp = temp_dir();
    let root = tmp.path();
    write_project(root);
    let calc = root.join("pkg/calc.py");

    let (ids, text) = ran(root, &["--testmon"]);
    assert_eq!(ids.len(), 5, "{text}");
    assert!(text.contains("testmon: new DB"), "{text}");
    assert!(root.join(".kyto_cache/testmon.json").is_file());

    // Nothing changed: everything is deselected, and the run still passes.
    let (out, text) = kyto(root, &["--testmon"]);
    assert_eq!(out.status.code(), Some(0), "{text}");
    assert!(text.contains("5 deselected"), "{text}");
    assert!(
        text.contains("changed files: 0, unchanged files: 2"),
        "{text}"
    );

    // A function body: only the tests that ran it.
    edit(&calc, "return a + b", "return b + a");
    let (ids, text) = ran(root, &["--testmon"]);
    assert_eq!(
        ids,
        ["test_add.py::test_add", "test_add.py::test_add_zero"],
        "{text}"
    );
    assert!(text.contains("3 deselected"), "{text}");
    assert!(
        text.contains("changed files: test_add.py, unchanged files: 1"),
        "{text}"
    );

    // A method body.
    edit(&calc, "return 3", "return 1 + 2");
    let (ids, text) = ran(root, &["--testmon"]);
    assert_eq!(ids, ["test_mul.py::test_box"], "{text}");

    // Comments, blank lines and moved code change nothing.
    edit(&calc, "def add(a, b):", "# a comment\n\n\ndef add(a, b):");
    let (ids, text) = ran(root, &["--testmon"]);
    assert!(ids.is_empty(), "{text}");

    // Module-level code: every test that used the module.
    edit(&calc, "FACTOR = 2", "FACTOR = 2\nOTHER = 1");
    let (ids, text) = ran(root, &["--testmon"]);
    assert_eq!(ids.len(), 5, "{text}");

    // A test's own body.
    edit(
        &root.join("test_mul.py"),
        "assert Box().size() == 3",
        "assert Box().size() == 3 > 0",
    );
    let (ids, text) = ran(root, &["--testmon"]);
    assert_eq!(ids, ["test_mul.py::test_box"], "{text}");
}

#[test]
fn testmon_reruns_failures_and_learns_new_and_removed_tests() {
    let tmp = temp_dir();
    let root = tmp.path();
    write_project(root);
    let calc = root.join("pkg/calc.py");
    kyto(root, &["--testmon"]);

    edit(&calc, "* FACTOR // 2", "* FACTOR // 2 + 1");
    let (out, text) = kyto(root, &["--testmon"]);
    assert_eq!(out.status.code(), Some(1), "{text}");
    assert!(text.contains("2 failed, 3 deselected"), "{text}");

    // Failed tests run again with no change, until they pass.
    let (out, text) = kyto(root, &["--testmon"]);
    assert!(text.contains("2 failed, 3 deselected"), "{text}");
    assert_eq!(out.status.code(), Some(1));
    edit(&calc, "* FACTOR // 2 + 1", "* FACTOR // 2");
    let (_, text) = kyto(root, &["--testmon"]);
    assert!(text.contains("2 passed, 3 deselected"), "{text}");
    let (_, text) = kyto(root, &["--testmon"]);
    assert!(text.contains("5 deselected"), "{text}");

    // A new test runs (its file changed, so its neighbours do too); then it is known.
    let test_add = root.join("test_add.py");
    let with_new = format!("{TEST_ADD}\n\ndef test_new():\n    assert True\n");
    fs::write(&test_add, &with_new).unwrap();
    let (ids, text) = ran(root, &["--testmon"]);
    assert!(ids.contains(&"test_add.py::test_new".to_string()), "{text}");
    let (ids, _) = ran(root, &["--testmon"]);
    assert!(ids.is_empty());

    // A removed test is forgotten; a removed file's tests too.
    fs::write(&test_add, TEST_ADD).unwrap();
    kyto(root, &["--testmon"]);
    fs::remove_file(root.join("test_mul.py")).unwrap();
    kyto(root, &["--testmon"]);
    let db = fs::read_to_string(root.join(".kyto_cache/testmon.json")).unwrap();
    let db: serde_json::Value = serde_json::from_str(&db).unwrap();
    let mut known: Vec<&str> = db["tests"]
        .as_object()
        .unwrap()
        .keys()
        .map(String::as_str)
        .collect();
    known.sort();
    assert_eq!(
        known,
        ["test_add.py::test_add", "test_add.py::test_add_zero"]
    );
}

#[test]
fn testmon_with_workers_runtime_collection_and_hooks() {
    let tmp = temp_dir();
    let root = tmp.path();
    write_project(root);
    // Runtime-only parametrization (ids from a fixture) and a runtest hook (full run path).
    fs::write(
        root.join("conftest.py"),
        r#"import pytest


@pytest.fixture(params=[1, 2])
def num(request):
    return request.param


def pytest_runtest_setup(item):
    pass
"#,
    )
    .unwrap();
    fs::write(
        root.join("test_fixture.py"),
        "from pkg.calc import mul\n\n\ndef test_fx(num):\n    assert mul(num, 1) == num\n",
    )
    .unwrap();

    let (ids, text) = ran(root, &["--testmon", "-n", "2"]);
    assert_eq!(ids.len(), 7, "{text}");
    let (out, text) = kyto(root, &["--testmon", "-n", "2"]);
    assert_eq!(out.status.code(), Some(0), "{text}");
    assert!(text.contains("7 deselected"), "{text}");

    edit(
        &root.join("pkg/calc.py"),
        "* FACTOR // 2",
        "* FACTOR // 2 * 1",
    );
    let (ids, text) = ran(root, &["--testmon", "-n", "2"]);
    assert_eq!(
        ids,
        [
            "test_fixture.py::test_fx[1]",
            "test_fixture.py::test_fx[2]",
            "test_mul.py::test_mul[1]",
            "test_mul.py::test_mul[2]",
        ],
        "{text}"
    );
}

#[test]
fn testmon_selection_and_collection_switches() {
    let tmp = temp_dir();
    let root = tmp.path();
    write_project(root);
    let calc = root.join("pkg/calc.py");
    kyto(root, &["--testmon"]);
    edit(&calc, "return a + b", "return b + a");

    // `-k` turns selection off (collection stays on).
    let (ids, text) = ran(root, &["--testmon", "-k", "add or box"]);
    assert_eq!(ids.len(), 3, "{text}");
    assert!(
        text.contains("testmon: selection automatically deactivated because -k was used"),
        "{text}"
    );
    // Under `-q` the header is hidden, so say it on stderr instead of silently running all.
    let (_, text) = kyto(root, &["-q", "--testmon", "-m", "not slow"]);
    assert!(
        text.contains("testmon is not deselecting anything because -m was used")
            && text.contains("--testmon-forceselect"),
        "{text}"
    );
    let (_, text) = kyto(root, &["-q", "--testmon-forceselect", "-m", "not slow"]);
    assert!(!text.contains("not deselecting anything"), "{text}");
    // ... unless forced.
    edit(&calc, "return b + a", "return a + b");
    let (ids, text) = ran(root, &["--testmon-forceselect", "-k", "add or box"]);
    assert_eq!(
        ids,
        ["test_add.py::test_add", "test_add.py::test_add_zero"],
        "{text}"
    );

    // `--testmon-nocollect` selects but records nothing: the same tests stay affected.
    edit(&calc, "return 3", "return 4 - 1");
    let (ids, text) = ran(root, &["--testmon-nocollect"]);
    assert_eq!(ids, ["test_mul.py::test_box"], "{text}");
    assert!(text.contains("testmon: collection deactivated"), "{text}");
    let (ids, _) = ran(root, &["--testmon"]);
    assert_eq!(ids, ["test_mul.py::test_box"]);

    // `--testmon-noselect` runs everything, recording.
    let (ids, text) = ran(root, &["--testmon-noselect"]);
    assert_eq!(ids.len(), 5, "{text}");
    assert!(text.contains("testmon: selection deactivated"), "{text}");

    // `--no-testmon` wins over `--testmon` (e.g. from addopts).
    fs::write(root.join("pytest.ini"), "[pytest]\naddopts = --testmon\n").unwrap();
    let (ids, text) = ran(root, &["--no-testmon"]);
    assert_eq!(ids.len(), 5, "{text}");
    assert!(
        text.contains("testmon: deactivated through --no-testmon"),
        "{text}"
    );
    let (out, text) = kyto(root, &[]);
    assert!(text.contains("5 deselected"), "{text}");
    assert_eq!(out.status.code(), Some(0));

    // A named environment keeps its own data.
    let (ids, text) = ran(root, &["--testmon-env", "other"]);
    assert_eq!(ids.len(), 5, "{text}");
    assert!(text.contains("new DB, environment: other"), "{text}");
    let names: Vec<String> = fs::read_dir(root.join(".kyto_cache"))
        .unwrap()
        .map(|e| e.unwrap().file_name().to_string_lossy().to_string())
        .filter(|n| n.starts_with("testmon"))
        .collect();
    assert_eq!(names.len(), 2, "{names:?}");
}

#[test]
fn cov_context_test_records_which_test_ran_each_line() {
    let tmp = temp_dir();
    let root = tmp.path();
    write_project(root);
    // Import the covered module during collection in every worker. Otherwise a worker
    // running only test_box.py may first import it inside box(), correctly adding setup
    // attribution to import-time lines and making the assertion below schedule-dependent.
    fs::write(
        root.join("conftest.py"),
        "import pytest\nfrom pkg.calc import Box\n\n@pytest.fixture\ndef box():\n    from pkg.calc import Box\n    return Box()\n\n\ndef pytest_runtest_setup(item):\n    pass\n",
    )
    .unwrap();
    fs::write(
        root.join("test_box.py"),
        "def test_box_fixture(box):\n    assert box.size() == 3\n",
    )
    .unwrap();

    for workers in ["0", "2"] {
        let (out, text) = kyto(
            root,
            &[
                "--cov=pkg",
                "--cov=conftest.py",
                "--cov-context=test",
                "--cov-report=json:cov.json",
                "--cov-report=html:htmlcov",
                "-n",
                workers,
            ],
        );
        assert_eq!(out.status.code(), Some(0), "{text}");
        let doc: serde_json::Value =
            serde_json::from_str(&fs::read_to_string(root.join("cov.json")).unwrap()).unwrap();
        assert_eq!(doc["meta"]["show_contexts"], true);
        let ctx = &doc["files"]["pkg/calc.py"]["contexts"];
        let names = |line: &str| -> Vec<String> {
            ctx[line]
                .as_array()
                .unwrap_or_else(|| panic!("no contexts for line {line}: {ctx}"))
                .iter()
                .map(|v| v.as_str().unwrap().to_string())
                .collect()
        };
        assert_eq!(
            names("5"),
            [
                "test_add.py::test_add_zero|run",
                "test_add.py::test_add|run"
            ]
        );
        assert_eq!(
            names("9"),
            [
                "test_mul.py::test_mul[1]|run",
                "test_mul.py::test_mul[2]|run"
            ]
        );
        assert_eq!(
            names("14"),
            [
                "test_box.py::test_box_fixture|run",
                "test_mul.py::test_box|run"
            ]
        );
        // Import-time lines belong to no test.
        assert_eq!(names("1"), [""]);
        // Fixture code runs in the setup phase.
        let conftest = &doc["files"]["conftest.py"]["contexts"]["6"];
        assert_eq!(
            conftest[0], "test_box.py::test_box_fixture|setup",
            "{conftest}"
        );

        let html: String = fs::read_dir(root.join("htmlcov"))
            .unwrap()
            .map(|e| fs::read_to_string(e.unwrap().path()).unwrap())
            .collect();
        assert!(
            html.contains("test_mul.py::test_box|run"),
            "html lacks contexts"
        );
    }

    // Without `--cov-context`, reports have no contexts.
    kyto(root, &["--cov=pkg", "--cov-report=json:cov.json"]);
    let doc: serde_json::Value =
        serde_json::from_str(&fs::read_to_string(root.join("cov.json")).unwrap()).unwrap();
    assert_eq!(doc["meta"]["show_contexts"], false);
    assert!(doc["files"]["pkg/calc.py"].get("contexts").is_none());

    let (out, text) = kyto(root, &["--cov=pkg", "--cov-context=lines"]);
    assert_eq!(out.status.code(), Some(4), "{text}");
    assert!(text.contains("invalid choice: 'lines'"), "{text}");
}

#[test]
fn testmon_and_cov_context_together() {
    let tmp = temp_dir();
    let root = tmp.path();
    write_project(root);
    let args = [
        "--testmon",
        "--cov=pkg",
        "--cov-context=test",
        "--cov-report=json:cov.json",
    ];
    let (out, text) = kyto(root, &args);
    assert_eq!(out.status.code(), Some(0), "{text}");
    edit(&root.join("pkg/calc.py"), "return a + b", "return b + a");
    let (ids, text) = ran(root, &args);
    assert_eq!(ids.len(), 2, "{text}");
    let doc: serde_json::Value =
        serde_json::from_str(&fs::read_to_string(root.join("cov.json")).unwrap()).unwrap();
    let ctx = &doc["files"]["pkg/calc.py"]["contexts"]["5"];
    assert_eq!(ctx.as_array().map(Vec::len), Some(2), "{ctx}");
}

#[test]
fn testmon_records_functions_a_previous_test_called_often() {
    // A function hot in one test stops reporting for that test; the next test that calls it
    // must still depend on it.
    let tmp = temp_dir();
    let root = tmp.path();
    write_project(root);
    fs::write(
        root.join("test_hot.py"),
        r#"from pkg.calc import add


def test_a_hot():
    for i in range(500):
        add(i, 1)


def test_b_once():
    assert add(2, 2) == 4


def test_c_other():
    assert True
"#,
    )
    .unwrap();
    kyto(root, &["--testmon", "test_hot.py"]);
    edit(&root.join("pkg/calc.py"), "return a + b", "return b + a");
    let (ids, text) = ran(root, &["--testmon", "test_hot.py"]);
    assert_eq!(
        ids,
        ["test_hot.py::test_a_hot", "test_hot.py::test_b_once"],
        "{text}"
    );
}

#[test]
fn testmon_knows_skipped_tests() {
    let tmp = temp_dir();
    let root = tmp.path();
    write_project(root);
    fs::write(
        root.join("test_skip.py"),
        "import pytest\n\n\n@pytest.mark.skip(reason='no')\ndef test_skipped():\n    pass\n\n\ndef test_runs():\n    pass\n",
    )
    .unwrap();
    let (_, text) = kyto(root, &["--testmon"]);
    assert!(text.contains("6 passed, 1 skipped"), "{text}");
    let (out, text) = kyto(root, &["--testmon"]);
    assert!(text.contains("7 deselected"), "{text}");
    assert_eq!(out.status.code(), Some(0));
}
