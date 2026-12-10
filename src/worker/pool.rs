//! Parallel test execution across a pool of warm workers, with crash/timeout recovery.

use anyhow::Result;
use std::collections::VecDeque;
use std::path::Path;
use std::process::Command;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use crate::cache::CacheStore;
use crate::discover::SelectedModule;
use crate::protocol::{HostCommand, TestOutcome, TestResultRecord, WarningRecord, WorkerEvent};

use super::config::WorkerRuntimeConfig;
use super::payload::{prepare_conftest_payloads, prepare_module_payloads};
use super::process::{ReadEventResult, WorkerProcess};
use super::results::{RunOutcome, make_crash_record, make_timeout_record, summary_results};
use super::script::ensure_worker_script;
use super::session::run_single_session;

/// Deterministic Fisher-Yates shuffle (SplitMix64) for shuffling module queues under `-n` + `--randomly`.
fn deterministic_shuffle<T>(items: &mut [T], seed: u64) {
    if items.len() <= 1 {
        return;
    }
    let mut state = seed ^ 0x9E37_79B9_7F4A_7C15;
    let mut next_u64 = || -> u64 {
        state = state.wrapping_add(0x9E37_79B9_7F4A_7C15);
        let mut z = state;
        z = (z ^ (z >> 30)).wrapping_mul(0xBF58_476D_1CE4_E5B9);
        z = (z ^ (z >> 27)).wrapping_mul(0x94D0_49BB_1331_11EB);
        z ^ (z >> 31)
    };
    for i in (1..items.len()).rev() {
        let j = (next_u64() as usize) % (i + 1);
        items.swap(i, j);
    }
}

/// Execute all selected modules across a pool of warm Python worker processes,
/// streaming every test result to `on_result` as soon as it completes.
#[allow(clippy::too_many_arguments)]
pub fn run_test_modules<R, F, L, P>(
    cfg: &WorkerRuntimeConfig,
    modules: &[SelectedModule],
    cache: &CacheStore,
    interrupted: Arc<AtomicBool>,
    in_pdb: Arc<AtomicBool>,
    on_ready: R,
    on_result: F,
    on_live_log: L,
    on_pdb_enter: P,
) -> Result<RunOutcome>
where
    R: Fn(&[String]) + Send + Sync,
    F: Fn(&TestResultRecord) + Send + Sync,
    L: Fn(&str, &str, &str) + Send + Sync,
    P: Fn() + Send + Sync,
{
    let worker_script = ensure_worker_script()?;

    let mut initial_results: Vec<TestResultRecord> = Vec::new();
    let mut runnable: Vec<SelectedModule> = Vec::new();
    let mut parse_error_records: Vec<TestResultRecord> = Vec::new();
    for m in modules {
        if let Some(ref err) = m.parse_error {
            let rec = TestResultRecord {
                nodeid: m.rel_path.clone(),
                outcome: TestOutcome::Error,
                duration_ms: 0.0,
                setup_duration_ms: 0.0,
                teardown_duration_ms: 0.0,
                phase: "collect".into(),
                message: err.clone(),
                longrepr: format!("{}: {}", m.rel_path, err),
                stdout: String::new(),
                stderr: String::new(),
                caplog: String::new(),
                reruns: 0,
                reason: None,
                location: None,
                is_subtest: false,
                subtest_context: None,
                subtest_passed_count: 0,
            };
            parse_error_records.push(rec);
        } else {
            runnable.push(m.clone());
        }
    }

    if runnable.is_empty() {
        on_ready(&[]);
        for rec in parse_error_records {
            on_result(&rec);
            initial_results.push(rec);
        }
        return Ok(RunOutcome {
            python_version: detect_python_version_fallback(&cfg.python_exe),
            pytest_version: None,
            results: initial_results,
            warnings: Vec::new(),
            runtime_deselected: 0,
            hit_maxfail: false,
            interrupted: interrupted.load(Ordering::SeqCst),
            terminal_summary: String::new(),
        });
    }

    let initial_conftests = prepare_conftest_payloads(&cfg.conftests, cfg.rewrite, cache);
    let mut jobs = prepare_module_payloads(&runnable, cfg.rewrite, cache);
    let num_workers = cfg.workers.min(jobs.len()).max(1);
    let inherit_tty = num_workers == 1;

    // Whole-session sequential execution when single worker + session/collection hooks or --randomly
    if num_workers == 1 && cfg.use_session_mode {
        return run_single_session(
            cfg,
            &worker_script,
            &initial_conftests,
            jobs,
            parse_error_records,
            interrupted,
            in_pdb,
            on_ready,
            on_result,
            on_live_log,
            on_pdb_enter,
        );
    }

    // In parallel mode with `--randomly`, deterministically shuffle module dispatch order too.
    if let Some(seed) = cfg.randomly_seed {
        if cfg.randomly_reorganize {
            deterministic_shuffle(&mut jobs, seed);
        }
    }

    let queue = Arc::new(Mutex::new(VecDeque::from(jobs)));
    let results_acc = Arc::new(Mutex::new(initial_results));
    let pending_parse_errors = Arc::new(Mutex::new(parse_error_records));
    let ready_emitted = Arc::new(AtomicBool::new(false));
    let warnings_acc: Arc<Mutex<Vec<WarningRecord>>> = Arc::new(Mutex::new(Vec::new()));
    let deselected_acc = Arc::new(AtomicUsize::new(0));
    let failures_count = Arc::new(AtomicUsize::new(0));
    let stop_flag = Arc::new(AtomicBool::new(false));
    let runtime_info: Arc<Mutex<Option<(String, Option<String>)>>> = Arc::new(Mutex::new(None));
    let on_ready_ref = &on_ready;
    let on_result_ref = &on_result;
    let on_live_log_ref = &on_live_log;
    let on_pdb_enter_ref = &on_pdb_enter;
    let first_err: Arc<Mutex<Option<anyhow::Error>>> = Arc::new(Mutex::new(None));
    let initial_conftests_ref = &initial_conftests;

    // The first worker runs `pytest_terminal_summary` once every worker is done: it returns
    // its process from the thread instead of shutting down, so it can get the final results.
    let summary_worker: Option<WorkerProcess> = std::thread::scope(|scope| {
        let mut handles = Vec::with_capacity(num_workers);
        for widx in 0..num_workers {
            let queue = Arc::clone(&queue);
            let results_acc = Arc::clone(&results_acc);
            let pending_parse_errors = Arc::clone(&pending_parse_errors);
            let ready_emitted = Arc::clone(&ready_emitted);
            let warnings_acc = Arc::clone(&warnings_acc);
            let deselected_acc = Arc::clone(&deselected_acc);
            let failures_count = Arc::clone(&failures_count);
            let stop_flag = Arc::clone(&stop_flag);
            let interrupted = Arc::clone(&interrupted);
            let in_pdb = Arc::clone(&in_pdb);
            let runtime_info = Arc::clone(&runtime_info);
            let first_err = Arc::clone(&first_err);
            let worker_script = worker_script.clone();
            let worker_id = if num_workers == 1 {
                "master".to_string()
            } else {
                format!("gw{widx}")
            };

            handles.push(scope.spawn(move || -> Option<WorkerProcess> {
                let mut worker = match WorkerProcess::spawn(
                    cfg,
                    &worker_script,
                    initial_conftests_ref,
                    &worker_id,
                    inherit_tty,
                    &interrupted,
                ) {
                    Ok(w) => w,
                    Err(e) => {
                        if !interrupted.load(Ordering::SeqCst) {
                            let mut guard = first_err.lock().unwrap();
                            if guard.is_none() {
                                *guard = Some(e);
                            }
                        }
                        stop_flag.store(true, Ordering::SeqCst);
                        return None;
                    }
                };

                if !worker.init_warnings.is_empty() {
                    warnings_acc
                        .lock()
                        .unwrap()
                        .extend(worker.init_warnings.drain(..));
                }

                {
                    let mut info = runtime_info.lock().unwrap();
                    if info.is_none() {
                        *info = Some((
                            worker.python_version.clone(),
                            worker.pytest_version.clone(),
                        ));
                    }
                }

                if !ready_emitted.swap(true, Ordering::SeqCst) {
                    on_ready_ref(&worker.report_header);
                    let errs = std::mem::take(&mut *pending_parse_errors.lock().unwrap());
                    for rec in errs {
                        on_result_ref(&rec);
                        results_acc.lock().unwrap().push(rec);
                    }
                }

                let timeout_dur = cfg.timeout.map(Duration::from_secs_f64);

                while !stop_flag.load(Ordering::SeqCst) && !interrupted.load(Ordering::SeqCst) {
                    let job = {
                        let mut q = queue.lock().unwrap();
                        q.pop_front()
                    };
                    let Some(job) = job else { break };

                    let mut completed_nodeids: Vec<String> = Vec::new();
                    let mut retries_for_crash = 0usize;

                    'module_loop: loop {
                        if stop_flag.load(Ordering::SeqCst) || interrupted.load(Ordering::SeqCst) {
                            break;
                        }
                        let maxfail_remaining = cfg.maxfail.map(|mf| {
                            mf.saturating_sub(failures_count.load(Ordering::SeqCst))
                        });
                        if maxfail_remaining == Some(0) {
                            stop_flag.store(true, Ordering::SeqCst);
                            break;
                        }

                        if worker
                            .send_cmd(&HostCommand::RunModule {
                                rel_path: job.rel_path.clone(),
                                abs_path: job.abs_path.clone(),
                                rewritten_source: job.rewritten_source.clone(),
                                conftests: job.conftests.clone(),
                                allowed_base_nodeids: job.allowed_base_nodeids.clone(),
                                node_selectors: job.node_selectors.clone(),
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
                                &worker_script,
                                initial_conftests_ref,
                                &worker_id,
                                inherit_tty,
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
                                        Some(
                                            limit
                                                .saturating_sub(elapsed)
                                                .max(Duration::from_millis(1)),
                                        )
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
                                    warnings_acc.lock().unwrap().push(w);
                                }
                                Ok(ReadEventResult::Event(WorkerEvent::LiveLog {
                                    nodeid,
                                    phase,
                                    line,
                                })) => {
                                    on_live_log_ref(&nodeid, &phase, &line);
                                }
                                Ok(ReadEventResult::Event(WorkerEvent::PdbEnter)) => {
                                    worker_in_pdb = true;
                                    in_pdb.store(true, Ordering::SeqCst);
                                    on_pdb_enter_ref();
                                }
                                Ok(ReadEventResult::Event(WorkerEvent::PdbExit)) => {
                                    worker_in_pdb = false;
                                    in_pdb.store(false, Ordering::SeqCst);
                                    if let Some((nid, _)) = active_test.take() {
                                        active_test = Some((nid, Instant::now()));
                                    }
                                }
                                Ok(ReadEventResult::Event(WorkerEvent::TestResult(rec))) => {
                                    if !rec.is_subtest {
                                        active_test = None;
                                        completed_nodeids.push(rec.nodeid.clone());
                                        if rec.outcome.is_failure() {
                                            let new_f =
                                                failures_count.fetch_add(1, Ordering::SeqCst) + 1;
                                            if let Some(mf) = cfg.maxfail {
                                                if new_f >= mf {
                                                    stop_flag.store(true, Ordering::SeqCst);
                                                }
                                            }
                                        }
                                    }
                                    on_result_ref(&rec);
                                    results_acc.lock().unwrap().push(rec);
                                }
                                Ok(ReadEventResult::Event(WorkerEvent::ModuleDone {
                                    deselected,
                                    ..
                                })) => {
                                    deselected_acc.fetch_add(deselected, Ordering::Relaxed);
                                    break 'module_loop;
                                }
                                Ok(ReadEventResult::Interrupted) => {
                                    worker.kill_and_wait();
                                    break 'module_loop;
                                }
                                Ok(ReadEventResult::Timeout) => {
                                    let timed_out_id = active_test
                                        .take()
                                        .map(|(id, _)| id)
                                        .unwrap_or_else(|| job.rel_path.clone());
                                    let limit_secs = cfg.timeout.unwrap_or(0.0);
                                    let rec = make_timeout_record(&timed_out_id, limit_secs);
                                    completed_nodeids.push(timed_out_id);
                                    let new_f = failures_count.fetch_add(1, Ordering::SeqCst) + 1;
                                    if let Some(mf) = cfg.maxfail {
                                        if new_f >= mf {
                                            stop_flag.store(true, Ordering::SeqCst);
                                        }
                                    }
                                    on_result_ref(&rec);
                                    results_acc.lock().unwrap().push(rec);

                                    worker.kill_and_wait();
                                    if stop_flag.load(Ordering::SeqCst)
                                        || interrupted.load(Ordering::SeqCst)
                                    {
                                        break 'module_loop;
                                    }
                                    match WorkerProcess::spawn(
                                        cfg,
                                        &worker_script,
                                        initial_conftests_ref,
                                        &worker_id,
                                        inherit_tty,
                                        &interrupted,
                                    ) {
                                        Ok(w) => worker = w,
                                        Err(_) => break 'module_loop,
                                    }
                                    continue 'module_loop;
                                }
                                Ok(ReadEventResult::Eof) | Err(_) => {
                                    if interrupted.load(Ordering::SeqCst) {
                                        worker.kill_and_wait();
                                        break 'module_loop;
                                    }
                                    let crashed_id = active_test
                                        .take()
                                        .map(|(id, _)| id)
                                        .unwrap_or_else(|| job.rel_path.clone());
                                    let rec = make_crash_record(&crashed_id);
                                    completed_nodeids.push(crashed_id);
                                    let new_f = failures_count.fetch_add(1, Ordering::SeqCst) + 1;
                                    if let Some(mf) = cfg.maxfail {
                                        if new_f >= mf {
                                            stop_flag.store(true, Ordering::SeqCst);
                                        }
                                    }
                                    on_result_ref(&rec);
                                    results_acc.lock().unwrap().push(rec);

                                    worker.kill_and_wait();
                                    if retries_for_crash >= 3
                                        || stop_flag.load(Ordering::SeqCst)
                                        || interrupted.load(Ordering::SeqCst)
                                    {
                                        break 'module_loop;
                                    }
                                    retries_for_crash += 1;
                                    match WorkerProcess::spawn(
                                        cfg,
                                        &worker_script,
                                        initial_conftests_ref,
                                        &worker_id,
                                        inherit_tty,
                                        &interrupted,
                                    ) {
                                        Ok(w) => worker = w,
                                        Err(_) => break 'module_loop,
                                    }
                                    continue 'module_loop;
                                }
                                Ok(ReadEventResult::Event(_)) => {}
                            }
                        }
                    }
                }

                let exitstatus = if failures_count.load(Ordering::SeqCst) > 0 {
                    1
                } else {
                    0
                };
                if widx == 0 && worker.has_terminal_summary && !interrupted.load(Ordering::SeqCst)
                {
                    return Some(worker);
                }
                let td_errors = worker.shutdown_gracefully_with_logs(
                    exitstatus,
                    &interrupted,
                    on_live_log_ref,
                );
                for rec in td_errors {
                    on_result_ref(&rec);
                    results_acc.lock().unwrap().push(rec);
                }
                None
            }));
        }
        handles
            .into_iter()
            .filter_map(|h| h.join().ok().flatten())
            .next()
    });

    let mut terminal_summary = String::new();
    if let Some(mut worker) = summary_worker {
        let input = summary_results(&results_acc.lock().unwrap());
        let exitstatus = if failures_count.load(Ordering::SeqCst) > 0 {
            1
        } else {
            0
        };
        let out = worker.shutdown_with_summary(exitstatus, Some(input), &interrupted, &on_live_log);
        for rec in out.errors {
            on_result(&rec);
            results_acc.lock().unwrap().push(rec);
        }
        terminal_summary = out.terminal_summary;
    }

    let was_interrupted = interrupted.load(Ordering::SeqCst);
    if !was_interrupted {
        if let Some(err) = first_err.lock().unwrap().take() {
            return Err(err);
        }
    }

    let (python_version, pytest_version) = runtime_info
        .lock()
        .unwrap()
        .clone()
        .unwrap_or_else(|| (detect_python_version_fallback(&cfg.python_exe), None));

    let results = Arc::try_unwrap(results_acc).unwrap().into_inner().unwrap();
    let warnings = Arc::try_unwrap(warnings_acc).unwrap().into_inner().unwrap();

    Ok(RunOutcome {
        python_version,
        pytest_version,
        results,
        warnings,
        runtime_deselected: deselected_acc.load(Ordering::Relaxed),
        hit_maxfail: stop_flag.load(Ordering::SeqCst),
        interrupted: was_interrupted,
        terminal_summary,
    })
}

fn detect_python_version_fallback(python: &Path) -> String {
    Command::new(python)
        .arg("--version")
        .output()
        .ok()
        .and_then(|o| String::from_utf8(o.stdout).ok())
        .map(|s| s.trim().trim_start_matches("Python ").to_string())
        .unwrap_or_else(|| "unknown".into())
}
