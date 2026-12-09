//! Hand-off to pytest when kyto can't run natively (or the `kyto doctor` report of it).

use anyhow::Result;
use std::sync::Arc;
use std::sync::atomic::AtomicBool;

use crate::cli::Cli;
use crate::doctor;
use crate::fallback::{FallbackReason, delegate_to_pytest};

/// Delegate to pytest, or under `kyto doctor` report why kyto would.
pub(super) fn fall_back(
    cli: &Cli,
    facts: &doctor::Facts,
    reason: &FallbackReason,
    in_pdb: &Arc<AtomicBool>,
) -> Result<i32> {
    if cli.doctor {
        return Ok(doctor::report(facts, doctor::Verdict::Fallback(reason)));
    }
    delegate_to_pytest(
        cli,
        facts.python,
        facts.plugin_scan.pytest_detected,
        reason,
        in_pdb,
    )
}
