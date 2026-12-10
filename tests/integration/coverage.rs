//! Coverage reports, shard merging and fail-under.

use std::fs;
use std::process::Command;

use crate::common::{kyto_bin, temp_dir};

#[test]
fn coverage_reports_and_parallel_shard_merging_and_fail_under() {
    let tmp = temp_dir();
    let pkg = tmp.path().join("mypkg");
    fs::create_dir_all(&pkg).unwrap();
    fs::write(pkg.join("__init__.py"), "").unwrap();

    fs::write(
        pkg.join("calc.py"),
        r#""""Calc module docstring."""
from __future__ import annotations
from typing import TYPE_CHECKING

if TYPE_CHECKING:
    import os

def add(a: int, b: int) -> int:
    """Add two numbers."""
    return a + b

def sub(a: int, b: int) -> int:
    return a - b

def mul(a: int, b: int) -> int:
    return a * b

def classify(n: int) -> str:
    if n > 0:
        return "pos"
    elif n < 0:
        return "neg"
    else:  # pragma: no cover
        return "zero"

def unused_branch(flag: bool) -> int:
    if flag:
        return 1
    return 2
"#,
    )
    .unwrap();

    // 4 separate test modules that will be distributed across `-n 4` parallel workers!
    // Each covers a DIFFERENT function in `mypkg/calc.py` so shard merging is essential!
    fs::write(
        tmp.path().join("test_part1.py"),
        "from mypkg.calc import add\ndef test_add(): assert add(2, 3) == 5\n",
    )
    .unwrap();
    fs::write(
        tmp.path().join("test_part2.py"),
        "from mypkg.calc import sub\ndef test_sub(): assert sub(5, 2) == 3\n",
    )
    .unwrap();
    fs::write(
        tmp.path().join("test_part3.py"),
        "from mypkg.calc import mul\ndef test_mul(): assert mul(3, 4) == 12\n",
    )
    .unwrap();
    fs::write(
        tmp.path().join("test_part4.py"),
        "from mypkg.calc import classify, unused_branch\ndef test_cls():\n    assert classify(1) == 'pos'\n    assert classify(-1) == 'neg'\n    assert unused_branch(False) == 2\n",
    )
    .unwrap();

    let xml_path = tmp.path().join("cov.xml");
    let json_path = tmp.path().join("cov.json");
    let lcov_path = tmp.path().join("cov.lcov");
    let html_dir = tmp.path().join("htmlcov_out");

    let out = Command::new(kyto_bin())
        .args([
            "-n",
            "4",
            "--cov=mypkg",
            "--cov-report=term-missing",
            &format!("--cov-report=xml:{}", xml_path.display()),
            &format!("--cov-report=json:{}", json_path.display()),
            &format!("--cov-report=lcov:{}", lcov_path.display()),
            &format!("--cov-report=html:{}", html_dir.display()),
            "--cov-fail-under=90",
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
        "parallel coverage run failed:\nSTDOUT:\n{stdout}\nSTDERR:\n{stderr}"
    );
    assert!(stdout.contains("4 passed"), "stdout:\n{stdout}");
    assert!(stdout.contains("worker shards merged"), "stdout:\n{stdout}");
    assert!(stdout.contains("mypkg/calc.py"), "stdout:\n{stdout}");
    // Only line 28 (`return 1` inside `if flag:`) should be missed!
    assert!(stdout.contains("28"), "expected line 28 missing:\n{stdout}");
    assert!(
        stdout.contains("Required test coverage of 90.00% reached"),
        "stdout:\n{stdout}"
    );

    // Verify XML, JSON, LCOV, HTML outputs
    let xml = fs::read_to_string(&xml_path).unwrap();
    assert!(xml.contains("filename=\"mypkg/calc.py\""));
    assert!(xml.contains("<line number=\"28\" hits=\"0\" />"));

    let json_val: serde_json::Value =
        serde_json::from_str(&fs::read_to_string(&json_path).unwrap()).unwrap();
    assert_eq!(
        json_val["files"]["mypkg/calc.py"]["missing_lines"],
        serde_json::json!([28])
    );
    assert!(json_val["totals"]["percent_covered"].as_f64().unwrap() > 90.0);

    let lcov = fs::read_to_string(&lcov_path).unwrap();
    assert!(lcov.contains("SF:mypkg/calc.py\n"));
    assert!(lcov.contains("DA:28,0\n"));
    assert!(lcov.contains("end_of_record\n"));

    assert!(html_dir.join("index.html").is_file());

    // Now verify `--cov-fail-under=100` fails with exit code 1!
    let out_fail = Command::new(kyto_bin())
        .args([
            "-n",
            "2",
            "--cov=mypkg",
            "--cov-fail-under=100",
            "--color=no",
            "--no-cache",
        ])
        .arg(tmp.path())
        .output()
        .unwrap();
    let stdout_f = String::from_utf8_lossy(&out_fail.stdout);
    assert_eq!(out_fail.status.code(), Some(1), "stdout:\n{stdout_f}");
    assert!(
        stdout_f.contains("FAIL Required test coverage of 100.00% not reached"),
        "stdout:\n{stdout_f}"
    );
}

#[test]
fn coverage_skips_kyto_cache_with_custom_norecursedirs() {
    let tmp = temp_dir();
    // A custom `norecursedirs` replaces the defaults, so `.kyto_cache` is no longer listed there.
    fs::write(
        tmp.path().join("pyproject.toml"),
        "[tool.pytest.ini_options]\nnorecursedirs = [\"build\"]\n",
    )
    .unwrap();
    fs::write(tmp.path().join("mod.py"), "def f():\n    return 1\n").unwrap();
    fs::write(
        tmp.path().join("test_mod.py"),
        "from mod import f\n\ndef test_f():\n    assert f() == 1\n",
    )
    .unwrap();

    // Run twice: the first run fills `.kyto_cache/rewritten/*.py`, the second would report it.
    for _ in 0..2 {
        let out = Command::new(kyto_bin())
            .args(["--cov=.", "--cov-report=term"])
            .current_dir(tmp.path())
            .output()
            .unwrap();
        let stdout = String::from_utf8_lossy(&out.stdout);
        assert!(out.status.success(), "stdout:\n{stdout}");
        assert!(stdout.contains("mod.py"), "stdout:\n{stdout}");
        assert!(!stdout.contains(".kyto_cache"), "stdout:\n{stdout}");
    }
    assert!(tmp.path().join(".kyto_cache").join("rewritten").is_dir());
}

#[test]
fn coverage_pep669_uses_py_start_and_per_code_line_events() {
    let tmp = temp_dir();
    let pkg = tmp.path().join("mypkg");
    fs::create_dir_all(&pkg).unwrap();
    fs::write(pkg.join("__init__.py"), "").unwrap();

    fs::write(
        pkg.join("features.py"),
        r#"import asyncio

def single_line(x): return x + 1

def decorated_helper(fn):
    def wrapped(*args):
        return fn(*args)
    return wrapped

@decorated_helper
def with_branches(flag):
    if flag:
        return "taken"
    return "missed"

def gen_values():
    yield 10
    yield 20

async def coro_sum(a, b):
    await asyncio.sleep(0)
    return a + b

async def agen_values():
    yield 1
    await asyncio.sleep(0)
    yield 2

def with_try_and_comp(items):
    vals = [x * 2 for x in items]
    try:
        1 / 0
    except ZeroDivisionError:
        caught = True
    finally:
        done = True
    return vals, caught, done

def boom_first_line():
    raise ValueError("boom")
"#,
    )
    .unwrap();

    fs::write(
        tmp.path().join("test_features.py"),
        r#"import asyncio
import json
import sys
import pytest
from mypkg import features

def _find_kyto_tool_id():
    mon = sys.monitoring
    for tid in range(6):
        if mon.get_tool(tid) == "kyto_cov":
            return tid
    return None

def test_all_constructs_and_monitoring_events():
    assert features.single_line(4) == 5
    assert features.with_branches(True) == "taken"
    assert list(features.gen_values()) == [10, 20]
    assert asyncio.run(features.coro_sum(2, 3)) == 5
    async def collect_agen():
        return [v async for v in features.agen_values()]
    assert asyncio.run(collect_agen()) == [1, 2]
    assert features.with_try_and_comp([1, 2]) == ([2, 4], True, True)
    with pytest.raises(ValueError):
        features.boom_first_line()

    # Exercise stdlib code so it triggers PY_START while coverage is active.
    assert json.loads(json.dumps({"ok": True})) == {"ok": True}

    if hasattr(sys, "monitoring"):
        mon = sys.monitoring
        tid = _find_kyto_tool_id()
        assert tid is not None, "expected kyto_cov PEP 669 tool to be registered"
        global_events = mon.get_events(tid)
        assert global_events & mon.events.PY_START, "global PY_START should be active"
        assert (global_events & mon.events.LINE) == 0, "global LINE must NOT be active"
        # Tracked code object has local LINE enabled.
        assert mon.get_local_events(tid, features.single_line.__code__) & mon.events.LINE
        # Stdlib and untracked test code must NOT have local LINE enabled.
        assert mon.get_local_events(tid, json.dumps.__code__) == 0
        assert mon.get_local_events(tid, test_all_constructs_and_monitoring_events.__code__) == 0
"#,
    )
    .unwrap();

    let json_path = tmp.path().join("cov.json");
    let out = Command::new(kyto_bin())
        .args([
            "--cov=mypkg",
            &format!("--cov-report=json:{}", json_path.display()),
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
        "PEP 669 coverage test failed:\nSTDOUT:\n{stdout}\nSTDERR:\n{stderr}"
    );
    assert!(stdout.contains("1 passed"), "stdout:\n{stdout}");

    let json_val: serde_json::Value =
        serde_json::from_str(&fs::read_to_string(&json_path).unwrap()).unwrap();
    // Only line 14 (`return "missed"`) in `with_branches` should be uncovered.
    assert_eq!(
        json_val["files"]["mypkg/features.py"]["missing_lines"],
        serde_json::json!([14]),
        "full json:\n{json_val}"
    );
}

#[test]
fn coverage_skips_venv_site_packages_and_norecursedirs_under_cov_dot() {
    let tmp = temp_dir();
    let site_pkg = tmp
        .path()
        .join(".venv")
        .join("lib")
        .join("python3.13")
        .join("site-packages");
    fs::create_dir_all(&site_pkg).unwrap();
    fs::write(
        site_pkg.join("fake_thirdparty.py"),
        "def helper(x):\n    y = x + 1\n    return y * 2\n",
    )
    .unwrap();

    // Custom norecursedirs replaces defaults; `.kyto_cache` and `site-packages` must still be skipped,
    // and the custom `ignored_dir` must also be skipped at trace time.
    let ignored_dir = tmp.path().join("ignored_dir");
    fs::create_dir_all(&ignored_dir).unwrap();
    fs::write(ignored_dir.join("gen_code.py"), "def g():\n    return 9\n").unwrap();

    fs::write(
        tmp.path().join("pyproject.toml"),
        "[tool.pytest.ini_options]\nnorecursedirs = [\"ignored_dir\"]\n",
    )
    .unwrap();

    let pkg = tmp.path().join("mypkg");
    fs::create_dir_all(&pkg).unwrap();
    fs::write(pkg.join("__init__.py"), "").unwrap();
    fs::write(pkg.join("app.py"), "def run(x):\n    return x + 1\n").unwrap();

    fs::write(
        tmp.path().join("test_skip_dirs.py"),
        format!(
            r#"import sys
sys.path.insert(0, {site_pkg:?})
sys.path.insert(0, {ignored_dir:?})
import fake_thirdparty
import gen_code
from mypkg import app

def test_skips_site_packages_and_norecursedirs():
    assert fake_thirdparty.helper(3) == 8
    assert gen_code.g() == 9
    assert app.run(1) == 2

    if hasattr(sys, "monitoring"):
        mon = sys.monitoring
        tid = next((i for i in range(6) if mon.get_tool(i) == "kyto_cov"), None)
        assert tid is not None
        assert mon.get_local_events(tid, app.run.__code__) & mon.events.LINE
        assert mon.get_local_events(tid, fake_thirdparty.helper.__code__) == 0
        assert mon.get_local_events(tid, gen_code.g.__code__) == 0
"#,
            site_pkg = site_pkg.to_string_lossy(),
            ignored_dir = ignored_dir.to_string_lossy(),
        ),
    )
    .unwrap();

    let json_path = tmp.path().join("cov.json");
    let out = Command::new(kyto_bin())
        .args([
            "--cov=.",
            &format!("--cov-report=json:{}", json_path.display()),
            "--color=no",
        ])
        .current_dir(tmp.path())
        .output()
        .unwrap();

    let stdout = String::from_utf8_lossy(&out.stdout);
    let stderr = String::from_utf8_lossy(&out.stderr);
    assert!(
        out.status.success(),
        "cov dot skip-dirs failed:\nSTDOUT:\n{stdout}\nSTDERR:\n{stderr}"
    );

    let json_val: serde_json::Value =
        serde_json::from_str(&fs::read_to_string(&json_path).unwrap()).unwrap();
    let files = json_val["files"].as_object().unwrap();
    assert!(files.contains_key("mypkg/app.py"), "files: {files:?}");
    assert!(
        files.keys().all(|k| !k.contains("site-packages")
            && !k.contains(".venv")
            && !k.contains("ignored_dir")
            && !k.contains(".kyto_cache")),
        "unexpected excluded files reported: {files:?}"
    );
}

#[test]
fn coverage_honors_include_and_omit_globs_at_trace_time() {
    let tmp = temp_dir();
    let pkg = tmp.path().join("mypkg");
    fs::create_dir_all(&pkg).unwrap();
    fs::write(pkg.join("__init__.py"), "").unwrap();
    fs::write(pkg.join("included.py"), "def inc(x):\n    return x + 1\n").unwrap();
    fs::write(pkg.join("omitted.py"), "def om(x):\n    return x * 2\n").unwrap();
    fs::write(pkg.join("other.py"), "def oth(x):\n    return x - 1\n").unwrap();

    fs::write(
        tmp.path().join("pyproject.toml"),
        r#"[tool.coverage.run]
include = ["mypkg/**/included.py", "mypkg/**/omitted.py"]
omit = ["**/omitted.py"]
"#,
    )
    .unwrap();

    fs::write(
        tmp.path().join("test_filtering.py"),
        r#"import sys
from mypkg import included, omitted, other

def test_honors_include_and_omit():
    assert included.inc(1) == 2
    assert omitted.om(2) == 4
    assert other.oth(3) == 2

    if hasattr(sys, "monitoring"):
        mon = sys.monitoring
        tid = next((i for i in range(6) if mon.get_tool(i) == "kyto_cov"), None)
        assert tid is not None
        assert mon.get_local_events(tid, included.inc.__code__) & mon.events.LINE
        assert mon.get_local_events(tid, omitted.om.__code__) == 0
        assert mon.get_local_events(tid, other.oth.__code__) == 0
"#,
    )
    .unwrap();

    let json_path = tmp.path().join("cov.json");
    let out = Command::new(kyto_bin())
        .args([
            "--cov=.",
            &format!("--cov-report=json:{}", json_path.display()),
            "--color=no",
            "--no-cache",
        ])
        .current_dir(tmp.path())
        .output()
        .unwrap();

    let stdout = String::from_utf8_lossy(&out.stdout);
    let stderr = String::from_utf8_lossy(&out.stderr);
    assert!(
        out.status.success(),
        "include/omit filtering failed:\nSTDOUT:\n{stdout}\nSTDERR:\n{stderr}"
    );

    let json_val: serde_json::Value =
        serde_json::from_str(&fs::read_to_string(&json_path).unwrap()).unwrap();
    let files = json_val["files"].as_object().unwrap();
    assert!(
        files.contains_key("mypkg/included.py"),
        "expected mypkg/included.py in files: {files:?}"
    );
    assert!(
        !files.contains_key("mypkg/omitted.py") && !files.contains_key("mypkg/other.py"),
        "omitted/non-included files should not be reported: {files:?}"
    );
    assert_eq!(
        json_val["files"]["mypkg/included.py"]["missing_lines"],
        serde_json::json!([])
    );
}

#[test]
fn coverage_tracer_stop_clears_local_events_and_supports_restart() {
    let tmp = temp_dir();
    fs::write(
        tmp.path().join("mod.py"),
        "def compute(x):\n    if x > 0:\n        return x + 1\n    return 0\n",
    )
    .unwrap();
    fs::write(
        tmp.path().join("other_mod.py"),
        "def other_fn(x):\n    return x * 3\n",
    )
    .unwrap();
    fs::write(
        tmp.path().join("test_tracer_lifecycle.py"),
        format!(
            r#"import json
import os
import sys
import mod
import other_mod
from kyto_worker.cov_tracer import _KytoCoverageTracer

def test_stop_clears_local_events_and_restart_works(tmp_path):
    shard1 = str(tmp_path / "shard1.json")
    tracer1 = _KytoCoverageTracer(
        rootdir={root:?},
        source_roots=[{mod_path:?}],
        omit_patterns=[],
        shard_path=shard1,
    )
    tracer1.start()
    assert mod.compute(1) == 2
    # Call an untracked function so PEP 669 disables PY_START on it during tracer1.
    assert other_mod.other_fn(4) == 12
    # Flush writes shard1; a second flush with no new hits is a no-op (even if shard1 is removed),
    # while stop() forces a final flush and recreates it.
    tracer1.flush()
    assert os.path.isfile(shard1)
    os.unlink(shard1)
    tracer1.flush()
    assert not os.path.exists(shard1)
    tid = tracer1._tool_id
    tracer1.stop()
    assert os.path.isfile(shard1)

    data1 = json.loads(open(shard1).read())
    real_mod = tracer1._realpath(mod.__file__)
    real_other = tracer1._realpath(other_mod.__file__)
    assert 2 in data1["files"][real_mod]
    assert 3 in data1["files"][real_mod]
    assert 4 not in data1["files"][real_mod]
    assert real_other not in data1["files"]

    if hasattr(sys, "monitoring") and tid is not None:
        mon = sys.monitoring
        mon.use_tool_id(tid, "verify_clean")
        try:
            assert mon.get_local_events(tid, mod.compute.__code__) == 0
        finally:
            mon.free_tool_id(tid)

    # Second tracer cycle tracks BOTH the previously-tracked function AND the previously-untracked
    # function (verifying `restart_events()` cleared `DISABLE` on untracked code objects).
    shard2 = str(tmp_path / "shard2.json")
    tracer2 = _KytoCoverageTracer(
        rootdir={root:?},
        source_roots=[{root:?}],
        omit_patterns=[],
        shard_path=shard2,
    )
    tracer2.start()
    assert mod.compute(-1) == 0
    assert other_mod.other_fn(5) == 15
    tracer2.stop()

    data2 = json.loads(open(shard2).read())
    assert 2 in data2["files"][real_mod]
    assert 4 in data2["files"][real_mod]
    assert 3 not in data2["files"][real_mod]
    assert 2 in data2["files"][real_other]
"#,
            root = tmp.path().to_string_lossy(),
            mod_path = tmp.path().join("mod.py").to_string_lossy(),
        ),
    )
    .unwrap();

    let out = Command::new(kyto_bin())
        .args(["--color=no", "--no-cache"])
        .arg(tmp.path())
        .output()
        .unwrap();

    let stdout = String::from_utf8_lossy(&out.stdout);
    let stderr = String::from_utf8_lossy(&out.stderr);
    assert!(
        out.status.success(),
        "tracer lifecycle test failed:\nSTDOUT:\n{stdout}\nSTDERR:\n{stderr}"
    );
    assert!(stdout.contains("1 passed"), "stdout:\n{stdout}");
}
