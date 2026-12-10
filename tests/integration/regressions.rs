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
