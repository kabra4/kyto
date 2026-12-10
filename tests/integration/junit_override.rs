//! Native `-o` / `--override-ini` and `junit_family=legacy` (xunit1 / xunit2) JUnit XML.

use quick_xml::events::Event;
use quick_xml::{Reader, XmlVersion};
use std::collections::BTreeMap;
use std::fs;
use std::path::Path;
use std::process::{Command, Output};

use crate::common::{find_pytest_python, kyto_bin, temp_dir};

fn kyto(dir: &Path, args: &[&str]) -> (Output, String, String) {
    let out = Command::new(kyto_bin())
        .args(["--no-fallback", "--color=no"])
        .args(args)
        .current_dir(dir)
        .output()
        .expect("failed to execute kyto");
    let stdout = String::from_utf8_lossy(&out.stdout).to_string();
    let stderr = String::from_utf8_lossy(&out.stderr).to_string();
    (out, stdout, stderr)
}

fn write(dir: &Path, rel: &str, body: &str) {
    let p = dir.join(rel);
    fs::create_dir_all(p.parent().unwrap()).unwrap();
    fs::write(p, body).unwrap();
}

#[derive(Debug, Clone, PartialEq, Eq)]
struct ParsedTestCase {
    classname: String,
    name: String,
    file: Option<String>,
    line: Option<String>,
    custom_attr: Option<String>,
    properties: Vec<(String, String)>,
}

fn parse_testcases(xml: &str) -> (String, Vec<(String, String)>, Vec<ParsedTestCase>) {
    let mut reader = Reader::from_str(xml);
    let mut suite_name = String::new();
    let mut suite_props: Vec<(String, String)> = Vec::new();
    let mut cases: Vec<ParsedTestCase> = Vec::new();
    let mut in_case: Option<ParsedTestCase> = None;

    let get_attr = |e: &quick_xml::events::BytesStart, key: &str| -> Option<String> {
        e.try_get_attribute(key).unwrap().map(|a| {
            a.normalized_value(XmlVersion::Implicit1_0)
                .unwrap()
                .into_owned()
        })
    };

    loop {
        match reader.read_event().expect("valid JUnit XML") {
            Event::Start(e) | Event::Empty(e) if e.name().as_ref() == "testsuite" => {
                suite_name = get_attr(&e, "name").unwrap_or_default();
            }
            Event::Start(e) if e.name().as_ref() == "testcase" => {
                in_case = Some(ParsedTestCase {
                    classname: get_attr(&e, "classname").unwrap_or_default(),
                    name: get_attr(&e, "name").unwrap_or_default(),
                    file: get_attr(&e, "file"),
                    line: get_attr(&e, "line"),
                    custom_attr: get_attr(&e, "custom_attr"),
                    properties: Vec::new(),
                });
            }
            Event::Empty(e) if e.name().as_ref() == "testcase" => {
                cases.push(ParsedTestCase {
                    classname: get_attr(&e, "classname").unwrap_or_default(),
                    name: get_attr(&e, "name").unwrap_or_default(),
                    file: get_attr(&e, "file"),
                    line: get_attr(&e, "line"),
                    custom_attr: get_attr(&e, "custom_attr"),
                    properties: Vec::new(),
                });
            }
            Event::Empty(e) | Event::Start(e) if e.name().as_ref() == "property" => {
                let pair = (
                    get_attr(&e, "name").unwrap_or_default(),
                    get_attr(&e, "value").unwrap_or_default(),
                );
                if let Some(ref mut tc) = in_case {
                    tc.properties.push(pair);
                } else {
                    suite_props.push(pair);
                }
            }
            Event::End(e) if e.name().as_ref() == "testcase" => {
                if let Some(tc) = in_case.take() {
                    cases.push(tc);
                }
            }
            Event::Eof => break,
            _ => {}
        }
    }
    (suite_name, suite_props, cases)
}

#[test]
fn override_ini_overrides_addopts_config_keys_custom_ini_and_errors_on_malformed() {
    let tmp = temp_dir();
    let d = tmp.path();

    write(
        d,
        "pyproject.toml",
        r#"
[tool.pytest.ini_options]
addopts = "-k never_matches_anything"
testpaths = ["only_here"]
filterwarnings = ["error"]
xfail_strict = false
env = ["APP_ENV=from_config"]
custom_ini = "from_config"
"#,
    );
    write(
        d,
        "conftest.py",
        r#"def pytest_addoption(parser):
    parser.addoption("--extra-tag", default="none")
    parser.addini("custom_ini", "custom value", default="default_val")
"#,
    );
    write(
        d,
        "only_here/test_main.py",
        r#"import os
import warnings
import pytest

def test_alpha(pytestconfig):
    warnings.warn("allowed when filterwarnings overridden", UserWarning)
    assert os.environ.get("APP_ENV") == "from_cli=val"
    assert pytestconfig.getini("custom_ini") == "from_override"
    assert pytestconfig.getoption("--extra-tag") == "smoke"
    assert pytestconfig.getoption("--override-ini") is not None

@pytest.mark.xfail(reason="expected fail")
def test_xpass_case():
    assert True
"#,
    );
    write(
        d,
        "other/check_extra.py",
        "def test_other():\n    assert True\n",
    );

    // 1. Without `-o addopts=`, config's `-k never_matches_anything` collects 0 tests (exit 5).
    let (out0, _, _) = kyto(d, &[]);
    assert_eq!(out0.status.code(), Some(5));

    // 2. `-o addopts=""` clears config `addopts`; `-o filterwarnings=default` allows warnings;
    //    `-o env=APP_ENV=from_cli=val` overrides env (keeping `=` in value);
    //    `-o custom_ini=from_override` overrides custom `addini` key;
    //    `--override-ini xfail_strict=true` followed by `-oxfail_strict=false` (last wins!);
    //    and works alongside unknown custom `pytest_addoption` flag `--extra-tag=smoke`!
    let (out1, so1, se1) = kyto(
        d,
        &[
            "-o",
            "addopts=",
            "-o",
            "filterwarnings=default",
            "--override-ini=env=APP_ENV=from_cli=val",
            "-ocustom_ini=from_override",
            "--override-ini",
            "xfail_strict=true",
            "-oxfail_strict=false",
            "--extra-tag=smoke",
        ],
    );
    assert_eq!(
        out1.status.code(),
        Some(0),
        "STDOUT:\n{so1}\nSTDERR:\n{se1}"
    );
    assert!(
        so1.contains("1 passed") && so1.contains("1 xpassed"),
        "{so1}"
    );

    // 3. `-o xfail_strict=true` turns xpass into failure (exit 1).
    let (out2, so2, se2) = kyto(
        d,
        &[
            "-o",
            "addopts=-k test_xpass_case",
            "-o",
            "xfail_strict=true",
        ],
    );
    assert_eq!(
        out2.status.code(),
        Some(1),
        "STDOUT:\n{so2}\nSTDERR:\n{se2}"
    );
    assert!(so2.contains("1 failed"), "{so2}");

    // 4. `-o testpaths=` and `-o python_files=check_*.py` invalidate cache and discover `other/check_extra.py`.
    let (out3, so3, se3) = kyto(
        d,
        &[
            "-o",
            "addopts=",
            "-o",
            "testpaths=",
            "-o",
            "python_files=check_*.py",
        ],
    );
    assert_eq!(
        out3.status.code(),
        Some(0),
        "STDOUT:\n{so3}\nSTDERR:\n{se3}"
    );
    assert!(so3.contains("1 passed"), "{so3}");

    // 5. Malformed `-o` without `=` returns exit code 4 (UsageError).
    let (out_bad, _, se_bad) = kyto(d, &["-o", "missing_equals"]);
    assert_eq!(out_bad.status.code(), Some(4), "STDERR:\n{se_bad}");
    assert!(
        se_bad.contains("-o/--override-ini expects option=value style"),
        "STDERR:\n{se_bad}"
    );

    // 6. `kyto doctor -o junit_family=legacy` reports native (exit 0) — no fallback!
    let doc_out = Command::new(kyto_bin())
        .args(["doctor", "-o", "addopts=", "-o", "junit_family=legacy"])
        .current_dir(d)
        .output()
        .unwrap();
    let doc_so = String::from_utf8_lossy(&doc_out.stdout);
    let doc_se = String::from_utf8_lossy(&doc_out.stderr);
    assert_eq!(
        doc_out.status.code(),
        Some(0),
        "doctor should report native for -o:\nSTDOUT:\n{doc_so}\nSTDERR:\n{doc_se}"
    );
}

#[test]
fn junit_family_legacy_xunit1_xunit2_fixtures_logging_and_empty_suite() {
    let tmp = temp_dir();
    let d = tmp.path();

    write(d, "pytest.ini", "[pytest]\n");
    write(
        d,
        "sub/test_sample.py",
        r#"import logging
import sys
import unittest
import pytest

log = logging.getLogger("junit.demo")

def test_top(record_property, record_xml_attribute, record_testsuite_property):
    record_testsuite_property("SUITE_KEY", "suite_val")
    record_property("prop_a", "val_a")
    record_property("prop_b", 42)
    record_xml_attribute("custom_attr", "hello")
    print("OUT_MARKER")
    print("ERR_MARKER", file=sys.stderr)
    log.warning("LOG_MARKER")
    assert True

@pytest.mark.parametrize("x", ["a::b", "c"])
def test_param(x):
    assert x

class TestGroup:
    def test_method(self):
        assert True

class TestUT(unittest.TestCase):
    def test_ut(self):
        self.assertEqual(1, 1)

@pytest.mark.skip(reason="skip_me")
def test_skipped():
    pass

@pytest.mark.xfail(reason="xf_me")
def test_xfailed():
    assert False
"#,
    );

    // 1. `-o junit_family=legacy` with `--junit-xml` alias, `--junit-prefix`, `junit_suite_name`,
    //    `junit_logging=all`.
    let legacy_xml_path = d.join("out/legacy.xml");
    let (out_leg, so_leg, se_leg) = kyto(
        d,
        &[
            "--junit-xml",
            legacy_xml_path.to_str().unwrap(),
            "--junit-prefix=myproj",
            "-o",
            "junit_family=legacy",
            "-o",
            "junit_suite_name=ci_suite",
            "-o",
            "junit_logging=all",
        ],
    );
    assert_eq!(
        out_leg.status.code(),
        Some(0),
        "STDOUT:\n{so_leg}\nSTDERR:\n{se_leg}"
    );
    assert!(
        !so_leg.contains("incompatible with junit_family"),
        "legacy family must not warn on record_property/record_xml_attribute:\n{so_leg}"
    );
    let legacy_xml = fs::read_to_string(&legacy_xml_path).unwrap();
    assert!(legacy_xml.contains("timestamp=\""), "{legacy_xml}");
    assert!(
        legacy_xml.contains("OUT_MARKER") && legacy_xml.contains("LOG_MARKER"),
        "{legacy_xml}"
    );
    assert!(legacy_xml.contains("ERR_MARKER"), "{legacy_xml}");

    let (suite_name, suite_props, cases) = parse_testcases(&legacy_xml);
    assert_eq!(suite_name, "ci_suite");
    assert_eq!(suite_props, vec![("SUITE_KEY".into(), "suite_val".into())]);
    assert_eq!(cases.len(), 7, "cases: {cases:#?}");

    let by_name: BTreeMap<&str, &ParsedTestCase> =
        cases.iter().map(|c| (c.name.as_str(), c)).collect();

    let top = by_name["test_top"];
    assert_eq!(top.classname, "myproj.sub.test_sample");
    assert_eq!(top.file.as_deref(), Some("sub/test_sample.py"));
    assert_eq!(top.line.as_deref(), Some("7")); // line 8 (1-based) -> 7 (0-based)
    assert_eq!(top.custom_attr.as_deref(), Some("hello"));
    assert_eq!(
        top.properties,
        vec![
            ("prop_a".into(), "val_a".into()),
            ("prop_b".into(), "42".into()),
        ]
    );

    let param_colon = by_name["test_param[a::b]"];
    assert_eq!(param_colon.classname, "myproj.sub.test_sample");
    assert_eq!(param_colon.file.as_deref(), Some("sub/test_sample.py"));
    assert_eq!(param_colon.line.as_deref(), Some("17")); // decorator on line 18 -> 17 (0-based)

    let method = by_name["test_method"];
    assert_eq!(method.classname, "myproj.sub.test_sample.TestGroup");
    assert_eq!(method.file.as_deref(), Some("sub/test_sample.py"));
    assert_eq!(method.line.as_deref(), Some("22"));

    let ut = by_name["test_ut"];
    assert_eq!(ut.classname, "myproj.sub.test_sample.TestUT");
    assert_eq!(ut.file.as_deref(), Some("sub/test_sample.py"));
    assert_eq!(ut.line.as_deref(), Some("26"));

    // 2. Default `xunit2` omits `file`, `line`, `custom_attr`, keeps `<properties>`, and warns!
    let x2_xml_path = d.join("out/xunit2.xml");
    let (out_x2, so_x2, se_x2) = kyto(
        d,
        &[
            "--junitxml",
            x2_xml_path.to_str().unwrap(),
            "-o",
            "junit_logging=all",
            "-o",
            "junit_log_passing_tests=false",
        ],
    );
    assert_eq!(
        out_x2.status.code(),
        Some(0),
        "STDOUT:\n{so_x2}\nSTDERR:\n{se_x2}"
    );
    assert!(
        so_x2.contains("record_property is incompatible with junit_family 'xunit2'"),
        "xunit2 should warn on record_property:\n{so_x2}"
    );
    let x2_xml = fs::read_to_string(&x2_xml_path).unwrap();
    assert!(
        !x2_xml.contains("OUT_MARKER") && !x2_xml.contains("ERR_MARKER"),
        "junit_log_passing_tests=false should suppress output for passing tests:\n{x2_xml}"
    );
    let (_, _, x2_cases) = parse_testcases(&x2_xml);
    let x2_top = x2_cases.iter().find(|c| c.name == "test_top").unwrap();
    assert_eq!(x2_top.file, None);
    assert_eq!(x2_top.line, None);
    assert_eq!(x2_top.custom_attr, None);
    assert_eq!(x2_top.properties.len(), 2);

    // 3. `junit_family = xunit1` in `pytest.ini` behaves identically to `legacy`.
    write(d, "pytest.ini", "[pytest]\njunit_family = xunit1\n");
    let x1_xml_path = d.join("out/xunit1.xml");
    let (out_x1, _, _) = kyto(
        d,
        &[
            "--junitxml",
            x1_xml_path.to_str().unwrap(),
            "-k",
            "test_top",
        ],
    );
    assert_eq!(out_x1.status.code(), Some(0));
    let x1_xml = fs::read_to_string(&x1_xml_path).unwrap();
    let (_, _, x1_cases) = parse_testcases(&x1_xml);
    assert_eq!(x1_cases[0].file.as_deref(), Some("sub/test_sample.py"));
    assert_eq!(x1_cases[0].line.as_deref(), Some("7"));
    assert_eq!(x1_cases[0].custom_attr.as_deref(), Some("hello"));

    // 4. Invalid `junit_family` returns exit code 4 (UsageError).
    let (out_bad, _, se_bad) = kyto(
        d,
        &[
            "--junitxml",
            d.join("out/bad.xml").to_str().unwrap(),
            "-o",
            "junit_family=bogus",
        ],
    );
    assert_eq!(out_bad.status.code(), Some(4), "STDERR:\n{se_bad}");
    assert!(se_bad.contains("invalid junit_family"), "STDERR:\n{se_bad}");

    // 5. Empty collection (exit 5) still writes an empty JUnit XML report (`tests="0"`).
    let empty_xml_path = d.join("out/empty.xml");
    let (out_empty, _, _) = kyto(
        d,
        &[
            "--junitxml",
            empty_xml_path.to_str().unwrap(),
            "-k",
            "does_not_match",
        ],
    );
    assert_eq!(out_empty.status.code(), Some(5));
    let empty_xml = fs::read_to_string(&empty_xml_path).unwrap();
    assert!(empty_xml.contains("tests=\"0\""), "{empty_xml}");

    // 6. `-p no:junitxml` disables writing the JUnit XML file.
    let disabled_xml_path = d.join("out/disabled.xml");
    let (out_dis, _, _) = kyto(
        d,
        &[
            "-p",
            "no:junitxml",
            "--junitxml",
            disabled_xml_path.to_str().unwrap(),
            "-k",
            "test_method",
        ],
    );
    assert_eq!(out_dis.status.code(), Some(0));
    assert!(!disabled_xml_path.exists());
}

#[test]
fn junit_family_legacy_exact_parity_with_installed_pytest() {
    let Some(py_exe) = find_pytest_python() else {
        return;
    };

    let tmp = temp_dir();
    let d = tmp.path();
    write(d, "pytest.ini", "[pytest]\n");
    write(
        d,
        "pkg/test_parity.py",
        r#"import unittest
import pytest

def test_plain(record_property, record_xml_attribute, record_testsuite_property):
    record_testsuite_property("ENV", "ci")
    record_property("k", "v")
    record_xml_attribute("custom_attr", "tag1")
    assert True

@pytest.mark.parametrize("v", [1, 2])
def test_param(v):
    assert v > 0

class TestBox:
    def test_inner(self):
        assert True

class TestUT(unittest.TestCase):
    def test_case(self):
        self.assertTrue(True)
"#,
    );
    write(
        d,
        "pkg/helpers.py",
        "def double(x):\n    \"\"\"\n    >>> double(3)\n    6\n    \"\"\"\n    return x * 2\n",
    );

    let kyto_xml = d.join("kyto.xml");
    let pytest_xml = d.join("pytest.xml");

    let k_out = Command::new(kyto_bin())
        .args([
            "--python",
            &py_exe,
            "--no-fallback",
            "--color=no",
            "--doctest-modules",
            "--junitxml",
            kyto_xml.to_str().unwrap(),
            "--junit-prefix=pfx",
            "-o",
            "junit_family=legacy",
            "-o",
            "junit_suite_name=parity",
        ])
        .current_dir(d)
        .output()
        .unwrap();
    assert_eq!(
        k_out.status.code(),
        Some(0),
        "kyto failed:\n{}\n{}",
        String::from_utf8_lossy(&k_out.stdout),
        String::from_utf8_lossy(&k_out.stderr)
    );

    let p_out = Command::new(&py_exe)
        .args([
            "-m",
            "pytest",
            "--doctest-modules",
            "--junitxml",
            pytest_xml.to_str().unwrap(),
            "--junit-prefix=pfx",
            "-o",
            "junit_family=legacy",
            "-o",
            "junit_suite_name=parity",
        ])
        .current_dir(d)
        .output()
        .unwrap();
    assert_eq!(
        p_out.status.code(),
        Some(0),
        "pytest failed:\n{}\n{}",
        String::from_utf8_lossy(&p_out.stdout),
        String::from_utf8_lossy(&p_out.stderr)
    );

    let (k_suite, k_props, k_cases) = parse_testcases(&fs::read_to_string(&kyto_xml).unwrap());
    let (p_suite, p_props, p_cases) = parse_testcases(&fs::read_to_string(&pytest_xml).unwrap());
    assert_eq!(k_suite, p_suite);
    assert_eq!(k_props, p_props);

    let normalize = |mut cases: Vec<ParsedTestCase>| -> BTreeMap<(String, String), ParsedTestCase> {
        for c in &mut cases {
            if let Some(ref mut f) = c.file {
                *f = f.replace('\\', "/");
            }
        }
        cases
            .into_iter()
            .map(|c| ((c.classname.clone(), c.name.clone()), c))
            .collect()
    };
    assert_eq!(normalize(k_cases), normalize(p_cases));

    // `kyto --verify -o junit_family=legacy` matches pytest too.
    let v_out = Command::new(kyto_bin())
        .args([
            "--verify",
            "--python",
            &py_exe,
            "--no-fallback",
            "--color=no",
            "-o",
            "junit_family=legacy",
        ])
        .current_dir(d)
        .output()
        .unwrap();
    assert_eq!(
        v_out.status.code(),
        Some(0),
        "kyto --verify failed:\n{}\n{}",
        String::from_utf8_lossy(&v_out.stdout),
        String::from_utf8_lossy(&v_out.stderr)
    );
}
