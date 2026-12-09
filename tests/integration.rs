use std::fs;
use std::path::PathBuf;
use std::process::Command;
use tempfile::TempDir;

fn kyto_bin() -> PathBuf {
    PathBuf::from(env!("CARGO_BIN_EXE_kyto"))
}

/// Test temp dir. Two Windows CI quirks:
/// - `%TEMP%` is an 8.3 short path (`C:\Users\RUNNER~1\...`) that pytest can't match
///   against its collected `Dir` nodes, so use the canonical long path.
/// - pytest lists the target's parent dir while collecting; a shared `%TEMP%` has entries
///   that parallel tests delete mid-scan (`FileNotFoundError`). So each dir gets its own
///   private parent.
struct TestDir {
    // Fields drop in order: the dir goes before its parent.
    dir: TempDir,
    _parent: TempDir,
}

impl TestDir {
    fn path(&self) -> &std::path::Path {
        self.dir.path()
    }
}

fn temp_dir() -> TestDir {
    let base = std::env::temp_dir();
    let base = fs::canonicalize(&base).unwrap_or(base);
    #[cfg(windows)]
    let base = match base.to_str().and_then(|s| s.strip_prefix(r"\\?\")) {
        Some(stripped) => PathBuf::from(stripped),
        None => base,
    };
    let parent = tempfile::Builder::new()
        .prefix("kyto-it-")
        .tempdir_in(base)
        .unwrap();
    let dir = TempDir::new_in(parent.path()).unwrap();
    TestDir {
        dir,
        _parent: parent,
    }
}

fn fixture_suite_dir() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/suite")
}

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
    assert!(stdout_k.contains("test_add[cancel_out]"), "stdout:\n{stdout_k}");
    assert!(
        stdout_k.contains("test_parametrized_fixture[alpha]"),
        "stdout:\n{stdout_k}"
    );
}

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
    assert!(stdout.contains("Left contains more items:"), "stdout:\n{stdout}");
    assert!(stdout.contains("At index 1 diff: 2 != 4"), "stdout:\n{stdout}");
    // Exact line number preservation AFTER a multiline assert!
    assert!(
        stdout.contains("test_diffs.py:24: in test_after_multiline_line_number"),
        "line number shifted after multiline assert!\n{stdout}"
    );
    // Original source line shown in traceback (not rewritten internal helper)!
    assert!(stdout.contains("assert val == 99"), "stdout:\n{stdout}");
    assert!(!stdout.contains("__kyto_rt__"), "internal runtime leaked into traceback!\n{stdout}");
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
    assert!(stdout.contains("test_fast_before PASSED"), "stdout:\n{stdout}");
    assert!(stdout.contains("test_hangs FAILED"), "stdout:\n{stdout}");
    assert!(stdout.contains("TimeoutError"), "stdout:\n{stdout}");
    assert!(stdout.contains("test_fast_after PASSED"), "stdout:\n{stdout}");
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
    assert!(out.status.success(), "flaky test should pass with --reruns 2:\n{stdout}");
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
    assert!(stdout_x.contains("1 failed, 1 passed"), "stdout:\n{stdout_x}");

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
fn runs_full_suite_over_authenticated_tcp_ipc() {
    let out = Command::new(kyto_bin())
        .env("KYTO_IPC", "tcp")
        .args(["-n", "4", "-v", "--no-cache"])
        .arg(fixture_suite_dir())
        .output()
        .expect("failed to execute kyto over TCP IPC");

    let stdout = String::from_utf8_lossy(&out.stdout);
    let stderr = String::from_utf8_lossy(&out.stderr);
    assert!(
        out.status.success(),
        "kyto over TCP IPC failed (code={:?}):\nSTDOUT:\n{}\nSTDERR:\n{}",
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

    let tmp = temp_dir();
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

    let child = Command::new(kyto_bin())
        .args(["-v", "--color=no", "--no-cache"])
        .arg(&test_file)
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .expect("failed to spawn kyto");

    let kyto_pid = child.id();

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

    // Send SIGINT directly to kyto (simulating Ctrl+C).
    let sig_start = Instant::now();
    let kill_status = Command::new("kill")
        .args(["-INT", &kyto_pid.to_string()])
        .status()
        .expect("failed to run kill -INT");
    assert!(kill_status.success());

    let output = child.wait_with_output().expect("failed to wait for kyto");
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
    let tmp = temp_dir();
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

    let out = Command::new(kyto_bin())
        .args(["--custom", "--no-cache", "--color=no"])
        .arg(tmp.path())
        .output()
        .unwrap();
    let stdout = String::from_utf8_lossy(&out.stdout);
    let stderr = String::from_utf8_lossy(&out.stderr);
    assert!(
        out.status.success(),
        "kyto failed:\nSTDOUT:\n{stdout}\nSTDERR:\n{stderr}"
    );

    let log = fs::read_to_string(&log_file)
        .unwrap()
        .replace("\r\n", "\n");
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
    let out_fail = Command::new(kyto_bin())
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
    let tmp = temp_dir();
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
    let out = Command::new(kyto_bin())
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
    let out_bad = Command::new(kyto_bin())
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
    let tmp_nocf = temp_dir();
    fs::write(tmp_nocf.path().join("test_plain.py"), "def test_a(): assert True\n").unwrap();
    let out_bad2 = Command::new(kyto_bin())
        .args(["--bogus-flag", "--no-cache"])
        .arg(tmp_nocf.path())
        .output()
        .unwrap();
    assert_eq!(out_bad2.status.code(), Some(4));
}

#[test]
fn conftest_collection_modifyitems_reorders_deselects_and_adds_dynamic_markers() {
    let tmp = temp_dir();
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
    let out_co = Command::new(kyto_bin())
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
    let out_run = Command::new(kyto_bin())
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
    let out_m = Command::new(kyto_bin())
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
    let tmp = temp_dir();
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

    let out = Command::new(kyto_bin())
        .args(["--color=no", "--no-cache"])
        .arg(tmp.path())
        .output()
        .unwrap();
    assert_eq!(out.status.code(), Some(1));
    let seen = fs::read_to_string(&results_file)
        .unwrap()
        .replace("\r\n", "\n");
    assert_eq!(seen, "test_will_pass:passed\ntest_will_fail:failed\n");

    // Also test modern pytest 8+ `@pytest.hookimpl(wrapper=True)` mutating report outcome!
    let tmp2 = temp_dir();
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

    let out2 = Command::new(kyto_bin())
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
    assert_eq!(json_val["files"]["mypkg/calc.py"]["missing_lines"], serde_json::json!([28]));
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
    assert!(s_last.contains("Using --randomly-seed=424242"), "stdout:\n{s_last}");
    assert_eq!(extract_order(&s_last), order1);

    // Run 3 with `--collect-only --randomly-seed=424242`: MUST match execution order!
    let out_co = Command::new(kyto_bin())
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
    let out2 = Command::new(kyto_bin())
        .args(["--randomly-seed=999999", "-v", "--color=no", "--no-cache"])
        .arg(tmp.path())
        .output()
        .unwrap();
    assert!(out2.status.success());
    let order2 = extract_order(&String::from_utf8_lossy(&out2.stdout));
    assert_ne!(order1, order2, "different random seeds should produce different orders");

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
fn fixture_shadowing_multilevel_conftest_module_class_builtin_and_parametrized() {
    let tmp = temp_dir();
    fs::write(
        tmp.path().join("pyproject.toml"),
        "[tool.pytest.ini_options]\n",
    )
    .unwrap();

    // Root conftest: session db, parametrized parent fixture, autouse parent fixture
    fs::write(
        tmp.path().join("conftest.py"),
        r#"import pytest

AUTO_LOG = []

@pytest.fixture(scope="session")
def db():
    return ["root_session"]

@pytest.fixture(params=[1, 2])
def num(request):
    return request.param

@pytest.fixture(autouse=True)
def track_auto():
    AUTO_LOG.append("root_auto")
"#,
    )
    .unwrap();

    let sub = tmp.path().join("sub");
    fs::create_dir_all(&sub).unwrap();
    // Child conftest wraps root `db`, wraps parametrized `num`, overrides autouse `track_auto`
    fs::write(
        sub.join("conftest.py"),
        r#"import pytest

@pytest.fixture(scope="module")
def db(db):
    return db + ["sub_module"]

@pytest.fixture
def num(num):
    return num * 10

@pytest.fixture
def track_auto(request):
    (request.config.rootpath / "auto.txt").open("a").write("sub_override\n")
"#,
    )
    .unwrap();

    fs::write(
        sub.join("test_shadow.py"),
        r#"import pytest

@pytest.fixture
def db(db):
    return db + ["mod_fn"]

@pytest.fixture
def tmp_path(tmp_path):
    (tmp_path / "seeded.txt").write_text("from_shadow")
    return tmp_path

@pytest.fixture
def via_getfixture(request):
    return request.getfixturevalue("db")

def test_multilevel_shadow(db):
    assert db == ["root_session", "sub_module", "mod_fn"]

def test_shadow_builtin_tmp_path(tmp_path):
    assert (tmp_path / "seeded.txt").read_text() == "from_shadow"

def test_shadow_parametrized_parent(num):
    assert num in (10, 20)

class TestClassShadow:
    @pytest.fixture
    def db(self, db):
        self.saw_from_fixture = True
        return db + ["cls_method"]

    @pytest.fixture
    def dynamic_shadow(self, request):
        return request.getfixturevalue("db")

    def test_cls_shadow_and_shared_self(self, db):
        assert db == ["root_session", "sub_module", "mod_fn", "cls_method"]
        assert self.saw_from_fixture is True

    def test_getfixturevalue_in_shadow(self, dynamic_shadow):
        assert dynamic_shadow == ["root_session", "sub_module", "mod_fn", "cls_method"]
"#,
    )
    .unwrap();

    let out = Command::new(kyto_bin())
        .args(["-v", "--color=no", "--no-cache"])
        .arg(&sub)
        .output()
        .unwrap();
    let stdout = String::from_utf8_lossy(&out.stdout);
    let stderr = String::from_utf8_lossy(&out.stderr);
    assert!(
        out.status.success(),
        "fixture shadowing failed:\nSTDOUT:\n{stdout}\nSTDERR:\n{stderr}"
    );
    assert!(stdout.contains("6 passed"), "stdout:\n{stdout}");
    assert!(
        stdout.contains("test_shadow_parametrized_parent[1] PASSED"),
        "stdout:\n{stdout}"
    );
    assert!(
        stdout.contains("test_shadow_parametrized_parent[2] PASSED"),
        "stdout:\n{stdout}"
    );
    // Autouse override in child conftest ran for every test
    let auto_log = fs::read_to_string(tmp.path().join("auto.txt")).unwrap();
    assert_eq!(auto_log.lines().count(), 6);
    assert!(auto_log.lines().all(|l| l == "sub_override"));

    // Verify true cycle (no parent!) and scope mismatch still raise clear setup errors
    let tmp_err = temp_dir();
    fs::write(
        tmp_err.path().join("conftest.py"),
        r#"import pytest
@pytest.fixture(scope="function")
def narrow():
    return 1
"#,
    )
    .unwrap();
    fs::write(
        tmp_err.path().join("test_err.py"),
        r#"import pytest

@pytest.fixture
def self_cycle(self_cycle):
    return self_cycle

@pytest.fixture(scope="session")
def narrow(narrow):
    return narrow + 1

def test_cycle(self_cycle):
    pass

def test_scope_mismatch(narrow):
    pass
"#,
    )
    .unwrap();
    let out_err = Command::new(kyto_bin())
        .args(["--color=no", "--no-cache"])
        .arg(tmp_err.path())
        .output()
        .unwrap();
    assert_eq!(out_err.status.code(), Some(1));
    let s_err = String::from_utf8_lossy(&out_err.stdout);
    assert!(s_err.contains("2 errors"), "stdout:\n{s_err}");
    assert!(s_err.contains("Recursive fixture dependency"), "stdout:\n{s_err}");
    assert!(s_err.contains("ScopeMismatch"), "stdout:\n{s_err}");
}

#[test]
fn scoped_parametrized_fixture_grouping_minimizes_setup_teardown_cycles() {
    let tmp = temp_dir();
    fs::write(
        tmp.path().join("pyproject.toml"),
        "[tool.pytest.ini_options]\n",
    )
    .unwrap();

    fs::write(
        tmp.path().join("conftest.py"),
        r#"import pytest

def _log(cfg, msg):
    with (cfg.rootpath / "events.log").open("a") as fh:
        fh.write(msg + "\n")

@pytest.fixture(scope="session", params=["sqlite", "postgres"])
def db(request):
    _log(request.config, f"setup:db:{request.param}")
    yield request.param
    _log(request.config, f"teardown:db:{request.param}")

@pytest.fixture(scope="session")
def client(request, db):
    _log(request.config, f"setup:client:{db}")
    yield f"client-{db}"
    _log(request.config, f"teardown:client:{db}")

@pytest.fixture(scope="module", params=["m1", "m2"])
def cache(request):
    _log(request.config, f"setup:cache:{request.param}")
    yield request.param
    _log(request.config, f"teardown:cache:{request.param}")
"#,
    )
    .unwrap();

    fs::write(
        tmp.path().join("test_a.py"),
        r#"def test_a1(request, client, cache):
    (request.config.rootpath / "events.log").open("a").write(f"run:a1:{client}:{cache}\n")

def test_a2(request, client, cache):
    (request.config.rootpath / "events.log").open("a").write(f"run:a2:{client}:{cache}\n")

def test_plain(request):
    (request.config.rootpath / "events.log").open("a").write("run:plain\n")
"#,
    )
    .unwrap();

    fs::write(
        tmp.path().join("test_b.py"),
        r#"def test_b1(request, db):
    (request.config.rootpath / "events.log").open("a").write(f"run:b1:{db}\n")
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
        "scoped grouping failed:\nSTDOUT:\n{stdout}\nSTDERR:\n{stderr}"
    );
    assert!(stdout.contains("11 passed"), "stdout:\n{stdout}");

    let events: Vec<String> = fs::read_to_string(tmp.path().join("events.log"))
        .unwrap()
        .lines()
        .map(|s| s.to_string())
        .collect();

    // Verify db=sqlite is set up ONCE and torn down ONCE, AFTER client-sqlite tears down,
    // and BEFORE db=postgres starts!
    assert_eq!(
        events.iter().filter(|e| *e == "setup:db:sqlite").count(),
        1,
        "events: {events:#?}"
    );
    assert_eq!(
        events.iter().filter(|e| *e == "setup:db:postgres").count(),
        1,
        "events: {events:#?}"
    );
    assert_eq!(
        events.iter().filter(|e| *e == "setup:client:sqlite").count(),
        1,
        "events: {events:#?}"
    );
    assert_eq!(
        events.iter().filter(|e| *e == "setup:client:postgres").count(),
        1,
        "events: {events:#?}"
    );
    let pos_td_client_sq = events
        .iter()
        .position(|e| e == "teardown:client:sqlite")
        .unwrap();
    let pos_td_db_sq = events
        .iter()
        .position(|e| e == "teardown:db:sqlite")
        .unwrap();
    let pos_setup_db_pg = events
        .iter()
        .position(|e| e == "setup:db:postgres")
        .unwrap();
    assert!(
        pos_td_client_sq < pos_td_db_sq,
        "dependent session fixture client must tear down BEFORE db!\n{events:#?}"
    );
    assert!(
        pos_td_db_sq < pos_setup_db_pg,
        "db:sqlite must tear down BEFORE db:postgres sets up!\n{events:#?}"
    );
    // Cross-module test_b1[sqlite] MUST have run while db=sqlite was active!
    let pos_b1_sq = events.iter().position(|e| e == "run:b1:sqlite").unwrap();
    let pos_setup_db_sq = events.iter().position(|e| e == "setup:db:sqlite").unwrap();
    assert!(
        pos_setup_db_sq < pos_b1_sq && pos_b1_sq < pos_td_db_sq,
        "cross-module test_b1[sqlite] should share db=sqlite!\n{events:#?}"
    );
    // Module cache=m1 under sqlite ran BOTH a1 and a2 before cache=m1 tore down!
    let pos_a1_sq_m1 = events
        .iter()
        .position(|e| e == "run:a1:client-sqlite:m1")
        .unwrap();
    let pos_a2_sq_m1 = events
        .iter()
        .position(|e| e == "run:a2:client-sqlite:m1")
        .unwrap();
    assert_eq!(
        pos_a2_sq_m1,
        pos_a1_sq_m1 + 1,
        "a1 and a2 with (sqlite, m1) should be contiguous!\n{events:#?}"
    );

    // Verify exact `--collect-only` order parity with installed pytest if available!
    if let Ok(pt) = Command::new("pytest")
        .args(["--collect-only", "-q"])
        .current_dir(tmp.path())
        .output()
    {
        if pt.status.success() {
            let pt_ids: Vec<String> = String::from_utf8_lossy(&pt.stdout)
                .lines()
                .filter(|l| l.contains("::"))
                .map(|l| l.trim().to_string())
                .collect();
            let ko = Command::new(kyto_bin())
                .args(["--collect-only", "-q", "--no-cache"])
                .arg(tmp.path())
                .output()
                .unwrap();
            let ky_ids: Vec<String> = String::from_utf8_lossy(&ko.stdout)
                .lines()
                .filter(|l| l.contains("::"))
                .map(|l| l.trim().to_string())
                .collect();
            assert_eq!(ky_ids, pt_ids, "grouped collection order diverged from pytest!");
        }
    }
}

#[test]
fn dynamic_fixture_scope_xunit_hooks_and_isolated_asyncio_testcase() {
    let tmp = temp_dir();
    fs::write(
        tmp.path().join("conftest.py"),
        r#"import pytest

def pytest_addoption(parser):
    parser.addoption("--shared-scope", action="store_true", default=False)

def choose_scope(fixture_name, config):
    assert fixture_name == "dyn_res"
    return "session" if config.getoption("--shared-scope") else "function"

COUNT = {"n": 0}

@pytest.fixture(scope=choose_scope)
def dyn_res():
    COUNT["n"] += 1
    return COUNT["n"]
"#,
    )
    .unwrap();

    fs::write(
        tmp.path().join("test_xunit_and_async.py"),
        r#"import asyncio
import contextlib
import contextvars
import unittest

EVENTS = []
CV = contextvars.ContextVar("cv", default="unset")

def setup_module(module):
    EVENTS.append(f"setup_module:{module.__name__.split('.')[-1]}")

def teardown_module():
    EVENTS.append("teardown_module")

def setup_function(fn):
    EVENTS.append(f"setup_function:{fn.__name__}")

def teardown_function():
    EVENTS.append("teardown_function")

def test_dyn_1(dyn_res):
    EVENTS.append(f"dyn1:{dyn_res}")

def test_dyn_2(dyn_res, pytestconfig):
    EVENTS.append(f"dyn2:{dyn_res}")
    if pytestconfig.getoption("--shared-scope"):
        assert dyn_res == 1
    else:
        assert dyn_res == 2

class TestXUnitClass:
    @classmethod
    def setup_class(cls):
        EVENTS.append("setup_class_cm")

    @classmethod
    def teardown_class(cls):
        EVENTS.append("teardown_class_cm")

    def setup_method(self, method):
        self.tag = method.__name__
        EVENTS.append(f"setup_method:{method.__name__}")

    def teardown_method(self):
        EVENTS.append(f"teardown_method:{self.tag}")

    def test_m1(self):
        EVENTS.append("run:m1")
        assert self.tag == "test_m1"

    def test_m2(self):
        EVENTS.append("run:m2")
        assert self.tag == "test_m2"

class TestPlainSetupClass:
    def setup_class(cls):
        cls.val = 99
        EVENTS.append("setup_class_plain")

    def teardown_class(cls):
        EVENTS.append("teardown_class_plain")

    def test_uses_cls_val(self):
        assert self.val == 99

class AsyncContext:
    def __init__(self, log):
        self.log = log
    async def __aenter__(self):
        await asyncio.sleep(0)
        self.log.append("aenter")
        return "ctx_val"
    async def __aexit__(self, *args):
        await asyncio.sleep(0)
        self.log.append("aexit")

class TestIsolatedAsync(unittest.IsolatedAsyncioTestCase):
    async_log = []

    @classmethod
    def setUpClass(cls):
        cls.async_log.append("ut_setup_class")
        cls.addClassCleanup(cls.async_log.append, "ut_class_cleanup")

    @classmethod
    def tearDownClass(cls):
        cls.async_log.append("ut_teardown_class")

    def setUp(self):
        self.async_log.append("sync_setup")
        CV.set("from_setup")

    async def asyncSetUp(self):
        await asyncio.sleep(0)
        self.async_log.append("async_setup")
        assert CV.get() == "from_setup"
        CV.set("from_async_setup")
        self.addAsyncCleanup(self._cleanup_async)

    async def _cleanup_async(self):
        await asyncio.sleep(0)
        self.async_log.append("async_cleanup")

    async def asyncTearDown(self):
        await asyncio.sleep(0)
        self.async_log.append("async_teardown")
        assert CV.get() == "from_test"

    def tearDown(self):
        self.async_log.append("sync_teardown")

    async def test_async_lifecycle(self):
        assert CV.get() == "from_async_setup"
        CV.set("from_test")
        val = await self.enterAsyncContext(AsyncContext(self.async_log))
        self.assertEqual(val, "ctx_val")
        for i in (1, 2):
            with self.subTest(i=i):
                self.assertGreater(i, 0)

    def test_verify_events(self):
        # Prior async test's full lifecycle completed in exact order!
        assert "sync_setup" in self.async_log
        assert "async_setup" in self.async_log
        assert "aenter" in self.async_log
        assert "async_teardown" in self.async_log
        assert "sync_teardown" in self.async_log
        assert "aexit" in self.async_log
        assert "async_cleanup" in self.async_log
        CV.set("from_test")

    def test_skip_inside_async(self):
        self.skipTest("skipped dynamically")

def test_check_xunit_ordering(request):
    assert EVENTS[0].startswith("setup_module:")
    assert "setup_function:test_dyn_1" in EVENTS
    assert "teardown_function" in EVENTS
    assert "setup_class_cm" in EVENTS
    assert "teardown_class_cm" in EVENTS
    assert "setup_class_plain" in EVENTS
    assert "teardown_class_plain" in EVENTS
    (request.config.rootpath / "xunit_done.txt").write_text("\n".join(EVENTS))
"#,
    )
    .unwrap();

    // Run 1: default dynamic scope -> "function" (dyn_res created twice)
    let out1 = Command::new(kyto_bin())
        .args(["-v", "--color=no", "--no-cache"])
        .arg(tmp.path())
        .output()
        .unwrap();
    let s1 = String::from_utf8_lossy(&out1.stdout);
    let e1 = String::from_utf8_lossy(&out1.stderr);
    assert!(
        out1.status.success(),
        "function dynamic scope + xunit + IsolatedAsyncioTestCase failed:\nSTDOUT:\n{s1}\nSTDERR:\n{e1}"
    );
    assert!(s1.contains("8 passed, 1 skipped"), "stdout:\n{s1}");
    assert!(s1.contains("2 subtests passed"), "stdout:\n{s1}");

    // Run 2: `--shared-scope` -> dynamic scope evaluates to "session" (dyn_res created once!)
    let out2 = Command::new(kyto_bin())
        .args(["--shared-scope", "-v", "--color=no", "--no-cache"])
        .arg(tmp.path())
        .output()
        .unwrap();
    let s2 = String::from_utf8_lossy(&out2.stdout);
    assert!(out2.status.success(), "session dynamic scope failed:\n{s2}");
    assert!(s2.contains("8 passed, 1 skipped"), "stdout:\n{s2}");

    // Verify setup_method error reports as setup ERROR (not call FAILED!)
    let tmp_sm = temp_dir();
    fs::write(
        tmp_sm.path().join("test_sm_err.py"),
        r#"class TestBoom:
    def setup_method(self):
        raise RuntimeError("boom in setup_method")
    def test_never_called(self):
        assert True
"#,
    )
    .unwrap();
    let out_sm = Command::new(kyto_bin())
        .args(["--color=no", "--no-cache"])
        .arg(tmp_sm.path())
        .output()
        .unwrap();
    assert_eq!(out_sm.status.code(), Some(1));
    let s_sm = String::from_utf8_lossy(&out_sm.stdout);
    assert!(s_sm.contains("1 error"), "setup_method failure should report ERROR:\n{s_sm}");
    assert!(s_sm.contains("boom in setup_method"), "stdout:\n{s_sm}");
}

#[test]
fn import_modes_importlib_prepend_append_src_layout_and_namespace_packages() {
    let tmp = temp_dir();
    fs::write(
        tmp.path().join("pyproject.toml"),
        r#"[tool.pytest.ini_options]
pythonpath = ["src"]
"#,
    )
    .unwrap();

    // PEP 420 namespace package under `src/myns/sub/calc.py` (NO __init__.py!)
    let ns_dir = tmp.path().join("src/myns/sub");
    fs::create_dir_all(&ns_dir).unwrap();
    fs::write(ns_dir.join("calc.py"), "def triple(x): return x * 3\n").unwrap();

    // Two test subdirs WITHOUT `__init__.py` containing identically named `test_dup.py` + `conftest.py`!
    let dir_a = tmp.path().join("tests/a");
    let dir_b = tmp.path().join("tests/b");
    fs::create_dir_all(&dir_a).unwrap();
    fs::create_dir_all(&dir_b).unwrap();

    fs::write(dir_a.join("helper_local.py"), "TAG = 'from_a'\n").unwrap();
    fs::write(
        dir_a.join("conftest.py"),
        "import pytest\n@pytest.fixture\ndef side(): return 'A'\n",
    )
    .unwrap();
    fs::write(
        dir_a.join("test_dup.py"),
        r#"import os, sys
from myns.sub.calc import triple
from . import helper_local

def test_in_a(side, request):
    assert side == "A"
    assert triple(4) == 12
    assert helper_local.TAG == "from_a"
    assert __name__ == "tests.a.test_dup"
    assert __package__ == "tests.a"
    # In importlib mode, rootdir & tests/a must NOT be injected into sys.path!
    root = os.path.realpath(str(request.config.rootpath))
    assert root not in [os.path.realpath(p) for p in sys.path if p]
"#,
    )
    .unwrap();

    fs::write(
        dir_b.join("conftest.py"),
        "import pytest\n@pytest.fixture\ndef side(): return 'B'\n",
    )
    .unwrap();
    fs::write(
        dir_b.join("test_dup.py"),
        r#"from myns.sub.calc import triple

def test_in_b(side):
    assert side == "B"
    assert triple(5) == 15
    assert __name__ == "tests.b.test_dup"
"#,
    )
    .unwrap();

    // 1. `--import-mode=importlib`: both duplicate-named test modules & namespace packages pass!
    let out_imp = Command::new(kyto_bin())
        .args(["--import-mode=importlib", "-v", "--color=no", "--no-cache"])
        .arg(tmp.path())
        .output()
        .unwrap();
    let s_imp = String::from_utf8_lossy(&out_imp.stdout);
    let e_imp = String::from_utf8_lossy(&out_imp.stderr);
    assert!(
        out_imp.status.success(),
        "--import-mode=importlib failed:\nSTDOUT:\n{s_imp}\nSTDERR:\n{e_imp}"
    );
    assert!(s_imp.contains("2 passed"), "stdout:\n{s_imp}");

    // 2. `--import-mode=prepend` (default) on duplicate non-package filenames reports import file mismatch!
    let tmp_dup = temp_dir();
    fs::create_dir_all(tmp_dup.path().join("a")).unwrap();
    fs::create_dir_all(tmp_dup.path().join("b")).unwrap();
    fs::write(tmp_dup.path().join("a/test_same.py"), "def test_1(): assert True\n").unwrap();
    fs::write(tmp_dup.path().join("b/test_same.py"), "def test_2(): assert True\n").unwrap();
    let out_prep = Command::new(kyto_bin())
        .args(["--import-mode=prepend", "--color=no", "--no-cache"])
        .arg(tmp_dup.path())
        .output()
        .unwrap();
    assert_eq!(out_prep.status.code(), Some(1));
    let s_prep = String::from_utf8_lossy(&out_prep.stdout);
    assert!(s_prep.contains("import file mismatch"), "stdout:\n{s_prep}");

    // 3. `--import-mode=append` vs `--import-mode=prepend` sys.path precedence test:
    // Put a shadowing `shadowmod.py` both in an external PYTHONPATH dir and in rootdir!
    let tmp_app = temp_dir();
    let ext_site = temp_dir();
    fs::write(ext_site.path().join("shadowmod.py"), "ORIGIN = 'installed'\n").unwrap();
    fs::write(tmp_app.path().join("shadowmod.py"), "ORIGIN = 'local'\n").unwrap();
    fs::write(
        tmp_app.path().join("test_order.py"),
        r#"import shadowmod
def test_origin_installed():
    assert shadowmod.ORIGIN == "installed"
"#,
    )
    .unwrap();

    // With `--import-mode=append`, PYTHONPATH (`installed`) beats local rootdir!
    let out_app = Command::new(kyto_bin())
        .env("PYTHONPATH", ext_site.path())
        .args(["--import-mode=append", "--color=no", "--no-cache"])
        .arg(tmp_app.path())
        .output()
        .unwrap();
    let s_app = String::from_utf8_lossy(&out_app.stdout);
    assert!(
        out_app.status.success(),
        "--import-mode=append should prefer PYTHONPATH over local dir:\n{s_app}"
    );

    // With `--import-mode=prepend`, local rootdir beats PYTHONPATH (`local` != `installed`)!
    let out_pr = Command::new(kyto_bin())
        .env("PYTHONPATH", ext_site.path())
        .args(["--import-mode=prepend", "--color=no", "--no-cache"])
        .arg(tmp_app.path())
        .output()
        .unwrap();
    assert_eq!(
        out_pr.status.code(),
        Some(1),
        "--import-mode=prepend should prepend local rootdir ahead of PYTHONPATH!"
    );
}

#[test]
fn warnings_control_config_cli_mark_and_summary() {
    let tmp = temp_dir();
    fs::write(
        tmp.path().join("pyproject.toml"),
        r#"[tool.pytest.ini_options]
filterwarnings = [
    "error",
    "ignore:allowed.*:UserWarning",
]
"#,
    )
    .unwrap();

    fs::write(
        tmp.path().join("test_warnings.py"),
        r#"import warnings
import pytest

def test_ignored_by_config():
    warnings.warn("allowed message", UserWarning)

def test_turned_into_error_by_config():
    warnings.warn("disallowed message", UserWarning)

@pytest.mark.filterwarnings("default::UserWarning")
def test_mark_overrides_error_and_records_warning():
    warnings.warn("recorded warning text", UserWarning)

def test_pytest_warns_still_catches_under_error():
    with pytest.warns(DeprecationWarning, match="old api"):
        warnings.warn("old api", DeprecationWarning)
"#,
    )
    .unwrap();

    // 1. Config filterwarnings: 1 failed (error), 3 passed, 1 warning in summary!
    let out1 = Command::new(kyto_bin())
        .args(["--color=no", "--no-cache"])
        .arg(tmp.path())
        .output()
        .unwrap();
    assert_eq!(out1.status.code(), Some(1));
    let s1 = String::from_utf8_lossy(&out1.stdout);
    assert!(s1.contains("1 failed, 3 passed, 1 warning"), "stdout:\n{s1}");
    assert!(s1.contains("warnings summary"), "stdout:\n{s1}");
    assert!(s1.contains("UserWarning: recorded warning text"), "stdout:\n{s1}");
    assert!(s1.contains("UserWarning: disallowed message"), "stdout:\n{s1}");

    // 2. CLI `-W default::UserWarning` overrides config `error` -> all 4 pass, warnings shown!
    let out2 = Command::new(kyto_bin())
        .args(["-W", "default::UserWarning", "--color=no", "--no-cache"])
        .arg(tmp.path())
        .output()
        .unwrap();
    let s2 = String::from_utf8_lossy(&out2.stdout);
    assert!(out2.status.success(), "CLI -W should override config error:\n{s2}");
    assert!(s2.contains("4 passed"), "stdout:\n{s2}");
    assert!(s2.contains("warnings summary"), "stdout:\n{s2}");

    // 3. `--disable-warnings` suppresses the warnings summary block!
    let out3 = Command::new(kyto_bin())
        .args([
            "-W",
            "default::UserWarning",
            "--disable-warnings",
            "--color=no",
            "--no-cache",
        ])
        .arg(tmp.path())
        .output()
        .unwrap();
    let s3 = String::from_utf8_lossy(&out3.stdout);
    assert!(out3.status.success(), "stdout:\n{s3}");
    assert!(!s3.contains("warnings summary"), "stdout:\n{s3}");

    // 4. Invalid `-W` filter specification returns exit code 4 (USAGE_ERROR)!
    let out4 = Command::new(kyto_bin())
        .args(["-W", "not_a_real_action", "--color=no", "--no-cache"])
        .arg(tmp.path())
        .output()
        .unwrap();
    assert_eq!(out4.status.code(), Some(4));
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
    assert!(stdout.contains("my_helpers.py:2: in check_payload"), "stdout:\n{stdout}");
    assert!(stdout.contains("Differing items:"), "stdout:\n{stdout}");
    assert!(stdout.contains("'b': 2 != 99"), "stdout:\n{stdout}");
    // Helper submodule `helper_pkg/checks.py` got nested `len([1, 2, 3])` capture!
    let stdout_norm = stdout.replace('\\', "/");
    assert!(
        stdout_norm.contains("helper_pkg/checks.py:2: in check_len"),
        "stdout:\n{stdout}"
    );
    assert!(stdout.contains("where 3 = len([1, 2, 3])"), "stdout:\n{stdout}");
    // Custom `pytest_assertrepr_compare` hook output!
    assert!(stdout.contains("assert Comparing Box instances:"), "stdout:\n{stdout}");
    assert!(stdout.contains("box vals: 10 != 20"), "stdout:\n{stdout}");
}

#[test]
fn interactive_pdb_breakpoint_report_chars_live_logs_and_show_capture() {
    use std::io::Write;
    use std::process::Stdio;

    // 1. `-r` summary flags (`-ra`, `-rP`, `-rN`), `--log-cli-level`, and `--show-capture`
    let tmp = temp_dir();
    fs::write(
        tmp.path().join("test_reporting.py"),
        r#"import logging
import sys
import pytest

log = logging.getLogger("demo.app")

def test_pass_with_output():
    print("PASS_STDOUT_MARKER")
    log.info("LIVE_INFO_PASS_MARKER")
    assert True

def test_fail_with_all_captures():
    print("FAIL_STDOUT_MARKER")
    print("FAIL_STDERR_MARKER", file=sys.stderr)
    log.warning("FAIL_LOG_MARKER")
    assert 1 == 2

@pytest.mark.skip(reason="skip_reason_abc")
def test_skipped_case():
    pass

@pytest.mark.xfail(reason="xfail_reason_xyz")
def test_xfail_case():
    assert False

@pytest.mark.xfail(reason="xpass_reason_123")
def test_xpass_case():
    assert True
"#,
    )
    .unwrap();

    // `-ra` shows FAILED, SKIPPED (with reason), XFAIL (with reason), XPASS (with reason)
    let out_ra = Command::new(kyto_bin())
        .args(["-ra", "--color=no", "--no-cache"])
        .arg(tmp.path())
        .output()
        .unwrap();
    assert_eq!(out_ra.status.code(), Some(1));
    let s_ra = String::from_utf8_lossy(&out_ra.stdout);
    assert!(s_ra.contains("FAILED test_reporting.py::test_fail_with_all_captures"), "stdout:\n{s_ra}");
    assert!(s_ra.contains("SKIPPED test_reporting.py:"), "stdout:\n{s_ra}");
    assert!(s_ra.contains("skip_reason_abc"), "stdout:\n{s_ra}");
    assert!(s_ra.contains("XFAIL test_reporting.py::test_xfail_case - xfail_reason_xyz"), "stdout:\n{s_ra}");
    assert!(s_ra.contains("XPASS test_reporting.py::test_xpass_case - xpass_reason_123"), "stdout:\n{s_ra}");
    // Default `--show-capture=all` includes stdout, stderr, AND caplog!
    assert!(s_ra.contains("FAIL_STDOUT_MARKER"), "stdout:\n{s_ra}");
    assert!(s_ra.contains("FAIL_STDERR_MARKER"), "stdout:\n{s_ra}");
    assert!(s_ra.contains("FAIL_LOG_MARKER"), "stdout:\n{s_ra}");

    // `-rP` prints PASSES section with captured stdout for passing test!
    let out_rp = Command::new(kyto_bin())
        .args(["-rP", "--color=no", "--no-cache"])
        .arg(tmp.path())
        .output()
        .unwrap();
    let s_rp = String::from_utf8_lossy(&out_rp.stdout);
    assert!(s_rp.contains("PASSES"), "stdout:\n{s_rp}");
    assert!(s_rp.contains("PASS_STDOUT_MARKER"), "stdout:\n{s_rp}");
    assert!(s_rp.contains("PASSED test_reporting.py::test_pass_with_output"), "stdout:\n{s_rp}");

    // `-rN` suppresses short test summary info completely!
    let out_rn = Command::new(kyto_bin())
        .args(["-rN", "--color=no", "--no-cache"])
        .arg(tmp.path())
        .output()
        .unwrap();
    let s_rn = String::from_utf8_lossy(&out_rn.stdout);
    assert!(!s_rn.contains("short test summary info"), "stdout:\n{s_rn}");

    // `--show-capture=log` shows ONLY captured log, hiding stdout and stderr!
    let out_log = Command::new(kyto_bin())
        .args(["--show-capture=log", "--color=no", "--no-cache"])
        .arg(tmp.path())
        .output()
        .unwrap();
    let s_log = String::from_utf8_lossy(&out_log.stdout);
    assert!(s_log.contains("FAIL_LOG_MARKER"), "stdout:\n{s_log}");
    assert!(!s_log.contains("FAIL_STDOUT_MARKER"), "stdout:\n{s_log}");
    assert!(!s_log.contains("FAIL_STDERR_MARKER"), "stdout:\n{s_log}");

    // `--show-capture=no` hides all three!
    let out_nocap = Command::new(kyto_bin())
        .args(["--show-capture=no", "--color=no", "--no-cache"])
        .arg(tmp.path())
        .output()
        .unwrap();
    let s_nocap = String::from_utf8_lossy(&out_nocap.stdout);
    assert!(!s_nocap.contains("FAIL_LOG_MARKER"), "stdout:\n{s_nocap}");
    assert!(!s_nocap.contains("FAIL_STDOUT_MARKER"), "stdout:\n{s_nocap}");
    assert!(!s_nocap.contains("FAIL_STDERR_MARKER"), "stdout:\n{s_nocap}");

    // `--log-cli-level=INFO` streams live INFO logs even for passing tests!
    let out_live = Command::new(kyto_bin())
        .args(["--log-cli-level=INFO", "-k", "test_pass_with_output", "--color=no", "--no-cache"])
        .arg(tmp.path())
        .output()
        .unwrap();
    let s_live = String::from_utf8_lossy(&out_live.stdout);
    assert!(out_live.status.success(), "stdout:\n{s_live}");
    assert!(s_live.contains("live log call"), "stdout:\n{s_live}");
    assert!(s_live.contains("LIVE_INFO_PASS_MARKER"), "stdout:\n{s_live}");

    // 2. Interactive `--pdb` post-mortem with piped commands (`p secret_val` + `q` stopping next test!)
    let tmp_pdb = temp_dir();
    fs::write(
        tmp_pdb.path().join("test_pdb_demo.py"),
        r#"def test_fails_into_pdb():
    secret_val = "KYTO_PDB_INSPECTED_42"
    assert secret_val == "other"

def test_should_not_run_after_pdb_quit():
    assert True
"#,
    )
    .unwrap();

    let mut child_pdb = Command::new(kyto_bin())
        .args(["--pdb", "--color=no", "--no-cache"])
        .arg(tmp_pdb.path())
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    {
        let stdin = child_pdb.stdin.as_mut().unwrap();
        stdin.write_all(b"p secret_val\nq\n").unwrap();
    }
    let out_pdb = child_pdb.wait_with_output().unwrap();
    let s_pdb = String::from_utf8_lossy(&out_pdb.stdout);
    assert_eq!(out_pdb.status.code(), Some(1), "stdout:\n{s_pdb}");
    assert!(s_pdb.contains("PDB post_mortem"), "stdout:\n{s_pdb}");
    assert!(s_pdb.contains("KYTO_PDB_INSPECTED_42"), "stdout:\n{s_pdb}");
    assert!(s_pdb.contains("1 failed"), "stdout:\n{s_pdb}");
    assert!(
        !s_pdb.contains("1 passed"),
        "typing q in --pdb should stop remaining tests!\n{s_pdb}"
    );

    // 3. Interactive `breakpoint()` inside a passing test (even with default capture enabled!)
    let tmp_bp = temp_dir();
    fs::write(
        tmp_bp.path().join("test_bp.py"),
        r#"def test_hits_breakpoint():
    local_token = "KYTO_BP_TOKEN_99"
    breakpoint()
    assert local_token.endswith("99")
"#,
    )
    .unwrap();

    let mut child_bp = Command::new(kyto_bin())
        .args(["--color=no", "--no-cache"])
        .arg(tmp_bp.path())
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    {
        let stdin = child_bp.stdin.as_mut().unwrap();
        stdin.write_all(b"p local_token\nc\n").unwrap();
    }
    let out_bp = child_bp.wait_with_output().unwrap();
    let s_bp = String::from_utf8_lossy(&out_bp.stdout);
    let e_bp = String::from_utf8_lossy(&out_bp.stderr);
    assert!(
        out_bp.status.success(),
        "breakpoint() + continue should pass!\nSTDOUT:\n{s_bp}\nSTDERR:\n{e_bp}"
    );
    assert!(s_bp.contains("KYTO_BP_TOKEN_99"), "stdout:\n{s_bp}");
    assert!(s_bp.contains("1 passed"), "stdout:\n{s_bp}");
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
    assert!(stdout.contains("assert Thing mismatch: 1 != 2"), "stdout:\n{stdout}");
}

/// Cross-platform helper to find a Python interpreter that has real `pytest` installed.
fn find_pytest_python() -> Option<String> {
    let candidates: &[&str] = if cfg!(windows) {
        &["python", "python3", "py"]
    } else {
        &["python3", "python"]
    };
    for cand in candidates {
        if let Ok(out) = Command::new(cand)
            .args(["-c", "import sys, pytest; print(sys.executable)"])
            .output()
        {
            if out.status.success() {
                let p = String::from_utf8_lossy(&out.stdout).trim().to_string();
                if !p.is_empty() && std::path::Path::new(&p).is_file() {
                    return Some(p);
                }
            }
        }
    }
    #[cfg(unix)]
    {
        if let Ok(wout) = Command::new("which").arg("pytest").output() {
            if wout.status.success() {
                let pytest_script = String::from_utf8_lossy(&wout.stdout).trim().to_string();
                if let Ok(contents) = fs::read_to_string(&pytest_script) {
                    if let Some(first_line) = contents.lines().next() {
                        if let Some(shebang_py) = first_line.strip_prefix("#!") {
                            let py_exe = shebang_py.split_whitespace().next().unwrap_or("");
                            if !py_exe.is_empty() && std::path::Path::new(py_exe).is_file() {
                                return Some(py_exe.to_string());
                            }
                        }
                    }
                }
            }
        }
    }
    None
}

#[test]
fn automatic_fallback_for_third_party_pytest11_plugin_and_suppression() {
    let Some(py_exe) = find_pytest_python() else {
        return;
    };

    let tmp = temp_dir();
    let plugin_site = tmp.path().join("plugin_site");
    let suite_dir = tmp.path().join("project");
    fs::create_dir_all(&plugin_site).unwrap();
    fs::create_dir_all(&suite_dir).unwrap();

    // Create a genuine third-party `pluggy` plugin with a `.dist-info/entry_points.txt` (`pytest11`).
    fs::write(
        plugin_site.join("acme_plugin.py"),
        r#"import pytest

def pytest_addoption(parser):
    parser.addoption("--acme-name", action="store", default="world")

@pytest.fixture
def acme_greeting(request):
    return f"hello-{request.config.getoption('--acme-name')}"

def pytest_terminal_summary(terminalreporter):
    terminalreporter.write_line("ACME_PLUGIN_SUMMARY_RAN=YES")
"#,
    )
    .unwrap();
    let dist_info = plugin_site.join("acme_pytest_plugin-1.0.0.dist-info");
    fs::create_dir_all(&dist_info).unwrap();
    fs::write(
        dist_info.join("entry_points.txt"),
        "[pytest11]\nacme = acme_plugin\n",
    )
    .unwrap();
    fs::write(
        dist_info.join("METADATA"),
        "Metadata-Version: 2.1\nName: acme-pytest-plugin\nVersion: 1.0.0\n",
    )
    .unwrap();

    fs::write(
        suite_dir.join("test_uses_acme.py"),
        r#"def test_acme_fixture(acme_greeting):
    assert acme_greeting == "hello-KytoUser"
"#,
    )
    .unwrap();

    // 1. Automatic fallback triggers on installed `pytest11` plugin, strips kyto-only flags,
    //    forwards plugin CLI options, runs real pytest, and executes plugin hooks & fixtures!
    let out = Command::new(kyto_bin())
        .args([
            "--python",
            &py_exe,
            "--acme-name=KytoUser",
            "--no-cache",
            "--color=no",
            "-v",
        ])
        .arg(&suite_dir)
        .env("PYTHONPATH", &plugin_site)
        .output()
        .unwrap();
    let stdout = String::from_utf8_lossy(&out.stdout);
    let stderr = String::from_utf8_lossy(&out.stderr);
    assert!(
        out.status.success(),
        "fallback run with third-party pytest11 plugin failed:\nSTDOUT:\n{stdout}\nSTDERR:\n{stderr}"
    );
    assert!(
        stderr.contains("kyto: falling back to pytest")
            && stderr.contains("acme")
            && stderr.contains("acme-pytest-plugin"),
        "expected clear fallback reason on stderr:\nSTDERR:\n{stderr}"
    );
    assert!(
        stdout.contains("ACME_PLUGIN_SUMMARY_RAN=YES"),
        "real pytest plugin terminal summary did not run:\nSTDOUT:\n{stdout}"
    );
    assert!(stdout.contains("1 passed"), "STDOUT:\n{stdout}");

    // 2. `--collect-only -q` fallback keeps stdout strictly clean (notice goes only to stderr)
    let out_co = Command::new(kyto_bin())
        .args(["--python", &py_exe, "--collect-only", "-q", "--no-cache"])
        .arg(&suite_dir)
        .env("PYTHONPATH", &plugin_site)
        .output()
        .unwrap();
    let stdout_co = String::from_utf8_lossy(&out_co.stdout);
    let stderr_co = String::from_utf8_lossy(&out_co.stderr);
    assert!(
        out_co.status.success(),
        "collect-only fallback failed:\nSTDOUT:\n{stdout_co}\nSTDERR:\n{stderr_co}"
    );
    assert!(
        stderr_co.contains("falling back to pytest"),
        "STDERR:\n{stderr_co}"
    );
    assert!(
        !stdout_co.contains("falling back to pytest"),
        "fallback notice must not pollute stdout:\nSTDOUT:\n{stdout_co}"
    );
    assert!(
        stdout_co.contains("test_uses_acme.py::test_acme_fixture"),
        "STDOUT:\n{stdout_co}"
    );

    // 3. Suppression controls on a plain suite with the third-party plugin installed on PYTHONPATH
    let plain_dir = tmp.path().join("plain_suite");
    fs::create_dir_all(&plain_dir).unwrap();
    fs::write(
        plain_dir.join("test_plain.py"),
        "def test_ok():\n    assert 2 + 2 == 4\n",
    )
    .unwrap();

    // 3a. `-p no:acme` disables the plugin -> kyto runs NATIVELY!
    let out_no_p = Command::new(kyto_bin())
        .args(["--python", &py_exe, "-p", "no:acme", "--no-cache", "--color=no"])
        .arg(&plain_dir)
        .env("PYTHONPATH", &plugin_site)
        .output()
        .unwrap();
    let stdout_no_p = String::from_utf8_lossy(&out_no_p.stdout);
    let stderr_no_p = String::from_utf8_lossy(&out_no_p.stderr);
    assert!(
        out_no_p.status.success(),
        "-p no:acme native run failed:\nSTDOUT:\n{stdout_no_p}\nSTDERR:\n{stderr_no_p}"
    );
    assert!(
        stdout_no_p.contains("kyto test session"),
        "expected native kyto execution with -p no:acme:\nSTDOUT:\n{stdout_no_p}"
    );
    assert!(
        !stderr_no_p.contains("falling back to pytest"),
        "STDERR:\n{stderr_no_p}"
    );

    // 3b. `PYTEST_DISABLE_PLUGIN_AUTOLOAD=1` -> kyto runs NATIVELY!
    let out_no_auto = Command::new(kyto_bin())
        .args(["--python", &py_exe, "--no-cache", "--color=no"])
        .arg(&plain_dir)
        .env("PYTHONPATH", &plugin_site)
        .env("PYTEST_DISABLE_PLUGIN_AUTOLOAD", "1")
        .output()
        .unwrap();
    let stdout_no_auto = String::from_utf8_lossy(&out_no_auto.stdout);
    let stderr_no_auto = String::from_utf8_lossy(&out_no_auto.stderr);
    assert!(out_no_auto.status.success(), "STDOUT:\n{stdout_no_auto}\nSTDERR:\n{stderr_no_auto}");
    assert!(
        stdout_no_auto.contains("kyto test session"),
        "expected native kyto execution with PYTEST_DISABLE_PLUGIN_AUTOLOAD=1:\nSTDOUT:\n{stdout_no_auto}"
    );

    // 3c. `--no-fallback` (and `KYTO_FALLBACK=never`) -> kyto runs NATIVELY!
    let out_nofb = Command::new(kyto_bin())
        .args(["--python", &py_exe, "--no-fallback", "--no-cache", "--color=no"])
        .arg(&plain_dir)
        .env("PYTHONPATH", &plugin_site)
        .output()
        .unwrap();
    assert!(out_nofb.status.success());
    assert!(String::from_utf8_lossy(&out_nofb.stdout).contains("kyto test session"));

    // 3d. `[tool.kyto] fallback_ignore_plugins = ["acme"]` -> kyto runs NATIVELY!
    fs::write(
        plain_dir.join("pyproject.toml"),
        "[tool.kyto]\nfallback_ignore_plugins = [\"acme\"]\n",
    )
    .unwrap();
    let out_ign = Command::new(kyto_bin())
        .args(["--python", &py_exe, "--no-cache", "--color=no"])
        .arg(&plain_dir)
        .env("PYTHONPATH", &plugin_site)
        .output()
        .unwrap();
    let stdout_ign = String::from_utf8_lossy(&out_ign.stdout);
    assert!(out_ign.status.success(), "STDOUT:\n{stdout_ign}");
    assert!(
        stdout_ign.contains("kyto test session"),
        "expected native kyto execution with fallback_ignore_plugins:\nSTDOUT:\n{stdout_ign}"
    );
}

#[test]
fn automatic_fallback_for_conftest_hooks_pytest_plugins_custom_collector_and_runtime_register() {
    let Some(py_exe) = find_pytest_python() else {
        return;
    };

    // 1. `pytest_plugins` declared in conftest.py
    let tmp1 = temp_dir();
    fs::write(
        tmp1.path().join("local_fix_plugin.py"),
        "import pytest\n\n@pytest.fixture\ndef injected_val():\n    return 4242\n",
    )
    .unwrap();
    fs::write(
        tmp1.path().join("conftest.py"),
        "pytest_plugins = ['local_fix_plugin']\n",
    )
    .unwrap();
    fs::write(
        tmp1.path().join("test_pp.py"),
        "def test_from_pytest_plugins(injected_val):\n    assert injected_val == 4242\n",
    )
    .unwrap();

    let out1 = Command::new(kyto_bin())
        .args(["--python", &py_exe, "--no-cache", "--color=no"])
        .arg(tmp1.path())
        .env("PYTHONPATH", tmp1.path())
        .output()
        .unwrap();
    let s1 = String::from_utf8_lossy(&out1.stdout);
    let e1 = String::from_utf8_lossy(&out1.stderr);
    assert!(out1.status.success(), "STDOUT:\n{s1}\nSTDERR:\n{e1}");
    assert!(
        e1.contains("falling back to pytest") && e1.contains("pytest_plugins"),
        "STDERR:\n{e1}"
    );
    assert!(s1.contains("1 passed"), "STDOUT:\n{s1}");

    // 2. Unsupported hook (`pytest_terminal_summary`) in conftest.py
    let tmp2 = temp_dir();
    fs::write(
        tmp2.path().join("conftest.py"),
        r#"def pytest_terminal_summary(terminalreporter):
    terminalreporter.write_line("CUSTOM_HOOK_SUMMARY_OK")
"#,
    )
    .unwrap();
    fs::write(
        tmp2.path().join("test_hook.py"),
        "def test_ok():\n    assert True\n",
    )
    .unwrap();

    let out2 = Command::new(kyto_bin())
        .args(["--python", &py_exe, "--no-cache", "--color=no"])
        .arg(tmp2.path())
        .output()
        .unwrap();
    let s2 = String::from_utf8_lossy(&out2.stdout);
    let e2 = String::from_utf8_lossy(&out2.stderr);
    assert!(out2.status.success(), "STDOUT:\n{s2}\nSTDERR:\n{e2}");
    assert!(
        e2.contains("falling back to pytest") && e2.contains("pytest_terminal_summary"),
        "STDERR:\n{e2}"
    );
    assert!(s2.contains("CUSTOM_HOOK_SUMMARY_OK"), "STDOUT:\n{s2}");

    // 3. Custom file collector (`pytest_collect_file`) in a directory with ZERO `test_*.py` files!
    let tmp3 = temp_dir();
    fs::write(
        tmp3.path().join("conftest.py"),
        r#"import pytest

class SpecFile(pytest.File):
    def collect(self):
        yield SpecItem.from_parent(self, name="spec_case")

class SpecItem(pytest.Item):
    def runtest(self):
        assert self.path.read_text().strip() == "OK"

def pytest_collect_file(parent, file_path):
    if file_path.suffix == ".spec":
        return SpecFile.from_parent(parent, path=file_path)
"#,
    )
    .unwrap();
    fs::write(tmp3.path().join("check.spec"), "OK\n").unwrap();

    let out3 = Command::new(kyto_bin())
        .args(["--python", &py_exe, "--no-cache", "--color=no"])
        .arg(tmp3.path())
        .output()
        .unwrap();
    let s3 = String::from_utf8_lossy(&out3.stdout);
    let e3 = String::from_utf8_lossy(&out3.stderr);
    assert!(out3.status.success(), "STDOUT:\n{s3}\nSTDERR:\n{e3}");
    assert!(
        e3.contains("falling back to pytest") && e3.contains("pytest_collect_file"),
        "STDERR:\n{e3}"
    );
    assert!(s3.contains("1 passed"), "STDOUT:\n{s3}");

    // 4. Runtime safety net: `pytest_configure` dynamically registers a plugin class via
    //    `config.pluginmanager.register(...)` implementing an unsupported hook!
    let tmp4 = temp_dir();
    fs::write(
        tmp4.path().join("conftest.py"),
        r#"class DynamicPlugin:
    def pytest_terminal_summary(self, terminalreporter):
        terminalreporter.write_line("DYNAMIC_REGISTERED_PLUGIN_RAN")

def pytest_configure(config):
    config.pluginmanager.register(DynamicPlugin(), name="dyn_test_plugin")
"#,
    )
    .unwrap();
    fs::write(
        tmp4.path().join("test_dyn.py"),
        "def test_ok():\n    assert 1 == 1\n",
    )
    .unwrap();

    let out4 = Command::new(kyto_bin())
        .args(["--python", &py_exe, "--no-cache", "--color=no"])
        .arg(tmp4.path())
        .output()
        .unwrap();
    let s4 = String::from_utf8_lossy(&out4.stdout);
    let e4 = String::from_utf8_lossy(&out4.stderr);
    assert!(out4.status.success(), "STDOUT:\n{s4}\nSTDERR:\n{e4}");
    assert!(
        e4.contains("falling back to pytest") && e4.contains("pytest_terminal_summary"),
        "STDERR:\n{e4}"
    );
    assert!(
        !s4.contains("kyto test session"),
        "kyto header should NOT be printed before runtime init fallback:\nSTDOUT:\n{s4}"
    );
    assert!(s4.contains("DYNAMIC_REGISTERED_PLUGIN_RAN"), "STDOUT:\n{s4}");
}

#[test]
fn automatic_fallback_for_config_cli_flags_dormant_plugins_and_controls() {
    let Some(py_exe) = find_pytest_python() else {
        return;
    };

    // 1. Built-in `required_plugins = ["pytest-mock"]` stays NATIVE (zero false fallback!)
    let tmp_builtin = temp_dir();
    fs::write(
        tmp_builtin.path().join("pyproject.toml"),
        "[tool.pytest.ini_options]\nrequired_plugins = [\"pytest-mock\"]\n",
    )
    .unwrap();
    fs::write(
        tmp_builtin.path().join("test_m.py"),
        "def test_mock(mocker):\n    fn = mocker.Mock(return_value=7)\n    assert fn() == 7\n",
    )
    .unwrap();

    let out_b = Command::new(kyto_bin())
        .args(["--python", &py_exe, "--no-cache", "--color=no"])
        .arg(tmp_builtin.path())
        .output()
        .unwrap();
    let sb = String::from_utf8_lossy(&out_b.stdout);
    let eb = String::from_utf8_lossy(&out_b.stderr);
    assert!(out_b.status.success(), "STDOUT:\n{sb}\nSTDERR:\n{eb}");
    assert!(
        sb.contains("kyto test session"),
        "built-in required_plugins should run natively:\nSTDOUT:\n{sb}"
    );
    assert!(!eb.contains("falling back to pytest"), "STDERR:\n{eb}");

    // 2. Unsupported CLI flag `--doctest-modules` delegates cleanly to pytest and runs doctests!
    let tmp_doc = temp_dir();
    fs::write(
        tmp_doc.path().join("math_doc.py"),
        r#"def add(a, b):
    """
    >>> add(2, 3)
    5
    """
    return a + b
"#,
    )
    .unwrap();
    let out_doc = Command::new(kyto_bin())
        .args(["--python", &py_exe, "--doctest-modules", "--no-cache", "--color=no"])
        .arg(tmp_doc.path())
        .output()
        .unwrap();
    let sdoc = String::from_utf8_lossy(&out_doc.stdout);
    let edoc = String::from_utf8_lossy(&out_doc.stderr);
    assert!(out_doc.status.success(), "STDOUT:\n{sdoc}\nSTDERR:\n{edoc}");
    assert!(
        edoc.contains("falling back to pytest") && edoc.contains("--doctest-modules"),
        "STDERR:\n{edoc}"
    );
    assert!(sdoc.contains("1 passed"), "STDOUT:\n{sdoc}");

    // 2b. Explicit `-p <plugin>` and `PYTEST_PLUGINS` delegate cleanly to pytest
    let tmp_p = temp_dir();
    fs::write(
        tmp_p.path().join("explicit_plug.py"),
        "import pytest\n\n@pytest.fixture\ndef p_val():\n    return 'FROM_EXPLICIT_P'\n",
    )
    .unwrap();
    fs::write(
        tmp_p.path().join("test_p.py"),
        "def test_p(p_val):\n    assert p_val == 'FROM_EXPLICIT_P'\n",
    )
    .unwrap();
    let out_p = Command::new(kyto_bin())
        .args(["--python", &py_exe, "-p", "explicit_plug", "--no-cache", "--color=no"])
        .arg(tmp_p.path())
        .env("PYTHONPATH", tmp_p.path())
        .output()
        .unwrap();
    let sp = String::from_utf8_lossy(&out_p.stdout);
    let ep = String::from_utf8_lossy(&out_p.stderr);
    assert!(out_p.status.success(), "STDOUT:\n{sp}\nSTDERR:\n{ep}");
    assert!(
        ep.contains("falling back to pytest") && ep.contains("explicit_plug"),
        "STDERR:\n{ep}"
    );
    assert!(sp.contains("1 passed"), "STDOUT:\n{sp}");

    let out_env_p = Command::new(kyto_bin())
        .args(["--python", &py_exe, "--no-cache", "--color=no"])
        .arg(tmp_p.path())
        .env("PYTHONPATH", tmp_p.path())
        .env("PYTEST_PLUGINS", "explicit_plug")
        .output()
        .unwrap();
    let sep = String::from_utf8_lossy(&out_env_p.stdout);
    let eep = String::from_utf8_lossy(&out_env_p.stderr);
    assert!(out_env_p.status.success(), "STDOUT:\n{sep}\nSTDERR:\n{eep}");
    assert!(
        eep.contains("falling back to pytest") && eep.contains("PYTEST_PLUGINS"),
        "STDERR:\n{eep}"
    );
    assert!(sep.contains("1 passed"), "STDOUT:\n{sep}");

    // 2c. Config `DJANGO_SETTINGS_MODULE` triggers fallback, and `-p no:django` suppresses it!
    let tmp_dj = temp_dir();
    fs::write(
        tmp_dj.path().join("pytest.ini"),
        "[pytest]\nDJANGO_SETTINGS_MODULE = myproj.settings\n",
    )
    .unwrap();
    fs::write(
        tmp_dj.path().join("test_dj.py"),
        "def test_unit():\n    assert True\n",
    )
    .unwrap();
    let out_dj = Command::new(kyto_bin())
        .args(["--python", &py_exe, "--no-cache", "--color=no"])
        .arg(tmp_dj.path())
        .output()
        .unwrap();
    let edj = String::from_utf8_lossy(&out_dj.stderr);
    assert!(
        edj.contains("falling back to pytest") && edj.contains("DJANGO_SETTINGS_MODULE"),
        "expected pytest-django config option to trigger fallback:\nSTDERR:\n{edj}"
    );
    let out_no_dj = Command::new(kyto_bin())
        .args(["--python", &py_exe, "-p", "no:django", "--no-cache", "--color=no"])
        .arg(tmp_dj.path())
        .output()
        .unwrap();
    let sndj = String::from_utf8_lossy(&out_no_dj.stdout);
    let endj = String::from_utf8_lossy(&out_no_dj.stderr);
    assert!(out_no_dj.status.success(), "STDOUT:\n{sndj}\nSTDERR:\n{endj}");
    assert!(
        sndj.contains("kyto test session"),
        "-p no:django should suppress django fallback and run natively:\nSTDOUT:\n{sndj}"
    );

    // 2d. `required_plugins = ["pytest-django>=4.5"]` triggers fallback!
    let tmp_req = temp_dir();
    fs::write(
        tmp_req.path().join("pyproject.toml"),
        "[tool.pytest.ini_options]\nrequired_plugins = [\"pytest-django>=4.5\"]\n",
    )
    .unwrap();
    fs::write(
        tmp_req.path().join("test_req.py"),
        "def test_ok():\n    assert True\n",
    )
    .unwrap();
    let out_req = Command::new(kyto_bin())
        .args(["--python", &py_exe, "--no-cache", "--color=no"])
        .arg(tmp_req.path())
        .output()
        .unwrap();
    let ereq = String::from_utf8_lossy(&out_req.stderr);
    assert!(
        ereq.contains("falling back to pytest") && ereq.contains("required_plugins"),
        "STDERR:\n{ereq}"
    );

    // 3. Tier-2 dormant library plugin (`faker` synthetic dist-info on PYTHONPATH):
    //    - Dormant when unused -> runs NATIVELY in kyto!
    //    - Active when a test requests `faker` fixture -> falls back to pytest!
    let tmp_dormant = temp_dir();
    let fake_site = tmp_dormant.path().join("site");
    let unused_suite = tmp_dormant.path().join("unused");
    let used_suite = tmp_dormant.path().join("used");
    fs::create_dir_all(&fake_site).unwrap();
    fs::create_dir_all(&unused_suite).unwrap();
    fs::create_dir_all(&used_suite).unwrap();

    fs::write(
        fake_site.join("fake_faker_plugin.py"),
        "import pytest\n\n@pytest.fixture\ndef faker():\n    return 'SYNTHETIC_FAKER_OK'\n",
    )
    .unwrap();
    let faker_dist = fake_site.join("Faker-30.0.0.dist-info");
    fs::create_dir_all(&faker_dist).unwrap();
    fs::write(
        faker_dist.join("entry_points.txt"),
        "[pytest11]\nfaker = fake_faker_plugin\n",
    )
    .unwrap();

    fs::write(
        unused_suite.join("test_no_faker.py"),
        "def test_plain():\n    assert 1 + 1 == 2\n",
    )
    .unwrap();
    fs::write(
        used_suite.join("test_with_faker.py"),
        "def test_uses_faker(faker):\n    assert faker == 'SYNTHETIC_FAKER_OK'\n",
    )
    .unwrap();

    let out_unused = Command::new(kyto_bin())
        .args(["--python", &py_exe, "--no-cache", "--color=no"])
        .arg(&unused_suite)
        .env("PYTHONPATH", &fake_site)
        .output()
        .unwrap();
    let su = String::from_utf8_lossy(&out_unused.stdout);
    let eu = String::from_utf8_lossy(&out_unused.stderr);
    assert!(out_unused.status.success(), "STDOUT:\n{su}\nSTDERR:\n{eu}");
    assert!(
        su.contains("kyto test session"),
        "unused dormant plugin must NOT trigger false fallback:\nSTDOUT:\n{su}\nSTDERR:\n{eu}"
    );

    let out_used = Command::new(kyto_bin())
        .args(["--python", &py_exe, "--no-cache", "--color=no"])
        .arg(&used_suite)
        .env("PYTHONPATH", &fake_site)
        .output()
        .unwrap();
    let s_used = String::from_utf8_lossy(&out_used.stdout);
    let e_used = String::from_utf8_lossy(&out_used.stderr);
    assert!(out_used.status.success(), "STDOUT:\n{s_used}\nSTDERR:\n{e_used}");
    assert!(
        e_used.contains("falling back to pytest") && e_used.contains("faker"),
        "STDERR:\n{e_used}"
    );
    assert!(s_used.contains("1 passed"), "STDOUT:\n{s_used}");

    // 4. `--fallback=always` forwards failures & preserves exit code 1
    let tmp_always = temp_dir();
    fs::write(
        tmp_always.path().join("test_fail.py"),
        "def test_boom():\n    assert 1 == 2\n",
    )
    .unwrap();
    let out_always = Command::new(kyto_bin())
        .args([
            "--python",
            &py_exe,
            "--fallback=always",
            "--no-cache",
            "--no-rewrite",
            "--color=no",
        ])
        .arg(tmp_always.path())
        .output()
        .unwrap();
    assert_eq!(out_always.status.code(), Some(1));
    assert!(
        String::from_utf8_lossy(&out_always.stderr).contains("falling back to pytest"),
        "STDERR:\n{}",
        String::from_utf8_lossy(&out_always.stderr)
    );

    // 5. Recursion guard (`KYTO_IN_FALLBACK=1`) refuses infinite loop with exit code 2
    let out_rec = Command::new(kyto_bin())
        .args(["--python", &py_exe, "--fallback=always", "--color=no"])
        .arg(tmp_always.path())
        .env("KYTO_IN_FALLBACK", "1")
        .output()
        .unwrap();
    assert_eq!(out_rec.status.code(), Some(2));
    assert!(
        String::from_utf8_lossy(&out_rec.stderr).contains("recursive fallback"),
        "STDERR:\n{}",
        String::from_utf8_lossy(&out_rec.stderr)
    );

    // 6. Explicit `--python` pointing to an isolated venv WITHOUT pytest gives a clear error
    //    (does NOT silently jump to another Python's pytest).
    let tmp_nopytest = temp_dir();
    let fake_venv = tmp_nopytest.path().join("venv_no_pytest");
    let mk_venv = Command::new(&py_exe)
        .args(["-m", "venv", "--without-pip"])
        .arg(&fake_venv)
        .output();
    if let Ok(mv) = mk_venv {
        if mv.status.success() {
            let venv_py = if cfg!(windows) {
                fake_venv.join("Scripts").join("python.exe")
            } else {
                fake_venv.join("bin").join("python")
            };
            if venv_py.is_file() {
                let out_missing = Command::new(kyto_bin())
                    .args([
                        "--python",
                        venv_py.to_str().unwrap(),
                        "--fallback=always",
                        "--color=no",
                    ])
                    .arg(tmp_always.path())
                    .output()
                    .unwrap();
                assert_eq!(out_missing.status.code(), Some(2));
                let em = String::from_utf8_lossy(&out_missing.stderr);
                assert!(
                    em.contains("is not installed") && em.contains("--no-fallback"),
                    "expected actionable missing-pytest error:\nSTDERR:\n{em}"
                );
            }
        }
    }
}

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
        stdout_p9.contains("slowest") && stdout_p9.contains("1 failed") && stdout_p9.contains("1 passed"),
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
            .args(["--no-fallback", "--color=no", &format!("--import-mode={mode}"), "tests/loads/test_no_shadow.py"])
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
    fs::write(tmp_nopkg.path().join("tests_nopkg/helper.py"), "VALUE = 7\n").unwrap();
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
fn doctor_reports_native_or_fallback_without_running_tests() {
    // 1. Native project: exit 0, test count, no test session.
    let out = Command::new(kyto_bin())
        .args(["doctor", "--no-cache"])
        .arg(fixture_suite_dir())
        .output()
        .unwrap();
    let so = String::from_utf8_lossy(&out.stdout);
    let se = String::from_utf8_lossy(&out.stderr);
    assert_eq!(out.status.code(), Some(0), "STDOUT:\n{so}\nSTDERR:\n{se}");
    assert!(so.contains("Result: runs natively with kyto"), "{so}");
    assert!(so.contains("tests in 5 files"), "{so}");
    assert!(!so.contains("kyto test session"), "doctor must not run tests:\n{so}");

    // 2. Installed third-party `pytest11` plugin: exit 1 with the plugin named, nothing run.
    let tmp = temp_dir();
    let plugin_site = tmp.path().join("plugin_site");
    let project = tmp.path().join("project");
    let dist_info = plugin_site.join("acme_pytest_plugin-1.0.0.dist-info");
    fs::create_dir_all(&dist_info).unwrap();
    fs::create_dir_all(&project).unwrap();
    fs::write(plugin_site.join("acme_plugin.py"), "").unwrap();
    fs::write(dist_info.join("entry_points.txt"), "[pytest11]\nacme = acme_plugin\n").unwrap();
    fs::write(
        dist_info.join("METADATA"),
        "Metadata-Version: 2.1\nName: acme-pytest-plugin\nVersion: 1.0.0\n",
    )
    .unwrap();
    let marker = project.join("ran.txt");
    fs::write(
        project.join("test_x.py"),
        format!(
            "def test_x():\n    open({:?}, 'w').close()\n",
            marker.to_string_lossy()
        ),
    )
    .unwrap();

    let out = Command::new(kyto_bin())
        .args(["doctor", "--no-cache"])
        .arg(&project)
        .env("PYTHONPATH", &plugin_site)
        .env_remove("PYTEST_DISABLE_PLUGIN_AUTOLOAD")
        .output()
        .unwrap();
    let so = String::from_utf8_lossy(&out.stdout);
    let se = String::from_utf8_lossy(&out.stderr);
    assert_eq!(out.status.code(), Some(1), "STDOUT:\n{so}\nSTDERR:\n{se}");
    assert!(so.contains("Result: falls back to pytest"), "{so}");
    assert!(so.contains("acme"), "reason should name the plugin:\n{so}");
    assert!(so.contains("acme-pytest-plugin  needs pytest"), "{so}");
    assert!(!se.contains("falling back to pytest"), "doctor must not delegate:\n{se}");
    assert!(!marker.exists(), "doctor must not run tests");

    // 3. Same plugin ignored via config: native again.
    fs::write(
        project.join("pyproject.toml"),
        "[tool.kyto]\nfallback_ignore_plugins = [\"acme\"]\n",
    )
    .unwrap();
    let out = Command::new(kyto_bin())
        .args(["doctor", "--no-cache"])
        .arg(&project)
        .env("PYTHONPATH", &plugin_site)
        .env_remove("PYTEST_DISABLE_PLUGIN_AUTOLOAD")
        .output()
        .unwrap();
    let so = String::from_utf8_lossy(&out.stdout);
    assert_eq!(out.status.code(), Some(0), "{so}");
    assert!(so.contains("acme-pytest-plugin  ignored"), "{so}");
    assert!(so.contains("runs natively with kyto (1 test in 1 file)"), "{so}");
    assert!(!marker.exists(), "doctor must not run tests");

    // 4. Unsupported CLI flag under `--fallback=never`: warns, exit 1.
    let out = Command::new(kyto_bin())
        .args(["doctor", "--no-cache", "--fallback=never", "--doctest-modules"])
        .arg(fixture_suite_dir())
        .output()
        .unwrap();
    let so = String::from_utf8_lossy(&out.stdout);
    assert_eq!(out.status.code(), Some(1), "{so}");
    assert!(so.contains("fallback is off") && so.contains("--doctest-modules"), "{so}");

    // 5. No tests match: exit 5, like a real run.
    let out = Command::new(kyto_bin())
        .args(["doctor", "--no-cache", "-k", "no_such_test_xyz"])
        .arg(&project)
        .env("PYTHONPATH", &plugin_site)
        .output()
        .unwrap();
    let so = String::from_utf8_lossy(&out.stdout);
    assert_eq!(out.status.code(), Some(5), "{so}");
    assert!(so.contains("no tests collected"), "{so}");
}

#[test]
fn doctor_counts_selected_ids_keeps_seed_and_reports_missing_python() {
    let tmp = temp_dir();
    let project = tmp.path().join("project");
    fs::create_dir_all(&project).unwrap();
    fs::write(
        project.join("pyproject.toml"),
        "[tool.pytest.ini_options]\naddopts = \"-p randomly\"\n[tool.kyto]\nrandomly = true\n",
    )
    .unwrap();
    fs::write(
        project.join("test_p.py"),
        "import pytest\n\n@pytest.mark.parametrize('v', ['a', 'b'])\ndef test_case(v):\n    assert v\n",
    )
    .unwrap();
    let seed_file = project.join(".kyto_cache").join("randomly_seed.txt");
    fs::create_dir_all(seed_file.parent().unwrap()).unwrap();
    fs::write(&seed_file, "12345").unwrap();

    // Node id selects one of two params: doctor counts 1, like the real run.
    let out = Command::new(kyto_bin())
        .current_dir(&project)
        .args(["doctor", "test_p.py::test_case[a]"])
        .output()
        .unwrap();
    let so = String::from_utf8_lossy(&out.stdout);
    let se = String::from_utf8_lossy(&out.stderr);
    assert_eq!(out.status.code(), Some(0), "STDOUT:\n{so}\nSTDERR:\n{se}");
    assert!(so.contains("(1 test in 1 file)"), "{so}");
    // Doctor must not overwrite the seed `--randomly-seed=last` replays.
    assert_eq!(fs::read_to_string(&seed_file).unwrap().trim(), "12345");

    // No Python anywhere: exit 2, not a native verdict.
    #[cfg(unix)]
    {
        let out = Command::new(kyto_bin())
            .current_dir(&project)
            .args(["doctor", "--no-cache"])
            .env("PATH", "/nonexistent")
            .env_remove("VIRTUAL_ENV")
            .output()
            .unwrap();
        let so = String::from_utf8_lossy(&out.stdout);
        assert_eq!(out.status.code(), Some(2), "{so}");
        assert!(so.contains("kyto cannot run here"), "{so}");
    }
}
