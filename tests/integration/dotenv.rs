//! Native `pytest-dotenv`: `env_files` / `env_override_existing_values` / `--envfile` load `.env`
//! files into workers, before pytest-env rules (and `--envfile` after them), with no fallback.

use std::fs;
use std::path::Path;
use std::process::{Command, Output};

use crate::common::{find_pytest_python, kyto_bin, temp_dir};

/// Fake `pytest-dotenv` distribution: registers the real plugin's options so pytest fallback
/// runs accept them; kyto never imports it on a native run.
fn install_dotenv_plugin(site: &Path) {
    fs::write(
        site.join("pytest_dotenv_fake.py"),
        r#"def pytest_addoption(parser):
    parser.addini("env_files", type="linelist", default=[".env"])
    parser.addini("env_override_existing_values", type="bool", default=False)
    parser.addoption("--envfile", dest="envfile", default="foo", type=str)
"#,
    )
    .unwrap();
    let dist_info = site.join("pytest_dotenv-0.5.2.dist-info");
    fs::create_dir_all(&dist_info).unwrap();
    fs::write(
        dist_info.join("entry_points.txt"),
        "[pytest11]\ndotenv = pytest_dotenv_fake\n",
    )
    .unwrap();
    fs::write(
        dist_info.join("METADATA"),
        "Metadata-Version: 2.1\nName: pytest-dotenv\nVersion: 0.5.2\n",
    )
    .unwrap();
}

fn run(py: &str, site: &Path, project: &Path, args: &[&str], envs: &[(&str, &str)]) -> Output {
    let mut cmd = Command::new(kyto_bin());
    cmd.args(["--python", py, "--no-cache", "--color=no"])
        .args(args)
        .arg(project)
        .current_dir(project)
        .env("PYTHONPATH", site)
        .env_remove("PYTEST_ADDOPTS")
        .env_remove("KYTO_FALLBACK")
        .env_remove("PYTHON_DOTENV_DISABLED");
    for key in ["FROM_DOTENV", "SHARED", "INTERP", "PRESET", "CLI_ONLY"] {
        cmd.env_remove(key);
    }
    for (k, v) in envs {
        cmd.env(k, v);
    }
    cmd.output().unwrap()
}

fn assert_native_pass(out: &Output, passed: &str) {
    let stdout = String::from_utf8_lossy(&out.stdout);
    let stderr = String::from_utf8_lossy(&out.stderr);
    assert!(out.status.success(), "STDOUT:\n{stdout}\nSTDERR:\n{stderr}");
    assert!(!stderr.contains("falling back"), "STDERR:\n{stderr}");
    assert!(stdout.contains(passed), "STDOUT:\n{stdout}");
}

/// Project whose tests assert the environment pytest-dotenv + pytest-env would produce.
fn write_project(project: &Path, test_body: &str) {
    fs::create_dir_all(project).unwrap();
    fs::write(
        project.join(".env"),
        "# comment\nexport FROM_DOTENV=\"hello world\" # note\nSHARED=dotenv\n\
         INTERP=${FROM_DOTENV}-${MISSING:-x}\nPRESET=dotenv\n",
    )
    .unwrap();
    fs::write(
        project.join("pytest.ini"),
        "[pytest]\nenv =\n    SHARED=pytest_env\n    D:FROM_DOTENV=ignored\n",
    )
    .unwrap();
    // pytest-dotenv loads before conftest import.
    fs::write(
        project.join("conftest.py"),
        "import os\nos.environ[\"CONFTEST_SAW\"] = os.environ.get(\"FROM_DOTENV\", \"\")\n",
    )
    .unwrap();
    fs::write(project.join("test_env.py"), test_body).unwrap();
}

const EXPECT_LOADED: &str = r#"import os


def test_env_one():
    assert os.environ["CONFTEST_SAW"] == "hello world"
    assert os.environ["FROM_DOTENV"] == "hello world"
    assert os.environ["SHARED"] == "pytest_env"
    assert os.environ["INTERP"] == "hello world-x"
    assert os.environ["PRESET"] == "outer"


def test_env_two():
    assert os.environ["FROM_DOTENV"] == "hello world"
"#;

#[test]
fn dotenv_loads_env_files_natively_before_pytest_env() {
    let Some(py) = find_pytest_python() else {
        return;
    };
    let tmp = temp_dir();
    let site = tmp.path().join("site");
    let project = tmp.path().join("project");
    fs::create_dir_all(&site).unwrap();
    install_dotenv_plugin(&site);
    write_project(&project, EXPECT_LOADED);
    let preset = [("PRESET", "outer")];

    let out = run(&py, &site, &project, &[], &preset);
    assert_native_pass(&out, "2 passed");

    // Every worker gets the env; `--fallback=never` (no fallback scan) still loads it.
    let out = run(&py, &site, &project, &["-n", "2"], &preset);
    assert_native_pass(&out, "2 passed");
    let out = run(&py, &site, &project, &["--fallback=never"], &preset);
    assert_native_pass(&out, "2 passed");
}

#[test]
fn dotenv_ini_keys_and_envfile_override() {
    let Some(py) = find_pytest_python() else {
        return;
    };
    let tmp = temp_dir();
    let site = tmp.path().join("site");
    let project = tmp.path().join("project");
    fs::create_dir_all(&site).unwrap();
    install_dotenv_plugin(&site);
    write_project(
        &project,
        r#"import os


def test_env():
    assert os.environ["FROM_DOTENV"] == "from up"
    assert os.environ["PRESET"] == "dotenv"
    assert os.environ["SHARED"] == "cli"
    assert os.environ["CLI_ONLY"] == "cli"
    assert "INTERP" not in os.environ
"#,
    );
    // `env_files` entries are searched upward from the cwd; later files see earlier values.
    fs::write(tmp.path().join("up.env"), "FROM_DOTENV=from up\n").unwrap();
    fs::write(project.join("second.env"), "PRESET=dotenv\n").unwrap();
    fs::write(project.join("cli.env"), "CLI_ONLY=cli\nSHARED=cli\n").unwrap();
    fs::write(
        project.join("pytest.ini"),
        "[pytest]\nenv_files =\n    up.env\n    missing.env\n    second.env\n\
         env_override_existing_values = 1\nenv =\n    SHARED=pytest_env\n",
    )
    .unwrap();

    // `--envfile` loads at session start (after pytest-env) and always overrides.
    for flag in [&["--envfile", "cli.env"][..], &["--envfile=cli.env"][..]] {
        let out = run(&py, &site, &project, flag, &[("PRESET", "outer")]);
        assert_native_pass(&out, "1 passed");
    }

    // From `addopts` too.
    fs::write(
        project.join("pytest.ini"),
        "[pytest]\naddopts = --envfile cli.env\nenv_files =\n    up.env\n    second.env\n\
         env_override_existing_values = true\nenv =\n    SHARED=pytest_env\n",
    )
    .unwrap();
    let out = run(&py, &site, &project, &[], &[("PRESET", "outer")]);
    assert_native_pass(&out, "1 passed");
}

#[test]
fn dotenv_needs_the_plugin_installed_and_enabled() {
    let Some(py) = find_pytest_python() else {
        return;
    };
    let tmp = temp_dir();
    let site = tmp.path().join("site");
    let project = tmp.path().join("project");
    fs::create_dir_all(&site).unwrap();
    write_project(
        &project,
        "import os\n\n\ndef test_env():\n    assert \"INTERP\" not in os.environ\n",
    );

    // Not installed: `.env` is ignored.
    for fallback in ["--fallback=auto", "--fallback=never"] {
        let out = run(&py, &site, &project, &[fallback], &[]);
        assert_native_pass(&out, "1 passed");
    }
    // `--envfile` without pytest-dotenv: pytest decides; usage error with `--fallback=never`.
    let out = run(&py, &site, &project, &["--envfile", "x.env"], &[]);
    let stderr = String::from_utf8_lossy(&out.stderr);
    assert!(
        stderr.contains("falling back to pytest") && stderr.contains("--envfile"),
        "STDERR:\n{stderr}"
    );
    let out = run(
        &py,
        &site,
        &project,
        &["--fallback=never", "--envfile", "x.env"],
        &[],
    );
    assert_eq!(out.status.code(), Some(4));

    // Installed but disabled, or turned off by python-dotenv's own switch.
    install_dotenv_plugin(&site);
    let out = run(&py, &site, &project, &["-p", "no:dotenv"], &[]);
    assert_native_pass(&out, "1 passed");
    let out = run(
        &py,
        &site,
        &project,
        &[],
        &[("PYTHON_DOTENV_DISABLED", "1")],
    );
    assert_native_pass(&out, "1 passed");
}
