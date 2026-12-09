use anyhow::{Context, Result};
use owo_colors::OwoColorize;
use std::fs;
use std::io::{self, IsTerminal, Write};
use std::path::Path;
use std::sync::Mutex;
use std::time::Duration;

use crate::cli::{ColorWhen, ShowCapture};
use crate::protocol::{TestOutcome, TestResultRecord, WarningRecord};

#[derive(Debug, Clone)]
pub struct ReportFlags {
    pub failed: bool,
    pub error: bool,
    pub skipped: bool,
    pub xfailed: bool,
    pub xpassed: bool,
    pub passed: bool,
    pub passed_output: bool,
    pub warnings: bool,
    pub explicit: bool,
    pub none: bool,
}

impl ReportFlags {
    pub fn from_chars(chars: Option<&str>, disable_warnings: bool) -> Self {
        let mut f = Self {
            failed: true,
            error: true,
            skipped: false,
            xfailed: false,
            xpassed: false,
            passed: false,
            passed_output: false,
            warnings: !disable_warnings,
            explicit: chars.is_some(),
            none: false,
        };
        if let Some(spec) = chars {
            f.failed = false;
            f.error = false;
            // In pytest, `w` remains enabled by default unless `N` or `--disable-warnings` is given.
            let mut saw_n = false;
            for ch in spec.chars() {
                match ch {
                    'N' => {
                        f.failed = false;
                        f.error = false;
                        f.skipped = false;
                        f.xfailed = false;
                        f.xpassed = false;
                        f.passed = false;
                        f.passed_output = false;
                        f.warnings = false;
                        saw_n = true;
                    }
                    'f' => {
                        f.failed = true;
                        saw_n = false;
                    }
                    'E' => {
                        f.error = true;
                        saw_n = false;
                    }
                    's' => {
                        f.skipped = true;
                        saw_n = false;
                    }
                    'x' => {
                        f.xfailed = true;
                        saw_n = false;
                    }
                    'X' => {
                        f.xpassed = true;
                        saw_n = false;
                    }
                    'p' => {
                        f.passed = true;
                        saw_n = false;
                    }
                    'P' => {
                        f.passed_output = true;
                        saw_n = false;
                    }
                    'w' => {
                        if !disable_warnings {
                            f.warnings = true;
                        }
                        saw_n = false;
                    }
                    'a' => {
                        f.failed = true;
                        f.error = true;
                        f.skipped = true;
                        f.xfailed = true;
                        f.xpassed = true;
                        saw_n = false;
                    }
                    'A' => {
                        f.failed = true;
                        f.error = true;
                        f.skipped = true;
                        f.xfailed = true;
                        f.xpassed = true;
                        f.passed = true;
                        f.passed_output = true;
                        saw_n = false;
                    }
                    _ => {}
                }
            }
            f.none = saw_n;
        }
        if disable_warnings {
            f.warnings = false;
        }
        f
    }

    pub fn includes_outcome(&self, outcome: TestOutcome) -> bool {
        match outcome {
            TestOutcome::Failed => self.failed,
            TestOutcome::Error => self.error,
            TestOutcome::Skipped => self.skipped,
            TestOutcome::Xfailed => self.xfailed,
            TestOutcome::Xpassed => self.xpassed,
            TestOutcome::Passed => self.passed || self.passed_output,
        }
    }
}

pub struct TerminalReporter {
    pub use_color: bool,
    pub verbose: u8,
    pub quiet: u8,
    pub parallel: bool,
    pub show_capture: ShowCapture,
    pub report_flags: ReportFlags,
    state: Mutex<StreamState>,
}

struct StreamState {
    last_file: Option<String>,
    col: usize,
    any_emitted: bool,
    mid_line: bool,
    last_log_header: Option<(String, String)>,
}

impl TerminalReporter {
    pub fn new(
        color: ColorWhen,
        verbose: u8,
        quiet: u8,
        parallel: bool,
        show_capture: ShowCapture,
        report_flags: ReportFlags,
    ) -> Self {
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
            show_capture,
            report_flags,
            state: Mutex::new(StreamState {
                last_file: None,
                col: 0,
                any_emitted: false,
                mid_line: false,
                last_log_header: None,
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
        let banner = center_banner("kyto test session", '=', 80);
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

    pub fn on_live_log(&self, nodeid: &str, phase: &str, line: &str) {
        let mut st = self.state.lock().unwrap();
        if st.mid_line {
            println!();
            st.mid_line = false;
            st.col = 0;
            st.last_file = None;
        }
        let header_key = (nodeid.to_string(), phase.to_string());
        if st.last_log_header.as_ref() != Some(&header_key) {
            let hdr = center_banner(&format!("live log {phase}"), '-', 80);
            if self.use_color {
                println!("{}", hdr.dimmed());
            } else {
                println!("{hdr}");
            }
            st.last_log_header = Some(header_key);
        }
        println!("{line}");
        let _ = io::stdout().flush();
    }

    pub fn on_pdb_enter(&self) {
        let mut st = self.state.lock().unwrap();
        if st.mid_line {
            println!();
            st.mid_line = false;
            st.col = 0;
            st.last_file = None;
        }
        let _ = io::stdout().flush();
    }

    pub fn on_test_result(&self, rec: &TestResultRecord) {
        let mut st = self.state.lock().unwrap();
        st.last_log_header = None;

        if rec.is_subtest {
            if self.verbose > 0 {
                st.any_emitted = true;
                st.mid_line = false;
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
            st.mid_line = false;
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
            st.mid_line = true;
            if st.col >= 78 {
                println!();
                st.col = 0;
                st.mid_line = false;
            }
            let _ = io::stdout().flush();
            return;
        }

        // Default sequential pytest-like per-file grouping!
        let file_part = rec.nodeid.split("::").next().unwrap_or(&rec.nodeid);
        if st.last_file.as_deref() != Some(file_part) {
            if st.mid_line {
                println!();
            }
            print!("{file_part} ");
            st.last_file = Some(file_part.to_string());
            st.col = file_part.len() + 1;
        }
        print!("{ch}");
        st.col += 1;
        st.mid_line = true;
        let _ = io::stdout().flush();
    }

    pub fn finish_progress_line(&self) {
        let mut st = self.state.lock().unwrap();
        if st.mid_line {
            println!();
            st.mid_line = false;
            st.col = 0;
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

        self.print_captured_sections(rec);
    }

    fn print_captured_sections(&self, rec: &TestResultRecord) {
        let show_stdout = matches!(self.show_capture, ShowCapture::All | ShowCapture::Stdout);
        let show_stderr = matches!(self.show_capture, ShowCapture::All | ShowCapture::Stderr);
        let show_log = matches!(self.show_capture, ShowCapture::All | ShowCapture::Log);

        if show_stdout && !rec.stdout.is_empty() {
            let cap_hdr = center_banner(&format!("Captured stdout {}", rec.phase), '-', 80);
            println!("{cap_hdr}");
            print!("{}", rec.stdout);
            if !rec.stdout.ends_with('\n') {
                println!();
            }
        }
        if show_stderr && !rec.stderr.is_empty() {
            let cap_hdr = center_banner(&format!("Captured stderr {}", rec.phase), '-', 80);
            println!("{cap_hdr}");
            print!("{}", rec.stderr);
            if !rec.stderr.ends_with('\n') {
                println!();
            }
        }
        if show_log && !rec.caplog.is_empty() {
            let cap_hdr = center_banner(&format!("Captured log {}", rec.phase), '-', 80);
            println!("{cap_hdr}");
            print!("{}", rec.caplog);
            if !rec.caplog.ends_with('\n') {
                println!();
            }
        }
    }

    pub fn print_passes_output(&self, results: &[TestResultRecord]) {
        if !self.report_flags.passed_output {
            return;
        }
        let passed_with_out: Vec<&TestResultRecord> = results
            .iter()
            .filter(|r| {
                !r.is_subtest
                    && r.outcome == TestOutcome::Passed
                    && (!r.stdout.is_empty() || !r.stderr.is_empty() || !r.caplog.is_empty())
            })
            .collect();
        if passed_with_out.is_empty() {
            return;
        }
        println!();
        let b = center_banner("PASSES", '=', 80);
        if self.use_color {
            println!("{}", b.green().bold());
        } else {
            println!("{b}");
        }
        for rec in passed_with_out {
            let hdr = center_banner(&rec.nodeid, '_', 80);
            if self.use_color {
                println!("{}", hdr.green().bold());
            } else {
                println!("{hdr}");
            }
            self.print_captured_sections(rec);
        }
    }

    pub fn print_warnings_summary(&self, warnings: &[WarningRecord]) {
        if warnings.is_empty() || !self.report_flags.warnings {
            return;
        }
        if self.quiet > 0 && !self.report_flags.explicit {
            return;
        }
        println!();
        let b = center_banner("warnings summary", '=', 80);
        if self.use_color {
            println!("{}", b.yellow().bold());
        } else {
            println!("{b}");
        }
        let mut last_nodeid: Option<&str> = None;
        for w in warnings {
            if last_nodeid != Some(w.nodeid.as_str()) {
                println!("{}", w.nodeid);
                last_nodeid = Some(w.nodeid.as_str());
            }
            println!(
                "  {}:{}: {}: {}",
                w.filename, w.lineno, w.category, w.message
            );
            if !w.source_line.trim().is_empty() {
                println!("    {}", w.source_line.trim());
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
        if self.report_flags.none {
            return;
        }
        if self.quiet > 0 && !self.report_flags.explicit {
            return;
        }
        let noteworthy: Vec<&TestResultRecord> = results
            .iter()
            .filter(|r| {
                if r.is_subtest {
                    return matches!(r.outcome, TestOutcome::Failed | TestOutcome::Error)
                        && self.report_flags.includes_outcome(r.outcome);
                }
                self.report_flags.includes_outcome(r.outcome)
            })
            .collect();
        if noteworthy.is_empty() {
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
            if r.is_subtest {
                let tag = format!("SUBFAILED{}", r.subtest_context.as_deref().unwrap_or(""));
                let first_line = r.message.lines().next().unwrap_or("");
                if self.use_color {
                    println!("{} {} - {}", tag.red().bold(), r.nodeid, first_line);
                } else {
                    println!("{tag} {} - {first_line}", r.nodeid);
                }
                continue;
            }
            match r.outcome {
                TestOutcome::Failed => {
                    let first_line = r.message.lines().next().unwrap_or("");
                    if self.use_color {
                        if first_line.is_empty() {
                            println!("{} {}", "FAILED".red().bold(), r.nodeid);
                        } else {
                            println!("{} {} - {}", "FAILED".red().bold(), r.nodeid, first_line);
                        }
                    } else if first_line.is_empty() {
                        println!("FAILED {}", r.nodeid);
                    } else {
                        println!("FAILED {} - {first_line}", r.nodeid);
                    }
                }
                TestOutcome::Error => {
                    let first_line = r.message.lines().next().unwrap_or("");
                    if self.use_color {
                        println!("{} {} - {}", "ERROR".red().bold(), r.nodeid, first_line);
                    } else {
                        println!("ERROR {} - {first_line}", r.nodeid);
                    }
                }
                TestOutcome::Skipped => {
                    let loc = r.location.as_deref().unwrap_or(&r.nodeid);
                    let detail = r.reason.as_deref().unwrap_or(&r.message);
                    if self.use_color {
                        println!("{} {} - {}", "SKIPPED".yellow(), loc, detail);
                    } else {
                        println!("SKIPPED {loc} - {detail}");
                    }
                }
                TestOutcome::Xfailed => {
                    let detail = r.reason.as_deref().unwrap_or(&r.message);
                    if self.use_color {
                        if detail.is_empty() {
                            println!("{} {}", "XFAIL".yellow(), r.nodeid);
                        } else {
                            println!("{} {} - {}", "XFAIL".yellow(), r.nodeid, detail);
                        }
                    } else if detail.is_empty() {
                        println!("XFAIL {}", r.nodeid);
                    } else {
                        println!("XFAIL {} - {detail}", r.nodeid);
                    }
                }
                TestOutcome::Xpassed => {
                    let detail = r.reason.as_deref().unwrap_or("");
                    if self.use_color {
                        if detail.is_empty() {
                            println!("{} {}", "XPASS".yellow().bold(), r.nodeid);
                        } else {
                            println!("{} {} - {}", "XPASS".yellow().bold(), r.nodeid, detail);
                        }
                    } else if detail.is_empty() {
                        println!("XPASS {}", r.nodeid);
                    } else {
                        println!("XPASS {} - {detail}", r.nodeid);
                    }
                }
                TestOutcome::Passed => {
                    if self.use_color {
                        println!("{} {}", "PASSED".green(), r.nodeid);
                    } else {
                        println!("PASSED {}", r.nodeid);
                    }
                }
            }
        }
    }

    pub fn print_final_summary(
        &self,
        results: &[TestResultRecord],
        warnings_count: usize,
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
        if warnings_count > 0 {
            parts.push(format!(
                "{warnings_count} warning{}",
                if warnings_count == 1 { "" } else { "s" }
            ));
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
