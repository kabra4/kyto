//! Outcome badges (`.`, `PASSED`, `SUBPASSED`, ...) and banner line formatting.

use owo_colors::OwoColorize;

use super::TerminalReporter;
use crate::protocol::TestOutcome;

impl TerminalReporter {
    pub(super) fn format_outcome_char(&self, outcome: TestOutcome) -> String {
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

    pub(super) fn format_subtest_word(&self, outcome: TestOutcome) -> String {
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

    pub(super) fn format_outcome_word(&self, outcome: TestOutcome) -> String {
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

pub(super) fn center_banner(title: &str, ch: char, width: usize) -> String {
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
