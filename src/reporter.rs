use anyhow::{Context, Result};
use owo_colors::OwoColorize;
use std::fs;
use std::io::{self, IsTerminal, Write};
use std::path::Path;
use std::sync::Mutex;
use std::time::Duration;

use crate::cli::ColorWhen;
use crate::protocol::{TestOutcome, TestResultRecord};

pub struct TerminalReporter {
    pub use_color: bool,
    pub verbose: u8,
    pub quiet: u8,
    pub parallel: bool,
    state: Mutex<StreamState>,
}

struct StreamState {
    last_file: Option<String>,
    col: usize,
    any_emitted: bool,
}

impl TerminalReporter {
    pub fn new(color: ColorWhen, verbose: u8, quiet: u8, parallel: bool) -> Self {
        let use_color = match color {
            ColorWhen::Yes => true,
            ColorWhen::No => false,
            ColorWhen::Auto => {
                std::env::var_os("NO_COLOR").is_none() && io::stdout().is_terminal()
            }
        };
        Self {
            use_color,
            verbose,
            quiet,
            parallel,
            state: Mutex::new(StreamState {
                last_file: None,
                col: 0,
                any_emitted: false,
            }),
        }
    }

    #[allow(clippy::too_many_arguments)]
    pub fn print_header(
        &self,
        rootdir: &Path,
        config_source: Option<&Path>,
        python_exe: &Path,
        workers: usize,
        rewrite: bool,
        files_scanned: usize,
        cache_hits: usize,
        discovery_dur: Duration,
        randomly_seed: Option<u64>,
    ) {
        if self.quiet > 0 {
            return;
        }
        let banner = center_banner("amerim test session", '=', 80);
        if self.use_color {
            println!("{}", banner.bold());
        } else {
            println!("{banner}");
        }
        println!("rootdir: {}", rootdir.display());
        if let Some(cfg) = config_source {
            let rel = cfg.strip_prefix(rootdir).unwrap_or(cfg);
            println!("configfile: {}", rel.display());
        }
        if let Some(seed) = randomly_seed {
            println!("Using --randomly-seed={seed}");
        }
        println!(
            "python: {} | workers: {} | assert-rewrite: {} | scanned {} file(s) in {:.1}ms (cache {}/{})",
            python_exe.display(),
            workers,
            if rewrite { "rust" } else { "off" },
            files_scanned,
            discovery_dur.as_secs_f64() * 1000.0,
            cache_hits,
            files_scanned,
        );
        println!();
    }

    pub fn on_test_result(&self, rec: &TestResultRecord) {
        let mut st = self.state.lock().unwrap();

        if rec.is_subtest {
            if self.verbose > 0 {
                st.any_emitted = true;
                let badge = self.format_subtest_word(rec.outcome);
                let ctx = rec.subtest_context.as_deref().unwrap_or("");
                let dur = format!("{:.2}ms", rec.duration_ms);
                if self.use_color {
                    println!("{} {}{} {}", rec.nodeid, badge, ctx, dur.dimmed());
                } else {
                    println!("{} {}{} {}", rec.nodeid, badge, ctx, dur);
                }
                let _ = io::stdout().flush();
            }
            return;
        }

        st.any_emitted = true;

        if self.verbose > 0 {
            let badge = self.format_outcome_word(rec.outcome);
            let rerun_note = if rec.reruns > 0 {
                format!(" (rerun x{})", rec.reruns)
            } else {
                String::new()
            };
            let dur = format!("{:.2}ms", rec.duration_ms);
            if self.use_color {
                println!("{} {} {}{}", rec.nodeid, badge, dur.dimmed(), rerun_note);
            } else {
                println!("{} {} {}{}", rec.nodeid, badge, dur, rerun_note);
            }
            let _ = io::stdout().flush();
            return;
        }

        let ch = self.format_outcome_char(rec.outcome);
        if self.quiet > 0 || self.parallel {
            print!("{ch}");
            st.col += 1;
            if st.col >= 78 {
                println!();
                st.col = 0;
            }
            let _ = io::stdout().flush();
            return;
        }

        // Default sequential pytest-like per-file grouping!
        let file_part = rec.nodeid.split("::").next().unwrap_or(&rec.nodeid);
        if st.last_file.as_deref() != Some(file_part) {
            if st.last_file.is_some() {
                println!();
            }
            print!("{file_part} ");
            st.last_file = Some(file_part.to_string());
            st.col = file_part.len() + 1;
        }
        print!("{ch}");
        st.col += 1;
        let _ = io::stdout().flush();
    }

    pub fn finish_progress_line(&self) {
        let st = self.state.lock().unwrap();
        if st.any_emitted && self.verbose == 0 {
            println!();
        }
    }

    pub fn print_failures(&self, results: &[TestResultRecord]) {
        let errors: Vec<&TestResultRecord> = results
            .iter()
            .filter(|r| r.outcome == TestOutcome::Error)
            .collect();
        let failures: Vec<&TestResultRecord> = results
            .iter()
            .filter(|r| r.outcome == TestOutcome::Failed)
            .collect();

        if !errors.is_empty() {
            println!();
            let b = center_banner("ERRORS", '=', 80);
            if self.use_color {
                println!("{}", b.red().bold());
            } else {
                println!("{b}");
            }
            for rec in errors {
                self.print_single_failure(rec);
            }
        }

        if !failures.is_empty() {
            println!();
            let b = center_banner("FAILURES", '=', 80);
            if self.use_color {
                println!("{}", b.red().bold());
            } else {
                println!("{b}");
            }
            for rec in failures {
                self.print_single_failure(rec);
            }
        }
    }

    fn print_single_failure(&self, rec: &TestResultRecord) {
        let title = if let Some(ref ctx) = rec.subtest_context {
            format!("{} {}", rec.nodeid, ctx)
        } else {
            rec.nodeid.clone()
        };
        let hdr = center_banner(&title, '_', 80);
        if self.use_color {
            println!("{}", hdr.red().bold());
        } else {
            println!("{hdr}");
        }

        if !rec.longrepr.is_empty() {
            for line in rec.longrepr.lines() {
                if self.use_color {
                    if line.starts_with("E   ") {
                        println!("{}", line.red().bold());
                    } else if line.starts_with("> ") {
                        println!("{}", line.bold());
                    } else if line.contains(": in ") {
                        println!("{}", line.cyan());
                    } else {
                        println!("{line}");
                    }
                } else {
                    println!("{line}");
                }
            }
        } else if !rec.message.is_empty() {
            if self.use_color {
                println!("{}", rec.message.red());
            } else {
                println!("{}", rec.message);
            }
        }

        if !rec.stdout.is_empty() {
            let cap_hdr = center_banner(&format!("Captured stdout {}", rec.phase), '-', 80);
            println!("{cap_hdr}");
            print!("{}", rec.stdout);
            if !rec.stdout.ends_with('\n') {
                println!();
            }
        }
        if !rec.stderr.is_empty() {
            let cap_hdr = center_banner(&format!("Captured stderr {}", rec.phase), '-', 80);
            println!("{cap_hdr}");
            print!("{}", rec.stderr);
            if !rec.stderr.ends_with('\n') {
                println!();
            }
        }
    }

    pub fn print_durations(&self, results: &[TestResultRecord], limit: usize) {
        let mut entries: Vec<(&str, f64, &str)> = Vec::new();
        for r in results {
            if r.is_subtest {
                continue;
            }
            let total = r.setup_duration_ms + r.duration_ms + r.teardown_duration_ms;
            entries.push((&r.nodeid, total, "total"));
        }
        entries.sort_by(|a, b| b.1.partial_cmp(&a.1).unwrap_or(std::cmp::Ordering::Equal));
        let take_n = if limit == 0 {
            entries.len()
        } else {
            limit.min(entries.len())
        };

        println!();
        let label = if limit == 0 {
            "slowest durations".to_string()
        } else {
            format!("slowest {take_n} durations")
        };
        let b = center_banner(&label, '=', 80);
        println!("{b}");
        for (nid, ms, phase) in entries.into_iter().take(take_n) {
            println!("{:>7.2}s {:<6} {}", ms / 1000.0, phase, nid);
        }
    }

    pub fn print_short_summary(&self, results: &[TestResultRecord]) {
        let noteworthy: Vec<&TestResultRecord> = results
            .iter()
            .filter(|r| matches!(r.outcome, TestOutcome::Failed | TestOutcome::Error))
            .collect();
        if noteworthy.is_empty() || self.quiet > 0 {
            return;
        }
        println!();
        let b = center_banner("short test summary info", '=', 80);
        if self.use_color {
            println!("{}", b.cyan().bold());
        } else {
            println!("{b}");
        }
        for r in noteworthy {
            let tag = if r.is_subtest {
                format!(
                    "SUBFAILED{}",
                    r.subtest_context.as_deref().unwrap_or("")
                )
            } else {
                match r.outcome {
                    TestOutcome::Failed => "FAILED".to_string(),
                    TestOutcome::Error => "ERROR".to_string(),
                    _ => String::new(),
                }
            };
            let first_line = r.message.lines().next().unwrap_or("");
            if self.use_color {
                println!("{} {} - {}", tag.red().bold(), r.nodeid, first_line);
            } else {
                println!("{tag} {} - {first_line}", r.nodeid);
            }
        }
    }

    pub fn print_final_summary(
        &self,
        results: &[TestResultRecord],
        deselected: usize,
        elapsed: Duration,
        hit_maxfail: bool,
        interrupted: bool,
    ) {
        let mut passed = 0usize;
        let mut failed = 0usize;
        let mut errors = 0usize;
        let mut skipped = 0usize;
        let mut xfailed = 0usize;
        let mut xpassed = 0usize;
        let mut reruns = 0usize;
        let mut subtests_passed = 0usize;
        let mut subtests_failed = 0usize;

        for r in results {
            if r.is_subtest {
                match r.outcome {
                    TestOutcome::Passed => subtests_passed += 1,
                    TestOutcome::Failed | TestOutcome::Error => subtests_failed += 1,
                    _ => {}
                }
                continue;
            }
            reruns += r.reruns;
            match r.outcome {
                TestOutcome::Passed => passed += 1,
                TestOutcome::Failed => failed += 1,
                TestOutcome::Error => errors += 1,
                TestOutcome::Skipped => skipped += 1,
                TestOutcome::Xfailed => xfailed += 1,
                TestOutcome::Xpassed => xpassed += 1,
            }
        }

        if interrupted {
            println!();
            let note = "!! KeyboardInterrupt: stopping workers cleanly !!";
            if self.use_color {
                println!("{}", note.yellow().bold());
            } else {
                println!("{note}");
            }
        }

        let mut parts: Vec<String> = Vec::new();
        if failed > 0 {
            parts.push(format!("{failed} failed"));
        }
        if errors > 0 {
            parts.push(format!("{errors} error{}", if errors == 1 { "" } else { "s" }));
        }
        if passed > 0 {
            parts.push(format!("{passed} passed"));
        }
        if skipped > 0 {
            parts.push(format!("{skipped} skipped"));
        }
        if xfailed > 0 {
            parts.push(format!("{xfailed} xfailed"));
        }
        if xpassed > 0 {
            parts.push(format!("{xpassed} xpassed"));
        }
        if subtests_failed > 0 {
            parts.push(format!(
                "{subtests_failed} subtest{} failed",
                if subtests_failed == 1 { "" } else { "s" }
            ));
        }
        if subtests_passed > 0 {
            parts.push(format!(
                "{subtests_passed} subtest{} passed",
                if subtests_passed == 1 { "" } else { "s" }
            ));
        }
        if deselected > 0 {
            parts.push(format!("{deselected} deselected"));
        }
        if reruns > 0 {
            parts.push(format!("{reruns} rerun{}", if reruns == 1 { "" } else { "s" }));
        }
        if parts.is_empty() {
            parts.push("no tests ran".into());
        }

        let stop_note = if interrupted {
            " (interrupted)"
        } else if hit_maxfail {
            " (stopped early)"
        } else {
            ""
        };
        let summary_text = format!(
            "{} in {:.2}s{}",
            parts.join(", "),
            elapsed.as_secs_f64(),
            stop_note
        );
        let line = if self.quiet > 0 {
            summary_text
        } else {
            center_banner(&summary_text, '=', 80)
        };

        if self.use_color {
            if failed > 0 || errors > 0 {
                println!("{}", line.red().bold());
            } else if interrupted || passed == 0 {
                println!("{}", line.yellow().bold());
            } else {
                println!("{}", line.green().bold());
            }
        } else {
            println!("{line}");
        }
    }

    fn format_outcome_char(&self, outcome: TestOutcome) -> String {
        match outcome {
            TestOutcome::Passed => {
                if self.use_color {
                    format!("{}", ".".green())
                } else {
                    ".".into()
                }
            }
            TestOutcome::Failed => {
                if self.use_color {
                    format!("{}", "F".red().bold())
                } else {
                    "F".into()
                }
            }
            TestOutcome::Error => {
                if self.use_color {
                    format!("{}", "E".red().bold())
                } else {
                    "E".into()
                }
            }
            TestOutcome::Skipped => {
                if self.use_color {
                    format!("{}", "s".yellow())
                } else {
                    "s".into()
                }
            }
            TestOutcome::Xfailed => {
                if self.use_color {
                    format!("{}", "x".yellow())
                } else {
                    "x".into()
                }
            }
            TestOutcome::Xpassed => {
                if self.use_color {
                    format!("{}", "X".yellow().bold())
                } else {
                    "X".into()
                }
            }
        }
    }

    fn format_subtest_word(&self, outcome: TestOutcome) -> String {
        match outcome {
            TestOutcome::Passed => {
                if self.use_color {
                    format!("{}", "SUBPASSED".green())
                } else {
                    "SUBPASSED".into()
                }
            }
            TestOutcome::Failed | TestOutcome::Error => {
                if self.use_color {
                    format!("{}", "SUBFAILED".red().bold())
                } else {
                    "SUBFAILED".into()
                }
            }
            TestOutcome::Skipped => {
                if self.use_color {
                    format!("{}", "SUBSKIPPED".yellow())
                } else {
                    "SUBSKIPPED".into()
                }
            }
            TestOutcome::Xfailed => {
                if self.use_color {
                    format!("{}", "SUBXFAIL".yellow())
                } else {
                    "SUBXFAIL".into()
                }
            }
            TestOutcome::Xpassed => {
                if self.use_color {
                    format!("{}", "SUBXPASS".yellow().bold())
                } else {
                    "SUBXPASS".into()
                }
            }
        }
    }

    fn format_outcome_word(&self, outcome: TestOutcome) -> String {
        match outcome {
            TestOutcome::Passed => {
                if self.use_color {
                    format!("{}", "PASSED".green().bold())
                } else {
                    "PASSED".into()
                }
            }
            TestOutcome::Failed => {
                if self.use_color {
                    format!("{}", "FAILED".red().bold())
                } else {
                    "FAILED".into()
                }
            }
            TestOutcome::Error => {
                if self.use_color {
                    format!("{}", "ERROR".red().bold())
                } else {
                    "ERROR".into()
                }
            }
            TestOutcome::Skipped => {
                if self.use_color {
                    format!("{}", "SKIPPED".yellow())
                } else {
                    "SKIPPED".into()
                }
            }
            TestOutcome::Xfailed => {
                if self.use_color {
                    format!("{}", "XFAIL".yellow())
                } else {
                    "XFAIL".into()
                }
            }
            TestOutcome::Xpassed => {
                if self.use_color {
                    format!("{}", "XPASS".yellow().bold())
                } else {
                    "XPASS".into()
                }
            }
        }
    }
}

fn center_banner(title: &str, ch: char, width: usize) -> String {
    let inner = format!(" {title} ");
    if inner.len() >= width {
        return inner;
    }
    let rem = width - inner.len();
    let left = rem / 2;
    let right = rem - left;
    format!(
        "{}{}{}",
        std::iter::repeat_n(ch, left).collect::<String>(),
        inner,
        std::iter::repeat_n(ch, right).collect::<String>()
    )
}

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
        "  <testsuite name=\"amerim\" tests=\"{total}\" errors=\"{errors}\" failures=\"{failures}\" skipped=\"{skipped}\" time=\"{:.6}\">\n",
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
        _ => ("amerim".into(), nodeid.to_string()),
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
