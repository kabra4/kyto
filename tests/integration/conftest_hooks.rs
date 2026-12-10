//! conftest hook lifecycle, addoption, collection_modifyitems, makereport.

use std::fs;
use std::process::Command;

use crate::common::{kyto_bin, temp_dir};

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

    let log = fs::read_to_string(&log_file).unwrap().replace("\r\n", "\n");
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
    fs::write(
        tmp_nocf.path().join("test_plain.py"),
        "def test_a(): assert True\n",
    )
    .unwrap();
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
    assert!(
        stdout.contains("1 passed, 1 skipped, 1 deselected"),
        "stdout:\n{stdout}"
    );
    let pos_b = stdout.find("test_beta_slow SKIPPED").expect("beta skipped");
    let pos_a = stdout.find("test_alpha PASSED").expect("alpha passed");
    assert!(
        pos_b < pos_a,
        "expected reversed execution order!\n{stdout}"
    );

    // 3. Run with `-m special`: dynamically added marker selects ONLY test_alpha!
    let out_m = Command::new(kyto_bin())
        .args(["-m", "special", "-v", "--color=no", "--no-cache"])
        .arg(tmp.path())
        .output()
        .unwrap();
    let stdout_m = String::from_utf8_lossy(&out_m.stdout);
    assert!(out_m.status.success(), "stdout:\n{stdout_m}");
    assert!(stdout_m.contains("1 passed"), "stdout:\n{stdout_m}");
    assert!(
        stdout_m.contains("test_alpha PASSED"),
        "stdout:\n{stdout_m}"
    );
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

const RUNTEST_HOOKS_CONFTEST: &str = r#"import pytest

LOG = []

def pytest_runtest_logstart(nodeid, location):
    LOG.append(f"logstart:{nodeid.split('::')[-1]}")

def pytest_runtest_logfinish(nodeid, location):
    LOG.append(f"logfinish:{nodeid.split('::')[-1]}")

def pytest_runtest_setup(item):
    LOG.append(f"setup:{item.name}")
    if item.get_closest_marker("needs_flag"):
        pytest.skip("flag missing")

@pytest.hookimpl(hookwrapper=True)
def pytest_runtest_call(item):
    LOG.append(f"call-in:{item.name}")
    outcome = yield
    LOG.append(f"call-out:{item.name}:{outcome.excinfo is None}")

@pytest.hookimpl(wrapper=True)
def pytest_runtest_teardown(item, nextitem):
    LOG.append(f"teardown-in:{item.name}:{nextitem.name if nextitem else None}")
    try:
        return (yield)
    finally:
        LOG.append(f"teardown-out:{item.name}")

def pytest_runtest_logreport(report):
    LOG.append(f"logreport:{report.when}:{report.outcome}")

@pytest.fixture
def fx():
    yield
    LOG.append("fx-teardown")

def pytest_unconfigure(config):
    (config.rootpath / "runtest.txt").write_text("\n".join(LOG))
"#;

#[test]
fn conftest_runtest_phase_hooks_run_in_pytest_order() {
    let tmp = temp_dir();
    fs::write(tmp.path().join("conftest.py"), RUNTEST_HOOKS_CONFTEST).unwrap();
    fs::write(
        tmp.path().join("pytest.ini"),
        "[pytest]\nmarkers =\n    needs_flag: test needs a flag\n",
    )
    .unwrap();
    fs::write(
        tmp.path().join("test_phases.py"),
        r#"import pytest

def test_ok(fx):
    pass

def test_bad():
    assert 1 == 2

@pytest.mark.needs_flag
def test_flag():
    pass
"#,
    )
    .unwrap();

    let out = Command::new(kyto_bin())
        .args(["--no-cache", "--color=no"])
        .arg(tmp.path())
        .output()
        .unwrap();
    let stdout = String::from_utf8_lossy(&out.stdout);
    let stderr = String::from_utf8_lossy(&out.stderr);
    assert_eq!(
        out.status.code(),
        Some(1),
        "STDOUT:\n{stdout}\nSTDERR:\n{stderr}"
    );
    assert!(!stderr.contains("falling back"), "STDERR:\n{stderr}");
    assert!(
        stdout.contains("1 failed, 1 passed, 1 skipped"),
        "STDOUT:\n{stdout}"
    );

    // Same order pytest 9 logs for this conftest.
    let log = fs::read_to_string(tmp.path().join("runtest.txt"))
        .unwrap()
        .replace("\r\n", "\n");
    let expected = [
        "logstart:test_ok",
        "setup:test_ok",
        "logreport:setup:passed",
        "call-in:test_ok",
        "call-out:test_ok:True",
        "logreport:call:passed",
        "teardown-in:test_ok:test_bad",
        "fx-teardown",
        "teardown-out:test_ok",
        "logreport:teardown:passed",
        "logfinish:test_ok",
        "logstart:test_bad",
        "setup:test_bad",
        "logreport:setup:passed",
        "call-in:test_bad",
        "call-out:test_bad:False",
        "logreport:call:failed",
        "teardown-in:test_bad:test_flag",
        "teardown-out:test_bad",
        "logreport:teardown:passed",
        "logfinish:test_bad",
        "logstart:test_flag",
        "setup:test_flag",
        "logreport:setup:skipped",
        "teardown-in:test_flag:None",
        "teardown-out:test_flag",
        "logreport:teardown:passed",
        "logfinish:test_flag",
    ]
    .join("\n");
    assert_eq!(log, expected);
}

#[test]
fn conftest_runtest_teardown_hook_error_is_a_teardown_error_and_fixtures_still_end() {
    let tmp = temp_dir();
    fs::write(
        tmp.path().join("conftest.py"),
        r#"import pytest

@pytest.fixture
def fx():
    yield
    with open("fx_done.txt", "a") as f:
        f.write("done\n")

def pytest_runtest_teardown(item, nextitem):
    if item.name == "test_one":
        raise RuntimeError("hook boom")
"#,
    )
    .unwrap();
    fs::write(
        tmp.path().join("test_td.py"),
        "def test_one(fx):\n    pass\n\ndef test_two(fx):\n    pass\n",
    )
    .unwrap();

    let out = Command::new(kyto_bin())
        .args(["--no-cache", "--color=no"])
        .arg(tmp.path())
        .current_dir(tmp.path())
        .output()
        .unwrap();
    let stdout = String::from_utf8_lossy(&out.stdout);
    assert_eq!(out.status.code(), Some(1), "STDOUT:\n{stdout}");
    assert!(
        stdout.contains("RuntimeError: hook boom"),
        "STDOUT:\n{stdout}"
    );
    assert!(stdout.contains("1 error, 1 passed"), "STDOUT:\n{stdout}");
    let done = fs::read_to_string(tmp.path().join("fx_done.txt")).unwrap();
    assert_eq!(done.lines().count(), 2, "fixture teardowns: {done}");
}

const SUMMARY_CONFTEST: &str = r#"def pytest_report_header(config, start_path):
    return ["custom header: hi", "second line"]

def pytest_terminal_summary(terminalreporter, exitstatus, config):
    stats = terminalreporter.stats
    terminalreporter.section("my summary")
    terminalreporter.write_line(
        f"passed={len(stats.get('passed', []))} failed={len(stats.get('failed', []))} "
        f"skipped={len(stats.get('skipped', []))} exit={exitstatus}"
    )
    for rep in stats.get("failed", []):
        terminalreporter.write_line(f"failed: {rep.nodeid} when={rep.when}")
"#;

#[test]
fn conftest_report_header_and_terminal_summary_print_once_in_place() {
    let tmp = temp_dir();
    fs::write(tmp.path().join("conftest.py"), SUMMARY_CONFTEST).unwrap();
    for i in 0..3 {
        fs::write(
            tmp.path().join(format!("test_s{i}.py")),
            format!(
                "import pytest\n\ndef test_ok():\n    pass\n\ndef test_skip():\n    pytest.skip('no')\n\ndef test_bad():\n    assert {i} == -1\n"
            ),
        )
        .unwrap();
    }

    for workers in ["1", "3"] {
        let out = Command::new(kyto_bin())
            .args(["--no-cache", "--color=no", "-n", workers])
            .arg(tmp.path())
            .output()
            .unwrap();
        let stdout = String::from_utf8_lossy(&out.stdout).replace("\r\n", "\n");
        let stderr = String::from_utf8_lossy(&out.stderr);
        assert_eq!(
            out.status.code(),
            Some(1),
            "-n {workers}\nSTDOUT:\n{stdout}\nSTDERR:\n{stderr}"
        );
        assert!(!stderr.contains("falling back"), "STDERR:\n{stderr}");

        // Header lines show once, right above `rootdir:` as in pytest.
        assert_eq!(
            stdout.matches("custom header: hi").count(),
            1,
            "-n {workers}\n{stdout}"
        );
        assert!(
            stdout.contains("custom header: hi\nsecond line\nrootdir: "),
            "-n {workers}\n{stdout}"
        );

        // Summary runs once with every worker's results, after failures, before the short summary.
        assert_eq!(
            stdout.matches("my summary").count(),
            1,
            "-n {workers}\n{stdout}"
        );
        assert!(
            stdout.contains("passed=3 failed=3 skipped=3 exit=1"),
            "-n {workers}\n{stdout}"
        );
        assert!(
            stdout.contains("failed: test_s1.py::test_bad when=call"),
            "-n {workers}\n{stdout}"
        );
        let summary_at = stdout.find("my summary").unwrap();
        assert!(stdout.find("FAILURES").unwrap() < summary_at, "{stdout}");
        assert!(
            summary_at < stdout.find("short test summary info").unwrap(),
            "{stdout}"
        );
    }

    // `-q` hides the header (as pytest does) but keeps the summary.
    let out = Command::new(kyto_bin())
        .args(["--no-cache", "--color=no", "-q"])
        .arg(tmp.path())
        .output()
        .unwrap();
    let stdout = String::from_utf8_lossy(&out.stdout);
    assert!(!stdout.contains("custom header"), "{stdout}");
    assert!(
        stdout.contains("passed=3 failed=3 skipped=3 exit=1"),
        "{stdout}"
    );
}

#[test]
fn conftest_ignore_collect_skips_dirs_and_files_without_importing_them() {
    let tmp = temp_dir();
    fs::write(
        tmp.path().join("conftest.py"),
        r#"def pytest_ignore_collect(collection_path, config):
    if collection_path.name in ("legacy", "test_broken.py"):
        return True
    return None
"#,
    )
    .unwrap();
    fs::create_dir_all(tmp.path().join("legacy")).unwrap();
    fs::create_dir_all(tmp.path().join("pkg")).unwrap();
    fs::write(
        tmp.path().join("legacy/test_old.py"),
        "raise SystemExit('legacy must not be imported')\n\ndef test_old():\n    pass\n",
    )
    .unwrap();
    fs::write(
        tmp.path().join("pkg/test_broken.py"),
        "import does_not_exist\n\ndef test_x():\n    pass\n",
    )
    .unwrap();
    fs::write(
        tmp.path().join("pkg/test_fine.py"),
        "def test_fine():\n    pass\n",
    )
    .unwrap();

    let out = Command::new(kyto_bin())
        .args(["--no-cache", "--color=no"])
        .arg(tmp.path())
        .output()
        .unwrap();
    let stdout = String::from_utf8_lossy(&out.stdout);
    let stderr = String::from_utf8_lossy(&out.stderr);
    assert!(out.status.success(), "STDOUT:\n{stdout}\nSTDERR:\n{stderr}");
    assert!(!stderr.contains("falling back"), "STDERR:\n{stderr}");
    assert!(stdout.contains("1 passed"), "STDOUT:\n{stdout}");

    let out = Command::new(kyto_bin())
        .args(["--no-cache", "--color=no", "--collect-only", "-q"])
        .arg(tmp.path())
        .output()
        .unwrap();
    let stdout = String::from_utf8_lossy(&out.stdout).replace('\\', "/");
    assert!(out.status.success(), "STDOUT:\n{stdout}");
    assert!(stdout.contains("pkg/test_fine.py::test_fine"), "{stdout}");
    assert!(!stdout.contains("test_old"), "{stdout}");
    assert!(!stdout.contains("test_broken"), "{stdout}");
}

#[test]
fn exception_notes_plugin_report_sections_and_report_attributes_reach_the_output() {
    let tmp = temp_dir();
    fs::write(
        tmp.path().join("conftest.py"),
        r#"import pytest

@pytest.hookimpl(hookwrapper=True)
def pytest_runtest_makereport(item, call):
    outcome = yield
    rep = outcome.get_result()
    if rep.when == "call":
        rep.sections.append(("My plugin", f"info for {item.name}\n"))
    if rep.when == "teardown":
        rep.my_note = f"note-{item.name}"

def pytest_terminal_summary(terminalreporter):
    notes = sorted(
        r.__dict__["my_note"]
        for reps in terminalreporter.stats.values()
        for r in reps
        if "my_note" in r.__dict__
    )
    terminalreporter.write_line("notes: " + ",".join(notes))
"#,
    )
    .unwrap();
    fs::write(
        tmp.path().join("test_notes.py"),
        r#"def helper():
    __tracebackhide__ = True
    raise ValueError("hidden helper")


def test_note():
    err = ValueError("boom")
    err.__notes__ = ["first note", "second\nnote"]
    raise err


def test_all_hidden():
    __tracebackhide__ = True
    helper()


def test_ok():
    pass
"#,
    )
    .unwrap();

    for workers in ["1", "2"] {
        let out = Command::new(kyto_bin())
            .args([
                "--no-cache",
                "--color=no",
                "-p",
                "no:randomly",
                "-n",
                workers,
            ])
            .arg(tmp.path())
            .output()
            .unwrap();
        let stdout = String::from_utf8_lossy(&out.stdout).replace("\r\n", "\n");
        let stderr = String::from_utf8_lossy(&out.stderr);
        assert_eq!(
            out.status.code(),
            Some(1),
            "STDOUT:\n{stdout}\nSTDERR:\n{stderr}"
        );
        assert!(!stderr.contains("falling back"), "STDERR:\n{stderr}");
        assert!(
            stdout.contains("E   ValueError: boom\nE   first note\nE   second\nE   note\n"),
            "-n {workers}\n{stdout}"
        );
        assert!(
            stdout.contains(
                "E   ValueError: hidden helper\nAll traceback entries are hidden. Pass `--full-trace` to see hidden and internal frames."
            ),
            "-n {workers}\n{stdout}"
        );
        assert!(
            stdout.contains("---------------------------------- My plugin -----------------------------------\ninfo for test_note\n"),
            "-n {workers}\n{stdout}"
        );
        assert!(
            !stdout.contains("info for test_ok"),
            "-n {workers}\n{stdout}"
        );
        assert!(
            stdout.contains("notes: note-test_all_hidden,note-test_note,note-test_ok"),
            "-n {workers}\n{stdout}"
        );
    }
}

#[test]
fn conftest_sessionfinish_exitstatus_propagation_seq_xdist_and_empty() {
    let tmp = temp_dir();
    let d = tmp.path();

    fs::write(
        d.join("conftest.py"),
        r#"import os
import pytest

def pytest_sessionfinish(session, exitstatus):
    mode = os.environ.get("TEST_FINISH_MODE", "")
    if mode == "custom42":
        session.exitstatus = 42
    elif mode == "fail_enum":
        session.exitstatus = pytest.ExitCode.TESTS_FAILED
    elif mode == "ok_enum":
        session.exitstatus = pytest.ExitCode.OK
    elif mode == "zero_on_empty":
        if exitstatus == pytest.ExitCode.NO_TESTS_COLLECTED:
            session.exitstatus = pytest.ExitCode.OK
    elif mode == "pytest_exit":
        pytest.exit("stop in sessionfinish", returncode=7)
"#,
    )
    .unwrap();

    fs::write(
        d.join("test_a.py"),
        "def test_pass_1():\n    assert True\n",
    )
    .unwrap();
    fs::write(
        d.join("test_b.py"),
        "def test_pass_2():\n    assert True\n",
    )
    .unwrap();

    // 1. Passing run overridden to custom exit code 42 (both sequential and -n 2).
    for extra in [vec![], vec!["-n", "2"]] {
        let mut cmd = Command::new(kyto_bin());
        cmd.args(["--no-cache", "--color=no"])
            .args(&extra)
            .arg(d)
            .env("TEST_FINISH_MODE", "custom42");
        let out = cmd.output().unwrap();
        let stderr = String::from_utf8_lossy(&out.stderr);
        assert!(!stderr.contains("falling back"), "STDERR:\n{stderr}");
        assert_eq!(
            out.status.code(),
            Some(42),
            "extra={extra:?}\nSTDOUT:\n{}\nSTDERR:\n{stderr}",
            String::from_utf8_lossy(&out.stdout)
        );
    }

    // 2. Passing run overridden to ExitCode.TESTS_FAILED (1).
    let out = Command::new(kyto_bin())
        .args(["--no-cache", "--color=no"])
        .arg(d)
        .env("TEST_FINISH_MODE", "fail_enum")
        .output()
        .unwrap();
    assert_eq!(out.status.code(), Some(1));

    // 3. No tests matched (`-k nope` -> static discovery empty, exitstatus=5) overridden to 0
    //    sequentially, under `-n 2`, and under `--collect-only`.
    for extra in [vec![], vec!["-n", "2"], vec!["--collect-only"]] {
        let out = Command::new(kyto_bin())
            .args(["--no-cache", "--color=no", "-k", "does_not_match_anything"])
            .args(&extra)
            .arg(d)
            .env("TEST_FINISH_MODE", "zero_on_empty")
            .output()
            .unwrap();
        let stderr = String::from_utf8_lossy(&out.stderr);
        assert!(!stderr.contains("falling back"), "STDERR:\n{stderr}");
        assert_eq!(
            out.status.code(),
            Some(0),
            "extra={extra:?}\nSTDOUT:\n{}\nSTDERR:\n{stderr}",
            String::from_utf8_lossy(&out.stdout)
        );
    }

    // Without override, `-k nope` still exits with 5 (NO_TESTS_COLLECTED).
    let out_5 = Command::new(kyto_bin())
        .args(["--no-cache", "--color=no", "-k", "does_not_match_anything"])
        .arg(d)
        .output()
        .unwrap();
    assert_eq!(out_5.status.code(), Some(5));

    // 4. `pytest.exit(..., returncode=7)` inside `pytest_sessionfinish` exits with 7.
    let out_exit = Command::new(kyto_bin())
        .args(["--no-cache", "--color=no"])
        .arg(d)
        .env("TEST_FINISH_MODE", "pytest_exit")
        .output()
        .unwrap();
    assert_eq!(out_exit.status.code(), Some(7));

    // 5. Failing run overridden to ExitCode.OK (0), both sequentially and under `-n 2`.
    fs::write(d.join("test_b.py"), "def test_fail():\n    assert False\n").unwrap();
    for extra in [vec![], vec!["-n", "2"]] {
        let out = Command::new(kyto_bin())
            .args(["--no-cache", "--color=no"])
            .args(&extra)
            .arg(d)
            .env("TEST_FINISH_MODE", "ok_enum")
            .output()
            .unwrap();
        let stderr = String::from_utf8_lossy(&out.stderr);
        assert!(!stderr.contains("falling back"), "STDERR:\n{stderr}");
        assert_eq!(
            out.status.code(),
            Some(0),
            "extra={extra:?}\nSTDOUT:\n{}\nSTDERR:\n{stderr}",
            String::from_utf8_lossy(&out.stdout)
        );
    }

    // 6. Empty directory containing only `conftest.py` (no test files at all) overrides 5 -> 0.
    let empty_tmp = temp_dir();
    fs::write(
        empty_tmp.path().join("conftest.py"),
        r#"import pytest

def pytest_sessionfinish(session, exitstatus):
    if exitstatus == pytest.ExitCode.NO_TESTS_COLLECTED:
        session.exitstatus = pytest.ExitCode.OK
"#,
    )
    .unwrap();
    let out_empty = Command::new(kyto_bin())
        .args(["--no-cache", "--color=no"])
        .arg(empty_tmp.path())
        .output()
        .unwrap();
    assert_eq!(
        out_empty.status.code(),
        Some(0),
        "STDOUT:\n{}\nSTDERR:\n{}",
        String::from_utf8_lossy(&out_empty.stdout),
        String::from_utf8_lossy(&out_empty.stderr)
    );
}

#[test]
fn controller_side_runtest_logreport_under_xdist_and_sessionfinish_exitstatus() {
    let tmp = temp_dir();
    let d = tmp.path();

    fs::write(
        d.join("conftest.py"),
        r#"import json
import os
import pytest


@pytest.hookimpl(hookwrapper=True)
def pytest_runtest_makereport(item, call):
    outcome = yield
    rep = outcome.get_result()
    rep.custom_meta = {"phase": rep.when, "name": item.name}
    if rep.when == "call" and item.name == "test_ok":
        rep.sections.append(("CustomSec", "sec-value"))


class ControllerReporter:
    def __init__(self, config):
        self.config = config
        self.reports = []

    def pytest_runtest_logreport(self, report):
        self.reports.append(
            {
                "nodeid": report.nodeid,
                "fspath": report.fspath,
                "head_line": report.head_line,
                "when": report.when,
                "outcome": report.outcome,
                "passed": report.passed,
                "failed": report.failed,
                "skipped": report.skipped,
                "wasxfail": getattr(report, "wasxfail", None),
                "capstdout": report.capstdout,
                "user_properties": list(report.user_properties),
                "sections": list(report.sections),
                "custom_meta": getattr(report, "custom_meta", None),
            }
        )

    def pytest_sessionfinish(self, session, exitstatus):
        out_path = self.config.rootpath / "controller_reports.json"
        out_path.write_text(
            json.dumps(
                {
                    "has_workerinput": hasattr(self.config, "workerinput"),
                    "env_worker": os.environ.get("PYTEST_XDIST_WORKER"),
                    "exitstatus": int(exitstatus),
                    "testscollected": session.testscollected,
                    "testsfailed": session.testsfailed,
                    "reports": self.reports,
                }
            )
        )
        if os.environ.get("OVERRIDE_EXIT") == "23":
            session.exitstatus = 23

    def pytest_terminal_summary(self, terminalreporter, exitstatus, config):
        terminalreporter.write_line(f"CTRL_LOGREPORTS={len(self.reports)}")


def pytest_configure(config):
    if not hasattr(config, "workerinput"):
        config.pluginmanager.register(ControllerReporter(config), "ctrl_reporter")
"#,
    )
    .unwrap();

    fs::write(
        d.join("test_one.py"),
        r#"import pytest

def test_ok(record_property):
    record_property("tag", "alpha")
    print("hello-from-ok")
    assert True

def test_fail():
    assert 1 == 2

@pytest.mark.skip(reason="stat-skip")
def test_skipped():
    pass
"#,
    )
    .unwrap();

    fs::write(
        d.join("test_two.py"),
        r#"import pytest

@pytest.mark.xfail(reason="expected-xf")
def test_xf():
    assert False

@pytest.mark.xfail(reason="surprise-xp")
def test_xp():
    assert True

@pytest.fixture
def bad_setup():
    raise RuntimeError("setup-boom")

def test_setup_err(bad_setup):
    pass

@pytest.fixture
def bad_teardown():
    yield
    raise RuntimeError("teardown-boom")

def test_teardown_err(bad_teardown):
    pass
"#,
    )
    .unwrap();

    let modes: &[(&[&str], usize)] = &[
        (&["-n", "0"], 1),
        (&["-n", "2", "--dist=load"], 1),
        (&["-n", "2", "--dist=loadfile"], 1),
        (&["-n", "2", "--dist=loadscope"], 1),
        (&["-n", "2", "--dist=worksteal"], 1),
        (&["-n", "2", "--dist=each"], 2),
    ];

    for (args, mult) in modes {
        let report_file = d.join("controller_reports.json");
        let _ = fs::remove_file(&report_file);
        let out = Command::new(kyto_bin())
            .args(["--no-cache", "--color=no", "-p", "no:randomly"])
            .args(*args)
            .arg(d)
            .env("OVERRIDE_EXIT", "23")
            .output()
            .unwrap();
        let stdout = String::from_utf8_lossy(&out.stdout);
        let stderr = String::from_utf8_lossy(&out.stderr);
        assert!(!stderr.contains("falling back"), "args={args:?}\nSTDERR:\n{stderr}");
        assert_eq!(
            out.status.code(),
            Some(23),
            "args={args:?}\nSTDOUT:\n{stdout}\nSTDERR:\n{stderr}"
        );

        let data: serde_json::Value =
            serde_json::from_str(&fs::read_to_string(&report_file).unwrap()).unwrap();
        assert_eq!(data["has_workerinput"], false, "args={args:?}");
        assert!(data["env_worker"].is_null(), "args={args:?}");
        assert_eq!(data["exitstatus"], 1, "args={args:?}");
        assert_eq!(data["testsfailed"], 3 * mult, "args={args:?}");

        let reports = data["reports"].as_array().unwrap();
        // 5 tests with 3 phases (ok, fail, xf, xp, teardown_err) + 2 tests with 2 phases
        // (skipped, setup_err) = 19 phase reports per full suite execution.
        let expected_reports = 19 * mult;
        assert_eq!(
            reports.len(),
            expected_reports,
            "args={args:?} reports={reports:#?}"
        );
        assert!(
            stdout.contains(&format!("CTRL_LOGREPORTS={expected_reports}")),
            "args={args:?}\nSTDOUT:\n{stdout}"
        );

        // Inspect rich report fields on `test_ok` call report.
        let ok_call = reports
            .iter()
            .find(|r| r["nodeid"] == "test_one.py::test_ok" && r["when"] == "call")
            .expect("test_ok call report");
        assert_eq!(ok_call["outcome"], "passed");
        assert_eq!(ok_call["passed"], true);
        assert_eq!(ok_call["fspath"], "test_one.py");
        assert_eq!(ok_call["head_line"], "test_ok");
        assert!(
            ok_call["capstdout"]
                .as_str()
                .unwrap()
                .contains("hello-from-ok"),
            "args={args:?} ok_call={ok_call:#?}"
        );
        assert_eq!(
            ok_call["custom_meta"],
            serde_json::json!({"phase": "call", "name": "test_ok"})
        );
        assert!(
            ok_call["user_properties"]
                .as_array()
                .unwrap()
                .contains(&serde_json::json!(["tag", "alpha"])),
            "ok_call={ok_call:#?}"
        );
        assert!(
            ok_call["sections"]
                .as_array()
                .unwrap()
                .contains(&serde_json::json!(["CustomSec", "sec-value"])),
            "ok_call={ok_call:#?}"
        );

        // Skipped and setup-error tests have NO call phase report.
        assert!(
            !reports
                .iter()
                .any(|r| r["nodeid"] == "test_one.py::test_skipped" && r["when"] == "call")
        );
        assert!(
            !reports
                .iter()
                .any(|r| r["nodeid"] == "test_two.py::test_setup_err" && r["when"] == "call")
        );
        let xf_call = reports
            .iter()
            .find(|r| r["nodeid"] == "test_two.py::test_xf" && r["when"] == "call")
            .expect("test_xf call report");
        assert_eq!(xf_call["outcome"], "skipped");
        assert_eq!(xf_call["wasxfail"], "expected-xf");

        let xp_call = reports
            .iter()
            .find(|r| r["nodeid"] == "test_two.py::test_xp" && r["when"] == "call")
            .expect("test_xp call report");
        assert_eq!(xp_call["outcome"], "passed");
        assert_eq!(xp_call["wasxfail"], "surprise-xp");

        let td_rep = reports
            .iter()
            .find(|r| r["nodeid"] == "test_two.py::test_teardown_err" && r["when"] == "teardown")
            .expect("test_teardown_err teardown report");
        assert_eq!(td_rep["outcome"], "failed");
    }
}

#[test]
fn controller_side_logreport_scopes_subdir_conftests_under_xdist() {
    let tmp = temp_dir();
    let d = tmp.path();
    fs::create_dir_all(d.join("sub")).unwrap();
    fs::create_dir_all(d.join("other")).unwrap();

    fs::write(
        d.join("conftest.py"),
        r#"ROOT_CALLS = []

def pytest_runtest_logreport(report):
    if report.when == "call":
        ROOT_CALLS.append(report.nodeid)

def pytest_sessionfinish(session, exitstatus):
    if not hasattr(session.config, "workerinput"):
        (session.config.rootpath / "root_calls.txt").write_text("\n".join(sorted(ROOT_CALLS)))
"#,
    )
    .unwrap();

    fs::write(
        d.join("sub/conftest.py"),
        r#"SUB_CALLS = []

def pytest_runtest_logreport(report):
    if report.when == "call":
        SUB_CALLS.append(report.nodeid)

def pytest_sessionfinish(session, exitstatus):
    if not hasattr(session.config, "workerinput"):
        (session.config.rootpath / "sub_calls.txt").write_text("\n".join(sorted(SUB_CALLS)))
"#,
    )
    .unwrap();

    fs::write(
        d.join("sub/test_sub.py"),
        "def test_s1():\n    pass\n\ndef test_s2():\n    pass\n",
    )
    .unwrap();
    fs::write(
        d.join("other/test_other.py"),
        "def test_o1():\n    pass\n\ndef test_o2():\n    pass\n",
    )
    .unwrap();

    let out = Command::new(kyto_bin())
        .args(["--no-cache", "--color=no", "-n", "2"])
        .arg(d)
        .output()
        .unwrap();
    let stdout = String::from_utf8_lossy(&out.stdout);
    let stderr = String::from_utf8_lossy(&out.stderr);
    assert!(out.status.success(), "STDOUT:\n{stdout}\nSTDERR:\n{stderr}");
    assert!(!stderr.contains("falling back"), "STDERR:\n{stderr}");

    let root_calls = fs::read_to_string(d.join("root_calls.txt"))
        .unwrap()
        .replace("\r\n", "\n");
    let sub_calls = fs::read_to_string(d.join("sub_calls.txt"))
        .unwrap()
        .replace("\r\n", "\n");
    assert_eq!(
        root_calls,
        "other/test_other.py::test_o1\nother/test_other.py::test_o2\nsub/test_sub.py::test_s1\nsub/test_sub.py::test_s2"
    );
    assert_eq!(
        sub_calls,
        "sub/test_sub.py::test_s1\nsub/test_sub.py::test_s2"
    );
}
