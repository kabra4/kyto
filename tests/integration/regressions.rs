//! Real-world project regressions.

use std::fs;
use std::process::Command;

use crate::common::{kyto_bin, temp_dir};

#[test]
fn real_world_fastapi_langchain_regression_fixes() {
    // 1. Bug 1: `compile(..., dont_inherit=True)` — test modules without
    //    `from __future__ import annotations` must evaluate local annotations
    //    eagerly (matching CPython/pytest), while modules WITH it postpone them.
    let tmp_ann = temp_dir();
    fs::write(
        tmp_ann.path().join("test_eager_annotations.py"),
        r#"
def test_local_class_annotation_is_evaluated_eagerly():
    class LocalModel:
        pass

    def endpoint(payload: LocalModel) -> int:
        return 1

    assert endpoint.__annotations__["payload"] is LocalModel
    assert endpoint.__annotations__["return"] is int
"#,
    )
    .unwrap();
    fs::write(
        tmp_ann.path().join("test_future_annotations.py"),
        r#"from __future__ import annotations

def test_future_annotations_stays_string():
    class LocalModel:
        pass

    def endpoint(payload: LocalModel) -> int:
        return 1

    assert endpoint.__annotations__["payload"] == "LocalModel"
    assert endpoint.__annotations__["return"] == "int"
"#,
    )
    .unwrap();

    for extra_flag in [None, Some("--no-rewrite")] {
        let mut cmd = Command::new(kyto_bin());
        cmd.args(["--no-fallback", "--color=no"]);
        if let Some(f) = extra_flag {
            cmd.arg(f);
        }
        let out = cmd.arg(tmp_ann.path()).output().unwrap();
        let stdout = String::from_utf8_lossy(&out.stdout);
        let stderr = String::from_utf8_lossy(&out.stderr);
        assert!(
            out.status.success(),
            "annotation test failed (flag={extra_flag:?}):\nSTDOUT:\n{stdout}\nSTDERR:\n{stderr}"
        );
        assert!(
            stdout.contains("2 passed"),
            "expected 2 passed:\nSTDOUT:\n{stdout}"
        );
    }

    // 2 & 5. Bug 2 & Bug 5: pytest 9 native `[tool.pytest]` table with
    //    `minversion`, array `addopts` containing `--durations=2`, `strict_xfail = true`,
    //    and string `timeout = "20"` runs natively (no false fallback) and enforces them.
    let tmp_p9 = temp_dir();
    fs::write(
        tmp_p9.path().join("pyproject.toml"),
        r#"[tool.pytest]
minversion = "9.0"
addopts = [
    "--strict-config",
    "--strict-markers",
    "--durations=2",
]
strict_xfail = true
timeout = "20"
"#,
    )
    .unwrap();
    fs::write(
        tmp_p9.path().join("test_p9.py"),
        r#"import pytest

def test_ok_one():
    assert 1 + 1 == 2

@pytest.mark.xfail(reason="unexpectedly passes")
def test_strict_xpass():
    assert True
"#,
    )
    .unwrap();

    let out_p9 = Command::new(kyto_bin())
        .args(["--no-fallback", "--color=no"])
        .current_dir(tmp_p9.path())
        .output()
        .unwrap();
    let stdout_p9 = String::from_utf8_lossy(&out_p9.stdout);
    let stderr_p9 = String::from_utf8_lossy(&out_p9.stderr);
    // `strict_xfail = true` turns XPASS into a failure (exit code 1).
    assert_eq!(
        out_p9.status.code(),
        Some(1),
        "expected strict_xfail failure:\nSTDOUT:\n{stdout_p9}\nSTDERR:\n{stderr_p9}"
    );
    assert!(
        !stderr_p9.contains("unrecognized arguments") && !stderr_p9.contains("--durations=2"),
        "expected --durations=2 in addopts to be accepted:\nSTDERR:\n{stderr_p9}"
    );
    assert!(
        stdout_p9.contains("slowest")
            && stdout_p9.contains("1 failed")
            && stdout_p9.contains("1 passed"),
        "expected durations table + 1 failed + 1 passed:\nSTDOUT:\n{stdout_p9}\nSTDERR:\n{stderr_p9}"
    );

    // 3. Bug 3: module-level `pytest.importorskip(...)` skips cleanly during `--collect-only`
    //    and execution (exit 0, no `ERROR collecting`), while bare module-level `pytest.skip()`
    //    without `allow_module_level=True` errors like pytest.
    let tmp_skip = temp_dir();
    fs::write(
        tmp_skip.path().join("test_importorskip.py"),
        r#"import pytest
pytest.importorskip("definitely_nonexistent_pkg_kyto_9999")

def test_never_collected():
    assert False
"#,
    )
    .unwrap();
    fs::write(
        tmp_skip.path().join("test_valid.py"),
        "def test_present():\n    assert True\n",
    )
    .unwrap();

    let out_col = Command::new(kyto_bin())
        .args(["--no-fallback", "--collect-only", "-q", "--color=no"])
        .arg(tmp_skip.path())
        .output()
        .unwrap();
    let stdout_col = String::from_utf8_lossy(&out_col.stdout);
    let stderr_col = String::from_utf8_lossy(&out_col.stderr);
    assert!(
        out_col.status.success(),
        "expected clean collection with importorskip:\nSTDOUT:\n{stdout_col}\nSTDERR:\n{stderr_col}"
    );
    assert!(
        !stderr_col.contains("ERROR collecting"),
        "importorskip must not report ERROR collecting:\nSTDERR:\n{stderr_col}"
    );
    assert!(
        stdout_col.contains("test_valid.py::test_present")
            && !stdout_col.contains("test_never_collected"),
        "unexpected collected items:\nSTDOUT:\n{stdout_col}"
    );

    let out_run = Command::new(kyto_bin())
        .args(["--no-fallback", "--color=no"])
        .arg(tmp_skip.path())
        .output()
        .unwrap();
    let stdout_run = String::from_utf8_lossy(&out_run.stdout);
    assert!(
        out_run.status.success(),
        "expected passing run with module-level importorskip:\nSTDOUT:\n{stdout_run}"
    );
    assert!(
        stdout_run.contains("1 passed") && stdout_run.contains("1 skipped"),
        "expected 1 passed, 1 skipped:\nSTDOUT:\n{stdout_run}"
    );

    let tmp_bad_skip = temp_dir();
    fs::write(
        tmp_bad_skip.path().join("test_bad_skip.py"),
        "import pytest\npytest.skip('missing allow_module_level')\n\ndef test_never():\n    pass\n",
    )
    .unwrap();
    let out_bad = Command::new(kyto_bin())
        .args(["--no-fallback", "--collect-only", "-q", "--color=no"])
        .arg(tmp_bad_skip.path())
        .output()
        .unwrap();
    let stderr_bad = String::from_utf8_lossy(&out_bad.stderr);
    assert!(
        !out_bad.status.success() && stderr_bad.contains("allow_module_level=True"),
        "expected error requiring allow_module_level=True:\nSTDERR:\n{stderr_bad}"
    );

    // 4. Bug 4: relative `--python` resolves against invocation CWD even when `-c`
    //    moves `rootdir` to another directory.
    let tmp_rel = temp_dir();
    let other_cfg_dir = temp_dir();
    let empty_cfg = other_cfg_dir.path().join("empty.ini");
    fs::write(&empty_cfg, "[pytest]\n").unwrap();
    fs::write(
        tmp_rel.path().join("test_rel_py.py"),
        "def test_rel_python_works():\n    assert 2 * 3 == 6\n",
    )
    .unwrap();
    let py_abs = kyto::worker::resolve_python_executable(None, tmp_rel.path()).unwrap();
    #[cfg(unix)]
    {
        let bin_dir = tmp_rel.path().join("local_venv").join("bin");
        fs::create_dir_all(&bin_dir).unwrap();
        let rel_link = bin_dir.join("python");
        std::os::unix::fs::symlink(&py_abs, &rel_link).unwrap();

        let out_rel = Command::new(kyto_bin())
            .args([
                "--no-fallback",
                "--color=no",
                "--python",
                "local_venv/bin/python",
                "-c",
                empty_cfg.to_str().unwrap(),
                "test_rel_py.py",
            ])
            .current_dir(tmp_rel.path())
            .output()
            .unwrap();
        let stdout_rel = String::from_utf8_lossy(&out_rel.stdout);
        let stderr_rel = String::from_utf8_lossy(&out_rel.stderr);
        assert!(
            out_rel.status.success(),
            "relative --python with external -c failed:\nSTDOUT:\n{stdout_rel}\nSTDERR:\n{stderr_rel}"
        );
        assert!(
            stdout_rel.contains("1 passed"),
            "expected 1 passed:\nSTDOUT:\n{stdout_rel}"
        );
    }
}

#[test]
fn conftest_package_does_not_shadow_top_level_app_and_platformdirs_is_dormant() {
    // 1. Package `tests/__init__.py` + `tests/conftest.py` with `tests/loads/` must NOT insert
    //    `tests/` onto `sys.path` and shadow top-level `loads/`.
    let tmp = temp_dir();
    fs::write(tmp.path().join("pytest.ini"), "[pytest]\n").unwrap();
    fs::create_dir_all(tmp.path().join("loads")).unwrap();
    fs::write(tmp.path().join("loads/__init__.py"), "").unwrap();
    fs::write(tmp.path().join("loads/service.py"), "ANSWER = 42\n").unwrap();

    fs::create_dir_all(tmp.path().join("tests/loads")).unwrap();
    fs::write(tmp.path().join("tests/__init__.py"), "").unwrap();
    fs::write(tmp.path().join("tests/loads/__init__.py"), "").unwrap();
    fs::write(
        tmp.path().join("tests/conftest.py"),
        r#"import os
import sys
import pytest
from loads.service import ANSWER

assert ANSWER == 42
_tests_dir = os.path.realpath(os.path.dirname(__file__))
assert all(os.path.realpath(p) != _tests_dir for p in sys.path if p), (
    f"tests package dir leaked onto sys.path: {sys.path}"
)

@pytest.fixture
def service_answer():
    return ANSWER
"#,
    )
    .unwrap();
    fs::write(
        tmp.path().join("tests/loads/test_no_shadow.py"),
        r#"from loads.service import ANSWER

def test_imports_top_level_package(service_answer):
    assert ANSWER == 42
    assert service_answer == 42
"#,
    )
    .unwrap();

    for mode in ["prepend", "append"] {
        let out = Command::new(kyto_bin())
            .args([
                "--no-fallback",
                "--color=no",
                &format!("--import-mode={mode}"),
                "tests/loads/test_no_shadow.py",
            ])
            .current_dir(tmp.path())
            .output()
            .unwrap();
        let stdout = String::from_utf8_lossy(&out.stdout);
        let stderr = String::from_utf8_lossy(&out.stderr);
        assert!(
            out.status.success() && stdout.contains("1 passed"),
            "import-mode={mode} failed:\nSTDOUT:\n{stdout}\nSTDERR:\n{stderr}"
        );
    }

    // Non-package `tests_nopkg/conftest.py` (no `__init__.py`) still puts its dir on `sys.path`
    // because `pkg_root == parent_dir`.
    let tmp_nopkg = temp_dir();
    fs::create_dir_all(tmp_nopkg.path().join("tests_nopkg")).unwrap();
    fs::write(
        tmp_nopkg.path().join("tests_nopkg/helper.py"),
        "VALUE = 7\n",
    )
    .unwrap();
    fs::write(
        tmp_nopkg.path().join("tests_nopkg/conftest.py"),
        "import helper\nassert helper.VALUE == 7\n",
    )
    .unwrap();
    fs::write(
        tmp_nopkg.path().join("tests_nopkg/test_sibling.py"),
        "import helper\ndef test_helper():\n    assert helper.VALUE == 7\n",
    )
    .unwrap();
    let out_nopkg = Command::new(kyto_bin())
        .args(["--no-fallback", "--color=no", "tests_nopkg/test_sibling.py"])
        .current_dir(tmp_nopkg.path())
        .output()
        .unwrap();
    let stdout_nopkg = String::from_utf8_lossy(&out_nopkg.stdout);
    let stderr_nopkg = String::from_utf8_lossy(&out_nopkg.stderr);
    assert!(
        out_nopkg.status.success() && stdout_nopkg.contains("1 passed"),
        "non-package conftest sibling import failed:\nSTDOUT:\n{stdout_nopkg}\nSTDERR:\n{stderr_nopkg}"
    );

    // 2. Installed `platformdirs` pytest11 entry point on PYTHONPATH must stay dormant in both
    //    Rust pre-discovery and Python worker runtime plugin scanning when unused.
    let fake_site = temp_dir();
    let dist_info = fake_site.path().join("platformdirs-4.4.0.dist-info");
    fs::create_dir_all(&dist_info).unwrap();
    fs::write(
        dist_info.join("entry_points.txt"),
        "[pytest11]\nplatformdirs = platformdirs.pytest_plugin\n",
    )
    .unwrap();
    let tmp_pd = temp_dir();
    fs::write(
        tmp_pd.path().join("test_pd_unused.py"),
        "def test_runs_natively():\n    assert 1 + 1 == 2\n",
    )
    .unwrap();

    let out_pd = Command::new(kyto_bin())
        .args(["--fallback=auto", "--color=no", "test_pd_unused.py"])
        .env("PYTHONPATH", fake_site.path())
        .current_dir(tmp_pd.path())
        .output()
        .unwrap();
    let stdout_pd = String::from_utf8_lossy(&out_pd.stdout);
    let stderr_pd = String::from_utf8_lossy(&out_pd.stderr);
    assert!(
        out_pd.status.success()
            && stdout_pd.contains("kyto test session")
            && stdout_pd.contains("1 passed")
            && !stderr_pd.contains("falling back to pytest"),
        "expected native kyto run with unused platformdirs plugin:\nSTDOUT:\n{stdout_pd}\nSTDERR:\n{stderr_pd}"
    );
}

#[test]
fn mock_objects_caplog_message_unittest_autouse_warnings_and_dynamic_collection_parity() {
    let tmp = temp_dir();

    // Shared mixin module imported by a test class with no local test_* methods.
    fs::write(
        tmp.path().join("mixin_cases.py"),
        r#"
class SharedCases:
    def test_from_mixin_one(self):
        assert self.value == 42

    def test_from_mixin_two(self):
        assert self.value * 2 == 84
"#,
    )
    .unwrap();

    // 1. `from unittest.mock import call` in module globals + `MagicMock` in parametrize
    // 2. `caplog.records[i].message` populated during emit
    // 3. `unittest.TestCase` with `@pytest.fixture(autouse=True)` method sharing `self` with `setUp()`
    // 4. `warnings.warn` inside test body must not send over the IPC socket while test runs
    // 5. `setattr` dynamic methods, imported mixins, and transitive `unittest.TestCase` subclasses
    fs::write(
        tmp.path().join("test_parity_regressions.py"),
        r#"
import logging
import sys
import unittest
import warnings
from unittest.mock import MagicMock, call

import pytest

from mixin_cases import SharedCases


def _make_mock_response(code: int) -> MagicMock:
    m = MagicMock()
    m.status_code = code
    return m


def test_call_import_does_not_break_fixture_collection():
    assert call(1, 2) == call(1, 2)


@pytest.mark.parametrize("resp", [_make_mock_response(200), _make_mock_response(500)])
def test_parametrize_magicmock_is_not_treated_as_parameter_set(resp):
    assert resp.status_code in (200, 500)


def test_caplog_record_has_message_attribute(caplog):
    logger = logging.getLogger("kyto.parity.caplog")
    with caplog.at_level(logging.INFO, logger="kyto.parity.caplog"):
        logger.info("hello %s", "world")
    assert any("hello world" in r.message for r in caplog.records)


class TestUnittestAutouseSharesInstance(unittest.TestCase):
    @pytest.fixture(autouse=True)
    def _attach_service(self):
        self.service = "attached"

    def setUp(self):
        super().setUp()
        self.seen_in_setup = self.service

    def test_setup_saw_autouse_attribute(self):
        assert self.seen_in_setup == "attached"
        assert self.service == "attached"


def test_warnings_do_not_write_to_worker_socket_during_call():
    worker_socket_sends = []

    def profile(frame, event, arg):
        if event == "c_call" and getattr(arg, "__qualname__", "") in ("socket.send", "socket.sendall"):
            f = frame
            while f is not None:
                mod = f.f_globals.get("__name__", "")
                if mod.startswith("kyto_worker."):
                    worker_socket_sends.append((mod, f.f_code.co_name))
                    break
                f = f.f_back

    sys.setprofile(profile)
    try:
        warnings.warn("buffered warning during test", UserWarning)
        warnings.warn("second buffered warning", DeprecationWarning)
    finally:
        sys.setprofile(None)

    assert worker_socket_sends == [], f"unexpected worker socket writes during test: {worker_socket_sends}"


class TestMixinInheritance(SharedCases, unittest.TestCase):
    def setUp(self):
        self.value = 42


class TestSetattrDynamic(unittest.TestCase):
    pass


for _name in ("alpha", "beta"):
    def _mk(label):
        def _test(self):
            assert label in ("alpha", "beta")
        return _test

    setattr(TestSetattrDynamic, f"test_dyn_{_name}", _mk(_name))


class BaseWebhookTests(unittest.TestCase):
    def test_base_behavior(self):
        assert True


class ChildWebhookTests(BaseWebhookTests):
    def test_child_behavior(self):
        assert True
"#,
    )
    .unwrap();

    // --collect-only must discover all 13 tests (including mixin, setattr, and transitive subclass).
    let collect_out = Command::new(kyto_bin())
        .args([
            "--no-fallback",
            "--color=no",
            "--collect-only",
            "test_parity_regressions.py",
        ])
        .current_dir(tmp.path())
        .output()
        .unwrap();
    let c_stdout = String::from_utf8_lossy(&collect_out.stdout);
    let c_stderr = String::from_utf8_lossy(&collect_out.stderr);
    assert!(
        collect_out.status.success() && c_stdout.contains("13 tests collected"),
        "expected 13 tests collected:\nSTDOUT:\n{c_stdout}\nSTDERR:\n{c_stderr}"
    );
    for expected in [
        "TestMixinInheritance::test_from_mixin_one",
        "TestMixinInheritance::test_from_mixin_two",
        "TestSetattrDynamic::test_dyn_alpha",
        "TestSetattrDynamic::test_dyn_beta",
        "BaseWebhookTests::test_base_behavior",
        "ChildWebhookTests::test_base_behavior",
        "ChildWebhookTests::test_child_behavior",
    ] {
        assert!(
            c_stdout.contains(expected),
            "missing {expected} in collect output:\n{c_stdout}"
        );
    }

    // Full sequential and parallel runs must pass all 13 tests and still report the buffered warnings.
    for extra in [&[][..], &["-n", "2"][..]] {
        let mut args = vec!["--no-fallback", "--color=no"];
        args.extend_from_slice(extra);
        args.push("test_parity_regressions.py");
        let out = Command::new(kyto_bin())
            .args(&args)
            .current_dir(tmp.path())
            .output()
            .unwrap();
        let stdout = String::from_utf8_lossy(&out.stdout);
        let stderr = String::from_utf8_lossy(&out.stderr);
        assert!(
            out.status.success() && stdout.contains("13 passed") && stdout.contains("2 warnings"),
            "args={args:?} failed:\nSTDOUT:\n{stdout}\nSTDERR:\n{stderr}"
        );
    }

    // An installed `pytest-testmon` entry point runs natively under `--fallback=auto`.
    let fake_site = temp_dir();
    let dist_info = fake_site.path().join("pytest_testmon-2.2.0.dist-info");
    fs::create_dir_all(&dist_info).unwrap();
    fs::write(
        dist_info.join("entry_points.txt"),
        "[pytest11]\npytest-testmon = testmon.pytest_testmon\n",
    )
    .unwrap();
    let out_tm = Command::new(kyto_bin())
        .args([
            "--fallback=auto",
            "--color=no",
            "test_parity_regressions.py",
        ])
        .env("PYTHONPATH", fake_site.path())
        .current_dir(tmp.path())
        .output()
        .unwrap();
    let stdout_tm = String::from_utf8_lossy(&out_tm.stdout);
    let stderr_tm = String::from_utf8_lossy(&out_tm.stderr);
    assert!(
        out_tm.status.success()
            && stdout_tm.contains("kyto test session")
            && stdout_tm.contains("13 passed")
            && !stderr_tm.contains("falling back to pytest"),
        "expected native kyto run with unused pytest-testmon:\nSTDOUT:\n{stdout_tm}\nSTDERR:\n{stderr_tm}"
    );
}

/// Parametrize ids match pytest 9.2 byte for byte: `ascii_escaped` strings, Python float `str()`,
/// duplicate suffixes (`7_0`, `<lambda>0`), long strings as `<argname><idx>`, enum/pattern/bytes
/// ids, callable `ids=` falling back to the arg name, and lone surrogates (once invalid IPC JSON).
/// Expected lists were taken from `pytest --collect-only -q` (pytest 9.2.0).
#[test]
fn parametrize_ids_match_pytest() {
    let tmp = temp_dir();
    fs::write(
        tmp.path().join("pytest.ini"),
        "[pytest]\nparametrize_long_str_id_strategy = short\n",
    )
    .unwrap();
    fs::write(tmp.path().join("test_ids.py"), r###"import enum
import re

import pytest


class Color(enum.Enum):
    RED = 1


def helper():
    pass


@pytest.mark.parametrize("v", ["²", "a\nb", "maps\\.com", "Kapa‘a", "\ud800", "plain"])
def test_static_strings(v):
    pass


@pytest.mark.parametrize("v", ["1" * 101, "x" * 100])
def test_long_static(v):
    pass


@pytest.mark.parametrize("v", ["111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111", "x"])
def test_long_literal(v):
    pass


@pytest.mark.parametrize("v", [1.0, 1e16, 1.5e-5, 0.1, -2.5, 10**30, 0x10])
def test_numbers(v):
    pass


@pytest.mark.parametrize("v", [1.0, 1e16, 1.5e-5, 0.1, -2.5, 0x10, 1_000])
def test_static_numbers(v):
    pass


@pytest.mark.parametrize("v", [7, 7, "a", "a", "a0"])
def test_dupes(v):
    pass


@pytest.mark.parametrize("v", [lambda: 1, lambda: 2])
def test_lambdas(v):
    pass


@pytest.mark.parametrize("v", [Color.RED, re.compile("a\\.b"), b"\xc3\xb4", helper, 3j])
def test_objects(v):
    pass


@pytest.mark.parametrize("a,b", [("x", 1), ("x", 1)], ids=["é", "é"])
def test_explicit_ids(a, b):
    pass


@pytest.mark.parametrize("v", [pytest.param(1, id="ü"), pytest.param(2, id="ü")])
def test_param_ids(v):
    pass


@pytest.mark.parametrize("v", [1, {"k": 1}], ids=lambda v: None if isinstance(v, dict) else f"n{v}")
def test_callable_ids(v):
    pass


@pytest.fixture(params=[1, 1, "ß"])
def fx(request):
    return request.param


def test_fixture_params(fx):
    pass


def pytest_generate_tests(metafunc):
    if "dyn" in metafunc.fixturenames:
        metafunc.parametrize("dyn", ["ä", "ä", None])


def test_metafunc(dyn):
    pass
"###).unwrap();
    fs::write(tmp.path().join("test_static_ids.py"), r###"import pytest


@pytest.mark.parametrize("v", ["²", "a\nb", "maps\\.com", "plain", 1.0, 1e16, 1.5e-5, -2.5, 0x10, 7, 7])
def test_static(v):
    pass


@pytest.mark.parametrize("a,b", [("x", 1), ("x", 1)], ids=["é", "é"])
def test_static_explicit(a, b):
    pass
"###).unwrap();

    let expected: Vec<&str> = [
        r#"test_ids.py::test_static_strings[\xb2]"#,
        r#"test_ids.py::test_static_strings[a\nb]"#,
        r#"test_ids.py::test_static_strings[maps\\.com]"#,
        r#"test_ids.py::test_static_strings[Kapa\u2018a]"#,
        r#"test_ids.py::test_static_strings[\ud800]"#,
        r#"test_ids.py::test_static_strings[plain]"#,
        r#"test_ids.py::test_long_static[v0]"#,
        r#"test_ids.py::test_long_static[xxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxx]"#,
        r#"test_ids.py::test_long_literal[v0]"#,
        r#"test_ids.py::test_long_literal[x]"#,
        r#"test_ids.py::test_numbers[1.0]"#,
        r#"test_ids.py::test_numbers[1e+16]"#,
        r#"test_ids.py::test_numbers[1.5e-05]"#,
        r#"test_ids.py::test_numbers[0.1]"#,
        r#"test_ids.py::test_numbers[-2.5]"#,
        r#"test_ids.py::test_numbers[1000000000000000000000000000000]"#,
        r#"test_ids.py::test_numbers[16]"#,
        r#"test_ids.py::test_static_numbers[1.0]"#,
        r#"test_ids.py::test_static_numbers[1e+16]"#,
        r#"test_ids.py::test_static_numbers[1.5e-05]"#,
        r#"test_ids.py::test_static_numbers[0.1]"#,
        r#"test_ids.py::test_static_numbers[-2.5]"#,
        r#"test_ids.py::test_static_numbers[16]"#,
        r#"test_ids.py::test_static_numbers[1000]"#,
        r#"test_ids.py::test_dupes[7_0]"#,
        r#"test_ids.py::test_dupes[7_1]"#,
        r#"test_ids.py::test_dupes[a1]"#,
        r#"test_ids.py::test_dupes[a2]"#,
        r#"test_ids.py::test_dupes[a0]"#,
        r#"test_ids.py::test_lambdas[<lambda>0]"#,
        r#"test_ids.py::test_lambdas[<lambda>1]"#,
        r#"test_ids.py::test_objects[Color.RED]"#,
        r#"test_ids.py::test_objects[a\\.b]"#,
        r#"test_ids.py::test_objects[\xc3\xb4]"#,
        r#"test_ids.py::test_objects[helper]"#,
        r#"test_ids.py::test_objects[3j]"#,
        r#"test_ids.py::test_explicit_ids[\xe9_0]"#,
        r#"test_ids.py::test_explicit_ids[\xe9_1]"#,
        r#"test_ids.py::test_param_ids[\xfc0]"#,
        r#"test_ids.py::test_param_ids[\xfc1]"#,
        r#"test_ids.py::test_callable_ids[n1]"#,
        r#"test_ids.py::test_callable_ids[v1]"#,
        r#"test_ids.py::test_fixture_params[1_0]"#,
        r#"test_ids.py::test_fixture_params[1_1]"#,
        r#"test_ids.py::test_fixture_params[\xdf]"#,
        r#"test_ids.py::test_metafunc[\xe4_0]"#,
        r#"test_ids.py::test_metafunc[\xe4_1]"#,
        r#"test_ids.py::test_metafunc[None]"#,
        r#"test_static_ids.py::test_static[\xb2]"#,
        r#"test_static_ids.py::test_static[a\nb]"#,
        r#"test_static_ids.py::test_static[maps\\.com]"#,
        r#"test_static_ids.py::test_static[plain]"#,
        r#"test_static_ids.py::test_static[1.0]"#,
        r#"test_static_ids.py::test_static[1e+16]"#,
        r#"test_static_ids.py::test_static[1.5e-05]"#,
        r#"test_static_ids.py::test_static[-2.5]"#,
        r#"test_static_ids.py::test_static[16]"#,
        r#"test_static_ids.py::test_static[7_0]"#,
        r#"test_static_ids.py::test_static[7_1]"#,
        r#"test_static_ids.py::test_static_explicit[\xe9_0]"#,
        r#"test_static_ids.py::test_static_explicit[\xe9_1]"#,
    ]
    .to_vec();
    // Twice: the second run reads static ids from the discovery cache.
    for _ in 0..2 {
        let out = Command::new(kyto_bin())
            .args(["--color=no", "-p", "no:randomly", "--collect-only", "-q"])
            .current_dir(tmp.path())
            .output()
            .unwrap();
        let stdout = String::from_utf8_lossy(&out.stdout);
        let stderr = String::from_utf8_lossy(&out.stderr);
        let got: Vec<&str> = stdout.lines().filter(|l| l.contains("::")).collect();
        assert_eq!(got, expected, "STDOUT:\n{stdout}\nSTDERR:\n{stderr}");
    }
}

/// A test whose static id (from the discovery cache) does not match the id runtime collection
/// builds is reported as an error under `-n`, never silently dropped. A stale cache written
/// with the old parametrize-id rules once lost 13 ai-dispatcher tests without a word.
#[test]
fn scheduled_test_missing_at_runtime_is_an_error_not_silently_dropped() {
    let tmp = temp_dir();
    fs::write(
        tmp.path().join("test_t.py"),
        "import pytest\n\n\n@pytest.mark.parametrize(\"v\", [\"a\", \"b\"])\ndef test_p(v):\n    pass\n",
    )
    .unwrap();
    let run = || {
        let out = Command::new(kyto_bin())
            .args(["--color=no", "-p", "no:randomly", "-n", "2"])
            .current_dir(tmp.path())
            .output()
            .unwrap();
        let stdout = String::from_utf8_lossy(&out.stdout).to_string();
        (out.status.code(), stdout)
    };
    let (code, stdout) = run();
    assert_eq!(code, Some(0), "STDOUT:\n{stdout}");

    // Make the cached static id disagree with what importing the module produces.
    let cache = tmp.path().join(".kyto_cache/discovery.json");
    let text = fs::read_to_string(&cache).unwrap();
    assert!(text.contains(r#""static_param_ids":["a","b"]"#), "{text}");
    fs::write(&cache, text.replace(r#"["a","b"]"#, r#"["zzz","b"]"#)).unwrap();

    let (code, stdout) = run();
    assert_ne!(code, Some(0), "STDOUT:\n{stdout}");
    assert!(
        stdout.contains("test_t.py::test_p[zzz]")
            && stdout.contains("static and runtime test ids disagree")
            && stdout.contains("1 error, 1 passed"),
        "STDOUT:\n{stdout}"
    );
}

/// Windows gives the main thread 1 MB of stack, and the unoptimized test binary overflowed it
/// while parsing the CLI (exit 0xC00000FD on every Windows CI test). Same limit via `ulimit`.
#[cfg(unix)]
#[test]
fn runs_with_a_one_megabyte_main_stack() {
    let tmp = temp_dir();
    fs::write(tmp.path().join("test_ok.py"), "def test_ok():\n    pass\n").unwrap();
    let out = Command::new("sh")
        .arg("-c")
        .arg("ulimit -s 1024 && exec \"$0\" --color=no -q")
        .arg(kyto_bin())
        .current_dir(tmp.path())
        .output()
        .unwrap();
    let stdout = String::from_utf8_lossy(&out.stdout);
    let stderr = String::from_utf8_lossy(&out.stderr);
    assert!(
        out.status.success() && stdout.contains("1 passed"),
        "STDOUT:\n{stdout}\nSTDERR:\n{stderr}"
    );
}

/// tms/api's conftest defines xdist's `pytest_configure_node`; kyto used to fall back to pytest.
/// Each worker now calls it on itself and keeps what it adds to `workerinput`.
#[test]
fn pytest_configure_node_runs_natively_and_fills_workerinput() {
    let tmp = temp_dir();
    fs::write(
        tmp.path().join("conftest.py"),
        r#"
def pytest_configure_node(node):
    node.workerinput["token"] = "from-configure-node:" + node.gateway.id
"#,
    )
    .unwrap();
    fs::write(
        tmp.path().join("test_wi.py"),
        r#"
import pytest

@pytest.mark.parametrize("i", range(4))
def test_workerinput(request, i):
    wi = request.config.workerinput
    assert wi["token"] == "from-configure-node:" + wi["workerid"]
"#,
    )
    .unwrap();
    let out = Command::new(kyto_bin())
        .args(["--color=no", "-q", "-n", "2", "-p", "no:randomly"])
        .current_dir(tmp.path())
        .output()
        .unwrap();
    let stdout = String::from_utf8_lossy(&out.stdout);
    let stderr = String::from_utf8_lossy(&out.stderr);
    assert!(
        out.status.success() && stdout.contains("4 passed"),
        "STDOUT:\n{stdout}\nSTDERR:\n{stderr}"
    );
    assert!(
        !stderr.contains("falling back") && !stdout.contains("falling back"),
        "STDOUT:\n{stdout}\nSTDERR:\n{stderr}"
    );
}

/// A conftest with a module-level mock object (answers every attribute, so it looked like a
/// pluggy hookimpl) crashed kyto with "unhashable type: '_Call'" (tms/api).
#[test]
fn conftest_mock_objects_are_not_mistaken_for_hooks() {
    let tmp = temp_dir();
    fs::write(
        tmp.path().join("conftest.py"),
        "from unittest import mock\n\nany_call = mock.call\nstub = mock.MagicMock()\n",
    )
    .unwrap();
    fs::write(tmp.path().join("test_ok.py"), "def test_ok():\n    pass\n").unwrap();
    let out = Command::new(kyto_bin())
        .args(["--color=no", "-q"])
        .current_dir(tmp.path())
        .output()
        .unwrap();
    let stdout = String::from_utf8_lossy(&out.stdout);
    let stderr = String::from_utf8_lossy(&out.stderr);
    assert!(
        out.status.success() && stdout.contains("1 passed") && !stderr.contains("falling back"),
        "STDOUT:\n{stdout}\nSTDERR:\n{stderr}"
    );
}

/// pytest collects a test class a module imports from another test module (tms/api's
/// test_update_trip_expense.py imports TestCreateDispatcherTripExpense); kyto skipped them.
#[test]
fn imported_test_classes_and_functions_are_collected_like_pytest() {
    let tmp = temp_dir();
    fs::create_dir_all(tmp.path().join("tests")).unwrap();
    fs::write(tmp.path().join("tests/__init__.py"), "").unwrap();
    fs::write(
        tmp.path().join("tests/test_a.py"),
        "class TestShared:\n    def test_one(self):\n        pass\n\n\ndef test_helper_style():\n    pass\n",
    )
    .unwrap();
    fs::write(
        tmp.path().join("tests/test_b.py"),
        "from tests.test_a import TestShared, test_helper_style\nfrom os import path\n\n\ndef test_own():\n    pass\n",
    )
    .unwrap();
    for _ in 0..2 {
        // Second run reads the discovery cache.
        let out = Command::new(kyto_bin())
            .args(["--color=no", "--collect-only", "-q", "-p", "no:randomly"])
            .current_dir(tmp.path())
            .output()
            .unwrap();
        let stdout = String::from_utf8_lossy(&out.stdout);
        let stderr = String::from_utf8_lossy(&out.stderr);
        for id in [
            "tests/test_a.py::TestShared::test_one",
            "tests/test_a.py::test_helper_style",
            "tests/test_b.py::TestShared::test_one",
            "tests/test_b.py::test_helper_style",
            "tests/test_b.py::test_own",
        ] {
            assert!(stdout.contains(id), "missing {id}\nSTDOUT:\n{stdout}\nSTDERR:\n{stderr}");
        }
    }
}
