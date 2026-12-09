//! Test result reporting: pytest-style terminal output and JUnit XML.

mod fixtures;
mod flags;
mod format;
mod junit;
mod summary;
mod terminal;

pub use flags::ReportFlags;
pub use junit::write_junit_xml;
pub use terminal::TerminalReporter;
