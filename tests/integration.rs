use std::fs;
use std::path::PathBuf;
use std::process::Command;
use tempfile::TempDir;

fn amerim_bin() -> PathBuf {
    PathBuf::from(env!("CARGO_BIN_EXE_amerim"))
}

fn fixture_suite_dir() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/suite")
}

#[test]
fn runs_full_fixture_suite_with_default_python() {
    let out = Command::new(amerim_bin())
        .args(["-v", "--no-cache"])
        .arg(fixture_suite_dir())
        .output()
        .expect("failed to execute amerim");

    let stdout = String::from_utf8_lossy(&out.stdout);
    let stderr = String::from_utf8_lossy(&out.stderr);
    assert!(
        out.status.success(),
        "amerim failed (code={:?}):\nSTDOUT:\n{}\nSTDERR:\n{}",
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
    let out = Command::new(amerim_bin())
        .args(["-n", "4", "--no-cache"])
        .arg(fixture_suite_dir())
        .output()
        .expect("failed to execute amerim");

    let stdout = String::from_utf8_lossy(&out.stdout);
    assert!(out.status.success(), "parallel run failed:\n{stdout}");
    assert!(stdout.contains("39 passed"), "stdout:\n{stdout}");
    assert!(stdout.contains("5 skipped"), "stdout:\n{stdout}");
}

#[test]
fn filters_by_keyword_and_marker_expressions() {
    // -m "slow or db"
    let out_m = Command::new(amerim_bin())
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
    let out_k = Command::new(amerim_bin())
        .args(["-k", "cancel_out or alpha", "-v", "--no-cache"])
        .arg(fixture_suite_dir())
        .output()
        .unwrap();
    let stdout_k = String::from_utf8_lossy(&out_k.stdout);
    assert!(out_k.status.success(), "stdout:\n{stdout_k}");
    assert!(stdout_k.contains("2 passed"), "stdout:\n{stdout_k}");
    assert!(stdout_k.contains("test_add[cancel_out]"), "stdout:\n{stdout_k}");
    assert!(
        stdout_k.contains("test_parametrized_fixture[alpha]"),
        "stdout:\n{stdout_k}"
    );
}

#[test]
fn rich_assertion_failure_diffs_and_exact_line_numbers() {
    let tmp = TempDir::new().unwrap();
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

    let out = Command::new(amerim_bin())
        .args(["--color=no", "--no-cache"])
        .arg(&test_file)
        .output()
        .unwrap();

    assert_eq!(out.status.code(), Some(1));
    let stdout = String::from_utf8_lossy(&out.stdout);
    assert!(stdout.contains("4 failed"), "stdout:\n{stdout}");
    assert!(stdout.contains("Differing items:"), "stdout:\n{stdout}");
    assert!(stdout.contains("Left contains more items:"), "stdout:\n{stdout}");
    assert!(stdout.contains("At index 1 diff: 2 != 4"), "stdout:\n{stdout}");
    // Exact line number preservation AFTER a multiline assert!
    assert!(
        stdout.contains("test_diffs.py:24: in test_after_multiline_line_number"),
        "line number shifted after multiline assert!\n{stdout}"
    );
    // Original source line shown in traceback (not rewritten internal helper)!
    assert!(stdout.contains("assert val == 99"), "stdout:\n{stdout}");
    assert!(!stdout.contains("__amerim_rt__"), "internal runtime leaked into traceback!\n{stdout}");
}

#[test]
fn timeout_kills_hung_worker_and_continues_remaining_tests() {
    let tmp = TempDir::new().unwrap();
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

    let out = Command::new(amerim_bin())
        .args(["--timeout", "0.4", "-v", "--color=no", "--no-cache"])
        .arg(&test_file)
        .output()
        .unwrap();

    assert_eq!(out.status.code(), Some(1));
    let stdout = String::from_utf8_lossy(&out.stdout);
    assert!(stdout.contains("test_fast_before PASSED"), "stdout:\n{stdout}");
    assert!(stdout.contains("test_hangs FAILED"), "stdout:\n{stdout}");
    assert!(stdout.contains("TimeoutError"), "stdout:\n{stdout}");
    assert!(stdout.contains("test_fast_after PASSED"), "stdout:\n{stdout}");
    assert!(stdout.contains("1 failed, 2 passed"), "stdout:\n{stdout}");
}

#[test]
fn reruns_recovers_flaky_test() {
    let tmp = TempDir::new().unwrap();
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

    let out = Command::new(amerim_bin())
        .args(["--reruns", "2", "-v", "--color=no", "--no-cache"])
        .arg(&test_file)
        .output()
        .unwrap();

    let stdout = String::from_utf8_lossy(&out.stdout);
    assert!(out.status.success(), "flaky test should pass with --reruns 2:\n{stdout}");
    assert!(stdout.contains("1 passed"), "stdout:\n{stdout}");
    assert!(stdout.contains("2 reruns"), "stdout:\n{stdout}");
}

#[test]
fn exitfirst_and_lastfailed_and_junitxml_and_exit_codes() {
    let tmp = TempDir::new().unwrap();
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
    let out_x = Command::new(amerim_bin())
        .args(["-x", "--color=no"])
        .arg(&test_file)
        .output()
        .unwrap();
    assert_eq!(out_x.status.code(), Some(1));
    let stdout_x = String::from_utf8_lossy(&out_x.stdout);
    assert!(stdout_x.contains("1 failed, 1 passed"), "stdout:\n{stdout_x}");

    // 2. Full run with --junitxml populates lastfailed cache
    let out_full = Command::new(amerim_bin())
        .args(["--color=no", "--junitxml"])
        .arg(&xml_file)
        .arg(&test_file)
        .output()
        .unwrap();
    assert_eq!(out_full.status.code(), Some(1));
    let xml = fs::read_to_string(&xml_file).unwrap();
    assert!(xml.contains("<testsuite name=\"amerim\" tests=\"3\""));
    assert!(xml.contains("failures=\"2\""));
    assert!(xml.contains("test_bad_1"));

    // 3. --lf reruns ONLY the 2 failed tests!
    let out_lf = Command::new(amerim_bin())
        .args(["--lf", "-v", "--color=no"])
        .arg(&test_file)
        .output()
        .unwrap();
    assert_eq!(out_lf.status.code(), Some(1));
    let stdout_lf = String::from_utf8_lossy(&out_lf.stdout);
    assert!(stdout_lf.contains("2 failed"), "stdout:\n{stdout_lf}");
    assert!(!stdout_lf.contains("test_ok_1"), "stdout:\n{stdout_lf}");

    // 4. Exit code 5 when 0 tests collected
    let out_empty = Command::new(amerim_bin())
        .args(["-k", "does_not_match_anything", "--no-cache"])
        .arg(&test_file)
        .output()
        .unwrap();
    assert_eq!(out_empty.status.code(), Some(5));

    // 5. Exit code 4 on invalid -k expression
    let out_bad_expr = Command::new(amerim_bin())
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

    let am_out = Command::new(amerim_bin())
        .args(["--collect-only", "-q", "--no-cache"])
        .arg(&suite)
        .output()
        .unwrap();
    let mut amerim_ids: Vec<String> = String::from_utf8_lossy(&am_out.stdout)
        .lines()
        .filter(|l| l.contains("::"))
        .map(|l| l.trim().to_string())
        .collect();
    amerim_ids.sort();

    assert_eq!(
        amerim_ids, pytest_ids,
        "collected nodeids diverged from pytest!"
    );
}

#[test]
fn runs_full_suite_over_authenticated_tcp_ipc() {
    let out = Command::new(amerim_bin())
        .env("AMERIM_IPC", "tcp")
        .args(["-n", "4", "-v", "--no-cache"])
        .arg(fixture_suite_dir())
        .output()
        .expect("failed to execute amerim over TCP IPC");

    let stdout = String::from_utf8_lossy(&out.stdout);
    let stderr = String::from_utf8_lossy(&out.stderr);
    assert!(
        out.status.success(),
        "amerim over TCP IPC failed (code={:?}):\nSTDOUT:\n{}\nSTDERR:\n{}",
        out.status.code(),
        stdout,
        stderr
    );
    assert!(stdout.contains("39 passed"), "stdout:\n{stdout}");
    assert!(stdout.contains("5 skipped"), "stdout:\n{stdout}");
    assert!(stdout.contains("4 xfailed"), "stdout:\n{stdout}");
    assert!(stdout.contains("1 xpassed"), "stdout:\n{stdout}");
}

#[cfg(unix)]
#[test]
fn sigint_stops_workers_cleanly_with_partial_summary_and_exit_code_2() {
    use std::process::Stdio;
    use std::time::{Duration, Instant};

    let tmp = TempDir::new().unwrap();
    let worker_pid_file = tmp.path().join("worker.pid");
    let test_file = tmp.path().join("test_interrupt.py");
    fs::write(
        &test_file,
        format!(
            r#"import os, time
from pathlib import Path

def test_fast_first():
    assert 1 + 1 == 2

def test_blocks_forever():
    Path({:?}).write_text(str(os.getpid()))
    time.sleep(30)

def test_never_reached():
    assert False
"#,
            worker_pid_file.to_string_lossy()
        ),
    )
    .unwrap();

    let child = Command::new(amerim_bin())
        .args(["-v", "--color=no", "--no-cache"])
        .arg(&test_file)
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .expect("failed to spawn amerim");

    let amerim_pid = child.id();

    // Wait until test_blocks_forever has written the worker PID (up to 5s).
    let wait_deadline = Instant::now() + Duration::from_secs(5);
    while !worker_pid_file.exists() {
        assert!(
            Instant::now() < wait_deadline,
            "timed out waiting for test_blocks_forever to start"
        );
        std::thread::sleep(Duration::from_millis(20));
    }
    let worker_pid: String = fs::read_to_string(&worker_pid_file)
        .unwrap()
        .trim()
        .to_string();

    // Send SIGINT directly to amerim (simulating Ctrl+C).
    let sig_start = Instant::now();
    let kill_status = Command::new("kill")
        .args(["-INT", &amerim_pid.to_string()])
        .status()
        .expect("failed to run kill -INT");
    assert!(kill_status.success());

    let output = child.wait_with_output().expect("failed to wait for amerim");
    let shutdown_elapsed = sig_start.elapsed();

    let stdout = String::from_utf8_lossy(&output.stdout);
    let stderr = String::from_utf8_lossy(&output.stderr);

    assert!(
        shutdown_elapsed < Duration::from_secs(3),
        "SIGINT shutdown took too long ({:?}):\nSTDOUT:\n{}\nSTDERR:\n{}",
        shutdown_elapsed,
        stdout,
        stderr
    );
    assert_eq!(
        output.status.code(),
        Some(2),
        "expected pytest interrupt exit code 2, got {:?}:\nSTDOUT:\n{}\nSTDERR:\n{}",
        output.status.code(),
        stdout,
        stderr
    );
    assert!(stdout.contains("test_fast_first PASSED"), "stdout:\n{stdout}");
    assert!(stdout.contains("KeyboardInterrupt"), "stdout:\n{stdout}");
    assert!(stdout.contains("(interrupted)"), "stdout:\n{stdout}");
    assert!(stdout.contains("1 passed"), "stdout:\n{stdout}");
    assert!(!stdout.contains("test_never_reached"), "stdout:\n{stdout}");
    assert!(!stdout.contains("WorkerCrashed"), "stdout:\n{stdout}");

    // Verify the child Python worker process is dead (no orphaned processes!).
    std::thread::sleep(Duration::from_millis(50));
    let alive = Command::new("kill")
        .args(["-0", &worker_pid])
        .stderr(Stdio::null())
        .status()
        .map(|s| s.success())
        .unwrap_or(false);
    assert!(
        !alive,
        "orphaned Python worker process (pid={worker_pid}) was left alive after SIGINT!"
    );
}

#[test]
fn conftest_hooks_full_lifecycle_and_exact_ordering() {
    let tmp = TempDir::new().unwrap();
    let log_file = tmp.path().join("lifecycle.txt");

    fs::write(
        tmp.path().join("conftest.py"),
        r#"import pytest

LOG = []

def pytest_addoption(parser):
    LOG.append("addoption")
    parser.addoption("--custom", action="store_true", default=False)

def pytest_configure(config):
    LOG.append(f"configure:{config.getoption('--custom')}")

def pytest_sessionstart(session):
    LOG.append("sessionstart")

def pytest_collection_modifyitems(session, config, items):
    LOG.append(f"modifyitems:{[i.name for i in items]}")

@pytest.fixture(scope="session")
def sfx():
    LOG.append("sfx_setup")
    yield "ready"
    LOG.append("sfx_teardown")

@pytest.hookimpl(hookwrapper=True)
def pytest_runtest_makereport(item, call):
    outcome = yield
    rep = outcome.get_result()
    LOG.append(f"makereport:{item.name}:{rep.when}:{rep.outcome}")

def pytest_sessionfinish(session, exitstatus):
    LOG.append(f"sessionfinish:{exitstatus}")

def pytest_unconfigure(config):
    LOG.append("unconfigure")
    (config.rootpath / "lifecycle.txt").write_text("\n".join(LOG))
"#,
    )
    .unwrap();

    fs::write(
        tmp.path().join("test_life.py"),
        r#"def test_one(sfx):
    assert sfx == "ready"
"#,
    )
    .unwrap();

    let out = Command::new(amerim_bin())
        .args(["--custom", "--no-cache", "--color=no"])
        .arg(tmp.path())
        .output()
        .unwrap();
    let stdout = String::from_utf8_lossy(&out.stdout);
    let stderr = String::from_utf8_lossy(&out.stderr);
    assert!(
        out.status.success(),
        "amerim failed:\nSTDOUT:\n{stdout}\nSTDERR:\n{stderr}"
    );

    let log = fs::read_to_string(&log_file).unwrap();
    let expected = [
        "addoption",
        "configure:True",
        "sessionstart",
        "modifyitems:['test_one']",
        "sfx_setup",
        "makereport:test_one:setup:passed",
        "makereport:test_one:call:passed",
        "sfx_teardown",
        "makereport:test_one:teardown:passed",
        "sessionfinish:0",
        "unconfigure",
    ]
    .join("\n");
    assert_eq!(log, expected, "hook lifecycle order diverged from pytest!");

    // Also verify failing run passes exitstatus=1 to pytest_sessionfinish.
    fs::write(
        tmp.path().join("test_life.py"),
        r#"def test_one(sfx):
    assert False
"#,
    )
    .unwrap();
    let out_fail = Command::new(amerim_bin())
        .args(["--no-cache", "--color=no"])
        .arg(tmp.path())
        .output()
        .unwrap();
    assert_eq!(out_fail.status.code(), Some(1));
    let log_fail = fs::read_to_string(&log_file).unwrap();
    assert!(log_fail.contains("configure:False"), "log:\n{log_fail}");
    assert!(
        log_fail.contains("makereport:test_one:call:failed"),
        "log:\n{log_fail}"
    );
    assert!(log_fail.contains("sessionfinish:1"), "log:\n{log_fail}");
    assert!(log_fail.ends_with("unconfigure"), "log:\n{log_fail}");
}

#[test]
fn conftest_addoption_custom_flags_groups_ini_and_usage_errors() {
    let tmp = TempDir::new().unwrap();
    let existing_data_dir = tmp.path().join("data_dir");
    fs::create_dir_all(&existing_data_dir).unwrap();

    fs::write(
        tmp.path().join("pyproject.toml"),
        r#"[tool.pytest.ini_options]
custom_endpoint = "https://api.example.test"
custom_ports = ["8080", "8443"]
addopts = "--from-addopts"
"#,
    )
    .unwrap();

    fs::write(
        tmp.path().join("conftest.py"),
        r#"def pytest_addoption(parser):
    parser.addoption("--runslow", action="store_true", default=False)
    parser.addoption("--from-addopts", action="store_true", default=False)
    grp = parser.getgroup("myplugin", "Custom options")
    grp.addoption("--env", action="store", default="dev")
    grp.addoption("--data-dir", action="store", default="")
    parser.addini("custom_endpoint", "API endpoint", default="http://localhost")
    parser.addini("custom_ports", "Ports", type="linelist", default=[])
    parser.addini("custom_missing_bool", "Missing flag", type="bool", default=True)
"#,
    )
    .unwrap();

    fs::write(
        tmp.path().join("test_opts.py"),
        r#"def test_custom_options(request, pytestconfig):
    assert request.config.getoption("--runslow") is True
    assert request.config.option.runslow is True
    assert pytestconfig.getoption("--env") == "staging"
    assert pytestconfig.getoption("env") == "staging"
    assert pytestconfig.getoption("--from-addopts") is True
    assert pytestconfig.getoption("--data-dir").endswith("data_dir")
    assert pytestconfig.getini("custom_endpoint") == "https://api.example.test"
    assert pytestconfig.getini("custom_ports") == ["8080", "8443"]
    assert pytestconfig.getini("custom_missing_bool") is True
"#,
    )
    .unwrap();

    // Pass both bool flag, value flag, and an existing directory as value of --data-dir!
    let out = Command::new(amerim_bin())
        .args([
            "--runslow",
            "--env",
            "staging",
            "--data-dir",
            existing_data_dir.to_str().unwrap(),
            "--no-cache",
            "--color=no",
        ])
        .arg(tmp.path())
        .output()
        .unwrap();
    let stdout = String::from_utf8_lossy(&out.stdout);
    let stderr = String::from_utf8_lossy(&out.stderr);
    assert!(
        out.status.success(),
        "custom options run failed:\nSTDOUT:\n{stdout}\nSTDERR:\n{stderr}"
    );
    assert!(stdout.contains("1 passed"), "stdout:\n{stdout}");

    // Unknown flag NOT registered in pytest_addoption must return exit code 4 (USAGE_ERROR)
    let out_bad = Command::new(amerim_bin())
        .args(["--totally-unknown-flag", "--no-cache"])
        .arg(tmp.path())
        .output()
        .unwrap();
    assert_eq!(
        out_bad.status.code(),
        Some(4),
        "expected exit code 4 for unknown flag, got {:?}\nSTDERR:\n{}",
        out_bad.status.code(),
        String::from_utf8_lossy(&out_bad.stderr)
    );

    // Also verify unknown flag when NO conftest exists returns exit code 4 without spawning Python
    let tmp_nocf = TempDir::new().unwrap();
    fs::write(tmp_nocf.path().join("test_plain.py"), "def test_a(): assert True\n").unwrap();
    let out_bad2 = Command::new(amerim_bin())
        .args(["--bogus-flag", "--no-cache"])
        .arg(tmp_nocf.path())
        .output()
        .unwrap();
    assert_eq!(out_bad2.status.code(), Some(4));
}

#[test]
fn conftest_collection_modifyitems_reorders_deselects_and_adds_dynamic_markers() {
    let tmp = TempDir::new().unwrap();
    fs::write(
        tmp.path().join("conftest.py"),
        r#"import pytest

def pytest_addoption(parser):
    parser.addoption("--runslow", action="store_true", default=False)

def pytest_collection_modifyitems(session, config, items):
    # 1. Reverse order across modules!
    items.reverse()
    # 2. Deselect any test named "drop_me"
    kept = []
    deselected = []
    for item in items:
        if "drop_me" in item.name:
            deselected.append(item)
            continue
        # 3. Dynamically tag tests with "special" for `-m special`!
        if "alpha" in item.name:
            item.add_marker(pytest.mark.special)
        # 4. Conditionally skip slow tests unless --runslow
        if "slow" in item.keywords and not config.getoption("--runslow"):
            item.add_marker(pytest.mark.skip(reason="need --runslow"))
        kept.append(item)
    if deselected:
        config.hook.pytest_deselected(items=deselected)
    items[:] = kept
"#,
    )
    .unwrap();

    fs::write(
        tmp.path().join("test_a.py"),
        r#"import pytest

def test_alpha():
    assert True

def test_drop_me():
    assert False
"#,
    )
    .unwrap();

    fs::write(
        tmp.path().join("test_b.py"),
        r#"import pytest

@pytest.mark.slow
def test_beta_slow():
    assert True
"#,
    )
    .unwrap();

    // 1. --collect-only reflects reversed cross-module order and deselection
    let out_co = Command::new(amerim_bin())
        .args(["--collect-only", "-q", "--no-cache"])
        .arg(tmp.path())
        .output()
        .unwrap();
    assert!(out_co.status.success());
    let co_lines: Vec<String> = String::from_utf8_lossy(&out_co.stdout)
        .lines()
        .filter(|l| l.contains("::"))
        .map(|l| l.trim().to_string())
        .collect();
    assert_eq!(
        co_lines,
        vec!["test_b.py::test_beta_slow", "test_a.py::test_alpha"]
    );

    // 2. Run without --runslow: test_beta_slow skipped, test_alpha passed, test_drop_me deselected
    let out_run = Command::new(amerim_bin())
        .args(["-v", "--color=no", "--no-cache"])
        .arg(tmp.path())
        .output()
        .unwrap();
    let stdout = String::from_utf8_lossy(&out_run.stdout);
    assert!(out_run.status.success(), "stdout:\n{stdout}");
    assert!(stdout.contains("1 passed, 1 skipped, 1 deselected"), "stdout:\n{stdout}");
    let pos_b = stdout.find("test_beta_slow SKIPPED").expect("beta skipped");
    let pos_a = stdout.find("test_alpha PASSED").expect("alpha passed");
    assert!(pos_b < pos_a, "expected reversed execution order!\n{stdout}");

    // 3. Run with `-m special`: dynamically added marker selects ONLY test_alpha!
    let out_m = Command::new(amerim_bin())
        .args(["-m", "special", "-v", "--color=no", "--no-cache"])
        .arg(tmp.path())
        .output()
        .unwrap();
    let stdout_m = String::from_utf8_lossy(&out_m.stdout);
    assert!(out_m.status.success(), "stdout:\n{stdout_m}");
    assert!(stdout_m.contains("1 passed"), "stdout:\n{stdout_m}");
    assert!(stdout_m.contains("test_alpha PASSED"), "stdout:\n{stdout_m}");
    assert!(!stdout_m.contains("test_beta_slow"), "stdout:\n{stdout_m}");
}

#[test]
fn conftest_makereport_hookwrapper_and_new_wrapper_expose_rep_in_teardown() {
    let tmp = TempDir::new().unwrap();
    let results_file = tmp.path().join("teardown_seen.txt");

    fs::write(
        tmp.path().join("conftest.py"),
        r#"import pytest

@pytest.hookimpl(tryfirst=True, hookwrapper=True)
def pytest_runtest_makereport(item, call):
    outcome = yield
    rep = outcome.get_result()
    setattr(item, f"rep_{rep.when}", rep)

@pytest.fixture(autouse=True)
def record_call_outcome(request):
    yield
    rep = getattr(request.node, "rep_call", None)
    status = "failed" if (rep and rep.failed) else "passed"
    p = request.config.rootpath / "teardown_seen.txt"
    prev = p.read_text() if p.exists() else ""
    p.write_text(prev + f"{request.node.name}:{status}\n")
"#,
    )
    .unwrap();

    fs::write(
        tmp.path().join("test_reports.py"),
        r#"def test_will_pass():
    assert 1 + 1 == 2

def test_will_fail():
    assert 1 + 1 == 3
"#,
    )
    .unwrap();

    let out = Command::new(amerim_bin())
        .args(["--color=no", "--no-cache"])
        .arg(tmp.path())
        .output()
        .unwrap();
    assert_eq!(out.status.code(), Some(1));
    let seen = fs::read_to_string(&results_file).unwrap();
    assert_eq!(seen, "test_will_pass:passed\ntest_will_fail:failed\n");

    // Also test modern pytest 8+ `@pytest.hookimpl(wrapper=True)` mutating report outcome!
    let tmp2 = TempDir::new().unwrap();
    fs::write(
        tmp2.path().join("conftest.py"),
        r#"import pytest

@pytest.hookimpl(wrapper=True)
def pytest_runtest_makereport(item, call):
    rep = yield
    if rep.when == "call" and rep.failed and "forgive" in item.name:
        rep.outcome = "skipped"
        rep._reason = "forgiven by wrapper"
    return rep
"#,
    )
    .unwrap();
    fs::write(
        tmp2.path().join("test_wrap.py"),
        r#"def test_forgive_me():
    assert False
"#,
    )
    .unwrap();

    let out2 = Command::new(amerim_bin())
        .args(["-v", "--color=no", "--no-cache"])
        .arg(tmp2.path())
        .output()
        .unwrap();
    let stdout2 = String::from_utf8_lossy(&out2.stdout);
    assert!(out2.status.success(), "stdout:\n{stdout2}");
    assert!(stdout2.contains("1 skipped"), "stdout:\n{stdout2}");
}

#[test]
fn coverage_reports_and_parallel_shard_merging_and_fail_under() {
    let tmp = TempDir::new().unwrap();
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

    let out = Command::new(amerim_bin())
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
    assert_eq!(json_val["files"]["mypkg/calc.py"]["missing_lines"], serde_json::json!([28]));
    assert!(json_val["totals"]["percent_covered"].as_f64().unwrap() > 90.0);

    let lcov = fs::read_to_string(&lcov_path).unwrap();
    assert!(lcov.contains("SF:mypkg/calc.py\n"));
    assert!(lcov.contains("DA:28,0\n"));
    assert!(lcov.contains("end_of_record\n"));

    assert!(html_dir.join("index.html").is_file());

    // Now verify `--cov-fail-under=100` fails with exit code 1!
    let out_fail = Command::new(amerim_bin())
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
fn builtin_mocker_fixture_pytest_mock_parity() {
    let tmp = TempDir::new().unwrap();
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
    assert g.greet("amerim") == "hello amerim"
    assert spy.call_count == 2
    assert spy.spy_return == "hello amerim"
    assert spy.spy_return_list == ["hello world", "hello amerim"]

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

    let out = Command::new(amerim_bin())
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
    let tmp = TempDir::new().unwrap();
    fs::write(
        tmp.path().join("pyproject.toml"),
        r#"[tool.pytest.ini_options]
env = [
    "AMERIM_TEST_MODE=ci",
    "D:AMERIM_EXISTING=should_not_override",
    "D:AMERIM_DEFAULT_ONLY=fallback_val",
    "R:AMERIM_RAW_LIT={AMERIM_TEST_MODE}",
    "AMERIM_INTERP=mode-{AMERIM_TEST_MODE}",
]

[tool.pytest_env]
AMERIM_TABLE_VAL = "from_table"
AMERIM_UNSET_ME = { unset = true }
AMERIM_NO_TRANSFORM = { value = "{AMERIM_TEST_MODE}", transform = false }
"#,
    )
    .unwrap();

    fs::write(
        tmp.path().join("test_env.py"),
        r#"import os

# Module-level read proves env is applied BEFORE test module import!
AT_IMPORT = os.environ.get("AMERIM_TEST_MODE")

def test_env_rules():
    assert AT_IMPORT == "ci"
    assert os.environ["AMERIM_EXISTING"] == "preset_outer"
    assert os.environ["AMERIM_DEFAULT_ONLY"] == "fallback_val"
    assert os.environ["AMERIM_RAW_LIT"] == "{AMERIM_TEST_MODE}"
    assert os.environ["AMERIM_INTERP"] == "mode-ci"
    assert os.environ["AMERIM_TABLE_VAL"] == "from_table"
    assert os.environ["AMERIM_NO_TRANSFORM"] == "{AMERIM_TEST_MODE}"
    assert "AMERIM_UNSET_ME" not in os.environ
"#,
    )
    .unwrap();

    let out = Command::new(amerim_bin())
        .env("AMERIM_EXISTING", "preset_outer")
        .env("AMERIM_UNSET_ME", "delete_me")
        .args(["--color=no", "--no-cache"])
        .arg(tmp.path())
        .output()
        .unwrap();
    let stdout = String::from_utf8_lossy(&out.stdout);
    assert!(out.status.success(), "stdout:\n{stdout}");
    assert!(stdout.contains("1 passed"), "stdout:\n{stdout}");

    // 2. pytest.ini `env =`
    let tmp_ini = TempDir::new().unwrap();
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
    let out_ini = Command::new(amerim_bin())
        .args(["--color=no", "--no-cache"])
        .arg(tmp_ini.path())
        .output()
        .unwrap();
    assert!(out_ini.status.success());
}

#[test]
fn builtin_pytest_randomly_reproducibility_last_and_reseeding() {
    let tmp = TempDir::new().unwrap();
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
    let out1 = Command::new(amerim_bin())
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
    let out_last = Command::new(amerim_bin())
        .args(["--randomly-seed=last", "-v", "--color=no"])
        .arg(tmp.path())
        .output()
        .unwrap();
    let s_last = String::from_utf8_lossy(&out_last.stdout);
    assert!(out_last.status.success(), "stdout:\n{s_last}");
    assert!(s_last.contains("Using --randomly-seed=424242"), "stdout:\n{s_last}");
    assert_eq!(extract_order(&s_last), order1);

    // Run 3 with `--collect-only --randomly-seed=424242`: MUST match execution order!
    let out_co = Command::new(amerim_bin())
        .args(["--collect-only", "-q", "--randomly-seed=424242", "--no-cache"])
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
    let out2 = Command::new(amerim_bin())
        .args(["--randomly-seed=999999", "-v", "--color=no", "--no-cache"])
        .arg(tmp.path())
        .output()
        .unwrap();
    assert!(out2.status.success());
    let order2 = extract_order(&String::from_utf8_lossy(&out2.stdout));
    assert_ne!(order1, order2, "different random seeds should produce different orders");

    // Run 5 with `--randomly-dont-reorganize`: keeps deterministic definition order!
    let out_noreorg = Command::new(amerim_bin())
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
    let tmp = TempDir::new().unwrap();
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

    let out = Command::new(amerim_bin())
        .args(["-v", "--color=no", "--no-cache"])
        .arg(tmp.path())
        .output()
        .unwrap();
    let stdout = String::from_utf8_lossy(&out.stdout);
    assert_eq!(out.status.code(), Some(1), "stdout:\n{stdout}");

    assert!(stdout.contains("SUBPASSED[ok] (i=0)"), "stdout:\n{stdout}");
    assert!(stdout.contains("SUBFAILED[even] (i=1)"), "stdout:\n{stdout}");
    assert!(stdout.contains("SUBFAILED[even] (i=3)"), "stdout:\n{stdout}");
    assert!(stdout.contains("SUBSKIPPED[skipped_case]"), "stdout:\n{stdout}");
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

    let tmp = TempDir::new().unwrap();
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

    let out = Command::new(amerim_bin())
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

