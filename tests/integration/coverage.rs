//! Coverage reports, shard merging and fail-under.

use std::fs;
use std::process::Command;

use crate::common::{kyto_bin, temp_dir};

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
    assert_eq!(
        json_val["files"]["mypkg/calc.py"]["missing_lines"],
        serde_json::json!([28])
    );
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
