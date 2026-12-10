//! Test result reporting: pytest-style terminal output and JUnit XML.

mod fixtures;
mod flags;
mod format;
mod github;
mod junit;
mod summary;
mod terminal;

pub use flags::ReportFlags;
pub use github::GithubAnnotator;
pub use junit::{JunitFamily, JunitOptions, write_junit_xml};
pub use terminal::TerminalReporter;
