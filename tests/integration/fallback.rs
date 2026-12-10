//! Automatic fallback to real pytest for plugins, conftest hooks and config.

use std::fs;
use std::process::Command;

use crate::common::{find_pytest_python, kyto_in, temp_dir};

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
    let out = kyto_in(&suite_dir)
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
    let out_co = kyto_in(&suite_dir)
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
    let out_no_p = kyto_in(&plain_dir)
        .args([
            "--python",
            &py_exe,
            "-p",
            "no:acme",
            "--no-cache",
            "--color=no",
        ])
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
    let out_no_auto = kyto_in(&plain_dir)
        .args(["--python", &py_exe, "--no-cache", "--color=no"])
        .arg(&plain_dir)
        .env("PYTHONPATH", &plugin_site)
        .env("PYTEST_DISABLE_PLUGIN_AUTOLOAD", "1")
        .output()
        .unwrap();
    let stdout_no_auto = String::from_utf8_lossy(&out_no_auto.stdout);
    let stderr_no_auto = String::from_utf8_lossy(&out_no_auto.stderr);
    assert!(
        out_no_auto.status.success(),
        "STDOUT:\n{stdout_no_auto}\nSTDERR:\n{stderr_no_auto}"
    );
    assert!(
        stdout_no_auto.contains("kyto test session"),
        "expected native kyto execution with PYTEST_DISABLE_PLUGIN_AUTOLOAD=1:\nSTDOUT:\n{stdout_no_auto}"
    );

    // 3c. `--no-fallback` (and `KYTO_FALLBACK=never`) -> kyto runs NATIVELY!
    let out_nofb = kyto_in(&plain_dir)
        .args([
            "--python",
            &py_exe,
            "--no-fallback",
            "--no-cache",
            "--color=no",
        ])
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
    let out_ign = kyto_in(&plain_dir)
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

    let out1 = kyto_in(tmp1.path())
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

    // 2. Unsupported hook (`pytest_report_teststatus`) in conftest.py
    let tmp2 = temp_dir();
    fs::write(
        tmp2.path().join("conftest.py"),
        r#"def pytest_report_teststatus(report, config):
    return None

def pytest_terminal_summary(terminalreporter):
    terminalreporter.write_line("CUSTOM_HOOK_SUMMARY_OK")
"#,
    )
    .unwrap();
    fs::write(
        tmp2.path().join("test_hook.py"),
        "def test_ok():\n    assert True\n",
    )
    .unwrap();

    let out2 = kyto_in(tmp2.path())
        .args(["--python", &py_exe, "--no-cache", "--color=no"])
        .arg(tmp2.path())
        .output()
        .unwrap();
    let s2 = String::from_utf8_lossy(&out2.stdout);
    let e2 = String::from_utf8_lossy(&out2.stderr);
    assert!(out2.status.success(), "STDOUT:\n{s2}\nSTDERR:\n{e2}");
    assert!(
        e2.contains("falling back to pytest") && e2.contains("pytest_report_teststatus"),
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

    let out3 = kyto_in(tmp3.path())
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
    def pytest_report_teststatus(self, report, config):
        return None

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

    let out4 = kyto_in(tmp4.path())
        .args(["--python", &py_exe, "--no-cache", "--color=no"])
        .arg(tmp4.path())
        .output()
        .unwrap();
    let s4 = String::from_utf8_lossy(&out4.stdout);
    let e4 = String::from_utf8_lossy(&out4.stderr);
    assert!(out4.status.success(), "STDOUT:\n{s4}\nSTDERR:\n{e4}");
    assert!(
        e4.contains("falling back to pytest") && e4.contains("pytest_report_teststatus"),
        "STDERR:\n{e4}"
    );
    assert!(
        !s4.contains("kyto test session"),
        "kyto header should NOT be printed before runtime init fallback:\nSTDOUT:\n{s4}"
    );
    assert!(
        s4.contains("DYNAMIC_REGISTERED_PLUGIN_RAN"),
        "STDOUT:\n{s4}"
    );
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

    let out_b = kyto_in(tmp_builtin.path())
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

    // 2. Unsupported CLI flag `--runxfail` delegates cleanly to pytest!
    let tmp_rxf = temp_dir();
    fs::write(
        tmp_rxf.path().join("test_rxf.py"),
        "import pytest\n\n@pytest.mark.xfail(reason='ignored under --runxfail')\ndef test_passes():\n    assert 2 + 3 == 5\n",
    )
    .unwrap();
    let out_rxf = kyto_in(tmp_rxf.path())
        .args([
            "--python",
            &py_exe,
            "--runxfail",
            "--no-cache",
            "--color=no",
        ])
        .arg(tmp_rxf.path())
        .output()
        .unwrap();
    let srxf = String::from_utf8_lossy(&out_rxf.stdout);
    let erxf = String::from_utf8_lossy(&out_rxf.stderr);
    assert!(out_rxf.status.success(), "STDOUT:\n{srxf}\nSTDERR:\n{erxf}");
    assert!(
        erxf.contains("falling back to pytest") && erxf.contains("--runxfail"),
        "STDERR:\n{erxf}"
    );
    assert!(srxf.contains("1 passed"), "STDOUT:\n{srxf}");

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
    let out_p = kyto_in(tmp_p.path())
        .args([
            "--python",
            &py_exe,
            "-p",
            "explicit_plug",
            "--no-cache",
            "--color=no",
        ])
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

    let out_env_p = kyto_in(tmp_p.path())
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

    // 2c. A third-party plugin config key (`qt_api`) triggers fallback, and `-p no:qt` suppresses it!
    let tmp_dj = temp_dir();
    fs::write(
        tmp_dj.path().join("pytest.ini"),
        "[pytest]\nqt_api = pyqt6\n",
    )
    .unwrap();
    fs::write(
        tmp_dj.path().join("test_dj.py"),
        "def test_unit():\n    assert True\n",
    )
    .unwrap();
    let out_dj = kyto_in(tmp_dj.path())
        .args(["--python", &py_exe, "--no-cache", "--color=no"])
        .arg(tmp_dj.path())
        .output()
        .unwrap();
    let edj = String::from_utf8_lossy(&out_dj.stderr);
    assert!(
        edj.contains("falling back to pytest") && edj.contains("qt_api"),
        "expected pytest-qt config option to trigger fallback:\nSTDERR:\n{edj}"
    );
    let out_no_dj = kyto_in(tmp_dj.path())
        .args([
            "--python",
            &py_exe,
            "-p",
            "no:qt",
            "--no-cache",
            "--color=no",
        ])
        .arg(tmp_dj.path())
        .output()
        .unwrap();
    let sndj = String::from_utf8_lossy(&out_no_dj.stdout);
    let endj = String::from_utf8_lossy(&out_no_dj.stderr);
    assert!(
        out_no_dj.status.success(),
        "STDOUT:\n{sndj}\nSTDERR:\n{endj}"
    );
    assert!(
        sndj.contains("kyto test session"),
        "-p no:qt should suppress the qt fallback and run natively:\nSTDOUT:\n{sndj}"
    );

    // 2d. `required_plugins = ["pytest-qt>=4"]` triggers fallback (pytest-django is built in)!
    let tmp_req = temp_dir();
    fs::write(
        tmp_req.path().join("pyproject.toml"),
        "[tool.pytest.ini_options]\nrequired_plugins = [\"pytest-qt>=4\"]\n",
    )
    .unwrap();
    fs::write(
        tmp_req.path().join("test_req.py"),
        "def test_ok():\n    assert True\n",
    )
    .unwrap();
    let out_req = kyto_in(tmp_req.path())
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

    let out_unused = kyto_in(&unused_suite)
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

    let out_used = kyto_in(&used_suite)
        .args(["--python", &py_exe, "--no-cache", "--color=no"])
        .arg(&used_suite)
        .env("PYTHONPATH", &fake_site)
        .output()
        .unwrap();
    let s_used = String::from_utf8_lossy(&out_used.stdout);
    let e_used = String::from_utf8_lossy(&out_used.stderr);
    assert!(
        out_used.status.success(),
        "STDOUT:\n{s_used}\nSTDERR:\n{e_used}"
    );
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
    let out_always = kyto_in(tmp_always.path())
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
    assert_eq!(
        out_always.status.code(),
        Some(1),
        "STDOUT:\n{}\nSTDERR:\n{}",
        String::from_utf8_lossy(&out_always.stdout),
        String::from_utf8_lossy(&out_always.stderr)
    );
    assert!(
        String::from_utf8_lossy(&out_always.stderr).contains("falling back to pytest"),
        "STDERR:\n{}",
        String::from_utf8_lossy(&out_always.stderr)
    );

    // 5. Recursion guard (`KYTO_IN_FALLBACK=1`) refuses infinite loop with exit code 2
    let out_rec = kyto_in(tmp_always.path())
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
                let out_missing = kyto_in(tmp_always.path())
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
