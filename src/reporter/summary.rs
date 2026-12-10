//! End-of-session sections: failures, passes, warnings, durations, and summaries.

use owo_colors::OwoColorize;
use std::time::Duration;

use super::TerminalReporter;
use super::format::center_banner;
use crate::cli::ShowCapture;
use crate::protocol::{TestOutcome, TestResultRecord, WarningRecord};

impl TerminalReporter {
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
        // Plugin sections (`report.sections`, e.g. `Hypothesis`): pytest shows them with
        // `--show-capture=all` only, unless the name holds the chosen capture kind.
        for (name, content) in &rec.sections {
            let shown = match self.show_capture {
                ShowCapture::All => true,
                ShowCapture::No => false,
                ShowCapture::Stdout => name.contains("stdout"),
                ShowCapture::Stderr => name.contains("stderr"),
                ShowCapture::Log => name.contains("log"),
            };
            if !shown {
                continue;
            }
            println!("{}", center_banner(name, '-', 80));
            println!("{}", content.strip_suffix('\n').unwrap_or(content));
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
            parts.push(format!(
                "{errors} error{}",
                if errors == 1 { "" } else { "s" }
            ));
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
            parts.push(format!(
                "{reruns} rerun{}",
                if reruns == 1 { "" } else { "s" }
            ));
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
}
