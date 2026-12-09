//! `kyto --verify`: run the tests with kyto, then with pytest, and compare every test outcome.
//!
//! Both runs are child processes that write JUnit XML; this module compares the two reports.
//! A project that kyto hands to pytest anyway has nothing to compare.

use anyhow::{Context, Result};
use quick_xml::events::{BytesStart, Event};
use quick_xml::{Reader, XmlVersion};
use std::collections::{BTreeMap, BTreeSet};
use std::fmt::{self, Write as _};
use std::fs::{self, File};
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::time::{Duration, Instant};

use crate::cli::{Cli, FallbackMode};
use crate::exit_code;
use crate::fallback::{
    IN_FALLBACK_ENV, PytestInvocation, build_pytest_args, resolve_pytest_invocation,
};
use crate::worker::ResolvedPython;

/// Exit code when at least one test outcome differs.
pub const EXIT_DIFFERENT: i32 = 1;

const FALLBACK_MARKER: &str = "kyto: falling back to pytest";

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub enum Outcome {
    Passed,
    Skipped,
    Xfailed,
    Failed,
    Error,
}

impl fmt::Display for Outcome {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(match self {
            Outcome::Passed => "passed",
            Outcome::Skipped => "skipped",
            Outcome::Xfailed => "xfailed",
            Outcome::Failed => "failed",
            Outcome::Error => "error",
        })
    }
}

/// Test id (`classname::name`, as in JUnit XML) -> outcome.
pub type Outcomes = BTreeMap<String, Outcome>;

/// One test whose outcome differs. `None` means the runner did not report the test.
#[derive(Debug, PartialEq, Eq)]
pub struct Difference {
    pub test: String,
    pub kyto: Option<Outcome>,
    pub pytest: Option<Outcome>,
}

pub fn run(cli: &Cli, python: Option<&ResolvedPython>, mode: FallbackMode) -> Result<i32> {
    let args = child_args(&cli.raw_args);
    let self_exe = std::env::current_exe().context("cannot locate the kyto executable")?;

    match mode {
        FallbackMode::Always => {
            println!(
                "kyto --verify: fallback mode is 'always', so kyto runs pytest itself. Nothing to compare."
            );
            return Ok(exit_code::OK);
        }
        FallbackMode::Auto => {
            if let Some(code) = check_runs_natively(&self_exe, &args)? {
                return Ok(code);
            }
        }
        FallbackMode::Never => {}
    }

    let pytest = match resolve_pytest_invocation(python, false) {
        Ok(inv) => inv,
        Err(msg) => {
            eprintln!("kyto: error: {msg}");
            return Ok(exit_code::INTERRUPTED_OR_ERROR);
        }
    };

    let dir = scratch_dir()?;
    println!("kyto --verify: running the tests with kyto, then with pytest\n");

    let kyto_run = run_child(Command::new(&self_exe), &args, &dir, "kyto")?;
    let kyto_log = fs::read_to_string(&kyto_run.log).unwrap_or_default();
    if kyto_log.contains(FALLBACK_MARKER) {
        println!("kyto handed this run to pytest at import time. Nothing to compare.");
        println!(
            "Run `kyto doctor` for details, or `kyto --verify --no-fallback` to compare anyway."
        );
        let _ = fs::remove_dir_all(&dir);
        return Ok(exit_code::OK);
    }

    let pytest_cmd = match pytest {
        PytestInvocation::PythonModule(py) => {
            let mut c = Command::new(py);
            c.args(["-m", "pytest"]);
            c
        }
        PytestInvocation::Executable(bin) => Command::new(bin),
    };
    let pytest_args = build_pytest_args(&args);
    let pytest_run = run_child(pytest_cmd, &pytest_args, &dir, "pytest")?;

    let mut text = String::new();
    let _ = writeln!(text, "{}", kyto_run.summary_row());
    let _ = writeln!(text, "{}\n", pytest_run.summary_row());

    let (kyto_res, pytest_res) = (read_junit(&kyto_run.xml), read_junit(&pytest_run.xml));
    let (kyto_outcomes, pytest_outcomes) = match (kyto_res, pytest_res) {
        (Ok(k), Ok(p)) => (k, p),
        (k, p) => {
            for (run, res) in [(&kyto_run, k), (&pytest_run, p)] {
                if let Err(err) = res {
                    let _ = writeln!(text, "{} wrote no report: {err:#}", run.name);
                    let _ = writeln!(text, "{}", tail(&run.log, 15));
                }
            }
            let _ = writeln!(text, "Logs: {}", dir.display());
            print!("{text}");
            return Ok(exit_code::INTERRUPTED_OR_ERROR);
        }
    };

    let diffs = compare(&kyto_outcomes, &pytest_outcomes);
    let total = kyto_outcomes
        .keys()
        .chain(pytest_outcomes.keys())
        .collect::<BTreeSet<_>>()
        .len();
    text.push_str(&render_diffs(&diffs, total));
    if diffs.is_empty() {
        let _ = fs::remove_dir_all(&dir);
    } else {
        let _ = writeln!(text, "Logs: {}", dir.display());
    }
    print!("{text}");
    Ok(if diffs.is_empty() {
        exit_code::OK
    } else {
        EXIT_DIFFERENT
    })
}

/// Tests whose outcome differs, or that only one runner reported, sorted by test id.
pub fn compare(kyto: &Outcomes, pytest: &Outcomes) -> Vec<Difference> {
    let tests: BTreeSet<&String> = kyto.keys().chain(pytest.keys()).collect();
    tests
        .into_iter()
        .filter_map(|t| {
            let (k, p) = (kyto.get(t).copied(), pytest.get(t).copied());
            (k != p).then(|| Difference {
                test: t.clone(),
                kyto: k,
                pytest: p,
            })
        })
        .collect()
}

pub fn render_diffs(diffs: &[Difference], total: usize) -> String {
    let mut out = String::new();
    if diffs.is_empty() {
        let _ = writeln!(out, "Result: all {} match", plural(total, "test outcome"));
        return out;
    }
    let width = diffs.iter().map(|d| d.test.len()).max().unwrap_or(0);
    let _ = writeln!(out, "Differences:");
    let show = |o: Option<Outcome>| o.map_or("not run".to_string(), |o| o.to_string());
    for d in diffs {
        let _ = writeln!(
            out,
            "  {:<width$}  kyto: {:<8} pytest: {}",
            d.test,
            show(d.kyto),
            show(d.pytest)
        );
    }
    let _ = writeln!(
        out,
        "\nResult: {} of {} differ",
        diffs.len(),
        plural(total, "test")
    );
    out
}

/// Parse a JUnit XML report (pytest's or kyto's) into test outcomes.
/// A test reported twice keeps its worse outcome.
pub fn parse_junit(xml: &str) -> Result<Outcomes> {
    let mut reader = Reader::from_str(xml);
    let mut outcomes = Outcomes::new();
    let mut current: Option<(String, Outcome)> = None;
    loop {
        match reader.read_event().context("invalid JUnit XML")? {
            Event::Start(e) if e.name().as_ref() == "testcase" => {
                current = Some((test_id(&e)?, Outcome::Passed));
            }
            Event::Empty(e) if e.name().as_ref() == "testcase" => {
                record(&mut outcomes, test_id(&e)?, Outcome::Passed);
            }
            Event::Start(e) | Event::Empty(e) => {
                if let Some((_, outcome)) = current.as_mut()
                    && let Some(o) = child_outcome(&e)?
                {
                    *outcome = (*outcome).max(o);
                }
            }
            Event::End(e) if e.name().as_ref() == "testcase" => {
                if let Some((id, outcome)) = current.take() {
                    record(&mut outcomes, id, outcome);
                }
            }
            Event::Eof => break,
            _ => {}
        }
    }
    Ok(outcomes)
}

/// The run's arguments without `--verify` and without the user's `--junitxml`
/// (each run writes its own report).
fn child_args(raw_args: &[String]) -> Vec<String> {
    let mut out = Vec::with_capacity(raw_args.len());
    let mut iter = raw_args.iter();
    while let Some(tok) = iter.next() {
        if tok == "--" {
            out.push(tok.clone());
            out.extend(iter.cloned());
            break;
        }
        match tok.as_str() {
            "--verify" => {}
            "--junitxml" | "--junit-xml" => {
                iter.next();
            }
            t if t.starts_with("--junitxml=") || t.starts_with("--junit-xml=") => {}
            _ => out.push(tok.clone()),
        }
    }
    out
}

/// Run `kyto doctor` with the same arguments. `None` when kyto runs natively; otherwise the
/// exit code `--verify` returns after printing why there is nothing to compare.
fn check_runs_natively(self_exe: &Path, args: &[String]) -> Result<Option<i32>> {
    let out = Command::new(self_exe)
        .arg("doctor")
        .args(args)
        .stdin(Stdio::null())
        .output()
        .context("failed to run `kyto doctor`")?;
    let stdout = String::from_utf8_lossy(&out.stdout);
    match out.status.code() {
        Some(0) => Ok(None),
        Some(crate::doctor::EXIT_FALLBACK) => {
            let why = stdout
                .lines()
                .find_map(|l| l.trim_start().strip_prefix("Why:"))
                .map(str::trim)
                .unwrap_or("see `kyto doctor`");
            println!("kyto --verify: kyto falls back to pytest here ({why}). Nothing to compare.");
            println!("Run `kyto --verify --no-fallback` to compare kyto's native run anyway.");
            Ok(Some(exit_code::OK))
        }
        code => {
            print!("{stdout}");
            eprint!("{}", String::from_utf8_lossy(&out.stderr));
            Ok(Some(code.unwrap_or(exit_code::INTERRUPTED_OR_ERROR)))
        }
    }
}

struct ChildRun {
    name: &'static str,
    code: Option<i32>,
    elapsed: Duration,
    xml: PathBuf,
    log: PathBuf,
}

impl ChildRun {
    fn summary_row(&self) -> String {
        let code = self
            .code
            .map_or("killed".to_string(), |c| format!("exit {c}"));
        format!(
            "  {:<7} {:>8.2}s  {code}",
            self.name,
            self.elapsed.as_secs_f64()
        )
    }
}

/// Run one test runner with its output in `<dir>/<name>.log` and its report in `<dir>/<name>.xml`.
fn run_child(
    mut cmd: Command,
    args: &[String],
    dir: &Path,
    name: &'static str,
) -> Result<ChildRun> {
    let xml = dir.join(format!("{name}.xml"));
    let log = dir.join(format!("{name}.log"));
    let log_file = File::create(&log)?;
    // The report flag goes before any `--`, so it is never read as a test path.
    let split = args.iter().position(|a| a == "--").unwrap_or(args.len());
    cmd.args(&args[..split])
        .arg(format!("--junitxml={}", xml.display()))
        .args(&args[split..])
        .stdin(Stdio::null())
        .stdout(log_file.try_clone()?)
        .stderr(log_file);
    if name == "pytest" {
        // Guards against `pytest` resolving back to kyto.
        cmd.env(IN_FALLBACK_ENV, "1");
    }
    let start = Instant::now();
    let status = cmd
        .status()
        .with_context(|| format!("failed to launch {name}"))?;
    Ok(ChildRun {
        name,
        code: status.code(),
        elapsed: start.elapsed(),
        xml,
        log,
    })
}

fn read_junit(path: &Path) -> Result<Outcomes> {
    let xml =
        fs::read_to_string(path).with_context(|| format!("cannot read {}", path.display()))?;
    parse_junit(&xml)
}

fn test_id(e: &BytesStart) -> Result<String> {
    let classname = attr(e, "classname")?.unwrap_or_default();
    let name = attr(e, "name")?.unwrap_or_default();
    Ok(if classname.is_empty() {
        name
    } else {
        format!("{classname}::{name}")
    })
}

fn child_outcome(e: &BytesStart) -> Result<Option<Outcome>> {
    Ok(match e.name().as_ref() {
        "failure" => Some(Outcome::Failed),
        "error" => Some(Outcome::Error),
        "skipped" => Some(if attr(e, "type")?.as_deref() == Some("pytest.xfail") {
            Outcome::Xfailed
        } else {
            Outcome::Skipped
        }),
        _ => None,
    })
}

fn attr(e: &BytesStart, key: &str) -> Result<Option<String>> {
    match e.try_get_attribute(key)? {
        Some(a) => Ok(Some(
            a.normalized_value(XmlVersion::Implicit1_0)?.into_owned(),
        )),
        None => Ok(None),
    }
}

fn record(outcomes: &mut Outcomes, id: String, outcome: Outcome) {
    let slot = outcomes.entry(id).or_insert(outcome);
    *slot = (*slot).max(outcome);
}

fn scratch_dir() -> Result<PathBuf> {
    let nanos = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.subsec_nanos())
        .unwrap_or(0);
    let dir = std::env::temp_dir().join(format!("kyto-verify-{}-{nanos}", std::process::id()));
    fs::create_dir_all(&dir).with_context(|| format!("cannot create {}", dir.display()))?;
    Ok(dir)
}

fn tail(path: &Path, lines: usize) -> String {
    let text = fs::read_to_string(path).unwrap_or_default();
    let all: Vec<&str> = text.lines().collect();
    all[all.len().saturating_sub(lines)..].join("\n")
}

fn plural(n: usize, word: &str) -> String {
    if n == 1 {
        format!("{n} {word}")
    } else {
        format!("{n} {word}s")
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn s(v: &[&str]) -> Vec<String> {
        v.iter().map(|x| x.to_string()).collect()
    }

    #[test]
    fn parses_pytest_junit_outcomes() {
        let xml = r#"<?xml version="1.0" encoding="utf-8"?>
<testsuites><testsuite name="pytest" errors="1" failures="1" skipped="2" tests="6">
<testcase classname="tests.test_a" name="test_pass" time="0.001" />
<testcase classname="tests.test_a" name="test_fail[a&amp;b]" time="0.001"><failure message="assert 0">x</failure></testcase>
<testcase classname="tests.test_a.TestC" name="test_skip" time="0"><skipped type="pytest.skip" message="no">s</skipped></testcase>
<testcase classname="tests.test_a" name="test_xfail" time="0"><skipped type="pytest.xfail" message="" /></testcase>
<testcase classname="tests.test_a" name="test_teardown" time="0"><error message="failed on teardown">e</error></testcase>
<testcase classname="tests.test_a" name="test_out" time="0"><system-out>hi</system-out></testcase>
<testcase classname="" name="tests.test_bad" time="0"><error message="collection failure">e</error></testcase>
</testsuite></testsuites>"#;
        let got = parse_junit(xml).unwrap();
        let want: Outcomes = [
            ("tests.test_a::test_pass", Outcome::Passed),
            ("tests.test_a::test_fail[a&b]", Outcome::Failed),
            ("tests.test_a.TestC::test_skip", Outcome::Skipped),
            ("tests.test_a::test_xfail", Outcome::Xfailed),
            ("tests.test_a::test_teardown", Outcome::Error),
            ("tests.test_a::test_out", Outcome::Passed),
            ("tests.test_bad", Outcome::Error),
        ]
        .into_iter()
        .map(|(k, v)| (k.to_string(), v))
        .collect();
        assert_eq!(got, want);
    }

    #[test]
    fn duplicate_test_keeps_worse_outcome() {
        let xml = r#"<testsuite><testcase classname="m" name="t" />
<testcase classname="m" name="t"><failure message="x" /></testcase>
<testcase classname="m" name="t" /></testsuite>"#;
        assert_eq!(parse_junit(xml).unwrap()["m::t"], Outcome::Failed);
    }

    #[test]
    fn invalid_xml_is_an_error() {
        assert!(
            parse_junit("<testsuite><testcase classname=\"m\" name=\"t\"></testsuite>").is_err()
        );
    }

    #[test]
    fn compare_reports_changed_and_one_sided_tests() {
        let k: Outcomes = [
            ("a", Outcome::Passed),
            ("b", Outcome::Failed),
            ("c", Outcome::Passed),
        ]
        .into_iter()
        .map(|(k, v)| (k.to_string(), v))
        .collect();
        let p: Outcomes = [
            ("a", Outcome::Passed),
            ("b", Outcome::Passed),
            ("d", Outcome::Skipped),
        ]
        .into_iter()
        .map(|(k, v)| (k.to_string(), v))
        .collect();
        let diffs = compare(&k, &p);
        assert_eq!(
            diffs,
            vec![
                Difference {
                    test: "b".into(),
                    kyto: Some(Outcome::Failed),
                    pytest: Some(Outcome::Passed)
                },
                Difference {
                    test: "c".into(),
                    kyto: Some(Outcome::Passed),
                    pytest: None
                },
                Difference {
                    test: "d".into(),
                    kyto: None,
                    pytest: Some(Outcome::Skipped)
                },
            ]
        );
        let text = render_diffs(&diffs, 4);
        assert!(text.contains("b  kyto: failed   pytest: passed"), "{text}");
        assert!(text.contains("c  kyto: passed   pytest: not run"), "{text}");
        assert!(text.contains("Result: 3 of 4 tests differ"), "{text}");
        assert_eq!(render_diffs(&[], 1), "Result: all 1 test outcome match\n");
    }

    #[test]
    fn child_args_drop_verify_and_junitxml() {
        assert_eq!(
            child_args(&s(&[
                "-v",
                "--verify",
                "--junitxml",
                "out.xml",
                "--junit-xml=o2.xml",
                "-k",
                "x",
                "--",
                "--verify",
            ])),
            s(&["-v", "-k", "x", "--", "--verify"])
        );
    }
}
