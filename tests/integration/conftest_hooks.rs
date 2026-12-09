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
