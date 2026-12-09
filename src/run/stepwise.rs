//! `--sw` / `--sw-skip` / `--sw-reset`: stop at the first failure and resume from it next run.
//!
//! Rust drops the modules before the last failed test; the worker drops the earlier items inside
//! that module (see `stepwise_start` in the worker), so parametrized items are handled too.

use crate::cache::{CacheStore, StepwiseState};
use crate::cli::Cli;
use crate::discover::DiscoverySummary;
use crate::protocol::{TestOutcome, TestResultRecord};

pub(super) struct StepwisePlan {
    /// Test the worker resumes from (items before it in its module are deselected).
    pub start: Option<String>,
    /// Test count saved with the new state; a changed count discards the saved test.
    pub test_count: usize,
    /// Line shown under the header, as pytest does.
    pub status: String,
}

/// Apply saved stepwise state to `discovery`: drop modules before the last failed test.
pub(super) fn prepare(
    cli: &Cli,
    cache: &CacheStore,
    discovery: &mut DiscoverySummary,
) -> StepwisePlan {
    let test_count = discovery.static_selected_count;
    let saved = cache.load_stepwise();
    let mut plan = StepwisePlan {
        start: None,
        test_count,
        status: String::new(),
    };
    let last_failed = match saved.last_failed {
        _ if cli.stepwise_reset => {
            plan.status = "resetting state, not skipping.".into();
            return plan;
        }
        None => {
            plan.status = "no previously failed tests, not skipping.".into();
            return plan;
        }
        Some(_) if saved.last_test_count.is_some_and(|n| n != test_count) => {
            plan.status = format!(
                "test count changed, not skipping (now {test_count} tests, previously {}).",
                saved.last_test_count.unwrap_or(0)
            );
            return plan;
        }
        Some(nid) => nid,
    };

    let file = last_failed.split("::").next().unwrap_or(&last_failed);
    let idx = discovery.modules.iter().position(|m| {
        m.rel_path == file
            && (m.needs_runtime_collection
                || m.items
                    .iter()
                    .any(|it| it.static_nodeids().iter().any(|n| n == &last_failed)))
    });
    let Some(idx) = idx else {
        plan.status = "previously failed test not found, not skipping.".into();
        return plan;
    };

    let dropped: usize = discovery.modules[..idx]
        .iter()
        .flat_map(|m| &m.items)
        .map(|it| it.static_nodeids().len())
        .sum();
    discovery.modules.drain(..idx);
    discovery.static_deselected_count += dropped;
    let in_module: usize = {
        let ids: Vec<String> = discovery.modules[0]
            .items
            .iter()
            .flat_map(|it| it.static_nodeids())
            .collect();
        ids.iter().position(|n| n == &last_failed).unwrap_or(0)
    };
    plan.status = format!("skipping {} already passed items.", dropped + in_module);
    plan.start = Some(last_failed);
    plan
}

/// Compute and save the new stepwise state from the run's results, in the order they ran.
pub(super) fn save(
    cli: &Cli,
    cache: &CacheStore,
    plan: &StepwisePlan,
    results: &[TestResultRecord],
) {
    let mut last_failed = plan.start.clone();
    let mut skip = cli.stepwise_skip;
    for r in results
        .iter()
        .filter(|r| !r.is_subtest && r.phase != "collect")
    {
        if r.outcome.is_failure() {
            if skip {
                if last_failed.as_deref() == Some(r.nodeid.as_str()) {
                    last_failed = None;
                }
                skip = false;
            } else {
                last_failed = Some(r.nodeid.clone());
                break;
            }
        } else if r.outcome == TestOutcome::Passed
            && last_failed.as_deref() == Some(r.nodeid.as_str())
        {
            last_failed = None;
        }
    }
    let _ = cache.save_stepwise(&StepwiseState {
        last_failed,
        last_test_count: Some(plan.test_count),
    });
}

#[cfg(test)]
mod tests {
    use super::*;
    use clap::Parser;

    fn rec(nodeid: &str, outcome: TestOutcome) -> TestResultRecord {
        serde_json::from_value(serde_json::json!({
            "nodeid": nodeid,
            "outcome": outcome,
            "duration_ms": 0.0,
        }))
        .unwrap()
    }

    fn run(args: &[&str], start: Option<&str>, results: &[TestResultRecord]) -> StepwiseState {
        let tmp = tempfile::tempdir().unwrap();
        let cache = CacheStore::open(tmp.path(), true, String::new());
        let cli = Cli::parse_from(std::iter::once("kyto").chain(args.iter().copied()));
        let plan = StepwisePlan {
            start: start.map(String::from),
            test_count: 3,
            status: String::new(),
        };
        save(&cli, &cache, &plan, results);
        cache.load_stepwise()
    }

    #[test]
    fn save_tracks_first_failure_and_clears_on_pass() {
        let fail = |n| rec(n, TestOutcome::Failed);
        let pass = |n| rec(n, TestOutcome::Passed);
        let st = run(&["--sw"], None, &[pass("a"), fail("b"), fail("c")]);
        assert_eq!(st.last_failed.as_deref(), Some("b"));
        assert_eq!(st.last_test_count, Some(3));
        // The saved test passed now: nothing to resume from.
        let st = run(&["--sw"], Some("b"), &[pass("b"), pass("c")]);
        assert_eq!(st.last_failed, None);
        // --sw-skip ignores the first failure.
        let st = run(
            &["--sw-skip"],
            Some("b"),
            &[fail("b"), pass("c"), fail("d")],
        );
        assert_eq!(st.last_failed.as_deref(), Some("d"));
    }
}
