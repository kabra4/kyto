//! Cosmetic terminal reporter plugins: `pytest-sugar` and `pytest-rich` run natively with kyto's
//! own reporter; `pytest-github-actions-annotate-failures` is emitted natively.

use std::fs;
use std::path::Path;
use std::process::{Command, Output};

use crate::common::{find_pytest_python, kyto_bin, temp_dir};

const SUGAR: (&str, &str, &str, &str) = (
    "pytest_sugar",
    "pytest-sugar",
    "sugar = pytest_sugar",
    r#"def pytest_addoption(parser):
    group = parser.getgroup("terminal reporting")
    group._addoption("--old-summary", action="store_true")
    group._addoption("--force-sugar", action="store_true")
    group._addoption("--sugar-trace-dir", action="store", default="test-results")
    group._addoption("--sugar-no-trace", action="store_true")
"#,
);
const RICH: (&str, &str, &str, &str) = (
    "pytest_rich",
    "pytest-rich",
    "rich = pytest_rich",
    r#"def pytest_addoption(parser):
    parser.addoption("--rich", action="store_true", default=False)
    parser.addoption("--rich-capture", action="store", nargs="?", const="")
"#,
);
const GHA: (&str, &str, &str, &str) = (
    "pytest_github_actions_annotate_failures",
    "pytest-github-actions-annotate-failures",
    "pytest_github_actions_annotate_failures = pytest_github_actions_annotate_failures",
    r#"def pytest_addoption(parser):
    parser.addoption("--exclude-warning-annotations", action="store_true", default=False)
"#,
);

/// Installs a fake plugin distribution (module + `.dist-info` with a `pytest11` entry point).
fn install_plugin(site: &Path, (module, dist, entry, source): (&str, &str, &str, &str)) {
    fs::write(site.join(format!("{module}.py")), source).unwrap();
    let dist_info = site.join(format!("{}-1.0.0.dist-info", dist.replace('-', "_")));
    fs::create_dir_all(&dist_info).unwrap();
    fs::write(
        dist_info.join("entry_points.txt"),
        format!("[pytest11]\n{entry}\n"),
    )
    .unwrap();
    fs::write(
        dist_info.join("METADATA"),
        format!("Metadata-Version: 2.1\nName: {dist}\nVersion: 1.0.0\n"),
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
        .env_remove("GITHUB_ACTIONS")
        .env_remove("GITHUB_WORKSPACE")
        .env_remove("PYTEST_RUN_PATH")
        .env_remove("PYTEST_ADDOPTS")
        .env_remove("KYTO_FALLBACK");
    for (k, v) in envs {
        cmd.env(k, v);
    }
    cmd.output().unwrap()
}

fn texts(out: &Output) -> (String, String) {
    (
        String::from_utf8_lossy(&out.stdout).into_owned(),
        String::from_utf8_lossy(&out.stderr).into_owned(),
    )
}

#[test]
fn sugar_and_rich_run_natively_and_accept_their_flags() {
    let Some(py) = find_pytest_python() else {
        return;
    };
    let tmp = temp_dir();
    let site = tmp.path().join("site");
    let project = tmp.path().join("project");
    fs::create_dir_all(&site).unwrap();
    fs::create_dir_all(&project).unwrap();
    install_plugin(&site, SUGAR);
    install_plugin(&site, RICH);
    fs::write(
        project.join("pytest.ini"),
        "[pytest]\naddopts = --force-sugar --sugar-trace-dir traces\n",
    )
    .unwrap();
    fs::write(
        project.join("test_a.py"),
        "def test_ok():\n    assert True\n",
    )
    .unwrap();

    // Installed only: native run.
    let out = run(&py, &site, &project, &[], &[]);
    let (stdout, stderr) = texts(&out);
    assert!(
        out.status.success(),
        "STDOUT:\n{stdout}\nSTDERR:\n{}",
        no_workflow_cmds(&stderr)
    );
    assert!(
        !stderr.contains("falling back"),
        "STDERR:\n{}",
        no_workflow_cmds(&stderr)
    );
    assert!(
        stdout.contains("kyto test session") && stdout.contains("1 passed"),
        "{stdout}"
    );

    // Their cosmetic CLI flags are accepted and ignored.
    let out = run(
        &py,
        &site,
        &project,
        &[
            "--rich",
            "--old-summary",
            "--sugar-no-trace",
            "--sugar-trace-dir=x",
            "-p",
            "sugar",
        ],
        &[],
    );
    let (stdout, stderr) = texts(&out);
    assert!(
        out.status.success(),
        "STDOUT:\n{stdout}\nSTDERR:\n{}",
        no_workflow_cmds(&stderr)
    );
    assert!(
        !stderr.contains("falling back"),
        "STDERR:\n{}",
        no_workflow_cmds(&stderr)
    );
    assert!(stdout.contains("1 passed"), "{stdout}");

    // `--rich-capture` writes a file kyto cannot produce: fall back to pytest.
    let out = run(&py, &site, &project, &["--rich-capture=out.txt"], &[]);
    let (_, stderr) = texts(&out);
    assert!(
        stderr.contains("falling back to pytest") && stderr.contains("--rich-capture"),
        "STDERR:\n{}",
        no_workflow_cmds(&stderr)
    );
}

#[test]
fn github_actions_annotations_for_failures_and_warnings() {
    let Some(py) = find_pytest_python() else {
        return;
    };
    let tmp = temp_dir();
    let site = tmp.path().join("site");
    let project = tmp.path().join("project");
    fs::create_dir_all(&site).unwrap();
    fs::create_dir_all(&project).unwrap();
    install_plugin(&site, GHA);
    fs::write(
        project.join("test_a.py"),
        r#"import warnings


def test_ok():
    assert True


def test_fail():
    x = 1
    assert x == 2


class TestGroup:
    def test_boom(self):
        raise ValueError("bad, value")


def test_warns():
    warnings.warn("careful", UserWarning)
"#,
    )
    .unwrap();
    let gha = [("GITHUB_ACTIONS", "true")];

    let out = run(&py, &site, &project, &[], &gha);
    let (stdout, stderr) = texts(&out);
    assert_eq!(
        out.status.code(),
        Some(1),
        "STDOUT:\n{stdout}\nSTDERR:\n{}",
        no_workflow_cmds(&stderr)
    );
    assert!(
        !stderr.contains("falling back"),
        "STDERR:\n{}",
        no_workflow_cmds(&stderr)
    );
    assert!(
        stderr.contains("::error file=test_a.py,line=10::test_fail%0A%0Aassert 1 == 2"),
        "STDERR:\n{}",
        no_workflow_cmds(&stderr)
    );
    assert!(
        stderr.contains(
            "::error file=test_a.py,line=15::TestGroup.test_boom%0A%0AValueError: bad, value"
        ),
        "STDERR:\n{}",
        no_workflow_cmds(&stderr)
    );
    assert!(
        stderr.contains("::warning file=test_a.py,line=19::careful"),
        "STDERR:\n{}",
        no_workflow_cmds(&stderr)
    );
    assert_eq!(
        stderr.matches("::error ").count(),
        2,
        "STDERR:\n{}",
        no_workflow_cmds(&stderr)
    );
    // Every command starts its own line.
    assert!(
        stderr
            .lines()
            .filter(|l| l.contains("::error "))
            .all(|l| l.starts_with("::error ")),
        "STDERR:\n{}",
        no_workflow_cmds(&stderr)
    );

    // `--exclude-warning-annotations` drops warnings only.
    let out = run(
        &py,
        &site,
        &project,
        &["--exclude-warning-annotations"],
        &gha,
    );
    let (_, stderr) = texts(&out);
    assert_eq!(
        stderr.matches("::error ").count(),
        2,
        "STDERR:\n{}",
        no_workflow_cmds(&stderr)
    );
    assert!(
        !stderr.contains("::warning "),
        "STDERR:\n{}",
        no_workflow_cmds(&stderr)
    );

    // `GITHUB_WORKSPACE` makes paths workspace-relative.
    let ws = tmp.path().to_string_lossy().into_owned();
    let out = run(
        &py,
        &site,
        &project,
        &[],
        &[("GITHUB_ACTIONS", "true"), ("GITHUB_WORKSPACE", &ws)],
    );
    let (_, stderr) = texts(&out);
    assert!(
        stderr.contains("::error file=project/test_a.py,line=10::"),
        "STDERR:\n{}",
        no_workflow_cmds(&stderr)
    );

    // Outside GitHub Actions, or with the plugin disabled: nothing.
    for (args, envs) in [
        (&[][..], &[][..]),
        (
            &["-p", "no:pytest_github_actions_annotate_failures"][..],
            &gha[..],
        ),
    ] {
        let out = run(&py, &site, &project, args, envs);
        let (_, stderr) = texts(&out);
        assert!(
            !stderr.contains("::error") && !stderr.contains("::warning"),
            "STDERR:\n{}",
            no_workflow_cmds(&stderr)
        );
    }
}

#[test]
fn github_actions_annotations_need_the_plugin_installed() {
    let Some(py) = find_pytest_python() else {
        return;
    };
    let tmp = temp_dir();
    let site = tmp.path().join("site");
    let project = tmp.path().join("project");
    fs::create_dir_all(&site).unwrap();
    fs::create_dir_all(&project).unwrap();
    fs::write(
        project.join("test_a.py"),
        "def test_fail():\n    assert False\n",
    )
    .unwrap();

    for fallback in ["auto", "never"] {
        let out = run(
            &py,
            &site,
            &project,
            &[&format!("--fallback={fallback}")],
            &[("GITHUB_ACTIONS", "true")],
        );
        let (_, stderr) = texts(&out);
        assert!(
            !stderr.contains("::error"),
            "STDERR:\n{}",
            no_workflow_cmds(&stderr)
        );
    }

    // With the plugin installed, `--fallback=never` (no fallback scan) still annotates.
    install_plugin(&site, GHA);
    let out = run(
        &py,
        &site,
        &project,
        &["--fallback=never"],
        &[("GITHUB_ACTIONS", "true")],
    );
    let (_, stderr) = texts(&out);
    assert!(
        stderr.contains("::error file=test_a.py,line=2::test_fail"),
        "STDERR:\n{}",
        no_workflow_cmds(&stderr)
    );
}

/// Breaks `::cmd` lines so a GitHub Actions log shows them instead of running them.
fn no_workflow_cmds(s: &str) -> String {
    s.replace("::", ":\u{200b}:")
}
