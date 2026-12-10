//! `TerminalReporter` state, session header, and live per-test progress output.

use owo_colors::OwoColorize;
use std::io::{self, IsTerminal, Write};
use std::path::Path;
use std::sync::Mutex;
use std::time::Duration;

use super::ReportFlags;
use super::format::center_banner;
use crate::cli::{ColorWhen, ShowCapture};
use crate::protocol::TestResultRecord;

/// Phase name the worker uses for `--setup-show` lines sent as `live_log` events.
pub const SETUP_SHOW_PHASE: &str = "setup_show";

pub struct TerminalReporter {
    pub use_color: bool,
    pub verbose: u8,
    pub quiet: u8,
    pub show_capture: ShowCapture,
    pub report_flags: ReportFlags,
    state: Mutex<StreamState>,
}

struct StreamState {
    parallel: bool,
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
            ColorWhen::Auto => std::env::var_os("NO_COLOR").is_none() && io::stdout().is_terminal(),
        };
        Self {
            use_color,
            verbose,
            quiet,
            show_capture,
            report_flags,
            state: Mutex::new(StreamState {
                parallel,
                last_file: None,
                col: 0,
                any_emitted: false,
                mid_line: false,
                last_log_header: None,
            }),
        }
    }

    pub fn set_parallel(&self, parallel: bool) {
        self.state.lock().unwrap().parallel = parallel;
    }

    #[allow(clippy::too_many_arguments)]
    pub fn print_header(
        &self,
        rootdir: &Path,
        config_source: Option<&Path>,
        python_exe: &Path,
        workers: usize,
        dist_mode: Option<&str>,
        rewrite: bool,
        files_scanned: usize,
        cache_hits: usize,
        discovery_dur: Duration,
        randomly_seed: Option<u64>,
        report_header: &[String],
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
        // pytest prints `pytest_report_header` lines above its rootdir/configfile lines.
        for line in report_header {
            println!("{line}");
        }
        println!("rootdir: {}", rootdir.display());
        if let Some(cfg) = config_source {
            let rel = cfg.strip_prefix(rootdir).unwrap_or(cfg);
            println!("configfile: {}", rel.display());
        }
        if let Some(seed) = randomly_seed {
            println!("Using --randomly-seed={seed}");
        }
        let workers_str = match dist_mode {
            Some(mode) => format!("{workers} ({mode})"),
            None => workers.to_string(),
        };
        println!(
            "python: {} | workers: {} | assert-rewrite: {} | scanned {} file(s) in {:.1}ms (cache {}/{})",
            python_exe.display(),
            workers_str,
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
        // `--setup-show` lines print as they are, without a live-log header.
        if phase == SETUP_SHOW_PHASE {
            println!("{line}");
            let _ = io::stdout().flush();
            return;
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
        self.on_test_results(std::slice::from_ref(rec));
    }

    pub fn on_test_results(&self, recs: &[TestResultRecord]) {
        if recs.is_empty() {
            return;
        }
        let mut st = self.state.lock().unwrap();
        st.last_log_header = None;

        for rec in recs {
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
                }
                continue;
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
                continue;
            }

            let ch = self.format_outcome_char(rec.outcome);
            if self.quiet > 0 || st.parallel {
                print!("{ch}");
                st.col += 1;
                st.mid_line = true;
                if st.col >= 78 {
                    println!();
                    st.col = 0;
                    st.mid_line = false;
                }
                continue;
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
        }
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
}
