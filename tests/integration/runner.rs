//! Core runs: fixture suite, workers, filters, timeout, reruns, exit codes, nodeid parity.

use std::fs;
use std::process::Command;

use crate::common::{fixture_suite_dir, kyto_bin, temp_dir};

#[test]
fn runs_full_fixture_suite_with_default_python() {
    let out = Command::new(kyto_bin())
        .args(["-v", "--no-cache"])
        .arg(fixture_suite_dir())
        .output()
        .expect("failed to execute kyto");

    let stdout = String::from_utf8_lossy(&out.stdout);
    let stderr = String::from_utf8_lossy(&out.stderr);
    assert!(
        out.status.success(),
        "kyto failed (code={:?}):\nSTDOUT:\n{}\nSTDERR:\n{}",
        out.status.code(),
        stdout,
        stderr
    );
    assert!(stdout.contains("39 passed"), "stdout:\n{stdout}");
    assert!(stdout.contains("5 skipped"), "stdout:\n{stdout}");
    assert!(stdout.contains("4 xfailed"), "stdout:\n{stdout}");
    assert!(stdout.contains("1 xpassed"), "stdout:\n{stdout}");
}

#[test]
fn runs_parallel_workers_across_modules() {
    let out = Command::new(kyto_bin())
        .args(["-n", "4", "--no-cache"])
        .arg(fixture_suite_dir())
        .output()
        .expect("failed to execute kyto");

    let stdout = String::from_utf8_lossy(&out.stdout);
    assert!(out.status.success(), "parallel run failed:\n{stdout}");
    assert!(stdout.contains("39 passed"), "stdout:\n{stdout}");
    assert!(stdout.contains("5 skipped"), "stdout:\n{stdout}");
}

#[test]
fn filters_by_keyword_and_marker_expressions() {
    // -m "slow or db"
    let out_m = Command::new(kyto_bin())
        .args(["-m", "slow or db", "-v", "--no-cache"])
        .arg(fixture_suite_dir())
        .output()
        .unwrap();
    let stdout_m = String::from_utf8_lossy(&out_m.stdout);
    assert!(out_m.status.success(), "stdout:\n{stdout_m}");
    assert!(stdout_m.contains("2 passed"), "stdout:\n{stdout_m}");
    assert!(stdout_m.contains("test_marked_slow"), "stdout:\n{stdout_m}");
    assert!(stdout_m.contains("test_marked_db"), "stdout:\n{stdout_m}");

    // -k "cancel_out or alpha"
    let out_k = Command::new(kyto_bin())
        .args(["-k", "cancel_out or alpha", "-v", "--no-cache"])
        .arg(fixture_suite_dir())
        .output()
        .unwrap();
    let stdout_k = String::from_utf8_lossy(&out_k.stdout);
    assert!(out_k.status.success(), "stdout:\n{stdout_k}");
    assert!(stdout_k.contains("2 passed"), "stdout:\n{stdout_k}");
    assert!(
        stdout_k.contains("test_add[cancel_out]"),
        "stdout:\n{stdout_k}"
    );
    assert!(
        stdout_k.contains("test_parametrized_fixture[alpha]"),
        "stdout:\n{stdout_k}"
    );
}

#[test]
fn timeout_kills_hung_worker_and_continues_remaining_tests() {
    let tmp = temp_dir();
    let test_file = tmp.path().join("test_timeout.py");
    fs::write(
        &test_file,
        r#"import time

def test_fast_before():
    assert 1 + 1 == 2

def test_hangs():
    time.sleep(10)

def test_fast_after():
    assert 2 + 2 == 4
"#,
    )
    .unwrap();

    let out = Command::new(kyto_bin())
        .args(["--timeout", "0.4", "-v", "--color=no", "--no-cache"])
        .arg(&test_file)
        .output()
        .unwrap();

    assert_eq!(out.status.code(), Some(1));
    let stdout = String::from_utf8_lossy(&out.stdout);
    assert!(
        stdout.contains("test_fast_before PASSED"),
        "stdout:\n{stdout}"
    );
    assert!(stdout.contains("test_hangs FAILED"), "stdout:\n{stdout}");
    assert!(stdout.contains("TimeoutError"), "stdout:\n{stdout}");
    assert!(
        stdout.contains("test_fast_after PASSED"),
        "stdout:\n{stdout}"
    );
    assert!(stdout.contains("1 failed, 2 passed"), "stdout:\n{stdout}");
}

#[test]
fn reruns_recovers_flaky_test() {
    let tmp = temp_dir();
    let counter_file = tmp.path().join("count.txt");
    let test_file = tmp.path().join("test_flaky.py");
    fs::write(
        &test_file,
        format!(
            r#"from pathlib import Path

def test_passes_on_third_try():
    p = Path({:?})
    n = int(p.read_text()) if p.exists() else 0
    n += 1
    p.write_text(str(n))
    assert n >= 3
"#,
            counter_file.to_string_lossy()
        ),
    )
    .unwrap();

    let out = Command::new(kyto_bin())
        .args(["--reruns", "2", "-v", "--color=no", "--no-cache"])
        .arg(&test_file)
        .output()
        .unwrap();

    let stdout = String::from_utf8_lossy(&out.stdout);
    assert!(
        out.status.success(),
        "flaky test should pass with --reruns 2:\n{stdout}"
    );
    assert!(stdout.contains("1 passed"), "stdout:\n{stdout}");
    assert!(stdout.contains("2 reruns"), "stdout:\n{stdout}");
}

#[test]
fn exitfirst_and_lastfailed_and_junitxml_and_exit_codes() {
    let tmp = temp_dir();
    let test_file = tmp.path().join("test_flow.py");
    let xml_file = tmp.path().join("report.xml");
    fs::write(
        &test_file,
        r#"def test_ok_1():
    assert True

def test_bad_1():
    assert 1 == 2

def test_bad_2():
    assert 3 == 4
"#,
    )
    .unwrap();

    // 1. -x stops on first failure
    let out_x = Command::new(kyto_bin())
        .args(["-x", "--color=no"])
        .arg(&test_file)
        .output()
        .unwrap();
    assert_eq!(out_x.status.code(), Some(1));
    let stdout_x = String::from_utf8_lossy(&out_x.stdout);
    assert!(
        stdout_x.contains("1 failed, 1 passed"),
        "stdout:\n{stdout_x}"
    );

    // 2. Full run with --junitxml populates lastfailed cache
    let out_full = Command::new(kyto_bin())
        .args(["--color=no", "--junitxml"])
        .arg(&xml_file)
        .arg(&test_file)
        .output()
        .unwrap();
    assert_eq!(out_full.status.code(), Some(1));
    let xml = fs::read_to_string(&xml_file).unwrap();
    assert!(xml.contains("<testsuite name=\"kyto\" tests=\"3\""));
    assert!(xml.contains("failures=\"2\""));
    assert!(xml.contains("test_bad_1"));

    // 3. --lf reruns ONLY the 2 failed tests!
    let out_lf = Command::new(kyto_bin())
        .args(["--lf", "-v", "--color=no"])
        .arg(&test_file)
        .output()
        .unwrap();
    assert_eq!(out_lf.status.code(), Some(1));
    let stdout_lf = String::from_utf8_lossy(&out_lf.stdout);
    assert!(stdout_lf.contains("2 failed"), "stdout:\n{stdout_lf}");
    assert!(!stdout_lf.contains("test_ok_1"), "stdout:\n{stdout_lf}");

    // 4. Exit code 5 when 0 tests collected
    let out_empty = Command::new(kyto_bin())
        .args(["-k", "does_not_match_anything", "--no-cache"])
        .arg(&test_file)
        .output()
        .unwrap();
    assert_eq!(out_empty.status.code(), Some(5));

    // 5. Exit code 4 on invalid -k expression
    let out_bad_expr = Command::new(kyto_bin())
        .args(["-k", "(unclosed", "--no-cache"])
        .arg(&test_file)
        .output()
        .unwrap();
    assert_eq!(out_bad_expr.status.code(), Some(4));
}

#[test]
fn exact_nodeid_parity_with_installed_pytest_if_available() {
    let pytest_check = Command::new("pytest").arg("--version").output();
    if pytest_check.is_err() || !pytest_check.unwrap().status.success() {
        return;
    }

    // Use python3.14 if pytest's shebang points there, otherwise default.
    let suite = fixture_suite_dir();
    let py_out = Command::new("pytest")
        .args(["--collect-only", "-q"])
        .current_dir(&suite)
        .output()
        .unwrap();
    let mut pytest_ids: Vec<String> = String::from_utf8_lossy(&py_out.stdout)
        .lines()
        .filter(|l| l.contains("::"))
        .map(|l| l.trim().to_string())
        .collect();
    pytest_ids.sort();

    let am_out = Command::new(kyto_bin())
        .args(["--collect-only", "-q", "--no-cache"])
        .arg(&suite)
        .output()
        .unwrap();
    let mut kyto_ids: Vec<String> = String::from_utf8_lossy(&am_out.stdout)
        .lines()
        .filter(|l| l.contains("::"))
        .map(|l| l.trim().to_string())
        .collect();
    kyto_ids.sort();

    assert_eq!(
        kyto_ids, pytest_ids,
        "collected nodeids diverged from pytest!"
    );
}

#[test]
fn fast_worker_boot_persistent_handles_fast_path_batching_and_adaptive_auto_workers() {
    let tmp = temp_dir();

    // 1. Lazy worker boot: pure sync test without `import pytest` keeps heavy stdlib & optional plugins unloaded.
    let lazy_file = tmp.path().join("test_lazy_boot.py");
    fs::write(
        &lazy_file,
        r#"import sys

def test_optional_modules_stay_unloaded():
    for mod in (
        "asyncio",
        "pdb",
        "logging",
        "kyto_worker.django_plugin",
        "kyto_worker.vcr_plugin",
        "kyto_worker.mock_plugins",
        "kyto_worker.hypothesis_plugin",
        "kyto_worker.doctest_runner",
        "kyto_worker.fail_slow",
        "kyto_worker.cov_tracer",
    ):
        assert mod not in sys.modules, f"{mod} was eagerly imported at worker boot"

def test_dynamic_logging_import_still_captured(caplog):
    import logging
    lg = logging.getLogger("kyto.lazy.test")
    with caplog.at_level(logging.INFO):
        lg.info("captured after lazy import")
    assert "captured after lazy import" in caplog.text

def test_dynamic_pytest_import_still_wires_skip():
    import pytest
    pytest.skip("lazy pytest skip works")
"#,
    )
    .unwrap();
    let out_lazy = Command::new(kyto_bin())
        .args(["--color=no", "--no-cache"])
        .arg(&lazy_file)
        .output()
        .unwrap();
    let stdout_lazy = String::from_utf8_lossy(&out_lazy.stdout);
    let stderr_lazy = String::from_utf8_lossy(&out_lazy.stderr);
    assert!(
        out_lazy.status.success(),
        "lazy boot test failed:\nSTDOUT:\n{stdout_lazy}\nSTDERR:\n{stderr_lazy}"
    );
    assert!(
        stdout_lazy.contains("2 passed, 1 skipped"),
        "stdout:\n{stdout_lazy}"
    );

    // 2. Persistent capture & log handles: isolation across consecutive tests, level restore, closed stdout recovery.
    let persist_file = tmp.path().join("test_persistent_handles.py");
    fs::write(
        &persist_file,
        r#"import logging
import sys

def test_first_writes_and_mutates_level(capsys, caplog):
    print("from-first-stdout")
    print("from-first-stderr", file=sys.stderr)
    caplog.set_level(logging.DEBUG, logger="kyto.persist")
    logging.getLogger("kyto.persist").debug("first-debug-log")
    out = capsys.readouterr()
    assert out.out == "from-first-stdout\n"
    assert out.err == "from-first-stderr\n"
    assert "first-debug-log" in caplog.text
    # Even if a test leaves unconsumed output or closes stdout, the next test starts clean.
    print("unconsumed-first")
    sys.stdout.close()

def test_second_sees_clean_handles(capsys, caplog):
    assert capsys.readouterr() == ("", "")
    assert caplog.records == []
    assert logging.getLogger("kyto.persist").level == logging.NOTSET
    print("second-clean")
    assert capsys.readouterr().out == "second-clean\n"
"#,
    )
    .unwrap();
    let out_persist = Command::new(kyto_bin())
        .args(["--color=no", "--no-cache"])
        .arg(&persist_file)
        .output()
        .unwrap();
    let stdout_persist = String::from_utf8_lossy(&out_persist.stdout);
    assert!(
        out_persist.status.success(),
        "persistent handle test failed:\nSTDOUT:\n{stdout_persist}"
    );
    assert!(
        stdout_persist.contains("2 passed"),
        "stdout:\n{stdout_persist}"
    );

    // 3. Zero-hook fast path & batched passing IPC results: 80 passing tests + failure + warning + xfail + skip.
    let batch_file = tmp.path().join("test_batched_fast_path.py");
    let mut body = String::from("import pytest\nimport warnings\n\n");
    for i in 0..80 {
        body.push_str(&format!(
            "def test_pass_{i:02}():\n    assert {i} + 1 == {}\n\n",
            i + 1
        ));
    }
    body.push_str(
        r#"def test_emits_warning():
    warnings.warn("batched-warning-msg", UserWarning)
    assert True

@pytest.mark.skip(reason="fast-path skip")
def test_skipped():
    assert False

@pytest.mark.xfail(reason="expected boom")
def test_xfail():
    assert False

@pytest.mark.xfail(reason="unexpected ok")
def test_xpass():
    assert True

@pytest.mark.xfail(strict=True, reason="strict xpass")
def test_xpass_strict():
    assert True

def test_real_failure():
    assert 2 * 3 == 7
"#,
    );
    fs::write(&batch_file, &body).unwrap();
    let out_batch = Command::new(kyto_bin())
        .args(["--color=no", "--no-cache"])
        .arg(&batch_file)
        .output()
        .unwrap();
    let stdout_batch = String::from_utf8_lossy(&out_batch.stdout);
    assert_eq!(out_batch.status.code(), Some(1), "stdout:\n{stdout_batch}");
    assert!(
        stdout_batch.contains("81 passed"),
        "stdout:\n{stdout_batch}"
    );
    assert!(stdout_batch.contains("2 failed"), "stdout:\n{stdout_batch}");
    assert!(
        stdout_batch.contains("1 skipped"),
        "stdout:\n{stdout_batch}"
    );
    assert!(
        stdout_batch.contains("1 xfailed"),
        "stdout:\n{stdout_batch}"
    );
    assert!(
        stdout_batch.contains("1 xpassed"),
        "stdout:\n{stdout_batch}"
    );
    assert!(
        stdout_batch.contains("batched-warning-msg"),
        "stdout:\n{stdout_batch}"
    );
    assert!(
        stdout_batch.contains("XPASS(strict)"),
        "stdout:\n{stdout_batch}"
    );

    // 4. Adaptive `-n auto` capping on small suites vs explicit `-n 3`.
    let small_dir = tmp.path().join("small_auto");
    fs::create_dir_all(&small_dir).unwrap();
    fs::write(
        small_dir.join("test_a.py"),
        "import os\ndef test_1(): assert os.environ.get('PYTEST_XDIST_WORKER_COUNT') == '1'\n",
    )
    .unwrap();
    fs::write(
        small_dir.join("test_b.py"),
        "import os\ndef test_2(): assert os.environ.get('PYTEST_XDIST_WORKER_COUNT') == '1'\n",
    )
    .unwrap();
    let out_auto = Command::new(kyto_bin())
        .args(["-n", "auto", "--color=no", "--no-cache"])
        .arg(&small_dir)
        .output()
        .unwrap();
    let stdout_auto = String::from_utf8_lossy(&out_auto.stdout);
    assert!(
        out_auto.status.success(),
        "adaptive -n auto small suite failed:\n{stdout_auto}"
    );
    assert!(
        stdout_auto.contains("workers: 1 (load)"),
        "expected -n auto to cap 2-test suite to 1 worker:\n{stdout_auto}"
    );
    assert!(stdout_auto.contains("2 passed"), "stdout:\n{stdout_auto}");

    // 5. Worker crash (`os._exit(1)`) in batched mode (no `--timeout`, no `-v`) isolates exact crashing test
    //    and preserves passing tests both before and after the crash.
    let crash_file = tmp.path().join("test_crash_batched.py");
    fs::write(
        &crash_file,
        r#"import os

def test_before_crash_1():
    assert True

def test_before_crash_2():
    assert True

def test_hard_crash():
    os._exit(1)

def test_after_crash():
    assert True
"#,
    )
    .unwrap();
    let out_crash = Command::new(kyto_bin())
        .args(["--color=no", "--no-cache"])
        .arg(&crash_file)
        .output()
        .unwrap();
    let stdout_crash = String::from_utf8_lossy(&out_crash.stdout);
    assert_eq!(out_crash.status.code(), Some(1), "stdout:\n{stdout_crash}");
    assert!(stdout_crash.contains("3 passed"), "stdout:\n{stdout_crash}");
    assert!(stdout_crash.contains("1 error"), "stdout:\n{stdout_crash}");
    assert!(
        stdout_crash.contains("test_crash_batched.py::test_hard_crash"),
        "expected exact crashing nodeid attribution:\n{stdout_crash}"
    );

    // 6. Caplog handler leak, filter/formatter reset, `@functools.wraps` location, and dynamic-scope autouse order.
    let edge_file = tmp.path().join("test_hot_loop_edges.py");
    fs::write(
        &edge_file,
        r#"import functools
import logging
import pytest

ORDER = []

def _dyn_scope(fixture_name, config):
    return "module"

@pytest.fixture(scope=_dyn_scope, autouse=True)
def dyn_mod_auto():
    ORDER.append("dyn_mod")

@pytest.fixture(scope="function", autouse=True)
def fn_auto():
    ORDER.append("fn")

def _my_decorator(fn):
    @functools.wraps(fn)
    def wrapper(*args, **kwargs):
        return fn(*args, **kwargs)
    return wrapper

def test_caplog_mutates_handler(caplog):
    # Exactly one _CapLogHandler must be attached (no re-entrant orphan leak).
    caplog_handlers = [h for h in logging.getLogger().handlers if type(h).__name__ == "_CapLogHandler"]
    assert len(caplog_handlers) == 1
    caplog.handler.addFilter(lambda rec: False)
    caplog.handler.setFormatter(logging.Formatter("CUSTOM:%(message)s"))
    logging.getLogger("edge").warning("filtered-out")
    assert caplog.records == []

def test_caplog_filters_and_formatter_reset(caplog):
    assert caplog.handler.filters == []
    logging.getLogger("edge").warning("visible-again")
    assert "visible-again" in caplog.text
    assert not caplog.text.startswith("CUSTOM:")

@_my_decorator
def test_wrapped_location(request):
    # `node.location[1]` must point to `def test_wrapped_location`, not `def wrapper`.
    _, lineno, _ = request.node.location
    assert lineno is not None and lineno > 35
    assert ORDER[:2] == ["dyn_mod", "fn"]
"#,
    )
    .unwrap();
    let out_edge = Command::new(kyto_bin())
        .args(["--color=no", "--no-cache"])
        .arg(&edge_file)
        .output()
        .unwrap();
    let stdout_edge = String::from_utf8_lossy(&out_edge.stdout);
    assert!(
        out_edge.status.success(),
        "hot-loop edge cases failed:\nSTDOUT:\n{stdout_edge}"
    );
    assert!(stdout_edge.contains("3 passed"), "stdout:\n{stdout_edge}");
}
