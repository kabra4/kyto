//! Command-line interface: argument definitions, value enums and pytest-style parsing.

mod args;
mod options;
mod parse;
mod target;

#[cfg(test)]
mod tests;

pub use args::{Cli, ShardPlan, XdistPlan};
pub use options::{
    CaptureMode, ColorWhen, DistMode, DoctestReport, FallbackMode, ImportMode, ShowCapture,
    TbStyle, parse_fail_slow_duration,
};
pub use parse::looks_like_target_path;
pub use target::TargetSpec;
