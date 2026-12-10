//! JUnit XML report writer (`xunit2` default, plus `legacy` / `xunit1` schema support).

use anyhow::{Context, Result};
use std::fmt::Write as _;
use std::fs;
use std::path::Path;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use crate::cli::Cli;
use crate::config::KytoConfig;
use crate::protocol::{TestOutcome, TestResultRecord};

/// JUnit XML schema family (`junit_family` ini option).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum JunitFamily {
    /// `legacy` or `xunit1`: emits `file`, `line` (0-based), and custom `record_xml_attribute`
    /// attributes on `<testcase>`.
    Legacy,
    /// `xunit2` (pytest default): strict base attributes (`classname`, `name`, `time`) only.
    #[default]
    Xunit2,
}

impl JunitFamily {
    pub fn parse_str(s: &str) -> Option<Self> {
        match s.trim() {
            "legacy" | "xunit1" => Some(Self::Legacy),
            "xunit2" => Some(Self::Xunit2),
            _ => None,
        }
    }

    pub fn as_str(self) -> &'static str {
        match self {
            Self::Legacy => "xunit1",
            Self::Xunit2 => "xunit2",
        }
    }
}

/// Captured output inclusion mode (`junit_logging` ini option).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum JunitLogging {
    /// Unset in config: emit `<system-out>` / `<system-err>` when captured stdout/stderr is non-empty.
    #[default]
    Default,
    No,
    Log,
    SystemOut,
    SystemErr,
    OutErr,
    All,
}

impl JunitLogging {
    pub fn parse_str(s: &str) -> Option<Self> {
        match s.trim() {
            "no" => Some(Self::No),
            "log" => Some(Self::Log),
            "system-out" => Some(Self::SystemOut),
            "system-err" => Some(Self::SystemErr),
            "out-err" => Some(Self::OutErr),
            "all" => Some(Self::All),
            _ => None,
        }
    }
}

/// Duration calculation mode (`junit_duration_report` ini option).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum JunitDurationReport {
    #[default]
    Total,
    Call,
}

impl JunitDurationReport {
    pub fn parse_str(s: &str) -> Option<Self> {
        match s.trim() {
            "total" => Some(Self::Total),
            "call" => Some(Self::Call),
            _ => None,
        }
    }
}

/// Resolved JUnit XML options from CLI and config (`-o` overrides already applied).
#[derive(Debug, Clone)]
pub struct JunitOptions {
    pub family: JunitFamily,
    /// Raw configured family string (`"legacy"`, `"xunit1"`, or `"xunit2"`), used for warnings.
    pub raw_family: String,
    pub suite_name: String,
    pub prefix: Option<String>,
    pub logging: JunitLogging,
    pub log_passing_tests: bool,
    pub duration_report: JunitDurationReport,
}

impl Default for JunitOptions {
    fn default() -> Self {
        Self {
            family: JunitFamily::Xunit2,
            raw_family: "xunit2".to_string(),
            suite_name: "kyto".to_string(),
            prefix: None,
            logging: JunitLogging::Default,
            log_passing_tests: true,
            duration_report: JunitDurationReport::Total,
        }
    }
}

impl JunitOptions {
    pub fn from_cli_and_config(
        cli: &Cli,
        config: &KytoConfig,
    ) -> std::result::Result<Self, String> {
        let (family, raw_family) = match config.junit_family.as_deref() {
            None => (JunitFamily::Xunit2, "xunit2".to_string()),
            Some(raw) => match JunitFamily::parse_str(raw) {
                Some(f) => (f, raw.trim().to_string()),
                None => {
                    return Err(format!(
                        "invalid junit_family {raw:?} (expected one of legacy, xunit1, xunit2)"
                    ));
                }
            },
        };

        let suite_name = config
            .junit_suite_name
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .unwrap_or("kyto")
            .to_string();

        let prefix = cli
            .junit_prefix
            .as_deref()
            .filter(|s| !s.is_empty())
            .map(ToString::to_string);

        let logging = match config.junit_logging.as_deref() {
            None => JunitLogging::Default,
            Some(raw) => JunitLogging::parse_str(raw).ok_or_else(|| {
                format!(
                    "invalid junit_logging {raw:?} (expected one of no, log, system-out, system-err, out-err, all)"
                )
            })?,
        };

        let duration_report = match config.junit_duration_report.as_deref() {
            None => JunitDurationReport::Total,
            Some(raw) => JunitDurationReport::parse_str(raw).ok_or_else(|| {
                format!("invalid junit_duration_report {raw:?} (expected one of total, call)")
            })?,
        };

        Ok(Self {
            family,
            raw_family,
            suite_name,
            prefix,
            logging,
            log_passing_tests: config.junit_log_passing_tests,
            duration_report,
        })
    }
}

pub fn write_junit_xml(
    path: &Path,
    results: &[TestResultRecord],
    testsuite_properties: &[(String, String)],
    elapsed: Duration,
    options: &JunitOptions,
) -> Result<()> {
    if let Some(parent) = path.parent() {
        if !parent.as_os_str().is_empty() {
            fs::create_dir_all(parent)?;
        }
    }

    let xml = render_junit_xml(results, testsuite_properties, elapsed, options);

    fs::write(path, xml)
        .with_context(|| format!("failed to write JUnit XML to {}", path.display()))?;
    Ok(())
}

pub fn render_junit_xml(
    results: &[TestResultRecord],
    testsuite_properties: &[(String, String)],
    elapsed: Duration,
    options: &JunitOptions,
) -> String {
    let parent_results: Vec<&TestResultRecord> = results.iter().filter(|r| !r.is_subtest).collect();
    let total = parent_results.len();
    let failures = parent_results
        .iter()
        .filter(|r| r.outcome == TestOutcome::Failed)
        .count();
    let errors = parent_results
        .iter()
        .filter(|r| r.outcome == TestOutcome::Error)
        .count();
    let skipped = parent_results
        .iter()
        .filter(|r| matches!(r.outcome, TestOutcome::Skipped | TestOutcome::Xfailed))
        .count();

    let timestamp = format_utc_timestamp(SystemTime::now());
    let hostname = std::env::var("HOSTNAME")
        .or_else(|_| std::env::var("COMPUTERNAME"))
        .ok()
        .filter(|s| !s.is_empty());

    let mut xml = String::with_capacity(parent_results.len() * 256 + 256);
    xml.push_str("<?xml version=\"1.0\" encoding=\"utf-8\"?>\n");
    xml.push_str("<testsuites>\n");
    let _ = write!(
        xml,
        "  <testsuite name=\"{}\" tests=\"{total}\" errors=\"{errors}\" failures=\"{failures}\" skipped=\"{skipped}\" time=\"{:.6}\" timestamp=\"{}\"",
        xml_escape(&options.suite_name),
        elapsed.as_secs_f64(),
        xml_escape(&timestamp),
    );
    if let Some(ref host) = hostname {
        let _ = write!(xml, " hostname=\"{}\"", xml_escape(host));
    }
    xml.push_str(">\n");

    if !testsuite_properties.is_empty() {
        xml.push_str("    <properties>\n");
        for (k, v) in testsuite_properties {
            let _ = writeln!(
                xml,
                "      <property name=\"{}\" value=\"{}\" />",
                xml_escape(k),
                xml_escape(v),
            );
        }
        xml.push_str("    </properties>\n");
    }

    for rec in parent_results {
        let (classname, name) = split_junit_names(&rec.nodeid, options.prefix.as_deref());
        let time_s = match options.duration_report {
            JunitDurationReport::Total => {
                (rec.setup_duration_ms + rec.duration_ms + rec.teardown_duration_ms) / 1000.0
            }
            JunitDurationReport::Call => rec.duration_ms / 1000.0,
        };

        let mut attrs: Vec<(String, String)> = Vec::with_capacity(6);
        attrs.push(("classname".to_string(), classname));
        attrs.push(("name".to_string(), name));

        if options.family == JunitFamily::Legacy {
            let (file, line_0based) = extract_junit_location(rec);
            if let Some(f) = file {
                attrs.push(("file".to_string(), f));
            }
            if let Some(l) = line_0based {
                attrs.push(("line".to_string(), l.to_string()));
            }
            // User-defined XML attributes via `record_xml_attribute` (only permitted in legacy/xunit1).
            for (k, v) in &rec.xml_attributes {
                if let Some(existing) = attrs.iter_mut().find(|(ek, _)| ek == k) {
                    existing.1 = v.clone();
                } else {
                    attrs.push((k.clone(), v.clone()));
                }
            }
        }

        // `time` always emitted on `<testcase>`.
        if let Some(existing) = attrs.iter_mut().find(|(ek, _)| ek == "time") {
            existing.1 = format!("{time_s:.6}");
        } else {
            attrs.push(("time".to_string(), format!("{time_s:.6}")));
        }

        let (sys_out, sys_err) = collect_captured_output(rec, options);
        let has_outcome = !matches!(rec.outcome, TestOutcome::Passed | TestOutcome::Xpassed);
        let has_children = !rec.user_properties.is_empty()
            || has_outcome
            || sys_out.is_some()
            || sys_err.is_some();

        xml.push_str("    <testcase");
        for (k, v) in &attrs {
            let _ = write!(xml, " {k}=\"{}\"", xml_escape(v));
        }

        if !has_children {
            xml.push_str(" />\n");
            continue;
        }
        xml.push_str(">\n");

        if !rec.user_properties.is_empty() {
            xml.push_str("      <properties>\n");
            for (k, v) in &rec.user_properties {
                let _ = writeln!(
                    xml,
                    "        <property name=\"{}\" value=\"{}\" />",
                    xml_escape(k),
                    xml_escape(v),
                );
            }
            xml.push_str("      </properties>\n");
        }

        match rec.outcome {
            TestOutcome::Failed => {
                let _ = writeln!(
                    xml,
                    "      <failure message=\"{}\">{}</failure>",
                    xml_escape(&rec.message),
                    xml_escape(&rec.longrepr)
                );
            }
            TestOutcome::Error => {
                let _ = writeln!(
                    xml,
                    "      <error message=\"{}\">{}</error>",
                    xml_escape(&rec.message),
                    xml_escape(&rec.longrepr)
                );
            }
            TestOutcome::Skipped => {
                let msg = rec.reason.as_deref().unwrap_or(&rec.message);
                if let Some(ref loc) = rec.location {
                    let details = format!("{loc}: {msg}");
                    let _ = writeln!(
                        xml,
                        "      <skipped type=\"pytest.skip\" message=\"{}\">{}</skipped>",
                        xml_escape(msg),
                        xml_escape(&details)
                    );
                } else {
                    let _ = writeln!(
                        xml,
                        "      <skipped type=\"pytest.skip\" message=\"{}\" />",
                        xml_escape(msg)
                    );
                }
            }
            TestOutcome::Xfailed => {
                let msg = rec.reason.as_deref().unwrap_or(&rec.message);
                let _ = writeln!(
                    xml,
                    "      <skipped type=\"pytest.xfail\" message=\"{}\" />",
                    xml_escape(msg)
                );
            }
            TestOutcome::Passed | TestOutcome::Xpassed => {}
        }

        if let Some(out) = sys_out {
            let _ = writeln!(xml, "      <system-out>{}</system-out>", xml_escape(&out));
        }
        if let Some(err) = sys_err {
            let _ = writeln!(xml, "      <system-err>{}</system-err>", xml_escape(&err));
        }
        xml.push_str("    </testcase>\n");
    }

    xml.push_str("  </testsuite>\n");
    xml.push_str("</testsuites>\n");
    xml
}

/// Extract `(file, 0-based line)` for `junit_family=legacy` / `xunit1`.
///
/// `rec.location` stores `"rel_path:1based_line"` (matching terminal/GitHub reporting).
/// Pytest's `junit_family=legacy` / `xunit1` emits 0-based line numbers matching `report.location[1]`.
fn extract_junit_location(rec: &TestResultRecord) -> (Option<String>, Option<usize>) {
    if let Some(ref loc) = rec.location {
        if let Some((path_part, line_str)) = loc.rsplit_once(':') {
            if let Ok(line_1based) = line_str.parse::<usize>() {
                if !path_part.is_empty() {
                    return (
                        Some(path_part.replace('\\', "/")),
                        Some(line_1based.saturating_sub(1)),
                    );
                }
            }
        }
    }
    // Fallback to the file part of `nodeid` (e.g. collection errors with `location: None`).
    let file_part = rec.nodeid.split("::").next().unwrap_or("").trim();
    if file_part.is_empty() {
        (None, None)
    } else {
        (Some(file_part.replace('\\', "/")), None)
    }
}

fn collect_captured_output(
    rec: &TestResultRecord,
    options: &JunitOptions,
) -> (Option<String>, Option<String>) {
    if !options.log_passing_tests
        && matches!(rec.outcome, TestOutcome::Passed | TestOutcome::Xpassed)
    {
        return (None, None);
    }

    match options.logging {
        JunitLogging::No => (None, None),
        JunitLogging::Default => (
            (!rec.stdout.is_empty()).then(|| rec.stdout.clone()),
            (!rec.stderr.is_empty()).then(|| rec.stderr.clone()),
        ),
        JunitLogging::Log => {
            let out = (!rec.caplog.is_empty())
                .then(|| format_captured_section(" Captured Log ", &rec.caplog));
            (out, None)
        }
        JunitLogging::SystemOut => {
            let out = (!rec.stdout.is_empty())
                .then(|| format_captured_section(" Captured Out ", &rec.stdout));
            (out, None)
        }
        JunitLogging::SystemErr => {
            let err = (!rec.stderr.is_empty())
                .then(|| format_captured_section(" Captured Err ", &rec.stderr));
            (None, err)
        }
        JunitLogging::OutErr => (
            (!rec.stdout.is_empty())
                .then(|| format_captured_section(" Captured Out ", &rec.stdout)),
            (!rec.stderr.is_empty())
                .then(|| format_captured_section(" Captured Err ", &rec.stderr)),
        ),
        JunitLogging::All => {
            let mut combined_out = String::new();
            if !rec.caplog.is_empty() {
                combined_out.push_str(&format_captured_section(" Captured Log ", &rec.caplog));
            }
            if !rec.stdout.is_empty() {
                combined_out.push_str(&format_captured_section(" Captured Out ", &rec.stdout));
            }
            let out = (!combined_out.is_empty()).then_some(combined_out);
            let err = (!rec.stderr.is_empty())
                .then(|| format_captured_section(" Captured Err ", &rec.stderr));
            (out, err)
        }
    }
}

fn format_captured_section(header: &str, content: &str) -> String {
    let width = 80usize;
    let pad = width.saturating_sub(header.len());
    let left = pad / 2;
    let right = pad - left;
    let bar = format!("{}{}{}", "-".repeat(left), header, "-".repeat(right));
    format!("{bar}\n{content}\n")
}

/// Match pytest's `mangle_test_address`: split before `[` so params containing `::` stay in `name`,
/// convert the file path to dotted notation, strip trailing `.py`, and prepend optional prefix.
fn split_junit_names(nodeid: &str, prefix: Option<&str>) -> (String, String) {
    let (path_part, params) = match nodeid.find('[') {
        Some(idx) => (&nodeid[..idx], &nodeid[idx..]),
        None => (nodeid, ""),
    };
    let mut names: Vec<String> = path_part.split("::").map(ToString::to_string).collect();
    if let Some(first) = names.first_mut() {
        let normalized = first.replace('\\', "/");
        let without_py = normalized.strip_suffix(".py").unwrap_or(&normalized);
        *first = without_py.replace('/', ".");
    }
    if let Some(last) = names.last_mut() {
        last.push_str(params);
    }
    let name = names.pop().unwrap_or_else(|| nodeid.to_string());
    let mut classnames: Vec<String> = Vec::new();
    if let Some(p) = prefix.filter(|s| !s.is_empty()) {
        classnames.push(p.to_string());
    }
    classnames.extend(names);
    (classnames.join("."), name)
}

/// Format `SystemTime` as ISO-8601 UTC (`YYYY-MM-DDTHH:MM:SS.ffffff+00:00`).
fn format_utc_timestamp(now: SystemTime) -> String {
    let dur = now.duration_since(UNIX_EPOCH).unwrap_or_default();
    let total_secs = dur.as_secs();
    let micros = dur.subsec_micros();
    let days = (total_secs / 86_400) as i64;
    let secs_of_day = total_secs % 86_400;
    let hour = secs_of_day / 3600;
    let minute = (secs_of_day % 3600) / 60;
    let second = secs_of_day % 60;

    // Civil date from days since 1970-01-01 (Howard Hinnant's algorithm).
    let z = days + 719_468;
    let era = if z >= 0 { z } else { z - 146_096 } / 146_097;
    let doe = (z - era * 146_097) as u64;
    let yoe = (doe - doe / 1460 + doe / 36524 - doe / 146_096) / 365;
    let y = (yoe as i64) + era * 400;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = doy - (153 * mp + 2) / 5 + 1;
    let m = if mp < 10 { mp + 3 } else { mp - 9 };
    let year = if m <= 2 { y + 1 } else { y };

    format!("{year:04}-{m:02}-{d:02}T{hour:02}:{minute:02}:{second:02}.{micros:06}+00:00")
}

/// Escape XML special characters and replace illegal XML 1.0 characters visually (`#xNN`),
/// matching pytest's `bin_xml_escape`.
fn xml_escape(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    for ch in s.chars() {
        match ch {
            '&' => out.push_str("&amp;"),
            '<' => out.push_str("&lt;"),
            '>' => out.push_str("&gt;"),
            '"' => out.push_str("&quot;"),
            '\'' => out.push_str("&apos;"),
            '\t' | '\n' | '\r' => out.push(ch),
            c if is_illegal_xml_char(c) => {
                let code = c as u32;
                if code <= 0xFF {
                    let _ = write!(out, "#x{code:02X}");
                } else {
                    let _ = write!(out, "#x{code:04X}");
                }
            }
            c => out.push(c),
        }
    }
    out
}

fn is_illegal_xml_char(c: char) -> bool {
    let code = c as u32;
    code < 0x20 || code == 0x7F || code == 0xFFFE || code == 0xFFFF
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sample_record(nodeid: &str, outcome: TestOutcome) -> TestResultRecord {
        TestResultRecord {
            nodeid: nodeid.to_string(),
            outcome,
            duration_ms: 12.5,
            setup_duration_ms: 2.5,
            teardown_duration_ms: 5.0,
            phase: "call".to_string(),
            message: String::new(),
            longrepr: String::new(),
            stdout: String::new(),
            stderr: String::new(),
            caplog: String::new(),
            reruns: 0,
            reason: None,
            location: Some("sub/test_sample.py:4".to_string()),
            is_subtest: false,
            subtest_context: None,
            subtest_passed_count: 0,
            user_properties: Vec::new(),
            xml_attributes: Vec::new(),
            sections: Vec::new(),
            report_extras: Vec::new(),
        }
    }

    #[test]
    fn split_junit_names_matches_pytest_mangle_test_address() {
        assert_eq!(
            split_junit_names("test_a.py::test_x", None),
            ("test_a".into(), "test_x".into())
        );
        assert_eq!(
            split_junit_names("sub/pkg/test_a.py::Outer::Inner::test_x", None),
            ("sub.pkg.test_a.Outer.Inner".into(), "test_x".into())
        );
        assert_eq!(
            split_junit_names("sub/test_a.py::test_x[a::b]", None),
            ("sub.test_a".into(), "test_x[a::b]".into())
        );
        assert_eq!(
            split_junit_names("sub/test_a.py::test_x", Some("myproj")),
            ("myproj.sub.test_a".into(), "test_x".into())
        );
        assert_eq!(
            split_junit_names("sub/test_bad.py", None),
            ("".into(), "sub.test_bad".into())
        );
    }

    #[test]
    fn legacy_family_emits_file_line_and_custom_xml_attributes() {
        let mut rec = sample_record("sub/test_sample.py::test_top", TestOutcome::Passed);
        rec.user_properties.push(("prop_a".into(), "val_a".into()));
        rec.xml_attributes
            .push(("custom_attr".into(), "hello".into()));

        let legacy_opts = JunitOptions {
            family: JunitFamily::Legacy,
            raw_family: "legacy".into(),
            suite_name: "mysuite".into(),
            ..Default::default()
        };
        let legacy_xml = render_junit_xml(
            &[rec.clone()],
            &[("SUITE_KEY".into(), "suite_val".into())],
            Duration::from_millis(50),
            &legacy_opts,
        );
        assert!(
            legacy_xml.contains("<testsuite name=\"mysuite\" tests=\"1\""),
            "{legacy_xml}"
        );
        assert!(
            legacy_xml.contains("<property name=\"SUITE_KEY\" value=\"suite_val\" />"),
            "{legacy_xml}"
        );
        assert!(
            legacy_xml.contains(
                "<testcase classname=\"sub.test_sample\" name=\"test_top\" file=\"sub/test_sample.py\" line=\"3\" custom_attr=\"hello\" time=\"0.020000\">"
            ),
            "{legacy_xml}"
        );
        assert!(
            legacy_xml.contains("<property name=\"prop_a\" value=\"val_a\" />"),
            "{legacy_xml}"
        );

        // xunit2 omits `file`, `line`, and custom XML attributes, while keeping `<properties>`.
        let xunit2_opts = JunitOptions {
            family: JunitFamily::Xunit2,
            raw_family: "xunit2".into(),
            suite_name: "mysuite".into(),
            ..Default::default()
        };
        let xunit2_xml = render_junit_xml(&[rec], &[], Duration::from_millis(50), &xunit2_opts);
        assert!(
            xunit2_xml.contains(
                "<testcase classname=\"sub.test_sample\" name=\"test_top\" time=\"0.020000\">"
            ),
            "{xunit2_xml}"
        );
        assert!(!xunit2_xml.contains("file="), "{xunit2_xml}");
        assert!(!xunit2_xml.contains("line="), "{xunit2_xml}");
        assert!(!xunit2_xml.contains("custom_attr="), "{xunit2_xml}");
        assert!(
            xunit2_xml.contains("<property name=\"prop_a\" value=\"val_a\" />"),
            "{xunit2_xml}"
        );
    }

    #[test]
    fn junit_duration_report_and_logging_and_log_passing_tests() {
        let mut rec = sample_record("test_a.py::test_out", TestOutcome::Passed);
        rec.stdout = "hello out\n".into();
        rec.stderr = "hello err\n".into();
        rec.caplog = "INFO log msg\n".into();

        let call_only = JunitOptions {
            duration_report: JunitDurationReport::Call,
            logging: JunitLogging::All,
            log_passing_tests: true,
            ..Default::default()
        };
        let xml_all = render_junit_xml(&[rec.clone()], &[], Duration::from_secs(1), &call_only);
        assert!(xml_all.contains("time=\"0.012500\""), "{xml_all}");
        assert!(xml_all.contains("Captured Log"), "{xml_all}");
        assert!(xml_all.contains("INFO log msg"), "{xml_all}");
        assert!(xml_all.contains("Captured Out"), "{xml_all}");
        assert!(xml_all.contains("hello out"), "{xml_all}");
        assert!(xml_all.contains("<system-err>"), "{xml_all}");
        assert!(xml_all.contains("hello err"), "{xml_all}");

        let no_pass_logs = JunitOptions {
            logging: JunitLogging::All,
            log_passing_tests: false,
            ..Default::default()
        };
        let xml_quiet = render_junit_xml(&[rec], &[], Duration::from_secs(1), &no_pass_logs);
        assert!(!xml_quiet.contains("<system-out>"), "{xml_quiet}");
        assert!(!xml_quiet.contains("<system-err>"), "{xml_quiet}");
    }

    #[test]
    fn xml_escape_matches_bin_xml_escape() {
        assert_eq!(
            xml_escape("a<b>&\"'\x07\x08\x7f"),
            "a&lt;b&gt;&amp;&quot;&apos;#x07#x08#x7F"
        );
    }
}
