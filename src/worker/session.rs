//! Whole-session sequential execution in one worker (session hooks, `--randomly`).

use anyhow::Result;
use std::path::Path;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant};

use crate::protocol::{
    ConftestPayload, HostCommand, ModulePayload, TestResultRecord, WarningRecord, WorkerEvent,
};

use super::config::WorkerRuntimeConfig;
use super::django_db::DjangoDbCoordinator;
use super::process::{ReadEventResult, WorkerProcess};
use super::results::{
    RunOutcome, compute_exitstatus, make_crash_record, make_timeout_record, summary_results,
};

#[allow(clippy::too_many_arguments)]
pub(super) fn run_single_session<R, F, L, P>(
    cfg: &WorkerRuntimeConfig,
    worker_script: &Path,
    initial_conftests: &[ConftestPayload],
    jobs: Vec<ModulePayload>,
    parse_error_records: Vec<TestResultRecord>,
    interrupted: Arc<AtomicBool>,
    in_pdb: Arc<AtomicBool>,
    on_ready: R,
    on_results: F,
    on_live_log: L,
    on_pdb_enter: P,
) -> Result<RunOutcome>
where
    R: Fn(&[String], usize),
    F: Fn(&[TestResultRecord]),
    L: Fn(&str, &str, &str),
    P: Fn(),
{
    let mut worker = WorkerProcess::spawn(
        cfg,
        worker_script,
        initial_conftests,
        "master",
        true,
        &interrupted,
    )?;
    on_ready(&worker.report_header, 1);
    let mut results: Vec<TestResultRecord> = Vec::with_capacity(parse_error_records.len());
    if !parse_error_records.is_empty() {
        on_results(&parse_error_records);
        results.extend(parse_error_records);
    }
    let python_version = worker.python_version.clone();
    let pytest_version = worker.pytest_version.clone();
    let timeout_dur = cfg.timeout.map(Duration::from_secs_f64);

    let mut completed_nodeids: Vec<String> = Vec::new();
    let mut warnings: Vec<WarningRecord> = std::mem::take(&mut worker.init_warnings);
    let mut failures_count = results
        .iter()
        .filter(|r| !r.is_subtest && r.outcome.is_failure())
        .count();
    let mut deselected_total = 0usize;
    let mut hit_maxfail = false;
    let mut retries_for_crash = 0usize;
    let mut strict_tracking = cfg.timeout.is_some();
    let db_coord = DjangoDbCoordinator::new();

    'session_loop: loop {
        if hit_maxfail || interrupted.load(Ordering::SeqCst) {
            break;
        }
        let maxfail_remaining = cfg.maxfail.map(|mf| mf.saturating_sub(failures_count));
        if maxfail_remaining == Some(0) {
            hit_maxfail = true;
            break;
        }

        if worker
            .send_cmd(&HostCommand::RunSession {
                modules: jobs.clone(),
                skip_nodeids: completed_nodeids.clone(),
                reruns: cfg.reruns,
                maxfail_remaining,
            })
            .is_err()
        {
            worker.kill_and_wait();
            if interrupted.load(Ordering::SeqCst) || retries_for_crash >= 3 {
                break;
            }
            retries_for_crash += 1;
            match WorkerProcess::spawn(
                cfg,
                worker_script,
                initial_conftests,
                "master",
                true,
                &interrupted,
            ) {
                Ok(w) => worker = w,
                Err(_) => break,
            }
            continue;
        }

        let mut active_test: Option<(String, Instant)> = None;
        let mut worker_in_pdb = false;

        loop {
            let read_timeout = if worker_in_pdb {
                None
            } else {
                match (&active_test, timeout_dur) {
                    (Some((_, started)), Some(limit)) => {
                        let elapsed = started.elapsed();
                        Some(limit.saturating_sub(elapsed).max(Duration::from_millis(1)))
                    }
                    (None, Some(limit)) => Some(limit.max(Duration::from_secs(30))),
                    (_, None) => None,
                }
            };

            match worker.read_event(read_timeout, &interrupted) {
                Ok(ReadEventResult::Event(WorkerEvent::TestStart { nodeid })) => {
                    active_test = Some((nodeid, Instant::now()));
                }
                Ok(ReadEventResult::Event(WorkerEvent::Warning(w))) => {
                    warnings.push(w);
                }
                Ok(ReadEventResult::Event(WorkerEvent::LiveLog {
                    nodeid,
                    phase,
                    line,
                })) => {
                    on_live_log(&nodeid, &phase, &line);
                }
                Ok(ReadEventResult::Event(WorkerEvent::PdbEnter)) => {
                    worker_in_pdb = true;
                    in_pdb.store(true, Ordering::SeqCst);
                    on_pdb_enter();
                }
                Ok(ReadEventResult::Event(WorkerEvent::PdbExit)) => {
                    worker_in_pdb = false;
                    in_pdb.store(false, Ordering::SeqCst);
                    if let Some((nid, _)) = active_test.take() {
                        active_test = Some((nid, Instant::now()));
                    }
                }
                Ok(ReadEventResult::Event(WorkerEvent::DjangoDbAcquire { key, scope_id })) => {
                    let grant = db_coord.acquire(0, &key, &scope_id, &interrupted);
                    let _ = worker.send_cmd(&HostCommand::DjangoDbGrant {
                        role: grant.role,
                        prune_stale: grant.prune_stale,
                    });
                    if let Some((nid, _)) = active_test.take() {
                        active_test = Some((nid, Instant::now()));
                    }
                }
                Ok(ReadEventResult::Event(WorkerEvent::DjangoDbBuilt { key, ok })) => {
                    db_coord.complete(&key, ok);
                    if let Some((nid, _)) = active_test.take() {
                        active_test = Some((nid, Instant::now()));
                    }
                }
                Ok(ReadEventResult::Event(WorkerEvent::TestResult(rec))) => {
                    if !rec.is_subtest {
                        active_test = None;
                        completed_nodeids.push(rec.nodeid.clone());
                        if rec.outcome.is_failure() {
                            failures_count += 1;
                            if let Some(mf) = cfg.maxfail {
                                if failures_count >= mf {
                                    hit_maxfail = true;
                                }
                            }
                        }
                    }
                    on_results(std::slice::from_ref(&rec));
                    results.push(rec);
                }
                Ok(ReadEventResult::Event(WorkerEvent::TestResults { results: batch })) => {
                    active_test = None;
                    for rec in &batch {
                        if !rec.is_subtest {
                            completed_nodeids.push(rec.nodeid.clone());
                            if rec.outcome.is_failure() {
                                failures_count += 1;
                                if let Some(mf) = cfg.maxfail {
                                    if failures_count >= mf {
                                        hit_maxfail = true;
                                    }
                                }
                            }
                        }
                    }
                    on_results(&batch);
                    results.extend(batch);
                }
                Ok(ReadEventResult::Event(WorkerEvent::SessionRunDone { deselected })) => {
                    deselected_total = deselected;
                    break 'session_loop;
                }
                Ok(ReadEventResult::Interrupted) => {
                    worker.kill_and_wait();
                    break 'session_loop;
                }
                Ok(ReadEventResult::Timeout) => {
                    let timed_out_id = active_test
                        .take()
                        .map(|(id, _)| id)
                        .unwrap_or_else(|| "session".to_string());
                    let limit_secs = cfg.timeout.unwrap_or(0.0);
                    let rec = make_timeout_record(&timed_out_id, limit_secs);
                    completed_nodeids.push(timed_out_id);
                    failures_count += 1;
                    if let Some(mf) = cfg.maxfail {
                        if failures_count >= mf {
                            hit_maxfail = true;
                        }
                    }
                    on_results(std::slice::from_ref(&rec));
                    results.push(rec);

                    worker.kill_and_wait();
                    if hit_maxfail || interrupted.load(Ordering::SeqCst) {
                        break 'session_loop;
                    }
                    match WorkerProcess::spawn(
                        cfg,
                        worker_script,
                        initial_conftests,
                        "master",
                        true,
                        &interrupted,
                    ) {
                        Ok(w) => worker = w,
                        Err(_) => break 'session_loop,
                    }
                    continue 'session_loop;
                }
                Ok(ReadEventResult::Eof) | Err(_) => {
                    if interrupted.load(Ordering::SeqCst) {
                        worker.kill_and_wait();
                        break 'session_loop;
                    }
                    // If the worker crashed while running in batched / no-`test_start` mode,
                    // respawn once with strict per-test tracking so passing tests before the
                    // crash are preserved and the exact crashing test nodeid is isolated.
                    if !strict_tracking && active_test.is_none() {
                        strict_tracking = true;
                        worker.kill_and_wait();
                        match WorkerProcess::spawn_strict(
                            cfg,
                            worker_script,
                            initial_conftests,
                            "master",
                            true,
                            false,
                            &interrupted,
                        ) {
                            Ok(w) => worker = w,
                            Err(_) => break 'session_loop,
                        }
                        continue 'session_loop;
                    }
                    let crashed_id = active_test
                        .take()
                        .map(|(id, _)| id)
                        .unwrap_or_else(|| "session".to_string());
                    let rec = make_crash_record(&crashed_id);
                    completed_nodeids.push(crashed_id);
                    failures_count += 1;
                    if let Some(mf) = cfg.maxfail {
                        if failures_count >= mf {
                            hit_maxfail = true;
                        }
                    }
                    on_results(std::slice::from_ref(&rec));
                    results.push(rec);

                    worker.kill_and_wait();
                    if retries_for_crash >= 3 || hit_maxfail || interrupted.load(Ordering::SeqCst) {
                        break 'session_loop;
                    }
                    retries_for_crash += 1;
                    let respawn = if strict_tracking {
                        WorkerProcess::spawn_strict(
                            cfg,
                            worker_script,
                            initial_conftests,
                            "master",
                            true,
                            false,
                            &interrupted,
                        )
                    } else {
                        WorkerProcess::spawn(
                            cfg,
                            worker_script,
                            initial_conftests,
                            "master",
                            true,
                            &interrupted,
                        )
                    };
                    match respawn {
                        Ok(w) => worker = w,
                        Err(_) => break 'session_loop,
                    }
                    continue 'session_loop;
                }
                Ok(ReadEventResult::Event(_)) => {}
            }
        }
    }

    let was_interrupted = interrupted.load(Ordering::SeqCst);
    let exitstatus = compute_exitstatus(&results, was_interrupted);

    let summary_input = worker
        .has_terminal_summary
        .then(|| summary_results(&results));
    let shutdown =
        worker.shutdown_with_summary(exitstatus, summary_input, &interrupted, &on_live_log);
    if !shutdown.errors.is_empty() {
        on_results(&shutdown.errors);
        results.extend(shutdown.errors);
    }

    Ok(RunOutcome {
        python_version,
        pytest_version,
        results,
        warnings,
        runtime_deselected: deselected_total,
        hit_maxfail,
        interrupted: was_interrupted,
        terminal_summary: shutdown.terminal_summary,
        testsuite_properties: shutdown.testsuite_properties,
        exitstatus_override: shutdown.session_exitstatus,
    })
}
