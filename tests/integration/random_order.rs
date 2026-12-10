//! Native `pytest-random-order`: buckets, seed, `random_order(disabled=True)`, header lines.
//! Expected orders come from the real plugin (1.2.0) on the same project.

use std::fs;
use std::path::Path;
use std::process::{Command, Output};

use crate::common::{find_pytest_python, kyto_bin, temp_dir};

#[test]
fn module_and_global_buckets_match_the_plugin_order() {
    let Some(py) = find_pytest_python() else {
        return;
    };
    let tmp = temp_dir();
    let project = tmp.path();
    write_project(project);

    let module = collected(&run(
        &py,
        project,
        &["--collect-only", "-q", "--random-order-seed=42"],
    ));
    assert_eq!(
        module,
        [
            "test_a.py::test_a2",
            "test_a.py::TestA::test_x",
            "test_a.py::TestA::test_y",
            "test_a.py::test_a1",
            "test_a.py::test_a3",
            "test_a.py::TestA::test_z",
            "test_a.py::test_a4",
            "test_c.py::test_c1",
            "test_c.py::test_c2",
            "test_c.py::test_c3",
            "test_c.py::test_c4",
            "test_b.py::test_b2",
            "test_b.py::test_b3",
            "test_b.py::test_b1",
            "test_b.py::test_b4",
        ]
    );

    let global = collected(&run(
        &py,
        project,
        &[
            "--collect-only",
            "-q",
            "--random-order-bucket=global",
            "--random-order-seed=42",
        ],
    ));
    assert_eq!(
        global,
        [
            "test_b.py::test_b3",
            "test_a.py::test_a3",
            "test_a.py::TestA::test_y",
            "test_a.py::test_a4",
            "test_b.py::test_b2",
            "test_a.py::TestA::test_z",
            "test_a.py::test_a1",
            "test_a.py::test_a2",
            "test_a.py::TestA::test_x",
            "test_b.py::test_b4",
            "test_b.py::test_b1",
            "test_c.py::test_c1",
            "test_c.py::test_c2",
            "test_c.py::test_c3",
            "test_c.py::test_c4",
        ]
    );

    // The run follows the collected order.
    let out = run(
        &py,
        project,
        &[
            "-v",
            "--random-order-bucket=global",
            "--random-order-seed=42",
        ],
    );
    let stdout = String::from_utf8_lossy(&out.stdout);
    assert!(out.status.success(), "{stdout}");
    let ran: Vec<&str> = stdout
        .lines()
        .filter(|l| l.contains(" PASSED"))
        .filter_map(|l| l.split_whitespace().next())
        .collect();
    assert_eq!(ran, global, "{stdout}");
}

#[test]
fn class_disabled_mark_and_bucket_none_keep_order() {
    let Some(py) = find_pytest_python() else {
        return;
    };
    let tmp = temp_dir();
    let project = tmp.path();
    write_project(project);
    fs::write(
        project.join("test_d.py"),
        "import pytest\n\n\n@pytest.mark.random_order(disabled=True)\nclass TestD:\n    \
         def test_1(self): pass\n    def test_2(self): pass\n    def test_3(self): pass\n    \
         def test_4(self): pass\n\n\ndef test_d1(): pass\ndef test_d2(): pass\n",
    )
    .unwrap();

    let declared = collected(&run(
        &py,
        project,
        &["--collect-only", "-q", "--random-order-bucket=none"],
    ));
    let plain = collected(&run(&py, project, &["--collect-only", "-q"]));
    assert_eq!(declared, plain, "bucket=none must not reorder");

    for seed in ["1", "2", "3", "abc"] {
        let args = [
            "--collect-only",
            "-q",
            "--random-order-bucket=class",
            &format!("--random-order-seed={seed}"),
        ];
        let order = collected(&run(&py, project, &args));
        assert_eq!(order, collected(&run(&py, project, &args)), "seed {seed}");
        let mut sorted = order.clone();
        sorted.sort();
        let mut want = declared.clone();
        want.sort();
        assert_eq!(sorted, want, "seed {seed}: same items");
        // Disabled class keeps its order and stays together; so does the disabled module.
        for prefix in ["test_d.py::TestD::", "test_c.py::"] {
            let group: Vec<&String> = order.iter().filter(|n| n.starts_with(prefix)).collect();
            let want: Vec<&String> = declared.iter().filter(|n| n.starts_with(prefix)).collect();
            assert_eq!(group, want, "seed {seed}: {prefix} order");
            assert_contiguous(&order, prefix);
        }
        // Each class is one bucket.
        assert_contiguous(&order, "test_a.py::TestA::");
    }
}

#[test]
fn header_defaults_addopts_plugin_off_and_bad_bucket() {
    let Some(py) = find_pytest_python() else {
        return;
    };
    let tmp = temp_dir();
    let project = tmp.path();
    write_project(project);

    // `--random-order`: bucket `module` and a fresh seed in 1..=1_000_000.
    let out = run(&py, project, &["--random-order"]);
    let stdout = String::from_utf8_lossy(&out.stdout);
    assert!(out.status.success(), "{stdout}");
    assert!(
        stdout.contains("Using --random-order-bucket=module\n"),
        "{stdout}"
    );
    let seed: u64 = stdout
        .lines()
        .find_map(|l| l.strip_prefix("Using --random-order-seed="))
        .and_then(|s| s.trim().parse().ok())
        .unwrap_or_else(|| panic!("no seed line:\n{stdout}"));
    assert!((1..=1_000_000).contains(&seed), "{seed}");

    // Off by default: no header, no reordering.
    let out = run(&py, project, &[]);
    let stdout = String::from_utf8_lossy(&out.stdout);
    assert!(!stdout.contains("random-order"), "{stdout}");

    // `addopts` turns it on; `-p no:random_order` turns it off.
    fs::write(
        project.join("pytest.ini"),
        "[pytest]\naddopts = --random-order-bucket=global --random-order-seed=7\n",
    )
    .unwrap();
    let out = run(&py, project, &[]);
    let stdout = String::from_utf8_lossy(&out.stdout);
    assert!(
        stdout.contains("Using --random-order-bucket=global\nUsing --random-order-seed=7\n"),
        "{stdout}"
    );
    let out = run(&py, project, &["-p", "no:random_order"]);
    let stdout = String::from_utf8_lossy(&out.stdout);
    assert!(out.status.success(), "{stdout}");
    assert!(!stdout.contains("random-order"), "{stdout}");

    // xdist workers run every test once.
    let out = run(&py, project, &["-n", "2"]);
    let stdout = String::from_utf8_lossy(&out.stdout);
    assert!(stdout.contains("15 passed"), "{stdout}");

    let out = run(&py, project, &["--random-order-bucket=bogus"]);
    let stderr = String::from_utf8_lossy(&out.stderr);
    assert_eq!(out.status.code(), Some(4), "{stderr}");
    assert!(
        stderr.contains("argument --random-order-bucket: invalid choice"),
        "{stderr}"
    );
}

#[test]
fn installed_plugin_runs_natively_with_not_enabled_header() {
    let Some(py) = find_pytest_python() else {
        return;
    };
    let tmp = temp_dir();
    let site = tmp.path().join("site");
    let project = tmp.path().join("project");
    fs::create_dir_all(&site).unwrap();
    fs::create_dir_all(&project).unwrap();
    write_project(&project);
    // Fake `pytest-random-order` distribution with its real entry point name.
    fs::create_dir_all(site.join("random_order")).unwrap();
    fs::write(site.join("random_order/__init__.py"), "").unwrap();
    fs::write(
        site.join("random_order/plugin.py"),
        "def pytest_addoption(parser):\n    parser.addoption(\"--random-order\", \
         action=\"store_true\")\n",
    )
    .unwrap();
    let dist_info = site.join("pytest_random_order-1.2.0.dist-info");
    fs::create_dir_all(&dist_info).unwrap();
    fs::write(
        dist_info.join("entry_points.txt"),
        "[pytest11]\nrandom_order = random_order.plugin\n",
    )
    .unwrap();
    fs::write(
        dist_info.join("METADATA"),
        "Metadata-Version: 2.1\nName: pytest-random-order\nVersion: 1.2.0\n",
    )
    .unwrap();

    let with_site = |args: &[&str]| {
        Command::new(kyto_bin())
            .args(["--python", &py, "--no-cache", "--color=no"])
            .args(args)
            .arg(&project)
            .current_dir(&project)
            .env("PYTHONPATH", &site)
            .env_remove("PYTEST_ADDOPTS")
            .env_remove("KYTO_FALLBACK")
            .output()
            .unwrap()
    };
    let out = with_site(&[]);
    let (stdout, stderr) = (
        String::from_utf8_lossy(&out.stdout),
        String::from_utf8_lossy(&out.stderr),
    );
    assert!(out.status.success(), "STDOUT:\n{stdout}\nSTDERR:\n{stderr}");
    assert!(!stderr.contains("falling back"), "STDERR:\n{stderr}");
    assert!(
        stdout.contains(
            "Test order randomisation NOT enabled. Enable with --random-order or \
             --random-order-bucket=<bucket_type>"
        ),
        "{stdout}"
    );

    let out = with_site(&["--random-order-seed=42", "-p", "random_order"]);
    let (stdout, stderr) = (
        String::from_utf8_lossy(&out.stdout),
        String::from_utf8_lossy(&out.stderr),
    );
    assert!(!stderr.contains("falling back"), "STDERR:\n{stderr}");
    assert!(stdout.contains("Using --random-order-seed=42"), "{stdout}");
}

fn write_project(project: &Path) {
    fs::write(project.join("pytest.ini"), "[pytest]\n").unwrap();
    fs::write(
        project.join("test_a.py"),
        "def test_a1(): pass\ndef test_a2(): pass\ndef test_a3(): pass\ndef test_a4(): pass\n\
         class TestA:\n    def test_x(self): pass\n    def test_y(self): pass\n    \
         def test_z(self): pass\n",
    )
    .unwrap();
    fs::write(
        project.join("test_b.py"),
        "def test_b1(): pass\ndef test_b2(): pass\ndef test_b3(): pass\ndef test_b4(): pass\n",
    )
    .unwrap();
    fs::write(
        project.join("test_c.py"),
        "import pytest\npytestmark = pytest.mark.random_order(disabled=True)\n\
         def test_c1(): pass\ndef test_c2(): pass\ndef test_c3(): pass\ndef test_c4(): pass\n",
    )
    .unwrap();
}

fn run(py: &str, project: &Path, args: &[&str]) -> Output {
    Command::new(kyto_bin())
        .args([
            "--python",
            py,
            "--no-cache",
            "--color=no",
            "--fallback=never",
        ])
        .args(args)
        .arg(project)
        .current_dir(project)
        .env_remove("PYTEST_ADDOPTS")
        .env_remove("KYTO_FALLBACK")
        .output()
        .unwrap()
}

fn collected(out: &Output) -> Vec<String> {
    let stdout = String::from_utf8_lossy(&out.stdout);
    assert!(out.status.success(), "{stdout}");
    stdout
        .lines()
        .filter(|l| l.contains("::"))
        .map(str::to_string)
        .collect()
}

fn assert_contiguous(order: &[String], prefix: &str) {
    let idx: Vec<usize> = order
        .iter()
        .enumerate()
        .filter(|(_, n)| n.starts_with(prefix))
        .map(|(i, _)| i)
        .collect();
    assert!(
        idx.windows(2).all(|w| w[1] == w[0] + 1),
        "{prefix} not contiguous: {order:?}"
    );
}
