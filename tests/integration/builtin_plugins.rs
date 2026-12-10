//! Built-in plugin parity: mocker, env, randomly, subtests.

use std::fs;
use std::process::Command;

use crate::common::{kyto_bin, temp_dir};

#[test]
fn builtin_mocker_fixture_pytest_mock_parity() {
    let tmp = temp_dir();
    fs::write(
        tmp.path().join("target_mod.py"),
        r#"VALUE = "original"
SETTINGS = {"debug": False}

class Greeter:
    def greet(self, name):
        return f"hello {name}"

    async def async_greet(self, name):
        return f"async hello {name}"

    def explode(self):
        raise ValueError("kaboom")

def fetch():
    return VALUE
"#,
    )
    .unwrap();

    fs::write(
        tmp.path().join("test_mocker.py"),
        r#"import pytest
import target_mod

def test_patch_and_dict_and_multiple(mocker):
    mocker.patch("target_mod.fetch", return_value="mocked")
    assert target_mod.fetch() == "mocked"

    mocker.patch.dict(target_mod.SETTINGS, {"debug": True, "extra": 42})
    assert target_mod.SETTINGS["debug"] is True
    assert target_mod.SETTINGS["extra"] == 42

    mocker.patch.multiple(target_mod, VALUE="changed")
    assert target_mod.VALUE == "changed"

def test_teardown_restored_patches():
    assert target_mod.fetch() == "original"
    assert target_mod.SETTINGS == {"debug": False}
    assert target_mod.VALUE == "original"

def test_spy_and_stub_and_stop(mocker):
    g = target_mod.Greeter()
    spy = mocker.spy(g, "greet")
    assert g.greet("world") == "hello world"
    assert g.greet("kyto") == "hello kyto"
    assert spy.call_count == 2
    assert spy.spy_return == "hello kyto"
    assert spy.spy_return_list == ["hello world", "hello kyto"]

    exc_spy = mocker.spy(g, "explode")
    with pytest.raises(ValueError, match="kaboom"):
        g.explode()
    assert isinstance(exc_spy.spy_exception, ValueError)

    stub = mocker.stub(name="cb")
    stub(1, 2)
    stub.assert_called_once_with(1, 2)

    patched = mocker.patch.object(g, "greet", return_value="override")
    assert g.greet("x") == "override"
    mocker.stop(patched)
    assert g.greet("x") == "hello x"

async def test_async_spy_and_stub(mocker):
    g = target_mod.Greeter()
    spy = mocker.spy(g, "async_greet")
    res = await g.async_greet("rust")
    assert res == "async hello rust"
    assert spy.spy_return == "async hello rust"

    astub = mocker.async_stub()
    astub.return_value = 99
    assert await astub(1) == 99
    astub.assert_awaited_once_with(1)

def test_module_mocker(module_mocker):
    m = module_mocker.MagicMock(return_value=7)
    assert m() == 7
"#,
    )
    .unwrap();

    let out = Command::new(kyto_bin())
        .args(["-v", "--color=no", "--no-cache"])
        .arg(tmp.path())
        .output()
        .unwrap();
    let stdout = String::from_utf8_lossy(&out.stdout);
    let stderr = String::from_utf8_lossy(&out.stderr);
    assert!(
        out.status.success(),
        "mocker test failed:\nSTDOUT:\n{stdout}\nSTDERR:\n{stderr}"
    );
    assert!(stdout.contains("5 passed"), "stdout:\n{stdout}");
}

#[test]
fn builtin_pytest_env_toml_and_ini() {
    // 1. pyproject.toml ([tool.pytest.ini_options] env + [tool.pytest_env])
    let tmp = temp_dir();
    fs::write(
        tmp.path().join("pyproject.toml"),
        r#"[tool.pytest.ini_options]
env = [
    "KYTO_TEST_MODE=ci",
    "D:KYTO_EXISTING=should_not_override",
    "D:KYTO_DEFAULT_ONLY=fallback_val",
    "R:KYTO_RAW_LIT={KYTO_TEST_MODE}",
    "KYTO_INTERP=mode-{KYTO_TEST_MODE}",
]

[tool.pytest_env]
KYTO_TABLE_VAL = "from_table"
KYTO_UNSET_ME = { unset = true }
KYTO_NO_TRANSFORM = { value = "{KYTO_TEST_MODE}", transform = false }
"#,
    )
    .unwrap();

    fs::write(
        tmp.path().join("test_env.py"),
        r#"import os

# Module-level read proves env is applied BEFORE test module import!
AT_IMPORT = os.environ.get("KYTO_TEST_MODE")

def test_env_rules():
    assert AT_IMPORT == "ci"
    assert os.environ["KYTO_EXISTING"] == "preset_outer"
    assert os.environ["KYTO_DEFAULT_ONLY"] == "fallback_val"
    assert os.environ["KYTO_RAW_LIT"] == "{KYTO_TEST_MODE}"
    assert os.environ["KYTO_INTERP"] == "mode-ci"
    assert os.environ["KYTO_TABLE_VAL"] == "from_table"
    assert os.environ["KYTO_NO_TRANSFORM"] == "{KYTO_TEST_MODE}"
    assert "KYTO_UNSET_ME" not in os.environ
"#,
    )
    .unwrap();

    let out = Command::new(kyto_bin())
        .env("KYTO_EXISTING", "preset_outer")
        .env("KYTO_UNSET_ME", "delete_me")
        .args(["--color=no", "--no-cache"])
        .arg(tmp.path())
        .output()
        .unwrap();
    let stdout = String::from_utf8_lossy(&out.stdout);
    assert!(out.status.success(), "stdout:\n{stdout}");
    assert!(stdout.contains("1 passed"), "stdout:\n{stdout}");

    // 2. pytest.ini `env =`
    let tmp_ini = temp_dir();
    fs::write(
        tmp_ini.path().join("pytest.ini"),
        r#"[pytest]
env =
    INI_ENV_A=hello
    INI_ENV_B={INI_ENV_A}_world
"#,
    )
    .unwrap();
    fs::write(
        tmp_ini.path().join("test_ini_env.py"),
        r#"import os
def test_ini():
    assert os.environ["INI_ENV_A"] == "hello"
    assert os.environ["INI_ENV_B"] == "hello_world"
"#,
    )
    .unwrap();
    let out_ini = Command::new(kyto_bin())
        .args(["--color=no", "--no-cache"])
        .arg(tmp_ini.path())
        .output()
        .unwrap();
    assert!(out_ini.status.success());
}

#[test]
fn builtin_pytest_randomly_reproducibility_last_and_reseeding() {
    let tmp = temp_dir();
    fs::write(
        tmp.path().join("test_rand_a.py"),
        r#"import random

DRAWS = []

def test_a1():
    DRAWS.append(random.random())

def test_a2():
    DRAWS.append(random.random())

def test_a3():
    DRAWS.append(random.random())

def test_a4():
    # Every test gets reset to the exact same seed by default!
    assert len(set(DRAWS)) <= 1
"#,
    )
    .unwrap();

    fs::write(
        tmp.path().join("test_rand_b.py"),
        r#"def test_b1(): assert True
def test_b2(): assert True
def test_b3(): assert True
def test_b4(): assert True
"#,
    )
    .unwrap();

    let extract_order = |stdout: &str| -> Vec<String> {
        stdout
            .lines()
            .filter(|l| l.contains(" PASSED "))
            .map(|l| l.split_whitespace().next().unwrap().to_string())
            .collect()
    };

    // Run 1 with explicit seed 424242 (cache enabled so seed is saved for `--randomly-seed=last`!)
    let out1 = Command::new(kyto_bin())
        .args(["--randomly-seed=424242", "-v", "--color=no"])
        .arg(tmp.path())
        .output()
        .unwrap();
    let s1 = String::from_utf8_lossy(&out1.stdout);
    assert!(out1.status.success(), "stdout:\n{s1}");
    assert!(s1.contains("Using --randomly-seed=424242"), "stdout:\n{s1}");
    let order1 = extract_order(&s1);
    assert_eq!(order1.len(), 8);

    // Run 2 with `--randomly-seed=last`: MUST reproduce the exact same seed & execution order!
    let out_last = Command::new(kyto_bin())
        .args(["--randomly-seed=last", "-v", "--color=no"])
        .arg(tmp.path())
        .output()
        .unwrap();
    let s_last = String::from_utf8_lossy(&out_last.stdout);
    assert!(out_last.status.success(), "stdout:\n{s_last}");
    assert!(
        s_last.contains("Using --randomly-seed=424242"),
        "stdout:\n{s_last}"
    );
    assert_eq!(extract_order(&s_last), order1);

    // Run 3 with `--collect-only --randomly-seed=424242`: MUST match execution order!
    let out_co = Command::new(kyto_bin())
        .args([
            "--collect-only",
            "-q",
            "--randomly-seed=424242",
            "--no-cache",
        ])
        .arg(tmp.path())
        .output()
        .unwrap();
    let co_order: Vec<String> = String::from_utf8_lossy(&out_co.stdout)
        .lines()
        .filter(|l| l.contains("::"))
        .map(|l| l.trim().to_string())
        .collect();
    assert_eq!(co_order, order1);

    // Run 4 with a different seed: order should differ!
    let out2 = Command::new(kyto_bin())
        .args(["--randomly-seed=999999", "-v", "--color=no", "--no-cache"])
        .arg(tmp.path())
        .output()
        .unwrap();
    assert!(out2.status.success());
    let order2 = extract_order(&String::from_utf8_lossy(&out2.stdout));
    assert_ne!(
        order1, order2,
        "different random seeds should produce different orders"
    );

    // Run 5 with `--randomly-dont-reorganize`: keeps deterministic definition order!
    let out_noreorg = Command::new(kyto_bin())
        .args([
            "--randomly-seed=424242",
            "--randomly-dont-reorganize",
            "-v",
            "--color=no",
            "--no-cache",
        ])
        .arg(tmp.path())
        .output()
        .unwrap();
    assert!(out_noreorg.status.success());
    let order_noreorg = extract_order(&String::from_utf8_lossy(&out_noreorg.stdout));
    assert_eq!(
        order_noreorg,
        vec![
            "test_rand_a.py::test_a1",
            "test_rand_a.py::test_a2",
            "test_rand_a.py::test_a3",
            "test_rand_a.py::test_a4",
            "test_rand_b.py::test_b1",
            "test_rand_b.py::test_b2",
            "test_rand_b.py::test_b3",
            "test_rand_b.py::test_b4",
        ]
    );
}

#[test]
fn builtin_subtests_fixture_and_unittest_subtest() {
    let tmp = temp_dir();
    fs::write(
        tmp.path().join("test_subtests.py"),
        r#"import unittest
import pytest

def test_subtests_all_pass(subtests):
    for i in range(3):
        with subtests.test(msg="ok", i=i):
            assert i >= 0

def test_subtests_partial_fail_continues_loop(subtests):
    ran = []
    for i in range(4):
        with subtests.test(msg="even", i=i):
            ran.append(i)
            assert i % 2 == 0
    # Loop MUST have executed all 4 iterations despite failures on 1 and 3!
    assert ran == [0, 1, 2, 3]

def test_subtests_skip(subtests):
    with subtests.test(msg="skipped_case"):
        pytest.skip("not applicable")
    with subtests.test(msg="good_case"):
        assert True

class TestUTSub(unittest.TestCase):
    def test_ut_subtest_failures(self):
        for i in range(3):
            with self.subTest(i=i):
                self.assertEqual(i % 2, 0)
"#,
    )
    .unwrap();

    let out = Command::new(kyto_bin())
        .args(["-v", "--color=no", "--no-cache"])
        .arg(tmp.path())
        .output()
        .unwrap();
    let stdout = String::from_utf8_lossy(&out.stdout);
    assert_eq!(out.status.code(), Some(1), "stdout:\n{stdout}");

    assert!(stdout.contains("SUBPASSED[ok] (i=0)"), "stdout:\n{stdout}");
    assert!(
        stdout.contains("SUBFAILED[even] (i=1)"),
        "stdout:\n{stdout}"
    );
    assert!(
        stdout.contains("SUBFAILED[even] (i=3)"),
        "stdout:\n{stdout}"
    );
    assert!(
        stdout.contains("SUBSKIPPED[skipped_case]"),
        "stdout:\n{stdout}"
    );
    assert!(stdout.contains("SUBFAILED(i=1)"), "stdout:\n{stdout}");
    assert!(
        stdout.contains("test_subtests_all_pass PASSED"),
        "stdout:\n{stdout}"
    );
    assert!(
        stdout.contains("test_subtests_partial_fail_continues_loop FAILED"),
        "stdout:\n{stdout}"
    );
    assert!(
        stdout.contains("test_subtests_skip PASSED"),
        "stdout:\n{stdout}"
    );
    assert!(
        stdout.contains("TestUTSub::test_ut_subtest_failures FAILED"),
        "stdout:\n{stdout}"
    );
    assert!(stdout.contains("2 failed, 2 passed"), "stdout:\n{stdout}");
    assert!(stdout.contains("3 subtests failed"), "stdout:\n{stdout}");
    assert!(stdout.contains("8 subtests passed"), "stdout:\n{stdout}");
}
