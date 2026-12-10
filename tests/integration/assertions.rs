//! Assertion diffs, line numbers and assert-rewrite parity.

use std::fs;
use std::process::Command;

use crate::common::{kyto_bin, temp_dir};

#[test]
fn rich_assertion_failure_diffs_and_exact_line_numbers() {
    let tmp = temp_dir();
    let test_file = tmp.path().join("test_diffs.py");
    fs::write(
        &test_file,
        r#"def test_dict_diff():
    left = {"a": 1, "b": 2, "only_left": True}
    right = {"a": 1, "b": 99, "only_right": False}
    assert left == right


def test_list_diff():
    xs = [1, 2, 3]
    ys = [1, 4, 3]
    assert xs == ys


def test_multiline_line_number():
    a = 10
    assert (
        a
        == 20
    )
    x = 1  # line 19


def test_after_multiline_line_number():
    val = 42
    assert val == 99  # exact line 24!
"#,
    )
    .unwrap();

    let out = Command::new(kyto_bin())
        .args(["--color=no", "--no-cache"])
        .arg(&test_file)
        .output()
        .unwrap();

    assert_eq!(out.status.code(), Some(1));
    let stdout = String::from_utf8_lossy(&out.stdout);
    assert!(stdout.contains("4 failed"), "stdout:\n{stdout}");
    assert!(stdout.contains("Differing items:"), "stdout:\n{stdout}");
    assert!(
        stdout.contains("Left contains more items:"),
        "stdout:\n{stdout}"
    );
    assert!(
        stdout.contains("At index 1 diff: 2 != 4"),
        "stdout:\n{stdout}"
    );
    // Exact line number preservation AFTER a multiline assert!
    assert!(
        stdout.contains("test_diffs.py:24: in test_after_multiline_line_number"),
        "line number shifted after multiline assert!\n{stdout}"
    );
    // Original source line shown in traceback (not rewritten internal helper)!
    assert!(stdout.contains("assert val == 99"), "stdout:\n{stdout}");
    assert!(
        !stdout.contains("__kyto_rt__"),
        "internal runtime leaked into traceback!\n{stdout}"
    );
}

#[test]
fn assertion_parity_register_assert_rewrite_nested_subexpr_and_assertrepr_compare() {
    let tmp = temp_dir();

    // Helper module & package registered via `pytest.register_assert_rewrite`
    fs::write(
        tmp.path().join("my_helpers.py"),
        r#"def check_payload(actual, expected):
    assert actual == expected
"#,
    )
    .unwrap();
    let hpkg = tmp.path().join("helper_pkg");
    fs::create_dir_all(&hpkg).unwrap();
    fs::write(hpkg.join("__init__.py"), "").unwrap();
    fs::write(
        hpkg.join("checks.py"),
        r#"def check_len(items, want):
    assert len(items) == want
"#,
    )
    .unwrap();

    fs::write(
        tmp.path().join("conftest.py"),
        r#"import pytest

pytest.register_assert_rewrite("my_helpers", "helper_pkg")

class Box:
    def __init__(self, val):
        self.val = val
    def __eq__(self, other):
        return isinstance(other, Box) and self.val == other.val

def pytest_assertrepr_compare(config, op, left, right):
    if isinstance(left, Box) and isinstance(right, Box) and op == "==":
        return [
            "Comparing Box instances:",
            f"   box vals: {left.val} != {right.val}",
        ]
"#,
    )
    .unwrap();

    fs::write(
        tmp.path().join("test_asserts_advanced.py"),
        r#"import my_helpers
from helper_pkg import checks

CALLS = []

def inc_and_ret(x):
    CALLS.append(x)
    return x + 1

class Profile:
    def __init__(self, age):
        self.age = age
    def __repr__(self):
        return "<Profile>"

class User:
    def __init__(self, age):
        self.profile = Profile(age)
    def __repr__(self):
        return "<User>"

def test_nested_binop_and_zero_double_eval():
    CALLS.clear()
    try:
        assert inc_and_ret(1) + inc_and_ret(2) == 10
    except AssertionError as exc:
        # Must NOT have double-evaluated!
        assert CALLS == [1, 2]
        msg = str(exc)
        assert "assert 5 == 10" in msg
        assert "where 5 = (2 + 3)" in msg
        assert "where 2 = inc_and_ret(1)" in msg
        assert "where 3 = inc_and_ret(2)" in msg
    else:
        raise RuntimeError("expected AssertionError")

def test_nested_len_attr_and_boolop():
    items = [10, 20]
    try:
        assert len(items) == 3
    except AssertionError as exc:
        assert "where 2 = len([10, 20])" in str(exc)

    user = User(17)
    try:
        assert user.profile.age == 21
    except AssertionError as exc:
        msg = str(exc)
        assert "where 17 = <Profile>.age" in msg
        assert "where <Profile> = <User>.profile" in msg

    try:
        assert (len(items) == 9) or (user.profile.age == 99)
    except AssertionError as exc:
        msg = str(exc)
        assert "where False = (2 == 9)" in msg
        assert "where 2 = len([10, 20])" in msg
        assert "and   False = (17 == 99)" in msg

def test_helper_module_rewritten_dict_diff():
    my_helpers.check_payload({"a": 1, "b": 2}, {"a": 1, "b": 99})

def test_helper_subpackage_rewritten_nested_len():
    checks.check_len([1, 2, 3], 5)

def test_custom_assertrepr_compare():
    from conftest import Box
    assert Box(10) == Box(20)
"#,
    )
    .unwrap();

    let out = Command::new(kyto_bin())
        .args(["--color=no", "--no-cache"])
        .arg(tmp.path())
        .output()
        .unwrap();
    assert_eq!(out.status.code(), Some(1));
    let stdout = String::from_utf8_lossy(&out.stdout);
    assert!(stdout.contains("3 failed, 2 passed"), "stdout:\n{stdout}");
    // Helper module `my_helpers.py` got rich dict diff + exact line number!
    assert!(
        stdout.contains("my_helpers.py:2: in check_payload"),
        "stdout:\n{stdout}"
    );
    assert!(stdout.contains("Differing items:"), "stdout:\n{stdout}");
    assert!(stdout.contains("'b': 2 != 99"), "stdout:\n{stdout}");
    // Helper submodule `helper_pkg/checks.py` got nested `len([1, 2, 3])` capture!
    let stdout_norm = stdout.replace('\\', "/");
    assert!(
        stdout_norm.contains("helper_pkg/checks.py:2: in check_len"),
        "stdout:\n{stdout}"
    );
    assert!(
        stdout.contains("where 3 = len([1, 2, 3])"),
        "stdout:\n{stdout}"
    );
    // Custom `pytest_assertrepr_compare` hook output!
    assert!(
        stdout.contains("assert Comparing Box instances:"),
        "stdout:\n{stdout}"
    );
    assert!(stdout.contains("box vals: 10 != 20"), "stdout:\n{stdout}");
}
