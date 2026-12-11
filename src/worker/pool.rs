//! Parallel test execution across a pool of warm workers, with pytest-xdist scheduling
//! (`load`, `loadscope`, `loadfile`, `loadgroup`, `worksteal`, `each`) and crash/timeout recovery.

use anyhow::Result;
use std::collections::{HashMap, HashSet, VecDeque};
use std::path::Path;
use std::process::Command;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use crate::cache::{CacheStore, TimingsCache};
use crate::cli::DistMode;
use crate::discover::SelectedModule;
use crate::expr::FilterExpr;
use crate::protocol::{
    ConftestPayload, HostCommand, LogReportRecord, ModulePayload, ScheduledItemInfo, TestOutcome,
    TestResultRecord, WarningRecord, WorkerEvent,
};

use super::config::WorkerRuntimeConfig;
use super::django_db::{DjangoDbCoordinator, WorkerCoordGuard};
use super::payload::{prepare_conftest_payloads, prepare_module_payloads};
use super::process::{ReadEventResult, ScheduleCollectionOutput, WorkerProcess};
use super::results::{
    RunOutcome, compute_exitstatus, make_crash_record, make_synthetic_log_report,
    make_timeout_record, summary_results,
};
use super::schedule::{
    WorkStealQueues, WorkUnit, build_static_scheduled_items_for_module, build_work_units,
    deterministic_shuffle, partition_dynamic_modules, sort_module_payloads_lpt,
};
use super::script::ensure_worker_script;
use super::session::run_single_session;

type RuntimeInfoSlot = Arc<Mutex<Option<(String, Option<String>)>>>;

/// Master/controller Python process used in distributed (`-n`) mode when conftests define
/// controller-side hooks (`pytest_runtest_logreport`, `pytest_sessionfinish`,
/// `pytest_terminal_summary`, `pytest_report_header`, `pytest_configure`, etc.).
struct DistributedController {
    process: Mutex<WorkerProcess>,
    has_logreport: bool,
    has_terminal_summary: bool,
    report_header: Vec<String>,
    python_version: String,
    pytest_version: Option<String>,
    init_warnings: Vec<WarningRecord>,
}

impl DistributedController {
    fn maybe_spawn(
        cfg: &WorkerRuntimeConfig,
        worker_script: &Path,
        initial_conftests: &[ConftestPayload],
        interrupted: &AtomicBool,
    ) -> Result<Option<Self>> {
        if !cfg.is_xdist_worker || !cfg.has_controller_hooks {
            return Ok(None);
        }
        let mut proc =
            WorkerProcess::spawn_controller(cfg, worker_script, initial_conftests, interrupted)?;
        let has_logreport = proc.has_logreport;
        let has_terminal_summary = proc.has_terminal_summary;
        let report_header = std::mem::take(&mut proc.report_header);
        let python_version = proc.python_version.clone();
        let pytest_version = proc.pytest_version.clone();
        let init_warnings = std::mem::take(&mut proc.init_warnings);
        Ok(Some(Self {
            process: Mutex::new(proc),
            has_logreport,
            has_terminal_summary,
            report_header,
            python_version,
            pytest_version,
            init_warnings,
        }))
    }

    fn forward_log_report(
        &self,
        report: &LogReportRecord,
        warnings_acc: &Mutex<Vec<WarningRecord>>,
        on_live_log: &dyn Fn(&str, &str, &str),
        interrupted: &AtomicBool,
    ) {
        if !self.has_logreport {
            return;
        }
        let mut proc = self.process.lock().unwrap();
        proc.send_log_report(
            report,
            interrupted,
            &mut |w| warnings_acc.lock().unwrap().push(w),
            on_live_log,
        );
    }

    fn into_process(self) -> WorkerProcess {
        self.process.into_inner().unwrap()
    }
}

fn random_order_shuffles(cfg: &WorkerRuntimeConfig) -> bool {
    cfg.random_order_seed.is_some()
        && cfg
            .random_order_bucket
            .as_deref()
            .is_some_and(|b| b != "none")
}

fn lpt_allowed(cfg: &WorkerRuntimeConfig) -> bool {
    cfg.is_xdist_worker
        && cfg.workers > 1
        && !cfg.stepwise_enabled
        && !(cfg.randomly_seed.is_some() && cfg.randomly_reorganize)
        && !random_order_shuffles(cfg)
}

fn needs_session_collect(cfg: &WorkerRuntimeConfig) -> bool {
    cfg.split.splits.is_some()
        || cfg.has_collection_modifyitems_hook
        || cfg.has_ignore_collect_hook
        || cfg.has_scoped_parametrized_fixture
        || cfg.stepwise_start.is_some()
        || (cfg.randomly_seed.is_some() && cfg.randomly_reorganize)
        || random_order_shuffles(cfg)
}

/// Execute all selected modules across a pool of warm Python worker processes,
/// streaming every test result to `on_result` as soon as it completes.
#[allow(clippy::too_many_arguments)]
pub fn run_test_modules<R, F, L, P>(
    cfg: &WorkerRuntimeConfig,
    modules: &[SelectedModule],
    cache: &CacheStore,
    timings: &TimingsCache,
    interrupted: Arc<AtomicBool>,
    in_pdb: Arc<AtomicBool>,
    on_ready: R,
    on_result: F,
    on_live_log: L,
    on_pdb_enter: P,
) -> Result<RunOutcome>
where
    R: Fn(&[String], usize) + Send + Sync,
    F: Fn(&[TestResultRecord]) + Send + Sync,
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
                user_properties: Vec::new(),
                xml_attributes: Vec::new(),
                sections: Vec::new(),
                report_extras: Vec::new(),
            };
            parse_error_records.push(rec);
        } else {
            runnable.push(m.clone());
        }
    }

    if runnable.is_empty() {
        if !cfg.conftests.is_empty() && (cfg.use_session_mode || cfg.has_controller_hooks) {
            let initial_conftests = prepare_conftest_payloads(&cfg.conftests, cfg.rewrite, cache);
            if !cfg.is_xdist_worker {
                return run_single_session(
                    cfg,
                    &worker_script,
                    &initial_conftests,
                    Vec::new(),
                    parse_error_records,
                    interrupted,
                    in_pdb,
                    on_ready,
                    on_result,
                    on_live_log,
                    on_pdb_enter,
                );
            }
            let mut ctrl = WorkerProcess::spawn_controller(
                cfg,
                &worker_script,
                &initial_conftests,
                &interrupted,
            )?;
            on_ready(&ctrl.report_header, 1);
            for rec in parse_error_records {
                on_result(std::slice::from_ref(&rec));
                initial_results.push(rec);
            }
            let was_interrupted = interrupted.load(Ordering::SeqCst);
            let exitstatus = compute_exitstatus(&initial_results, was_interrupted);
            let non_subtest = initial_results.iter().filter(|r| !r.is_subtest).count();
            let failed_count = initial_results
                .iter()
                .filter(|r| !r.is_subtest && r.outcome.is_failure())
                .count();
            let summary_input = ctrl
                .has_terminal_summary
                .then(|| summary_results(&initial_results));
            let out = ctrl.shutdown_with_summary_and_counts(
                exitstatus,
                summary_input,
                Some(non_subtest),
                Some(failed_count),
                &interrupted,
                &on_live_log,
            );
            for rec in out.errors {
                on_result(std::slice::from_ref(&rec));
                initial_results.push(rec);
            }
            return Ok(RunOutcome {
                python_version: ctrl.python_version.clone(),
                pytest_version: ctrl.pytest_version.clone(),
                results: initial_results,
                warnings: std::mem::take(&mut ctrl.init_warnings),
                runtime_deselected: 0,
                hit_maxfail: false,
                interrupted: was_interrupted,
                terminal_summary: out.terminal_summary,
                testsuite_properties: out.testsuite_properties,
                exitstatus_override: out.session_exitstatus,
            });
        }
        on_ready(&[], 1);
        for rec in parse_error_records {
            on_result(std::slice::from_ref(&rec));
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
            testsuite_properties: Vec::new(),
            exitstatus_override: None,
        });
    }

    let initial_conftests = prepare_conftest_payloads(&cfg.conftests, cfg.rewrite, cache);
    let jobs = prepare_module_payloads(&runnable, cfg.rewrite, cache);

    // 1. Whole-session sequential execution (no xdist, single worker + hooks/--randomly/--pdb).
    if !cfg.is_xdist_worker && cfg.use_session_mode {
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

    // 2. `--dist=each`: every worker executes the full test suite independently.
    if cfg.is_xdist_worker && cfg.dist_mode == DistMode::Each {
        return run_each_pool(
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

    // 3. Sequential single worker OR `--dist=loadfile` fast path (no cross-module collection hooks).
    if !cfg.is_xdist_worker || (cfg.dist_mode == DistMode::LoadFile && !needs_session_collect(cfg))
    {
        return run_module_queue_pool(
            cfg,
            &worker_script,
            &initial_conftests,
            jobs,
            timings,
            parse_error_records,
            interrupted,
            in_pdb,
            on_ready,
            on_result,
            on_live_log,
            on_pdb_enter,
        );
    }

    // 4. Item-level & scope/group-level distributed schedulers:
    //    `load`, `loadscope`, `loadgroup`, `worksteal`, and `loadfile` with session hooks.
    run_scheduled_items_pool(
        cfg,
        &worker_script,
        &initial_conftests,
        &runnable,
        jobs,
        timings,
        parse_error_records,
        interrupted,
        in_pdb,
        on_ready,
        on_result,
        on_live_log,
        on_pdb_enter,
    )
}

#[allow(clippy::too_many_arguments)]
fn run_module_queue_pool<R, F, L, P>(
    cfg: &WorkerRuntimeConfig,
    worker_script: &Path,
    initial_conftests: &[ConftestPayload],
    mut jobs: Vec<ModulePayload>,
    timings: &TimingsCache,
    parse_error_records: Vec<TestResultRecord>,
    interrupted: Arc<AtomicBool>,
    in_pdb: Arc<AtomicBool>,
    on_ready: R,
    on_result: F,
    on_live_log: L,
    on_pdb_enter: P,
) -> Result<RunOutcome>
where
    R: Fn(&[String], usize) + Send + Sync,
    F: Fn(&[TestResultRecord]) + Send + Sync,
    L: Fn(&str, &str, &str) + Send + Sync,
    P: Fn() + Send + Sync,
{
    let num_workers = cfg.workers.min(jobs.len()).max(1);
    let inherit_tty = !cfg.is_xdist_worker && num_workers == 1;

    if let Some(seed) = cfg.randomly_seed
        && cfg.randomly_reorganize
    {
        deterministic_shuffle(&mut jobs, seed);
    } else if lpt_allowed(cfg) && num_workers > 1 {
        sort_module_payloads_lpt(&mut jobs, timings, cfg.failed_first.as_deref());
    }

    let mut controller =
        DistributedController::maybe_spawn(cfg, worker_script, initial_conftests, &interrupted)?;
    let emit_logreports = controller.as_ref().is_some_and(|c| c.has_logreport);
    let has_controller = controller.is_some();

    let queue = Arc::new(Mutex::new(VecDeque::from(jobs)));
    let results_acc = Arc::new(Mutex::new(Vec::new()));
    let pending_parse_errors = Arc::new(Mutex::new(parse_error_records));
    let ready_emitted = Arc::new(AtomicBool::new(false));
    let warnings_acc: Arc<Mutex<Vec<WarningRecord>>> = Arc::new(Mutex::new(Vec::new()));
    let testsuite_props_acc: Arc<Mutex<Vec<(String, String)>>> = Arc::new(Mutex::new(Vec::new()));
    let deselected_acc = Arc::new(AtomicUsize::new(0));
    let failures_count = Arc::new(AtomicUsize::new(0));
    let stop_flag = Arc::new(AtomicBool::new(false));
    let runtime_info: RuntimeInfoSlot = Arc::new(Mutex::new(None));
    let on_ready_ref = &on_ready;
    let on_result_ref = &on_result;
    let on_live_log_ref = &on_live_log;
    let on_pdb_enter_ref = &on_pdb_enter;
    let first_err: Arc<Mutex<Option<anyhow::Error>>> = Arc::new(Mutex::new(None));
    let db_coord = DjangoDbCoordinator::new();

    if let Some(ctrl) = controller.as_mut() {
        if !ctrl.init_warnings.is_empty() {
            warnings_acc
                .lock()
                .unwrap()
                .extend(ctrl.init_warnings.drain(..));
        }
        *runtime_info.lock().unwrap() = Some((
            ctrl.python_version.clone(),
            ctrl.pytest_version.clone(),
        ));
        ready_emitted.store(true, Ordering::SeqCst);
        on_ready(&ctrl.report_header, num_workers);
        let errs = std::mem::take(&mut *pending_parse_errors.lock().unwrap());
        for rec in errs {
            if rec.outcome.is_failure() {
                failures_count.fetch_add(1, Ordering::SeqCst);
            }
            on_result(std::slice::from_ref(&rec));
            results_acc.lock().unwrap().push(rec);
        }
    }
    let controller_ref = controller.as_ref();

    let summary_worker: Option<WorkerProcess> = std::thread::scope(|scope| {
        let mut handles = Vec::with_capacity(num_workers);
        for widx in 0..num_workers {
            let queue = Arc::clone(&queue);
            let results_acc = Arc::clone(&results_acc);
            let pending_parse_errors = Arc::clone(&pending_parse_errors);
            let ready_emitted = Arc::clone(&ready_emitted);
            let warnings_acc = Arc::clone(&warnings_acc);
            let testsuite_props_acc = Arc::clone(&testsuite_props_acc);
            let deselected_acc = Arc::clone(&deselected_acc);
            let failures_count = Arc::clone(&failures_count);
            let stop_flag = Arc::clone(&stop_flag);
            let interrupted = Arc::clone(&interrupted);
            let in_pdb = Arc::clone(&in_pdb);
            let runtime_info = Arc::clone(&runtime_info);
            let first_err = Arc::clone(&first_err);
            let db_coord = Arc::clone(&db_coord);
            let worker_id = if cfg.is_xdist_worker {
                format!("gw{widx}")
            } else {
                "master".to_string()
            };

            handles.push(scope.spawn(move || -> Option<WorkerProcess> {
                let _coord_guard = WorkerCoordGuard::new(Arc::clone(&db_coord), widx);
                let mut worker = match WorkerProcess::spawn_xdist_worker(
                    cfg,
                    worker_script,
                    initial_conftests,
                    &worker_id,
                    inherit_tty,
                    emit_logreports,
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
                        *info =
                            Some((worker.python_version.clone(), worker.pytest_version.clone()));
                    }
                }

                if !ready_emitted.swap(true, Ordering::SeqCst) {
                    on_ready_ref(&worker.report_header, num_workers);
                    let errs = std::mem::take(&mut *pending_parse_errors.lock().unwrap());
                    for rec in errs {
                        on_result_ref(std::slice::from_ref(&rec));
                        results_acc.lock().unwrap().push(rec);
                    }
                }

                let timeout_dur = cfg.timeout.map(Duration::from_secs_f64);
                let mut strict_tracking = cfg.timeout.is_some();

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
                        let maxfail_remaining = cfg
                            .maxfail
                            .map(|mf| mf.saturating_sub(failures_count.load(Ordering::SeqCst)));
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
                                kind: job.kind,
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
                            match WorkerProcess::spawn_xdist_worker(
                                cfg,
                                worker_script,
                                initial_conftests,
                                &worker_id,
                                inherit_tty,
                                emit_logreports,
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
                            let read_timeout = compute_read_timeout(
                                worker_in_pdb,
                                active_test.as_ref(),
                                timeout_dur,
                            );

                            match worker.read_event(read_timeout, &interrupted) {
                                Ok(ReadEventResult::Event(WorkerEvent::TestStart { nodeid })) => {
                                    active_test = Some((nodeid, Instant::now()));
                                }
                                Ok(ReadEventResult::Event(WorkerEvent::LogReport(rep))) => {
                                    if let Some(ctrl) = controller_ref {
                                        ctrl.forward_log_report(
                                            &rep,
                                            &warnings_acc,
                                            on_live_log_ref,
                                            &interrupted,
                                        );
                                    }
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
                                Ok(ReadEventResult::Event(WorkerEvent::DjangoDbAcquire {
                                    key,
                                    scope_id,
                                })) => {
                                    let grant =
                                        db_coord.acquire(widx, &key, &scope_id, &interrupted);
                                    let _ = worker.send_cmd(&HostCommand::DjangoDbGrant {
                                        role: grant.role,
                                        prune_stale: grant.prune_stale,
                                    });
                                    if let Some((nid, _)) = active_test.take() {
                                        active_test = Some((nid, Instant::now()));
                                    }
                                }
                                Ok(ReadEventResult::Event(WorkerEvent::DjangoDbBuilt {
                                    key,
                                    ok,
                                })) => {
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
                                            let new_f =
                                                failures_count.fetch_add(1, Ordering::SeqCst) + 1;
                                            if let Some(mf) = cfg.maxfail {
                                                if new_f >= mf {
                                                    stop_flag.store(true, Ordering::SeqCst);
                                                }
                                            }
                                        }
                                    }
                                    on_result_ref(std::slice::from_ref(&rec));
                                    results_acc.lock().unwrap().push(rec);
                                }
                                Ok(ReadEventResult::Event(WorkerEvent::TestResults {
                                    results: batch,
                                })) => {
                                    active_test = None;
                                    for rec in &batch {
                                        if !rec.is_subtest {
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
                                    }
                                    on_result_ref(&batch);
                                    results_acc.lock().unwrap().extend(batch);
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
                                    db_coord.release_worker(widx);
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
                                    if let Some(ctrl) = controller_ref {
                                        ctrl.forward_log_report(
                                            &make_synthetic_log_report(&rec),
                                            &warnings_acc,
                                            on_live_log_ref,
                                            &interrupted,
                                        );
                                    }
                                    on_result_ref(std::slice::from_ref(&rec));
                                    results_acc.lock().unwrap().push(rec);

                                    worker.kill_and_wait();
                                    if stop_flag.load(Ordering::SeqCst)
                                        || interrupted.load(Ordering::SeqCst)
                                    {
                                        break 'module_loop;
                                    }
                                    match WorkerProcess::spawn_xdist_worker(
                                        cfg,
                                        worker_script,
                                        initial_conftests,
                                        &worker_id,
                                        inherit_tty,
                                        emit_logreports,
                                        &interrupted,
                                    ) {
                                        Ok(w) => worker = w,
                                        Err(_) => break 'module_loop,
                                    }
                                    continue 'module_loop;
                                }
                                Ok(ReadEventResult::Eof) | Err(_) => {
                                    db_coord.release_worker(widx);
                                    if interrupted.load(Ordering::SeqCst) {
                                        worker.kill_and_wait();
                                        break 'module_loop;
                                    }
                                    if !strict_tracking && active_test.is_none() {
                                        strict_tracking = true;
                                        worker.kill_and_wait();
                                        match WorkerProcess::spawn_strict(
                                            cfg,
                                            worker_script,
                                            initial_conftests,
                                            &worker_id,
                                            inherit_tty,
                                            emit_logreports,
                                            &interrupted,
                                        ) {
                                            Ok(w) => worker = w,
                                            Err(_) => break 'module_loop,
                                        }
                                        continue 'module_loop;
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
                                    if let Some(ctrl) = controller_ref {
                                        ctrl.forward_log_report(
                                            &make_synthetic_log_report(&rec),
                                            &warnings_acc,
                                            on_live_log_ref,
                                            &interrupted,
                                        );
                                    }
                                    on_result_ref(std::slice::from_ref(&rec));
                                    results_acc.lock().unwrap().push(rec);

                                    worker.kill_and_wait();
                                    if retries_for_crash >= 3
                                        || stop_flag.load(Ordering::SeqCst)
                                        || interrupted.load(Ordering::SeqCst)
                                    {
                                        break 'module_loop;
                                    }
                                    retries_for_crash += 1;
                                    let respawn = if strict_tracking {
                                        WorkerProcess::spawn_strict(
                                            cfg,
                                            worker_script,
                                            initial_conftests,
                                            &worker_id,
                                            inherit_tty,
                                            emit_logreports,
                                            &interrupted,
                                        )
                                    } else {
                                        WorkerProcess::spawn_xdist_worker(
                                            cfg,
                                            worker_script,
                                            initial_conftests,
                                            &worker_id,
                                            inherit_tty,
                                            emit_logreports,
                                            &interrupted,
                                        )
                                    };
                                    match respawn {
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

                finish_worker_thread(
                    widx,
                    worker,
                    cfg.is_xdist_worker,
                    has_controller,
                    &failures_count,
                    &interrupted,
                    on_live_log_ref,
                    on_result_ref,
                    &results_acc,
                    &testsuite_props_acc,
                )
            }));
        }
        handles
            .into_iter()
            .filter_map(|h| h.join().ok().flatten())
            .next()
    });

    finalize_pool_outcome(
        cfg,
        controller,
        summary_worker,
        results_acc,
        warnings_acc,
        testsuite_props_acc,
        deselected_acc,
        stop_flag,
        interrupted,
        runtime_info,
        first_err,
        &on_result,
        &on_live_log,
    )
}

#[allow(clippy::too_many_arguments)]
fn run_each_pool<R, F, L, P>(
    cfg: &WorkerRuntimeConfig,
    worker_script: &Path,
    initial_conftests: &[ConftestPayload],
    jobs: Vec<ModulePayload>,
    parse_error_records: Vec<TestResultRecord>,
    interrupted: Arc<AtomicBool>,
    in_pdb: Arc<AtomicBool>,
    on_ready: R,
    on_result: F,
    on_live_log: L,
    on_pdb_enter: P,
) -> Result<RunOutcome>
where
    R: Fn(&[String], usize) + Send + Sync,
    F: Fn(&[TestResultRecord]) + Send + Sync,
    L: Fn(&str, &str, &str) + Send + Sync,
    P: Fn() + Send + Sync,
{
    let num_workers = cfg.workers.max(1);
    let mut controller =
        DistributedController::maybe_spawn(cfg, worker_script, initial_conftests, &interrupted)?;
    let emit_logreports = controller.as_ref().is_some_and(|c| c.has_logreport);
    let has_controller = controller.is_some();

    let jobs_ref = &jobs;
    let results_acc = Arc::new(Mutex::new(Vec::new()));
    let pending_parse_errors = Arc::new(Mutex::new(parse_error_records));
    let ready_emitted = Arc::new(AtomicBool::new(false));
    let warnings_acc: Arc<Mutex<Vec<WarningRecord>>> = Arc::new(Mutex::new(Vec::new()));
    let testsuite_props_acc: Arc<Mutex<Vec<(String, String)>>> = Arc::new(Mutex::new(Vec::new()));
    let deselected_acc = Arc::new(AtomicUsize::new(0));
    let failures_count = Arc::new(AtomicUsize::new(0));
    let stop_flag = Arc::new(AtomicBool::new(false));
    let runtime_info: RuntimeInfoSlot = Arc::new(Mutex::new(None));
    let first_err: Arc<Mutex<Option<anyhow::Error>>> = Arc::new(Mutex::new(None));
    let db_coord = DjangoDbCoordinator::new();
    let on_ready_ref = &on_ready;
    let on_result_ref = &on_result;
    let on_live_log_ref = &on_live_log;
    let on_pdb_enter_ref = &on_pdb_enter;

    if let Some(ctrl) = controller.as_mut() {
        if !ctrl.init_warnings.is_empty() {
            warnings_acc
                .lock()
                .unwrap()
                .extend(ctrl.init_warnings.drain(..));
        }
        *runtime_info.lock().unwrap() = Some((
            ctrl.python_version.clone(),
            ctrl.pytest_version.clone(),
        ));
        ready_emitted.store(true, Ordering::SeqCst);
        on_ready(&ctrl.report_header, num_workers);
        let errs = std::mem::take(&mut *pending_parse_errors.lock().unwrap());
        for rec in errs {
            if rec.outcome.is_failure() {
                failures_count.fetch_add(1, Ordering::SeqCst);
            }
            on_result(std::slice::from_ref(&rec));
            results_acc.lock().unwrap().push(rec);
        }
    }
    let controller_ref = controller.as_ref();

    let summary_worker: Option<WorkerProcess> = std::thread::scope(|scope| {
        let mut handles = Vec::with_capacity(num_workers);
        for widx in 0..num_workers {
            let results_acc = Arc::clone(&results_acc);
            let pending_parse_errors = Arc::clone(&pending_parse_errors);
            let ready_emitted = Arc::clone(&ready_emitted);
            let warnings_acc = Arc::clone(&warnings_acc);
            let testsuite_props_acc = Arc::clone(&testsuite_props_acc);
            let deselected_acc = Arc::clone(&deselected_acc);
            let failures_count = Arc::clone(&failures_count);
            let stop_flag = Arc::clone(&stop_flag);
            let interrupted = Arc::clone(&interrupted);
            let in_pdb = Arc::clone(&in_pdb);
            let runtime_info = Arc::clone(&runtime_info);
            let first_err = Arc::clone(&first_err);
            let db_coord = Arc::clone(&db_coord);
            let worker_id = format!("gw{widx}");

            handles.push(scope.spawn(move || -> Option<WorkerProcess> {
                let _coord_guard = WorkerCoordGuard::new(Arc::clone(&db_coord), widx);
                let mut worker = match WorkerProcess::spawn_xdist_worker(
                    cfg,
                    worker_script,
                    initial_conftests,
                    &worker_id,
                    false,
                    emit_logreports,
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
                        *info =
                            Some((worker.python_version.clone(), worker.pytest_version.clone()));
                    }
                }

                if !ready_emitted.swap(true, Ordering::SeqCst) {
                    on_ready_ref(&worker.report_header, num_workers);
                    let errs = std::mem::take(&mut *pending_parse_errors.lock().unwrap());
                    for rec in errs {
                        on_result_ref(std::slice::from_ref(&rec));
                        results_acc.lock().unwrap().push(rec);
                    }
                }

                let timeout_dur = cfg.timeout.map(Duration::from_secs_f64);
                let mut strict_tracking = cfg.timeout.is_some();
                let mut completed_nodeids: Vec<String> = Vec::new();
                let mut retries_for_crash = 0usize;

                'session_loop: loop {
                    if stop_flag.load(Ordering::SeqCst) || interrupted.load(Ordering::SeqCst) {
                        break;
                    }
                    let maxfail_remaining = cfg
                        .maxfail
                        .map(|mf| mf.saturating_sub(failures_count.load(Ordering::SeqCst)));
                    if maxfail_remaining == Some(0) {
                        stop_flag.store(true, Ordering::SeqCst);
                        break;
                    }

                    if worker
                        .send_cmd(&HostCommand::RunSession {
                            modules: jobs_ref.clone(),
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
                        match WorkerProcess::spawn_xdist_worker(
                            cfg,
                            worker_script,
                            initial_conftests,
                            &worker_id,
                            false,
                            emit_logreports,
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
                        let read_timeout =
                            compute_read_timeout(worker_in_pdb, active_test.as_ref(), timeout_dur);
                        match worker.read_event(read_timeout, &interrupted) {
                            Ok(ReadEventResult::Event(WorkerEvent::TestStart { nodeid })) => {
                                active_test = Some((nodeid, Instant::now()));
                            }
                            Ok(ReadEventResult::Event(WorkerEvent::LogReport(rep))) => {
                                if let Some(ctrl) = controller_ref {
                                    ctrl.forward_log_report(
                                        &rep,
                                        &warnings_acc,
                                        on_live_log_ref,
                                        &interrupted,
                                    );
                                }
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
                            Ok(ReadEventResult::Event(WorkerEvent::DjangoDbAcquire {
                                key,
                                scope_id,
                            })) => {
                                let grant = db_coord.acquire(widx, &key, &scope_id, &interrupted);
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
                                        let new_f =
                                            failures_count.fetch_add(1, Ordering::SeqCst) + 1;
                                        if let Some(mf) = cfg.maxfail {
                                            if new_f >= mf {
                                                stop_flag.store(true, Ordering::SeqCst);
                                            }
                                        }
                                    }
                                }
                                on_result_ref(std::slice::from_ref(&rec));
                                results_acc.lock().unwrap().push(rec);
                            }
                            Ok(ReadEventResult::Event(WorkerEvent::TestResults {
                                results: batch,
                            })) => {
                                active_test = None;
                                for rec in &batch {
                                    if !rec.is_subtest {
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
                                }
                                on_result_ref(&batch);
                                results_acc.lock().unwrap().extend(batch);
                            }
                            Ok(ReadEventResult::Event(WorkerEvent::SessionRunDone {
                                deselected,
                            })) => {
                                if widx == 0 {
                                    deselected_acc.fetch_add(deselected, Ordering::Relaxed);
                                }
                                break 'session_loop;
                            }
                            Ok(ReadEventResult::Interrupted) => {
                                worker.kill_and_wait();
                                break 'session_loop;
                            }
                            Ok(ReadEventResult::Timeout) => {
                                db_coord.release_worker(widx);
                                let timed_out_id = active_test
                                    .take()
                                    .map(|(id, _)| id)
                                    .unwrap_or_else(|| "session".to_string());
                                let limit_secs = cfg.timeout.unwrap_or(0.0);
                                let rec = make_timeout_record(&timed_out_id, limit_secs);
                                completed_nodeids.push(timed_out_id);
                                let new_f = failures_count.fetch_add(1, Ordering::SeqCst) + 1;
                                if let Some(mf) = cfg.maxfail {
                                    if new_f >= mf {
                                        stop_flag.store(true, Ordering::SeqCst);
                                    }
                                }
                                if let Some(ctrl) = controller_ref {
                                    ctrl.forward_log_report(
                                        &make_synthetic_log_report(&rec),
                                        &warnings_acc,
                                        on_live_log_ref,
                                        &interrupted,
                                    );
                                }
                                on_result_ref(std::slice::from_ref(&rec));
                                results_acc.lock().unwrap().push(rec);

                                worker.kill_and_wait();
                                if stop_flag.load(Ordering::SeqCst)
                                    || interrupted.load(Ordering::SeqCst)
                                {
                                    break 'session_loop;
                                }
                                match WorkerProcess::spawn_xdist_worker(
                                    cfg,
                                    worker_script,
                                    initial_conftests,
                                    &worker_id,
                                    false,
                                    emit_logreports,
                                    &interrupted,
                                ) {
                                    Ok(w) => worker = w,
                                    Err(_) => break 'session_loop,
                                }
                                continue 'session_loop;
                            }
                            Ok(ReadEventResult::Eof) | Err(_) => {
                                db_coord.release_worker(widx);
                                if interrupted.load(Ordering::SeqCst) {
                                    worker.kill_and_wait();
                                    break 'session_loop;
                                }
                                if !strict_tracking && active_test.is_none() {
                                    strict_tracking = true;
                                    worker.kill_and_wait();
                                    match WorkerProcess::spawn_strict(
                                        cfg,
                                        worker_script,
                                        initial_conftests,
                                        &worker_id,
                                        false,
                                        emit_logreports,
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
                                let new_f = failures_count.fetch_add(1, Ordering::SeqCst) + 1;
                                if let Some(mf) = cfg.maxfail {
                                    if new_f >= mf {
                                        stop_flag.store(true, Ordering::SeqCst);
                                    }
                                }
                                if let Some(ctrl) = controller_ref {
                                    ctrl.forward_log_report(
                                        &make_synthetic_log_report(&rec),
                                        &warnings_acc,
                                        on_live_log_ref,
                                        &interrupted,
                                    );
                                }
                                on_result_ref(std::slice::from_ref(&rec));
                                results_acc.lock().unwrap().push(rec);

                                worker.kill_and_wait();
                                if retries_for_crash >= 3
                                    || stop_flag.load(Ordering::SeqCst)
                                    || interrupted.load(Ordering::SeqCst)
                                {
                                    break 'session_loop;
                                }
                                retries_for_crash += 1;
                                let respawn = if strict_tracking {
                                    WorkerProcess::spawn_strict(
                                        cfg,
                                        worker_script,
                                        initial_conftests,
                                        &worker_id,
                                        false,
                                        emit_logreports,
                                        &interrupted,
                                    )
                                } else {
                                    WorkerProcess::spawn_xdist_worker(
                                        cfg,
                                        worker_script,
                                        initial_conftests,
                                        &worker_id,
                                        false,
                                        emit_logreports,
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

                finish_worker_thread(
                    widx,
                    worker,
                    cfg.is_xdist_worker,
                    has_controller,
                    &failures_count,
                    &interrupted,
                    on_live_log_ref,
                    on_result_ref,
                    &results_acc,
                    &testsuite_props_acc,
                )
            }));
        }
        handles
            .into_iter()
            .filter_map(|h| h.join().ok().flatten())
            .next()
    });

    finalize_pool_outcome(
        cfg,
        controller,
        summary_worker,
        results_acc,
        warnings_acc,
        testsuite_props_acc,
        deselected_acc,
        stop_flag,
        interrupted,
        runtime_info,
        first_err,
        &on_result,
        &on_live_log,
    )
}

const WORKSTEAL_MAX_BATCH: usize = 32;

enum ScheduledDispatch {
    Units(Mutex<VecDeque<WorkUnit>>),
    WorkSteal(Mutex<WorkStealQueues>),
}

impl ScheduledDispatch {
    fn next_unit(&self, worker_idx: usize) -> Option<WorkUnit> {
        match self {
            ScheduledDispatch::Units(q) => q.lock().unwrap().pop_front(),
            ScheduledDispatch::WorkSteal(ws) => ws
                .lock()
                .unwrap()
                .pop_batch_or_steal(worker_idx, WORKSTEAL_MAX_BATCH),
        }
    }
}

struct PreSpawnedWorker {
    process: WorkerProcess,
    sent_modules: HashSet<String>,
    session_loaded: bool,
}

fn pick_priority_error(err_a: anyhow::Error, err_b: anyhow::Error) -> anyhow::Error {
    use super::errors::{WorkerFallbackRequired, WorkerInitError};
    if err_a.is::<WorkerFallbackRequired>() || err_a.is::<WorkerInitError>() {
        return err_a;
    }
    if err_b.is::<WorkerFallbackRequired>() || err_b.is::<WorkerInitError>() {
        return err_b;
    }
    err_a
}

#[allow(clippy::too_many_arguments)]
fn run_scheduled_items_pool<R, F, L, P>(
    cfg: &WorkerRuntimeConfig,
    worker_script: &Path,
    initial_conftests: &[ConftestPayload],
    runnable: &[SelectedModule],
    jobs: Vec<ModulePayload>,
    timings: &TimingsCache,
    parse_error_records: Vec<TestResultRecord>,
    interrupted: Arc<AtomicBool>,
    in_pdb: Arc<AtomicBool>,
    on_ready: R,
    on_result: F,
    on_live_log: L,
    on_pdb_enter: P,
) -> Result<RunOutcome>
where
    R: Fn(&[String], usize) + Send + Sync,
    F: Fn(&[TestResultRecord]) + Send + Sync,
    L: Fn(&str, &str, &str) + Send + Sync,
    P: Fn() + Send + Sync,
{
    let session_collect = needs_session_collect(cfg);
    let lpt_timings = (lpt_allowed(cfg) && !timings.is_empty()).then_some(timings);
    let payload_by_rel: HashMap<String, ModulePayload> = jobs
        .iter()
        .map(|p| (p.rel_path.clone(), p.clone()))
        .collect();

    let dynamic_rel_paths: HashSet<&str> = if session_collect {
        HashSet::new()
    } else {
        runnable
            .iter()
            .filter(|m| {
                // pytest-shard hashes final node ids, so the worker plans every module.
                m.needs_runtime_collection
                    || cfg.shard.is_some()
                    || (cfg.dist_mode == DistMode::LoadGroup && m.has_dynamic_xdist_group)
            })
            .map(|m| m.rel_path.as_str())
            .collect()
    };

    let k_expr_parsed = cfg
        .k_expr
        .as_deref()
        .and_then(|s| FilterExpr::parse(s).ok());
    let lf_set: Option<HashSet<&str>> = cfg
        .lastfailed_only
        .as_deref()
        .map(|v| v.iter().map(String::as_str).collect());

    let mut controller =
        DistributedController::maybe_spawn(cfg, worker_script, initial_conftests, &interrupted)?;
    let emit_logreports = controller.as_ref().is_some_and(|c| c.has_logreport);
    let has_controller = controller.is_some();

    let mut pre_warnings: Vec<WarningRecord> = Vec::new();
    if let Some(ctrl) = controller.as_mut() {
        pre_warnings.append(&mut ctrl.init_warnings);
    }
    let mut pre_collect_errors: Vec<TestResultRecord> = Vec::new();
    let mut pre_deselected = 0usize;
    let mut counted_deselected_init: HashSet<String> = HashSet::new();
    let mut pre_workers: Vec<Option<PreSpawnedWorker>> = Vec::new();
    let all_items: Vec<ScheduledItemInfo>;

    if session_collect {
        let pre_count = cfg.workers.min(runnable.len()).max(1);
        let sent_all: HashSet<String> = jobs.iter().map(|p| p.rel_path.clone()).collect();
        let on_live_log_ref = &on_live_log;
        let jobs_ref = &jobs;
        let interrupted_ref = &interrupted;

        let results: Vec<Result<(PreSpawnedWorker, Vec<WarningRecord>, ScheduleCollectionOutput)>> =
            std::thread::scope(|scope| {
                let mut handles = Vec::with_capacity(pre_count);
                for widx in 0..pre_count {
                    let worker_id = format!("gw{widx}");
                    let sent_all_clone = sent_all.clone();
                    handles.push(scope.spawn(move || {
                        let mut worker = WorkerProcess::spawn_xdist_worker(
                            cfg,
                            worker_script,
                            initial_conftests,
                            &worker_id,
                            false,
                            emit_logreports,
                            interrupted_ref,
                        )?;
                        let mut collect_warnings = Vec::new();
                        let noop_log = |_: &str, _: &str, _: &str| {};
                        let live_log_cb: &dyn Fn(&str, &str, &str) = if widx == 0 {
                            on_live_log_ref
                        } else {
                            &noop_log
                        };
                        let col = worker.collect_for_schedule(
                            jobs_ref.clone(),
                            true,
                            interrupted_ref,
                            &mut |w| {
                                if widx == 0 {
                                    collect_warnings.push(w);
                                }
                            },
                            live_log_cb,
                        )?;
                        Ok((
                            PreSpawnedWorker {
                                process: worker,
                                sent_modules: sent_all_clone,
                                session_loaded: true,
                            },
                            collect_warnings,
                            col,
                        ))
                    }));
                }
                handles
                    .into_iter()
                    .map(|h| {
                        h.join()
                            .unwrap_or_else(|_| Err(anyhow::anyhow!("pre-collect worker panicked")))
                    })
                    .collect()
            });

        let mut first_err: Option<anyhow::Error> = None;
        let mut canonical_items = Vec::new();
        for (widx, res) in results.into_iter().enumerate() {
            match res {
                Ok((mut pre, mut collect_warnings, col)) => {
                    if widx == 0 {
                        pre_warnings.append(&mut pre.process.init_warnings);
                        pre_warnings.append(&mut collect_warnings);
                        canonical_items = col.items;
                        pre_deselected = col.deselected;
                        pre_collect_errors = col.errors;
                    }
                    pre_workers.push(Some(pre));
                }
                Err(e) => {
                    first_err = Some(match first_err {
                        Some(prev) => pick_priority_error(prev, e),
                        None => e,
                    });
                    pre_workers.push(None);
                }
            }
        }
        if let Some(err) = first_err {
            for mut pre in pre_workers.into_iter().flatten() {
                pre.process.kill_and_wait();
            }
            return Err(err);
        }
        all_items = canonical_items;
        for m in runnable {
            counted_deselected_init.insert(m.rel_path.clone());
        }
    } else if !dynamic_rel_paths.is_empty() {
        let dynamic_payloads: Vec<ModulePayload> = jobs
            .iter()
            .filter(|p| dynamic_rel_paths.contains(p.rel_path.as_str()))
            .cloned()
            .collect();
        let pre_count = cfg.workers.min(runnable.len()).max(1);
        let slices = partition_dynamic_modules(dynamic_payloads, pre_count, lpt_timings);

        let on_live_log_ref = &on_live_log;
        let interrupted_ref = &interrupted;

        let results: Vec<
            Result<(
                PreSpawnedWorker,
                Vec<WarningRecord>,
                Option<ScheduleCollectionOutput>,
            )>,
        > = std::thread::scope(|scope| {
            let mut handles = Vec::with_capacity(pre_count);
            for (widx, slice) in slices.into_iter().enumerate() {
                let worker_id = format!("gw{widx}");
                handles.push(scope.spawn(move || {
                    let mut worker = WorkerProcess::spawn_xdist_worker(
                        cfg,
                        worker_script,
                        initial_conftests,
                        &worker_id,
                        false,
                        emit_logreports,
                        interrupted_ref,
                    )?;
                    let mut collect_warnings = Vec::new();
                    let mut sent_mods = HashSet::with_capacity(slice.len());
                    let col = if slice.is_empty() {
                        None
                    } else {
                        for p in &slice {
                            sent_mods.insert(p.rel_path.clone());
                        }
                        Some(worker.collect_for_schedule(
                            slice,
                            false,
                            interrupted_ref,
                            &mut |w| collect_warnings.push(w),
                            on_live_log_ref,
                        )?)
                    };
                    Ok((
                        PreSpawnedWorker {
                            process: worker,
                            sent_modules: sent_mods,
                            session_loaded: false,
                        },
                        collect_warnings,
                        col,
                    ))
                }));
            }
            handles
                .into_iter()
                .map(|h| {
                    h.join()
                        .unwrap_or_else(|_| Err(anyhow::anyhow!("pre-collect worker panicked")))
                })
                .collect()
        });

        let mut first_err: Option<anyhow::Error> = None;
        let mut dyn_by_rel: HashMap<String, Vec<ScheduledItemInfo>> = HashMap::new();
        for res in results {
            match res {
                Ok((mut pre, mut collect_warnings, col)) => {
                    pre_warnings.append(&mut pre.process.init_warnings);
                    pre_warnings.append(&mut collect_warnings);
                    if let Some(c) = col {
                        pre_deselected += c.deselected;
                        pre_collect_errors.extend(c.errors);
                        for it in c.items {
                            dyn_by_rel.entry(it.rel_path.clone()).or_default().push(it);
                        }
                    }
                    pre_workers.push(Some(pre));
                }
                Err(e) => {
                    first_err = Some(match first_err {
                        Some(prev) => pick_priority_error(prev, e),
                        None => e,
                    });
                    pre_workers.push(None);
                }
            }
        }
        if let Some(err) = first_err {
            for mut pre in pre_workers.into_iter().flatten() {
                pre.process.kill_and_wait();
            }
            return Err(err);
        }

        let mut merged = Vec::new();
        for m in runnable {
            counted_deselected_init.insert(m.rel_path.clone());
            if dynamic_rel_paths.contains(m.rel_path.as_str()) {
                if let Some(items) = dyn_by_rel.remove(&m.rel_path) {
                    merged.extend(items);
                }
            } else {
                let (static_items, static_desel) = build_static_scheduled_items_for_module(
                    m,
                    k_expr_parsed.as_ref(),
                    &cfg.deselect,
                    lf_set.as_ref(),
                );
                pre_deselected += static_desel;
                merged.extend(static_items);
            }
        }
        all_items = merged;
    } else {
        // Pure static AST planning: zero Python pre-collection!
        let mut merged = Vec::new();
        for m in runnable {
            counted_deselected_init.insert(m.rel_path.clone());
            let (static_items, static_desel) = build_static_scheduled_items_for_module(
                m,
                k_expr_parsed.as_ref(),
                &cfg.deselect,
                lf_set.as_ref(),
            );
            pre_deselected += static_desel;
            merged.extend(static_items);
        }
        all_items = merged;
    }

    // Handle 0 runnable items (e.g., all skipped/errored during collection or all deselected).
    if all_items.is_empty() || interrupted.load(Ordering::SeqCst) {
        let mut results = Vec::new();
        let mut python_version = detect_python_version_fallback(&cfg.python_exe);
        let mut pytest_version = None;
        let mut terminal_summary = String::new();
        let mut testsuite_properties = Vec::new();
        let mut exitstatus_override = None;

        if let Some(ctrl) = controller.as_ref() {
            python_version = ctrl.python_version.clone();
            pytest_version = ctrl.pytest_version.clone();
            on_ready(&ctrl.report_header, 1);
        } else if let Some(pre) = pre_workers.first().and_then(|s| s.as_ref()) {
            python_version = pre.process.python_version.clone();
            pytest_version = pre.process.pytest_version.clone();
            on_ready(&pre.process.report_header, 1);
        } else {
            on_ready(&[], 1);
        }
        for rec in parse_error_records {
            on_result(std::slice::from_ref(&rec));
            results.push(rec);
        }
        for rec in pre_collect_errors {
            on_result(std::slice::from_ref(&rec));
            results.push(rec);
        }

        let was_interrupted = interrupted.load(Ordering::SeqCst);
        let exitstatus = compute_exitstatus(&results, was_interrupted);
        let mut pre_iter = pre_workers.into_iter().flatten();
        let first_pre = pre_iter.next();
        let extra_pres: Vec<PreSpawnedWorker> = pre_iter.collect();
        if !extra_pres.is_empty() {
            let interrupted_ref = &interrupted;
            let on_live_log_ref = &on_live_log;
            let extra_outs: Vec<_> = std::thread::scope(|scope| {
                let handles: Vec<_> = extra_pres
                    .into_iter()
                    .map(|mut pre| {
                        scope.spawn(move || {
                            pre.process.shutdown_with_summary(
                                exitstatus,
                                None,
                                interrupted_ref,
                                on_live_log_ref,
                            )
                        })
                    })
                    .collect();
                handles.into_iter().filter_map(|h| h.join().ok()).collect()
            });
            for out in extra_outs {
                for rec in out.errors {
                    on_result(std::slice::from_ref(&rec));
                    results.push(rec);
                }
                testsuite_properties.extend(out.testsuite_properties);
            }
        }
        if let Some(mut pre) = first_pre {
            let exitstatus = compute_exitstatus(&results, was_interrupted);
            let summary_input = (!has_controller && pre.process.has_terminal_summary)
                .then(|| summary_results(&results));
            let out = pre.process.shutdown_with_summary(
                exitstatus,
                summary_input,
                &interrupted,
                &on_live_log,
            );
            for rec in out.errors {
                on_result(std::slice::from_ref(&rec));
                results.push(rec);
            }
            if !has_controller {
                terminal_summary = out.terminal_summary;
            }
            testsuite_properties.extend(out.testsuite_properties);
        }
        if let Some(ctrl) = controller {
            let exitstatus = compute_exitstatus(&results, was_interrupted);
            let non_subtest = results.iter().filter(|r| !r.is_subtest).count();
            let failed_count = results
                .iter()
                .filter(|r| !r.is_subtest && r.outcome.is_failure())
                .count();
            let summary_input = ctrl
                .has_terminal_summary
                .then(|| summary_results(&results));
            let mut proc = ctrl.into_process();
            let out = proc.shutdown_with_summary_and_counts(
                exitstatus,
                summary_input,
                Some(non_subtest),
                Some(failed_count),
                &interrupted,
                &on_live_log,
            );
            for rec in out.errors {
                on_result(std::slice::from_ref(&rec));
                results.push(rec);
            }
            terminal_summary = out.terminal_summary;
            testsuite_properties.extend(out.testsuite_properties);
            exitstatus_override = out.session_exitstatus;
        }

        return Ok(RunOutcome {
            python_version,
            pytest_version,
            results,
            warnings: pre_warnings,
            runtime_deselected: pre_deselected,
            hit_maxfail: false,
            interrupted: was_interrupted,
            terminal_summary,
            testsuite_properties,
            exitstatus_override,
        });
    }

    let (dispatch, num_workers) = if cfg.dist_mode == DistMode::WorkSteal {
        let w = cfg.workers.min(all_items.len()).max(1);
        let pre_collected_owner: HashMap<String, usize> =
            if !session_collect && !cfg.stepwise_enabled && !random_order_shuffles(cfg) {
                let mut owners = HashMap::new();
                for (widx, pre_opt) in pre_workers.iter().take(w).enumerate() {
                    if let Some(pre) = pre_opt {
                        for rel in &pre.sent_modules {
                            owners.insert(rel.clone(), widx);
                        }
                    }
                }
                owners
            } else {
                HashMap::new()
            };
        let queues = WorkStealQueues::new(
            all_items,
            w,
            cfg.failed_first.as_deref(),
            cfg.randomly_seed,
            cfg.randomly_reorganize,
            lpt_timings,
            (!pre_collected_owner.is_empty()).then_some(&pre_collected_owner),
        );
        (ScheduledDispatch::WorkSteal(Mutex::new(queues)), w)
    } else {
        let units = build_work_units(
            cfg.dist_mode,
            &all_items,
            cfg.workers,
            cfg.failed_first.as_deref(),
            cfg.randomly_seed,
            cfg.randomly_reorganize,
            lpt_timings,
        );
        let w = cfg.workers.min(units.len()).max(1);
        (
            ScheduledDispatch::Units(Mutex::new(VecDeque::from(units))),
            w,
        )
    };

    let results_acc = Arc::new(Mutex::new(Vec::new()));
    let pending_parse_errors = Arc::new(Mutex::new(parse_error_records));
    let ready_emitted = Arc::new(AtomicBool::new(false));
    let warnings_acc: Arc<Mutex<Vec<WarningRecord>>> = Arc::new(Mutex::new(pre_warnings));
    let testsuite_props_acc: Arc<Mutex<Vec<(String, String)>>> = Arc::new(Mutex::new(Vec::new()));
    let deselected_acc = Arc::new(AtomicUsize::new(pre_deselected));
    let counted_deselected_mods = Arc::new(Mutex::new(counted_deselected_init));
    let reported_collect_mods: Arc<Mutex<HashSet<String>>> = Arc::new(Mutex::new(HashSet::new()));
    let failures_count = Arc::new(AtomicUsize::new(0));
    let stop_flag = Arc::new(AtomicBool::new(false));
    let runtime_info: RuntimeInfoSlot = Arc::new(Mutex::new(None));
    let first_err: Arc<Mutex<Option<anyhow::Error>>> = Arc::new(Mutex::new(None));

    if let Some(ctrl) = controller.as_ref() {
        *runtime_info.lock().unwrap() = Some((
            ctrl.python_version.clone(),
            ctrl.pytest_version.clone(),
        ));
        ready_emitted.store(true, Ordering::SeqCst);
        on_ready(&ctrl.report_header, num_workers);

        let errs = std::mem::take(&mut *pending_parse_errors.lock().unwrap());
        for rec in errs {
            if rec.outcome.is_failure() {
                failures_count.fetch_add(1, Ordering::SeqCst);
            }
            on_result(std::slice::from_ref(&rec));
            results_acc.lock().unwrap().push(rec);
        }
        for rec in pre_collect_errors {
            reported_collect_mods
                .lock()
                .unwrap()
                .insert(rec.nodeid.clone());
            if rec.outcome.is_failure() {
                let new_f = failures_count.fetch_add(1, Ordering::SeqCst) + 1;
                if let Some(mf) = cfg.maxfail {
                    if new_f >= mf {
                        stop_flag.store(true, Ordering::SeqCst);
                    }
                }
            }
            on_result(std::slice::from_ref(&rec));
            results_acc.lock().unwrap().push(rec);
        }
    } else if let Some(pre) = pre_workers.first().and_then(|s| s.as_ref()) {
        *runtime_info.lock().unwrap() = Some((
            pre.process.python_version.clone(),
            pre.process.pytest_version.clone(),
        ));
        ready_emitted.store(true, Ordering::SeqCst);
        on_ready(&pre.process.report_header, num_workers);

        let errs = std::mem::take(&mut *pending_parse_errors.lock().unwrap());
        for rec in errs {
            if rec.outcome.is_failure() {
                failures_count.fetch_add(1, Ordering::SeqCst);
            }
            on_result(std::slice::from_ref(&rec));
            results_acc.lock().unwrap().push(rec);
        }
        for rec in pre_collect_errors {
            reported_collect_mods
                .lock()
                .unwrap()
                .insert(rec.nodeid.clone());
            if rec.outcome.is_failure() {
                let new_f = failures_count.fetch_add(1, Ordering::SeqCst) + 1;
                if let Some(mf) = cfg.maxfail {
                    if new_f >= mf {
                        stop_flag.store(true, Ordering::SeqCst);
                    }
                }
            }
            on_result(std::slice::from_ref(&rec));
            results_acc.lock().unwrap().push(rec);
        }
    }

    let controller_ref = controller.as_ref();
    let dispatch_ref = &dispatch;
    let payload_by_rel_ref = &payload_by_rel;
    let jobs_ref = &jobs;
    let on_ready_ref = &on_ready;
    let on_result_ref = &on_result;
    let on_live_log_ref = &on_live_log;
    let on_pdb_enter_ref = &on_pdb_enter;

    // Cleanly shut down any extra pre-spawned workers if fewer work units than workers were found.
    if pre_workers.len() > num_workers {
        let extra: Vec<PreSpawnedWorker> = pre_workers.drain(num_workers..).flatten().collect();
        if !extra.is_empty() {
            let interrupted_ref = &interrupted;
            let on_live_log_ref = &on_live_log;
            std::thread::scope(|scope| {
                for mut pre in extra {
                    scope.spawn(move || {
                        let _ = pre
                            .process
                            .shutdown_with_summary(0, None, interrupted_ref, on_live_log_ref);
                    });
                }
            });
        }
    }

    let db_coord = DjangoDbCoordinator::new();
    let summary_worker: Option<WorkerProcess> = std::thread::scope(|scope| {
        let mut handles = Vec::with_capacity(num_workers);
        for widx in 0..num_workers {
            let taken_pre = pre_workers.get_mut(widx).and_then(Option::take);
            let results_acc = Arc::clone(&results_acc);
            let pending_parse_errors = Arc::clone(&pending_parse_errors);
            let ready_emitted = Arc::clone(&ready_emitted);
            let warnings_acc = Arc::clone(&warnings_acc);
            let testsuite_props_acc = Arc::clone(&testsuite_props_acc);
            let deselected_acc = Arc::clone(&deselected_acc);
            let counted_deselected_mods = Arc::clone(&counted_deselected_mods);
            let reported_collect_mods = Arc::clone(&reported_collect_mods);
            let failures_count = Arc::clone(&failures_count);
            let stop_flag = Arc::clone(&stop_flag);
            let interrupted = Arc::clone(&interrupted);
            let in_pdb = Arc::clone(&in_pdb);
            let runtime_info = Arc::clone(&runtime_info);
            let first_err = Arc::clone(&first_err);
            let db_coord = Arc::clone(&db_coord);
            let worker_id = format!("gw{widx}");

            handles.push(scope.spawn(move || -> Option<WorkerProcess> {
                let _coord_guard = WorkerCoordGuard::new(Arc::clone(&db_coord), widx);
                let (mut worker, mut sent_modules, mut session_loaded) = match taken_pre {
                    Some(pre) => (pre.process, pre.sent_modules, pre.session_loaded),
                    None => match WorkerProcess::spawn_xdist_worker(
                        cfg,
                        worker_script,
                        initial_conftests,
                        &worker_id,
                        false,
                        emit_logreports,
                        &interrupted,
                    ) {
                        Ok(w) => (w, HashSet::new(), false),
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
                    },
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
                        *info =
                            Some((worker.python_version.clone(), worker.pytest_version.clone()));
                    }
                }

                if !ready_emitted.swap(true, Ordering::SeqCst) {
                    on_ready_ref(&worker.report_header, num_workers);
                    let errs = std::mem::take(&mut *pending_parse_errors.lock().unwrap());
                    for rec in errs {
                        on_result_ref(std::slice::from_ref(&rec));
                        results_acc.lock().unwrap().push(rec);
                    }
                }

                let timeout_dur = cfg.timeout.map(Duration::from_secs_f64);
                let mut strict_tracking = cfg.timeout.is_some();

                while !stop_flag.load(Ordering::SeqCst) && !interrupted.load(Ordering::SeqCst) {
                    let Some(unit) = dispatch_ref.next_unit(widx) else {
                        break;
                    };

                    // Filter out nodeids belonging to modules already known to have failed/skipped collection.
                    let active_nodeids: Vec<String> = {
                        let failed_mods = reported_collect_mods.lock().unwrap();
                        if failed_mods.is_empty() {
                            unit.nodeids.clone()
                        } else {
                            unit.nodeids
                                .iter()
                                .filter(|nid| {
                                    let rel = nid.split("::").next().unwrap_or(nid.as_str());
                                    !failed_mods.contains(rel)
                                })
                                .cloned()
                                .collect()
                        }
                    };
                    if active_nodeids.is_empty() {
                        continue;
                    }

                    let mut completed_nodeids: Vec<String> = Vec::new();
                    let mut retries_for_crash = 0usize;

                    'unit_loop: loop {
                        if stop_flag.load(Ordering::SeqCst) || interrupted.load(Ordering::SeqCst) {
                            break;
                        }
                        if !active_nodeids
                            .iter()
                            .any(|n| !completed_nodeids.contains(n))
                        {
                            break;
                        }
                        let maxfail_remaining = cfg
                            .maxfail
                            .map(|mf| mf.saturating_sub(failures_count.load(Ordering::SeqCst)));
                        if maxfail_remaining == Some(0) {
                            stop_flag.store(true, Ordering::SeqCst);
                            break;
                        }

                        // Send only modules this worker process has not yet collected/cached.
                        let modules_to_send: Vec<ModulePayload> = if session_collect {
                            if session_loaded {
                                Vec::new()
                            } else {
                                jobs_ref.clone()
                            }
                        } else {
                            let needed_rels: HashSet<&str> = active_nodeids
                                .iter()
                                .filter(|n| !completed_nodeids.contains(n))
                                .filter_map(|n| n.split("::").next())
                                .collect();
                            unit.rel_paths
                                .iter()
                                .filter(|r| {
                                    needed_rels.contains(r.as_str()) && !sent_modules.contains(*r)
                                })
                                .filter_map(|r| payload_by_rel_ref.get(r).cloned())
                                .collect()
                        };

                        if worker
                            .send_cmd(&HostCommand::RunItems {
                                modules: modules_to_send.clone(),
                                nodeids: active_nodeids.clone(),
                                skip_nodeids: completed_nodeids.clone(),
                                session_mode: session_collect,
                                reruns: cfg.reruns,
                                maxfail_remaining,
                            })
                            .is_err()
                        {
                            worker.kill_and_wait();
                            sent_modules.clear();
                            session_loaded = false;
                            if interrupted.load(Ordering::SeqCst) || retries_for_crash >= 3 {
                                break;
                            }
                            retries_for_crash += 1;
                            match WorkerProcess::spawn_xdist_worker(
                                cfg,
                                worker_script,
                                initial_conftests,
                                &worker_id,
                                false,
                                emit_logreports,
                                &interrupted,
                            ) {
                                Ok(w) => worker = w,
                                Err(_) => break,
                            }
                            continue;
                        }

                        if session_collect {
                            session_loaded = true;
                        } else {
                            for m in &modules_to_send {
                                sent_modules.insert(m.rel_path.clone());
                            }
                        }

                        let mut active_test: Option<(String, Instant)> = None;
                        let mut worker_in_pdb = false;

                        loop {
                            let read_timeout = compute_read_timeout(
                                worker_in_pdb,
                                active_test.as_ref(),
                                timeout_dur,
                            );

                            match worker.read_event(read_timeout, &interrupted) {
                                Ok(ReadEventResult::Event(WorkerEvent::TestStart { nodeid })) => {
                                    active_test = Some((nodeid, Instant::now()));
                                }
                                Ok(ReadEventResult::Event(WorkerEvent::LogReport(rep))) => {
                                    if let Some(ctrl) = controller_ref {
                                        ctrl.forward_log_report(
                                            &rep,
                                            &warnings_acc,
                                            on_live_log_ref,
                                            &interrupted,
                                        );
                                    }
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
                                Ok(ReadEventResult::Event(WorkerEvent::DjangoDbAcquire {
                                    key,
                                    scope_id,
                                })) => {
                                    let grant =
                                        db_coord.acquire(widx, &key, &scope_id, &interrupted);
                                    let _ = worker.send_cmd(&HostCommand::DjangoDbGrant {
                                        role: grant.role,
                                        prune_stale: grant.prune_stale,
                                    });
                                    if let Some((nid, _)) = active_test.take() {
                                        active_test = Some((nid, Instant::now()));
                                    }
                                }
                                Ok(ReadEventResult::Event(WorkerEvent::DjangoDbBuilt {
                                    key,
                                    ok,
                                })) => {
                                    db_coord.complete(&key, ok);
                                    if let Some((nid, _)) = active_test.take() {
                                        active_test = Some((nid, Instant::now()));
                                    }
                                }
                                Ok(ReadEventResult::Event(WorkerEvent::TestResult(rec))) => {
                                    if rec.phase == "collect" {
                                        let is_new = reported_collect_mods
                                            .lock()
                                            .unwrap()
                                            .insert(rec.nodeid.clone());
                                        if !is_new {
                                            continue;
                                        }
                                    }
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
                                    on_result_ref(std::slice::from_ref(&rec));
                                    results_acc.lock().unwrap().push(rec);
                                }
                                Ok(ReadEventResult::Event(WorkerEvent::TestResults {
                                    results: batch,
                                })) => {
                                    active_test = None;
                                    for rec in &batch {
                                        if !rec.is_subtest {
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
                                    }
                                    on_result_ref(&batch);
                                    results_acc.lock().unwrap().extend(batch);
                                }
                                Ok(ReadEventResult::Event(WorkerEvent::ItemsDone {
                                    deselected,
                                    module_deselected,
                                })) => {
                                    if deselected > 0 {
                                        deselected_acc.fetch_add(deselected, Ordering::Relaxed);
                                    }
                                    if !module_deselected.is_empty() {
                                        let mut seen = counted_deselected_mods.lock().unwrap();
                                        for (rel, d) in module_deselected {
                                            if d > 0 && seen.insert(rel) {
                                                deselected_acc.fetch_add(d, Ordering::Relaxed);
                                            }
                                        }
                                    }
                                    break 'unit_loop;
                                }
                                Ok(ReadEventResult::Interrupted) => {
                                    worker.kill_and_wait();
                                    break 'unit_loop;
                                }
                                Ok(ReadEventResult::Timeout) => {
                                    db_coord.release_worker(widx);
                                    let had_active = active_test.is_some();
                                    let timed_out_id = active_test
                                        .take()
                                        .map(|(id, _)| id)
                                        .unwrap_or_else(|| unit.label.clone());
                                    let limit_secs = cfg.timeout.unwrap_or(0.0);
                                    let rec = make_timeout_record(&timed_out_id, limit_secs);
                                    completed_nodeids.push(timed_out_id);
                                    let new_f = failures_count.fetch_add(1, Ordering::SeqCst) + 1;
                                    if let Some(mf) = cfg.maxfail {
                                        if new_f >= mf {
                                            stop_flag.store(true, Ordering::SeqCst);
                                        }
                                    }
                                    if let Some(ctrl) = controller_ref {
                                        ctrl.forward_log_report(
                                            &make_synthetic_log_report(&rec),
                                            &warnings_acc,
                                            on_live_log_ref,
                                            &interrupted,
                                        );
                                    }
                                    on_result_ref(std::slice::from_ref(&rec));
                                    results_acc.lock().unwrap().push(rec);

                                    worker.kill_and_wait();
                                    sent_modules.clear();
                                    session_loaded = false;
                                    if stop_flag.load(Ordering::SeqCst)
                                        || interrupted.load(Ordering::SeqCst)
                                    {
                                        break 'unit_loop;
                                    }
                                    match WorkerProcess::spawn_xdist_worker(
                                        cfg,
                                        worker_script,
                                        initial_conftests,
                                        &worker_id,
                                        false,
                                        emit_logreports,
                                        &interrupted,
                                    ) {
                                        Ok(w) => worker = w,
                                        Err(_) => break 'unit_loop,
                                    }
                                    if !had_active {
                                        break 'unit_loop;
                                    }
                                    continue 'unit_loop;
                                }
                                Ok(ReadEventResult::Eof) | Err(_) => {
                                    db_coord.release_worker(widx);
                                    if interrupted.load(Ordering::SeqCst) {
                                        worker.kill_and_wait();
                                        break 'unit_loop;
                                    }
                                    if !strict_tracking && active_test.is_none() {
                                        strict_tracking = true;
                                        worker.kill_and_wait();
                                        sent_modules.clear();
                                        session_loaded = false;
                                        match WorkerProcess::spawn_strict(
                                            cfg,
                                            worker_script,
                                            initial_conftests,
                                            &worker_id,
                                            false,
                                            emit_logreports,
                                            &interrupted,
                                        ) {
                                            Ok(w) => worker = w,
                                            Err(_) => break 'unit_loop,
                                        }
                                        continue 'unit_loop;
                                    }
                                    let crashed_id = active_test
                                        .take()
                                        .map(|(id, _)| id)
                                        .unwrap_or_else(|| unit.label.clone());
                                    let rec = make_crash_record(&crashed_id);
                                    completed_nodeids.push(crashed_id);
                                    let new_f = failures_count.fetch_add(1, Ordering::SeqCst) + 1;
                                    if let Some(mf) = cfg.maxfail {
                                        if new_f >= mf {
                                            stop_flag.store(true, Ordering::SeqCst);
                                        }
                                    }
                                    if let Some(ctrl) = controller_ref {
                                        ctrl.forward_log_report(
                                            &make_synthetic_log_report(&rec),
                                            &warnings_acc,
                                            on_live_log_ref,
                                            &interrupted,
                                        );
                                    }
                                    on_result_ref(std::slice::from_ref(&rec));
                                    results_acc.lock().unwrap().push(rec);

                                    worker.kill_and_wait();
                                    sent_modules.clear();
                                    session_loaded = false;
                                    if retries_for_crash >= 3
                                        || stop_flag.load(Ordering::SeqCst)
                                        || interrupted.load(Ordering::SeqCst)
                                    {
                                        break 'unit_loop;
                                    }
                                    retries_for_crash += 1;
                                    let respawn = if strict_tracking {
                                        WorkerProcess::spawn_strict(
                                            cfg,
                                            worker_script,
                                            initial_conftests,
                                            &worker_id,
                                            false,
                                            emit_logreports,
                                            &interrupted,
                                        )
                                    } else {
                                        WorkerProcess::spawn_xdist_worker(
                                            cfg,
                                            worker_script,
                                            initial_conftests,
                                            &worker_id,
                                            false,
                                            emit_logreports,
                                            &interrupted,
                                        )
                                    };
                                    match respawn {
                                        Ok(w) => worker = w,
                                        Err(_) => break 'unit_loop,
                                    }
                                    continue 'unit_loop;
                                }
                                Ok(ReadEventResult::Event(_)) => {}
                            }
                        }
                    }
                }

                finish_worker_thread(
                    widx,
                    worker,
                    cfg.is_xdist_worker,
                    has_controller,
                    &failures_count,
                    &interrupted,
                    on_live_log_ref,
                    on_result_ref,
                    &results_acc,
                    &testsuite_props_acc,
                )
            }));
        }
        handles
            .into_iter()
            .filter_map(|h| h.join().ok().flatten())
            .next()
    });

    finalize_pool_outcome(
        cfg,
        controller,
        summary_worker,
        results_acc,
        warnings_acc,
        testsuite_props_acc,
        deselected_acc,
        stop_flag,
        interrupted,
        runtime_info,
        first_err,
        &on_result,
        &on_live_log,
    )
}

fn compute_read_timeout(
    worker_in_pdb: bool,
    active_test: Option<&(String, Instant)>,
    timeout_dur: Option<Duration>,
) -> Option<Duration> {
    if worker_in_pdb {
        return None;
    }
    match (active_test, timeout_dur) {
        (Some((_, started)), Some(limit)) => {
            let elapsed = started.elapsed();
            Some(limit.saturating_sub(elapsed).max(Duration::from_millis(1)))
        }
        (None, Some(limit)) => Some(limit.max(Duration::from_secs(30))),
        (_, None) => None,
    }
}

#[allow(clippy::too_many_arguments)]
fn finish_worker_thread(
    widx: usize,
    mut worker: WorkerProcess,
    is_xdist_worker: bool,
    has_controller: bool,
    failures_count: &AtomicUsize,
    interrupted: &AtomicBool,
    on_live_log: &dyn Fn(&str, &str, &str),
    on_result: &dyn Fn(&[TestResultRecord]),
    results_acc: &Mutex<Vec<TestResultRecord>>,
    testsuite_props_acc: &Mutex<Vec<(String, String)>>,
) -> Option<WorkerProcess> {
    if !has_controller
        && widx == 0
        && (!is_xdist_worker || worker.has_terminal_summary)
        && !interrupted.load(Ordering::SeqCst)
    {
        return Some(worker);
    }
    let exitstatus = if failures_count.load(Ordering::SeqCst) > 0 {
        1
    } else {
        0
    };
    let out = worker.shutdown_with_summary(exitstatus, None, interrupted, on_live_log);
    for rec in out.errors {
        on_result(std::slice::from_ref(&rec));
        results_acc.lock().unwrap().push(rec);
    }
    if !out.testsuite_properties.is_empty() {
        testsuite_props_acc
            .lock()
            .unwrap()
            .extend(out.testsuite_properties);
    }
    None
}

#[allow(clippy::too_many_arguments)]
fn finalize_pool_outcome(
    cfg: &WorkerRuntimeConfig,
    controller: Option<DistributedController>,
    summary_worker: Option<WorkerProcess>,
    results_acc: Arc<Mutex<Vec<TestResultRecord>>>,
    warnings_acc: Arc<Mutex<Vec<WarningRecord>>>,
    testsuite_props_acc: Arc<Mutex<Vec<(String, String)>>>,
    deselected_acc: Arc<AtomicUsize>,
    stop_flag: Arc<AtomicBool>,
    interrupted: Arc<AtomicBool>,
    runtime_info: RuntimeInfoSlot,
    first_err: Arc<Mutex<Option<anyhow::Error>>>,
    on_result: &dyn Fn(&[TestResultRecord]),
    on_live_log: &dyn Fn(&str, &str, &str),
) -> Result<RunOutcome> {
    let was_interrupted = interrupted.load(Ordering::SeqCst);
    if !was_interrupted {
        if let Some(err) = first_err.lock().unwrap().take() {
            return Err(err);
        }
    }

    let mut terminal_summary = String::new();
    let mut exitstatus_override = None;
    if let Some(ctrl) = controller {
        let (exitstatus, input, non_subtest, failed_count) = {
            let guard = results_acc.lock().unwrap();
            let es = compute_exitstatus(&guard, was_interrupted);
            let inp = ctrl.has_terminal_summary.then(|| summary_results(&guard));
            let total = guard.iter().filter(|r| !r.is_subtest).count();
            let failed = guard
                .iter()
                .filter(|r| !r.is_subtest && r.outcome.is_failure())
                .count();
            (es, inp, total, failed)
        };
        let mut proc = ctrl.into_process();
        let out = proc.shutdown_with_summary_and_counts(
            exitstatus,
            input,
            Some(non_subtest),
            Some(failed_count),
            &interrupted,
            on_live_log,
        );
        for rec in out.errors {
            on_result(std::slice::from_ref(&rec));
            results_acc.lock().unwrap().push(rec);
        }
        if !out.testsuite_properties.is_empty() {
            testsuite_props_acc
                .lock()
                .unwrap()
                .extend(out.testsuite_properties);
        }
        terminal_summary = out.terminal_summary;
        exitstatus_override = out.session_exitstatus;
    } else if let Some(mut worker) = summary_worker {
        let (exitstatus, input) = {
            let guard = results_acc.lock().unwrap();
            let es = compute_exitstatus(&guard, was_interrupted);
            let inp = worker.has_terminal_summary.then(|| summary_results(&guard));
            (es, inp)
        };
        let out = worker.shutdown_with_summary(exitstatus, input, &interrupted, on_live_log);
        for rec in out.errors {
            on_result(std::slice::from_ref(&rec));
            results_acc.lock().unwrap().push(rec);
        }
        if !out.testsuite_properties.is_empty() {
            testsuite_props_acc
                .lock()
                .unwrap()
                .extend(out.testsuite_properties);
        }
        terminal_summary = out.terminal_summary;
        if !cfg.is_xdist_worker {
            exitstatus_override = out.session_exitstatus;
        }
    }

    let (python_version, pytest_version) = runtime_info
        .lock()
        .unwrap()
        .clone()
        .unwrap_or_else(|| (detect_python_version_fallback(&cfg.python_exe), None));

    let results = Arc::try_unwrap(results_acc).unwrap().into_inner().unwrap();
    let warnings = Arc::try_unwrap(warnings_acc).unwrap().into_inner().unwrap();
    let testsuite_properties = Arc::try_unwrap(testsuite_props_acc)
        .unwrap()
        .into_inner()
        .unwrap();

    Ok(RunOutcome {
        python_version,
        pytest_version,
        results,
        warnings,
        runtime_deselected: deselected_acc.load(Ordering::Relaxed),
        hit_maxfail: stop_flag.load(Ordering::SeqCst),
        interrupted: was_interrupted,
        terminal_summary,
        testsuite_properties,
        exitstatus_override,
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
