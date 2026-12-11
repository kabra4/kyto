//! Result types returned by worker runs and collection, plus synthetic timeout/crash records.

use std::collections::HashMap;

use crate::exit_code;
use crate::protocol::{FixtureInfo, LogReportRecord, TestOutcome, TestResultRecord, WarningRecord};

#[derive(Debug, Clone)]
pub struct RunOutcome {
    pub python_version: String,
    pub pytest_version: Option<String>,
    pub results: Vec<TestResultRecord>,
    pub warnings: Vec<WarningRecord>,
    pub runtime_deselected: usize,
    pub hit_maxfail: bool,
    pub interrupted: bool,
    /// Text written by `pytest_terminal_summary` hooks.
    pub terminal_summary: String,
    /// Suite-level JUnit properties recorded via `record_testsuite_property`.
    pub testsuite_properties: Vec<(String, String)>,
    /// Override returned when `pytest_sessionfinish` modified `session.exitstatus`.
    pub exitstatus_override: Option<i32>,
}

/// Compute pytest's session exit code from accumulated test results.
pub(super) fn compute_exitstatus(results: &[TestResultRecord], interrupted: bool) -> i32 {
    if interrupted {
        return exit_code::INTERRUPTED_OR_ERROR;
    }
    let non_subtest_count = results.iter().filter(|r| !r.is_subtest).count();
    if non_subtest_count == 0 {
        return exit_code::NO_TESTS_COLLECTED;
    }
    let has_collect_err = results
        .iter()
        .any(|r| r.phase == "collect" && r.outcome == TestOutcome::Error);
    if has_collect_err && !results.iter().any(|r| r.phase != "collect") {
        return exit_code::INTERRUPTED_OR_ERROR;
    }
    if results.iter().any(|r| r.outcome.is_failure()) {
        return exit_code::TESTS_FAILED;
    }
    exit_code::OK
}

/// Build a synthetic `LogReportRecord` for host-generated crash/timeout records so controller-side
/// `pytest_runtest_logreport` hooks observe them too.
pub(super) fn make_synthetic_log_report(rec: &TestResultRecord) -> LogReportRecord {
    let fspath = rec
        .nodeid
        .split("::")
        .next()
        .unwrap_or(&rec.nodeid)
        .to_string();
    LogReportRecord {
        nodeid: rec.nodeid.clone(),
        location: (fspath, None, rec.nodeid.clone()),
        keywords: HashMap::new(),
        outcome: "failed".to_string(),
        longrepr: rec.longrepr.clone(),
        when: rec.phase.clone(),
        duration: rec.duration_ms / 1000.0,
        user_properties: Vec::new(),
        sections: rec.sections.clone(),
        wasxfail: None,
        capstdout: rec.stdout.clone(),
        capstderr: rec.stderr.clone(),
        caplog: rec.caplog.clone(),
        message: rec.message.clone(),
        reason: rec.reason.clone(),
        extras: Vec::new(),
    }
}

/// Results handed to `pytest_terminal_summary` as `terminalreporter.stats` (subtests left out).
pub(super) fn summary_results(results: &[TestResultRecord]) -> Vec<TestResultRecord> {
    results.iter().filter(|r| !r.is_subtest).cloned().collect()
}

#[derive(Debug, Clone)]
pub struct DynamicCollectionResult {
    pub rel_path: String,
    pub nodeids: Vec<String>,
    pub deselected: usize,
    pub error: Option<String>,
}

#[derive(Debug, Clone)]
pub struct SessionCollectionResult {
    pub nodeids: Vec<String>,
    pub deselected: usize,
    pub errors: Vec<(String, String)>,
    pub exitstatus_override: Option<i32>,
}

#[derive(Debug, Clone, Default)]
pub struct FixtureListing {
    pub fixtures: Vec<FixtureInfo>,
    pub errors: Vec<(String, String)>,
}

#[derive(Debug, Clone)]
pub struct ParsedCustomOptions {
    pub ok: bool,
    pub error: Option<String>,
    pub consumed_args: Vec<String>,
    pub remaining_targets: Vec<String>,
}

pub(super) fn make_timeout_record(nodeid: &str, limit_secs: f64) -> TestResultRecord {
    TestResultRecord {
        nodeid: nodeid.to_string(),
        outcome: TestOutcome::Failed,
        duration_ms: limit_secs * 1000.0,
        setup_duration_ms: 0.0,
        teardown_duration_ms: 0.0,
        phase: "call".into(),
        message: format!("TimeoutError: test exceeded {:.2}s timeout", limit_secs),
        longrepr: format!(
            "Failed: Timeout (> {:.2}s) while running {}",
            limit_secs, nodeid
        ),
        stdout: String::new(),
        stderr: String::new(),
        caplog: String::new(),
        reruns: 0,
        reason: None,
        location: None,
        is_subtest: false,
        subtest_context: None,
        subtest_passed_count: 0,
        user_properties: Vec::new(),
        xml_attributes: Vec::new(),
        sections: Vec::new(),
        report_extras: Vec::new(),
    }
}

pub(super) fn make_crash_record(nodeid: &str) -> TestResultRecord {
    TestResultRecord {
        nodeid: nodeid.to_string(),
        outcome: TestOutcome::Error,
        duration_ms: 0.0,
        setup_duration_ms: 0.0,
        teardown_duration_ms: 0.0,
        phase: "call".into(),
        message: "WorkerCrashed: Python worker exited unexpectedly".into(),
        longrepr: format!(
            "Worker process exited unexpectedly while running {}",
            nodeid
        ),
        stdout: String::new(),
        stderr: String::new(),
        caplog: String::new(),
        reruns: 0,
        reason: None,
        location: None,
        is_subtest: false,
        subtest_context: None,
        subtest_passed_count: 0,
        user_properties: Vec::new(),
        xml_attributes: Vec::new(),
        sections: Vec::new(),
        report_extras: Vec::new(),
    }
}
