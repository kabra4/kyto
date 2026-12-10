//! Hooks, plugins and semantics checked against an installed pytest.

use std::fs;
use std::process::Command;

use crate::common::{kyto_bin, temp_dir};

#[test]
fn hooks_and_plugins_interop_with_installed_pytest_interpreter() {
    // Detect the Python interpreter backing `pytest` (when installed) so we verify
    // `@pytest.hookimpl`, `pytest.mark`, fixtures, `mocker`, `subtests`, and `--cov`
    // work identically with real installed `pytest` (in addition to standalone shim mode).
    let which_pytest = Command::new("which").arg("pytest").output();
    let Ok(wout) = which_pytest else { return };
    if !wout.status.success() {
        return;
    }
    let pytest_script = String::from_utf8_lossy(&wout.stdout).trim().to_string();
    let Ok(contents) = fs::read_to_string(&pytest_script) else {
        return;
    };
    let Some(first_line) = contents.lines().next() else {
        return;
    };
    let Some(shebang_py) = first_line.strip_prefix("#!") else {
        return;
    };
    let py_exe = shebang_py.split_whitespace().next().unwrap_or("");
    if py_exe.is_empty() || !std::path::Path::new(py_exe).is_file() {
        return;
    }

    let tmp = temp_dir();
    let pkg = tmp.path().join("demo");
    fs::create_dir_all(&pkg).unwrap();
    fs::write(pkg.join("__init__.py"), "").unwrap();
    fs::write(pkg.join("ops.py"), "def dbl(x):\n    return x * 2\n").unwrap();

    fs::write(
        tmp.path().join("conftest.py"),
        r#"import pytest

def pytest_addoption(parser):
    parser.addoption("--flag-x", action="store_true", default=False)

def pytest_configure(config):
    config.addinivalue_line("markers", "dyn: dynamically added")

def pytest_collection_modifyitems(config, items):
    for item in items:
        item.add_marker(pytest.mark.dyn)

@pytest.hookimpl(tryfirst=True, hookwrapper=True)
def pytest_runtest_makereport(item, call):
    outcome = yield
    rep = outcome.get_result()
    setattr(item, f"rep_{rep.when}", rep)
"#,
    )
    .unwrap();

    fs::write(
        tmp.path().join("test_interop.py"),
        r#"import pytest
from demo import ops

def test_all(request, mocker, subtests):
    assert request.config.getoption("--flag-x") is True
    spy = mocker.spy(ops, "dbl")
    for n in (1, 2, 3):
        with subtests.test(n=n):
            assert ops.dbl(n) == n * 2
    assert spy.call_count == 3
"#,
    )
    .unwrap();

    let out = Command::new(kyto_bin())
        .args([
            "--python",
            py_exe,
            "--flag-x",
            "-m",
            "dyn",
            "--cov=demo",
            "--cov-fail-under=100",
            "-v",
            "--color=no",
            "--no-cache",
        ])
        .arg(tmp.path())
        .output()
        .unwrap();
    let stdout = String::from_utf8_lossy(&out.stdout);
    let stderr = String::from_utf8_lossy(&out.stderr);
    assert!(
        out.status.success(),
        "real-pytest interop test failed:\nSTDOUT:\n{stdout}\nSTDERR:\n{stderr}"
    );
    assert!(stdout.contains("1 passed"), "stdout:\n{stdout}");
    assert!(stdout.contains("3 subtests passed"), "stdout:\n{stdout}");
    assert!(stdout.contains("demo/ops.py"), "stdout:\n{stdout}");
    assert!(stdout.contains("100%"), "stdout:\n{stdout}");
}

#[test]
fn pytest_semantics_interop_with_installed_pytest_interpreter() {
    let which_pytest = Command::new("which").arg("pytest").output();
    let Ok(wout) = which_pytest else { return };
    if !wout.status.success() {
        return;
    }
    let pytest_script = String::from_utf8_lossy(&wout.stdout).trim().to_string();
    let Ok(contents) = fs::read_to_string(&pytest_script) else {
        return;
    };
    let Some(first_line) = contents.lines().next() else {
        return;
    };
    let Some(shebang_py) = first_line.strip_prefix("#!") else {
        return;
    };
    let py_exe = shebang_py.split_whitespace().next().unwrap_or("");
    if py_exe.is_empty() || !std::path::Path::new(py_exe).is_file() {
        return;
    }

    let tmp = temp_dir();
    fs::write(
        tmp.path().join("pyproject.toml"),
        r#"[tool.pytest.ini_options]
filterwarnings = ["error", "ignore:ok_warn.*:UserWarning"]
"#,
    )
    .unwrap();
    fs::write(
        tmp.path().join("assert_helpers.py"),
        "def check_eq(a, b):\n    assert a == b\n",
    )
    .unwrap();
    fs::write(
        tmp.path().join("conftest.py"),
        r#"import pytest

pytest.register_assert_rewrite("assert_helpers")

def dyn_scope(fixture_name, config):
    return "session"

@pytest.fixture(scope=dyn_scope)
def base():
    return ["root"]

class Thing:
    def __init__(self, x): self.x = x
    def __eq__(self, o): return isinstance(o, Thing) and self.x == o.x

def pytest_assertrepr_compare(config, op, left, right):
    if isinstance(left, Thing) and isinstance(right, Thing) and op == "==":
        return [f"Thing mismatch: {left.x} != {right.x}"]
"#,
    )
    .unwrap();
    fs::write(
        tmp.path().join("test_real_pytest_semantics.py"),
        r#"import warnings
import pytest
import assert_helpers
from conftest import Thing

@pytest.fixture
def base(base):
    return base + ["shadowed"]

def test_shadow_and_ignored_warning(base):
    assert base == ["root", "shadowed"]
    warnings.warn("ok_warn ignored", UserWarning)

def test_helper_rewrite_failure():
    assert_helpers.check_eq({"k": 1}, {"k": 2})

def test_custom_assertrepr_failure():
    assert Thing(1) == Thing(2)
"#,
    )
    .unwrap();

    let out = Command::new(kyto_bin())
        .args(["--python", py_exe, "-ra", "--color=no", "--no-cache"])
        .arg(tmp.path())
        .output()
        .unwrap();
    assert_eq!(out.status.code(), Some(1));
    let stdout = String::from_utf8_lossy(&out.stdout);
    let stderr = String::from_utf8_lossy(&out.stderr);
    assert!(
        stdout.contains("2 failed, 1 passed"),
        "STDOUT:\n{stdout}\nSTDERR:\n{stderr}"
    );
    assert!(stdout.contains("Differing items:"), "stdout:\n{stdout}");
    assert!(stdout.contains("'k': 1 != 2"), "stdout:\n{stdout}");
    assert!(
        stdout.contains("assert Thing mismatch: 1 != 2"),
        "stdout:\n{stdout}"
    );
}
