//! `kyto doctor` command.

use std::fs;
use std::process::Command;

use crate::common::{fixture_suite_dir, kyto_bin, temp_dir};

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
    assert!(
        !so.contains("kyto test session"),
        "doctor must not run tests:\n{so}"
    );

    // 2. Installed third-party `pytest11` plugin: exit 1 with the plugin named, nothing run.
    let tmp = temp_dir();
    let plugin_site = tmp.path().join("plugin_site");
    let project = tmp.path().join("project");
    let dist_info = plugin_site.join("acme_pytest_plugin-1.0.0.dist-info");
    fs::create_dir_all(&dist_info).unwrap();
    fs::create_dir_all(&project).unwrap();
    fs::write(plugin_site.join("acme_plugin.py"), "").unwrap();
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
    assert!(
        !se.contains("falling back to pytest"),
        "doctor must not delegate:\n{se}"
    );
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
    assert!(
        so.contains("runs natively with kyto (1 test in 1 file)"),
        "{so}"
    );
    assert!(!marker.exists(), "doctor must not run tests");

    // 4. Unsupported CLI flag under `--fallback=never`: warns, exit 1.
    let out = Command::new(kyto_bin())
        .args(["doctor", "--no-cache", "--fallback=never", "--runxfail"])
        .arg(fixture_suite_dir())
        .output()
        .unwrap();
    let so = String::from_utf8_lossy(&out.stdout);
    assert_eq!(out.status.code(), Some(1), "{so}");
    assert!(
        so.contains("fallback is off") && so.contains("--runxfail"),
        "{so}"
    );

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
