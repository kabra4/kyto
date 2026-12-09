//! JUnit XML report writer.

use anyhow::{Context, Result};
use std::fs;
use std::path::Path;
use std::time::Duration;

use crate::protocol::{TestOutcome, TestResultRecord};

pub fn write_junit_xml(path: &Path, results: &[TestResultRecord], elapsed: Duration) -> Result<()> {
    if let Some(parent) = path.parent() {
        if !parent.as_os_str().is_empty() {
            fs::create_dir_all(parent)?;
        }
    }

    let parent_results: Vec<&TestResultRecord> =
        results.iter().filter(|r| !r.is_subtest).collect();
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

    let mut xml = String::with_capacity(parent_results.len() * 256);
    xml.push_str("<?xml version=\"1.0\" encoding=\"utf-8\"?>\n");
    xml.push_str("<testsuites>\n");
    xml.push_str(&format!(
        "  <testsuite name=\"kyto\" tests=\"{total}\" errors=\"{errors}\" failures=\"{failures}\" skipped=\"{skipped}\" time=\"{:.6}\">\n",
        elapsed.as_secs_f64()
    ));

    for rec in parent_results {
        let (classname, name) = split_junit_names(&rec.nodeid);
        let time_s = (rec.setup_duration_ms + rec.duration_ms + rec.teardown_duration_ms) / 1000.0;
        xml.push_str(&format!(
            "    <testcase classname=\"{}\" name=\"{}\" time=\"{:.6}\"",
            xml_escape(&classname),
            xml_escape(&name),
            time_s
        ));

        let has_children = rec.outcome != TestOutcome::Passed
            || !rec.stdout.is_empty()
            || !rec.stderr.is_empty();

        if !has_children {
            xml.push_str(" />\n");
            continue;
        }
        xml.push_str(">\n");

        match rec.outcome {
            TestOutcome::Failed => {
                xml.push_str(&format!(
                    "      <failure message=\"{}\">{}</failure>\n",
                    xml_escape(&rec.message),
                    xml_escape(&rec.longrepr)
                ));
            }
            TestOutcome::Error => {
                xml.push_str(&format!(
                    "      <error message=\"{}\">{}</error>\n",
                    xml_escape(&rec.message),
                    xml_escape(&rec.longrepr)
                ));
            }
            TestOutcome::Skipped | TestOutcome::Xfailed => {
                let kind = if rec.outcome == TestOutcome::Xfailed {
                    "pytest.xfail"
                } else {
                    "pytest.skip"
                };
                let msg = rec.reason.as_deref().unwrap_or(&rec.message);
                xml.push_str(&format!(
                    "      <skipped type=\"{kind}\" message=\"{}\" />\n",
                    xml_escape(msg)
                ));
            }
            TestOutcome::Passed | TestOutcome::Xpassed => {}
        }

        if !rec.stdout.is_empty() {
            xml.push_str(&format!(
                "      <system-out>{}</system-out>\n",
                xml_escape(&rec.stdout)
            ));
        }
        if !rec.stderr.is_empty() {
            xml.push_str(&format!(
                "      <system-err>{}</system-err>\n",
                xml_escape(&rec.stderr)
            ));
        }
        xml.push_str("    </testcase>\n");
    }

    xml.push_str("  </testsuite>\n");
    xml.push_str("</testsuites>\n");

    fs::write(path, xml)
        .with_context(|| format!("failed to write JUnit XML to {}", path.display()))?;
    Ok(())
}

fn split_junit_names(nodeid: &str) -> (String, String) {
    let parts: Vec<&str> = nodeid.split("::").collect();
    match parts.as_slice() {
        [file, cls, func] => {
            let mod_part = file.trim_end_matches(".py").replace('/', ".");
            (format!("{mod_part}.{cls}"), (*func).to_string())
        }
        [file, func] => {
            let mod_part = file.trim_end_matches(".py").replace('/', ".");
            (mod_part, (*func).to_string())
        }
        _ => ("kyto".into(), nodeid.to_string()),
    }
}

fn xml_escape(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    for ch in s.chars() {
        match ch {
            '&' => out.push_str("&amp;"),
            '<' => out.push_str("&lt;"),
            '>' => out.push_str("&gt;"),
            '"' => out.push_str("&quot;"),
            '\'' => out.push_str("&apos;"),
            // Strip illegal XML 1.0 control chars
            c if (c as u32) < 0x20 && c != '\t' && c != '\n' && c != '\r' => {}
            c => out.push(c),
        }
    }
    out
}
