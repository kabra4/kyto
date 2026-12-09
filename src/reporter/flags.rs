//! `-r` report-chars flags: which outcomes appear in the short test summary.

use crate::protocol::TestOutcome;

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
