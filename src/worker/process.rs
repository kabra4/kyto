//! One Python worker process: spawn, IPC handshake, command send, interruptible event reads.

use anyhow::{Context, Result, bail};
use std::fs;
use std::io::{BufRead, BufReader, Write};
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant};

use crate::ipc::{IpcListener, IpcStream, IpcTransportKind};
use crate::protocol::{
    ConftestPayload, HostCommand, LogReportRecord, ModulePayload, ScheduledItemInfo,
    TestResultRecord, WarningRecord, WorkerEvent,
};

use super::config::WorkerRuntimeConfig;
use super::errors::{WorkerFallbackRequired, WorkerInitError};
use super::payload::next_shard_path;

const INTERRUPT_POLL_INTERVAL: Duration = Duration::from_millis(75);

pub(super) enum ReadEventResult {
    Event(WorkerEvent),
    Timeout,
    Interrupted,
    Eof,
}

pub(super) struct WorkerProcess {
    pub(super) child: Child,
    cleanup_path: Option<PathBuf>,
    reader: BufReader<IpcStream>,
    writer: IpcStream,
    last_read_timeout: Option<Duration>,
    pub(super) python_version: String,
    pub(super) pytest_version: Option<String>,
    /// Lines from `pytest_report_header`, sent with `init_ok`.
    pub(super) report_header: Vec<String>,
    /// A loaded conftest or plugin implements `pytest_terminal_summary`.
    pub(super) has_terminal_summary: bool,
    /// A loaded conftest or plugin implements `pytest_runtest_logreport`.
    pub(super) has_logreport: bool,
    /// Warnings emitted during `handle_init` (e.g. `pytest_configure` / config warnings).
    pub(super) init_warnings: Vec<WarningRecord>,
}

/// Result of `HostCommand::CollectForSchedule`.
pub(super) struct ScheduleCollectionOutput {
    pub(super) items: Vec<ScheduledItemInfo>,
    pub(super) deselected: usize,
    pub(super) errors: Vec<TestResultRecord>,
}

/// What a worker sends back when its session is torn down.
#[derive(Default)]
pub(super) struct ShutdownOutput {
    pub(super) errors: Vec<TestResultRecord>,
    pub(super) terminal_summary: String,
    pub(super) testsuite_properties: Vec<(String, String)>,
    pub(super) session_exitstatus: Option<i32>,
}

impl WorkerProcess {
    pub(super) fn spawn_raw(
        python_exe: &Path,
        rootdir: &Path,
        capture: bool,
        inherit_tty: bool,
        ipc_kind: IpcTransportKind,
        worker_script: &Path,
        interrupted: &AtomicBool,
    ) -> Result<Self> {
        let (mut listener, auth_token) = IpcListener::bind(ipc_kind)?;
        let endpoint = listener.endpoint().to_string();

        let mut cmd = Command::new(python_exe);
        cmd.arg("-u")
            .arg(worker_script)
            .arg(&endpoint)
            .env("KYTO_IPC_TOKEN", &auth_token)
            .current_dir(rootdir);

        if inherit_tty {
            cmd.stdin(Stdio::inherit())
                .stdout(Stdio::inherit())
                .stderr(Stdio::inherit());
        } else {
            cmd.stdin(Stdio::null());
            if capture {
                cmd.stdout(Stdio::null()).stderr(Stdio::piped());
            } else {
                cmd.stdout(Stdio::inherit()).stderr(Stdio::inherit());
            }
        }

        let mut child = cmd.spawn().with_context(|| {
            format!(
                "failed to spawn Python worker using {}",
                python_exe.display()
            )
        })?;

        let deadline = Instant::now() + Duration::from_secs(10);
        let stream = loop {
            if interrupted.load(Ordering::SeqCst) {
                let _ = child.kill();
                let _ = child.wait();
                bail!("interrupted while starting Python worker");
            }
            match listener.accept_nonblocking() {
                Ok(s) => break s,
                Err(e) if e.kind() == std::io::ErrorKind::WouldBlock => {
                    if let Ok(Some(status)) = child.try_wait() {
                        let mut err_out = String::new();
                        if let Some(mut se) = child.stderr.take() {
                            use std::io::Read;
                            let _ = se.read_to_string(&mut err_out);
                        }
                        bail!(
                            "Python worker exited immediately with {}:\n{}",
                            status,
                            err_out.trim()
                        );
                    }
                    if Instant::now() >= deadline {
                        let _ = child.kill();
                        let _ = child.wait();
                        bail!("timed out waiting for Python worker to connect");
                    }
                    std::thread::sleep(Duration::from_millis(1));
                }
                Err(e) => {
                    let _ = child.kill();
                    let _ = child.wait();
                    return Err(e.into());
                }
            }
        };

        let cleanup_path = listener.take_cleanup_path();
        drop(listener);

        let writer = stream.try_clone()?;
        let reader = BufReader::new(stream);

        let mut worker = Self {
            child,
            cleanup_path,
            reader,
            writer,
            last_read_timeout: None,
            python_version: String::new(),
            report_header: Vec::new(),
            has_terminal_summary: false,
            has_logreport: false,
            init_warnings: Vec::new(),
            pytest_version: None,
        };

        // Expect Ready handshake and verify IPC authentication token.
        match worker.read_event(Some(Duration::from_secs(10)), interrupted)? {
            ReadEventResult::Event(WorkerEvent::Ready {
                python_version,
                pytest_version,
                auth_token: peer_token,
            }) => {
                if peer_token.as_deref() != Some(auth_token.as_str()) {
                    worker.kill_and_wait();
                    bail!("IPC handshake authentication failed");
                }
                worker.python_version = python_version;
                worker.pytest_version = pytest_version;
            }
            ReadEventResult::Interrupted => {
                worker.kill_and_wait();
                bail!("interrupted during worker handshake");
            }
            _ => {
                worker.kill_and_wait();
                bail!("Python worker did not send Ready handshake");
            }
        }

        Ok(worker)
    }

    pub(super) fn spawn(
        cfg: &WorkerRuntimeConfig,
        worker_script: &Path,
        initial_conftests: &[ConftestPayload],
        worker_id: &str,
        inherit_tty: bool,
        interrupted: &AtomicBool,
    ) -> Result<Self> {
        Self::spawn_with_role(
            cfg,
            worker_script,
            initial_conftests,
            worker_id,
            inherit_tty,
            cfg.is_xdist_worker,
            true,
            false,
            false,
            interrupted,
        )
    }

    pub(super) fn spawn_strict(
        cfg: &WorkerRuntimeConfig,
        worker_script: &Path,
        initial_conftests: &[ConftestPayload],
        worker_id: &str,
        inherit_tty: bool,
        emit_logreports: bool,
        interrupted: &AtomicBool,
    ) -> Result<Self> {
        Self::spawn_with_role(
            cfg,
            worker_script,
            initial_conftests,
            worker_id,
            inherit_tty,
            cfg.is_xdist_worker,
            true,
            emit_logreports,
            true,
            interrupted,
        )
    }

    pub(super) fn spawn_xdist_worker(
        cfg: &WorkerRuntimeConfig,
        worker_script: &Path,
        initial_conftests: &[ConftestPayload],
        worker_id: &str,
        inherit_tty: bool,
        emit_logreports: bool,
        interrupted: &AtomicBool,
    ) -> Result<Self> {
        Self::spawn_with_role(
            cfg,
            worker_script,
            initial_conftests,
            worker_id,
            inherit_tty,
            cfg.is_xdist_worker,
            true,
            emit_logreports,
            false,
            interrupted,
        )
    }

    /// Spawn the distributed controller (`master`, `is_xdist_worker = false`, no `workerinput`,
    /// no coverage tracing) for controller-side hooks under `-n`.
    pub(super) fn spawn_controller(
        cfg: &WorkerRuntimeConfig,
        worker_script: &Path,
        initial_conftests: &[ConftestPayload],
        interrupted: &AtomicBool,
    ) -> Result<Self> {
        Self::spawn_with_role(
            cfg,
            worker_script,
            initial_conftests,
            "master",
            false,
            false,
            false,
            false,
            false,
            interrupted,
        )
    }

    #[allow(clippy::too_many_arguments)]
    fn spawn_with_role(
        cfg: &WorkerRuntimeConfig,
        worker_script: &Path,
        initial_conftests: &[ConftestPayload],
        worker_id: &str,
        inherit_tty: bool,
        is_xdist_worker: bool,
        traces: bool,
        emit_logreports: bool,
        strict_tracking: bool,
        interrupted: &AtomicBool,
    ) -> Result<Self> {
        let mut worker = Self::spawn_raw(
            &cfg.python_exe,
            &cfg.rootdir,
            cfg.capture,
            inherit_tty,
            cfg.ipc_kind,
            worker_script,
            interrupted,
        )?;

        // The controller (`traces == false`) runs no tests, so it traces nothing.
        let testmon_shard_path = if traces {
            next_shard_path(cfg.testmon_shard_dir.as_deref(), worker_id)
        } else {
            None
        };
        let cov_enabled = traces && cfg.cov_enabled;
        let cov_shard_path = if cov_enabled {
            next_shard_path(cfg.cov_shard_dir.as_deref(), worker_id)
        } else {
            None
        };

        worker.send_cmd(&HostCommand::Init {
            rootdir: cfg.rootdir.to_string_lossy().to_string(),
            pythonpath: cfg.pythonpath.clone(),
            capture: cfg.capture,
            tb_style: cfg.tb_style.clone(),
            xfail_strict: cfg.xfail_strict,
            k_expr: cfg.k_expr.clone(),
            m_expr: cfg.m_expr.clone(),
            lastfailed_only: cfg.lastfailed_only.clone(),
            failed_first: cfg.failed_first.clone(),
            conftests: initial_conftests.to_vec(),
            extra_args: cfg.extra_args.clone(),
            raw_args: cfg.raw_args.clone(),
            ini_values: cfg.ini_values.clone(),
            config_file: cfg.config_file.clone(),
            env_vars: cfg.env_vars.clone(),
            randomly_seed: cfg.randomly_seed,
            randomly_reorganize: cfg.randomly_reorganize,
            randomly_reset_seed: cfg.randomly_reset_seed,
            random_order_bucket: cfg.random_order_bucket.clone(),
            random_order_seed: cfg.random_order_seed.clone(),
            cov_enabled,
            cov_source_roots: cfg.cov_source_roots.clone(),
            cov_omit: cfg.cov_omit.clone(),
            cov_include: cfg.cov_include.clone(),
            cov_norecursedirs: cfg.cov_norecursedirs.clone(),
            cov_shard_path,
            cov_contexts: cfg.cov_contexts,
            testmon_shard_path,
            testmon_deselect: cfg.testmon_deselect.clone(),
            worker_id: worker_id.to_string(),
            import_mode: cfg.import_mode.clone(),
            filterwarnings: cfg.filterwarnings.clone(),
            pythonwarnings: cfg.pythonwarnings.clone(),
            pdb: cfg.pdb,
            pdbcls: cfg.pdbcls.clone(),
            trace: cfg.trace,
            log_cli_level: cfg.log_cli_level.clone(),
            log_cli_format: cfg.log_cli_format.clone(),
            log_cli_date_format: cfg.log_cli_date_format.clone(),
            log_level: cfg.log_level.clone(),
            log_format: cfg.log_format.clone(),
            log_date_format: cfg.log_date_format.clone(),
            fallback_auto: cfg.fallback_auto,
            suppressed_plugins: cfg.suppressed_plugins.clone(),
            deselect: cfg.deselect.clone(),
            strict_markers: cfg.strict_markers,
            showlocals: cfg.showlocals,
            setup_show: cfg.setup_show,
            fail_slow: cfg.fail_slow,
            fail_slow_setup: cfg.fail_slow_setup,
            stepwise_start: cfg.stepwise_start.clone(),
            shard_id: cfg.shard.map_or(0, |s| s.id),
            num_shards: cfg.shard.map_or(0, |s| s.total),
            asyncio_mode: cfg.asyncio_mode.clone(),
            asyncio_debug: cfg.asyncio_debug,
            asyncio_default_fixture_loop_scope: cfg.asyncio_default_fixture_loop_scope.clone(),
            asyncio_default_test_loop_scope: cfg.asyncio_default_test_loop_scope.clone(),
            anyio_mode: cfg.anyio_mode.clone(),
            anyio_active_in_suite: cfg.anyio_active_in_suite,
            asyncio_disabled: cfg.asyncio_disabled,
            anyio_disabled: cfg.anyio_disabled,
            asyncio_explicitly_enabled: cfg.asyncio_explicitly_enabled,
            anyio_explicitly_enabled: cfg.anyio_explicitly_enabled,
            dist_mode: cfg.dist_mode.as_str().to_string(),
            is_xdist_worker,
            worker_count: cfg.worker_count,
            testrun_uid: cfg.testrun_uid.clone(),
            numprocesses_opt: cfg.numprocesses_opt,
            maxprocesses_opt: cfg.maxprocesses_opt,
            xdist_disabled: cfg.xdist_disabled,
            doctest_modules: cfg.doctest_modules,
            doctest_glob: cfg.doctest_glob.clone(),
            doctest_report: cfg.doctest_report.as_str().to_string(),
            doctest_ignore_import_errors: cfg.doctest_ignore_import_errors,
            doctest_continue_on_failure: cfg.doctest_continue_on_failure,
            doctest_optionflags: cfg.doctest_optionflags.clone(),
            doctest_encoding: cfg.doctest_encoding.clone(),
            doctest_disabled: cfg.doctest_disabled,
            django: cfg.django.clone(),
            vcr: cfg.vcr.clone(),
            mock_plugins: cfg.mock_plugins.clone(),
            hypothesis: cfg.hypothesis.clone(),
            socket: cfg.socket.clone(),
            split: cfg.split.clone(),
            override_ini: cfg.override_ini.clone(),
            junitxml: cfg.junitxml.clone(),
            junit_prefix: cfg.junit_prefix.clone(),
            junit_family: cfg.junit_family.clone(),
            junitxml_disabled: cfg.junitxml_disabled,
            emit_logreports,
            timeout_enabled: cfg.timeout.is_some() || strict_tracking,
            batch_results: !strict_tracking && cfg.timeout.is_none() && cfg.verbose == 0,
        })?;

        loop {
            match worker.read_event(Some(Duration::from_secs(30)), interrupted)? {
                ReadEventResult::Event(WorkerEvent::Warning(w)) => {
                    worker.init_warnings.push(w);
                }
                ReadEventResult::Event(WorkerEvent::LiveLog { .. }) => {}
                ReadEventResult::Event(WorkerEvent::InitOk {
                    report_header,
                    has_terminal_summary,
                    has_logreport,
                }) => {
                    worker.report_header = report_header;
                    worker.has_terminal_summary = has_terminal_summary;
                    worker.has_logreport = has_logreport;
                    return Ok(worker);
                }
                ReadEventResult::Event(WorkerEvent::FallbackRequired { reason }) => {
                    worker.kill_and_wait();
                    return Err(anyhow::Error::new(WorkerFallbackRequired { reason }));
                }
                ReadEventResult::Event(WorkerEvent::InitError {
                    message,
                    usage_error,
                }) => {
                    worker.kill_and_wait();
                    return Err(anyhow::Error::new(WorkerInitError {
                        message,
                        usage_error,
                    }));
                }
                ReadEventResult::Interrupted => {
                    worker.kill_and_wait();
                    bail!("interrupted during worker init");
                }
                _ => {
                    worker.kill_and_wait();
                    bail!("Python worker exited unexpectedly during init");
                }
            }
        }
    }

    pub(super) fn send_cmd(&mut self, cmd: &HostCommand) -> Result<()> {
        let mut line = serde_json::to_string(cmd)?;
        line.push('\n');
        self.writer.write_all(line.as_bytes())?;
        self.writer.flush()?;
        Ok(())
    }

    /// Interruptible event read: polls in short chunks so `Ctrl+C` wakes up and kills workers
    /// immediately even if Python is blocked in `time.sleep` or C code.
    pub(super) fn read_event(
        &mut self,
        timeout: Option<Duration>,
        interrupted: &AtomicBool,
    ) -> Result<ReadEventResult> {
        let deadline = timeout.map(|d| Instant::now() + d);
        let mut line = String::new();

        loop {
            if interrupted.load(Ordering::SeqCst) {
                return Ok(ReadEventResult::Interrupted);
            }

            if !self.reader.buffer().contains(&b'\n') {
                let step_timeout = match deadline {
                    Some(dl) => {
                        let now = Instant::now();
                        if now >= dl {
                            return Ok(ReadEventResult::Timeout);
                        }
                        dl.saturating_duration_since(now)
                            .min(INTERRUPT_POLL_INTERVAL)
                            .max(Duration::from_millis(1))
                    }
                    None => INTERRUPT_POLL_INTERVAL,
                };

                if self.last_read_timeout != Some(step_timeout) {
                    self.reader.get_ref().set_read_timeout(Some(step_timeout))?;
                    self.last_read_timeout = Some(step_timeout);
                }
            }

            match self.reader.read_line(&mut line) {
                Ok(0) => {
                    if interrupted.load(Ordering::SeqCst) {
                        return Ok(ReadEventResult::Interrupted);
                    }
                    return Ok(ReadEventResult::Eof);
                }
                Ok(_) => {
                    if line.ends_with('\n') {
                        let ev: WorkerEvent =
                            serde_json::from_str(line.trim()).with_context(|| {
                                format!("invalid JSON from worker: {}", line.trim())
                            })?;
                        if let WorkerEvent::CollectionMessage { text } = ev {
                            println!("{text}");
                            line.clear();
                            continue;
                        }
                        return Ok(ReadEventResult::Event(ev));
                    }
                }
                Err(e)
                    if e.kind() == std::io::ErrorKind::WouldBlock
                        || e.kind() == std::io::ErrorKind::TimedOut =>
                {
                    if interrupted.load(Ordering::SeqCst) {
                        return Ok(ReadEventResult::Interrupted);
                    }
                    if let Some(dl) = deadline {
                        if Instant::now() >= dl {
                            return Ok(ReadEventResult::Timeout);
                        }
                    }
                    continue;
                }
                Err(e) if e.kind() == std::io::ErrorKind::Interrupted => {
                    if interrupted.load(Ordering::SeqCst) {
                        return Ok(ReadEventResult::Interrupted);
                    }
                    continue;
                }
                Err(e) => {
                    if interrupted.load(Ordering::SeqCst) {
                        return Ok(ReadEventResult::Interrupted);
                    }
                    return Err(e.into());
                }
            }
        }
    }

    pub(super) fn collect_for_schedule(
        &mut self,
        modules: Vec<ModulePayload>,
        session_mode: bool,
        interrupted: &AtomicBool,
        on_warning: &mut impl FnMut(WarningRecord),
        on_live_log: &dyn Fn(&str, &str, &str),
    ) -> Result<ScheduleCollectionOutput> {
        self.send_cmd(&HostCommand::CollectForSchedule {
            modules,
            session_mode,
        })?;
        loop {
            match self.read_event(Some(Duration::from_secs(60)), interrupted)? {
                ReadEventResult::Event(WorkerEvent::Warning(w)) => on_warning(w),
                ReadEventResult::Event(WorkerEvent::LiveLog {
                    nodeid,
                    phase,
                    line,
                }) => on_live_log(&nodeid, &phase, &line),
                ReadEventResult::Event(WorkerEvent::ScheduleCollected {
                    items,
                    deselected,
                    errors,
                }) => {
                    return Ok(ScheduleCollectionOutput {
                        items,
                        deselected,
                        errors,
                    });
                }
                ReadEventResult::Event(WorkerEvent::FallbackRequired { reason }) => {
                    self.kill_and_wait();
                    return Err(anyhow::Error::new(WorkerFallbackRequired { reason }));
                }
                ReadEventResult::Event(WorkerEvent::InitError {
                    message,
                    usage_error,
                }) => {
                    self.kill_and_wait();
                    return Err(anyhow::Error::new(WorkerInitError {
                        message,
                        usage_error,
                    }));
                }
                ReadEventResult::Interrupted => {
                    self.kill_and_wait();
                    return Ok(ScheduleCollectionOutput {
                        items: Vec::new(),
                        deselected: 0,
                        errors: Vec::new(),
                    });
                }
                _ => {
                    self.kill_and_wait();
                    bail!("Python worker exited unexpectedly during schedule collection");
                }
            }
        }
    }

    /// Forward one worker phase report to the controller's `pytest_runtest_logreport` hooks.
    pub(super) fn send_log_report(
        &mut self,
        report: &LogReportRecord,
        interrupted: &AtomicBool,
        on_warning: &mut impl FnMut(WarningRecord),
        on_live_log: &dyn Fn(&str, &str, &str),
    ) {
        if interrupted.load(Ordering::SeqCst) {
            return;
        }
        if self
            .send_cmd(&HostCommand::LogReport {
                report: report.clone(),
            })
            .is_err()
        {
            return;
        }
        loop {
            match self.read_event(Some(Duration::from_secs(30)), interrupted) {
                Ok(ReadEventResult::Event(WorkerEvent::Warning(w))) => on_warning(w),
                Ok(ReadEventResult::Event(WorkerEvent::LiveLog {
                    nodeid,
                    phase,
                    line,
                })) => on_live_log(&nodeid, &phase, &line),
                Ok(ReadEventResult::Event(WorkerEvent::LogReportDone)) => break,
                _ => break,
            }
        }
    }

    pub(super) fn shutdown_gracefully(
        &mut self,
        exitstatus: i32,
        interrupted: &AtomicBool,
    ) -> ShutdownOutput {
        self.shutdown_with_summary(exitstatus, None, interrupted, &|_, _, _| {})
    }

    /// Tear down the session; with `summary_results`, the worker also runs
    /// `pytest_terminal_summary` over them and returns its text.
    pub(super) fn shutdown_with_summary(
        &mut self,
        exitstatus: i32,
        summary_results: Option<Vec<TestResultRecord>>,
        interrupted: &AtomicBool,
        on_live_log: &dyn Fn(&str, &str, &str),
    ) -> ShutdownOutput {
        self.shutdown_with_summary_and_counts(
            exitstatus,
            summary_results,
            None,
            None,
            interrupted,
            on_live_log,
        )
    }

    /// Like `shutdown_with_summary`, optionally seeding `session.testscollected` / `session.testsfailed`
    /// on the distributed controller before `pytest_sessionfinish`.
    pub(super) fn shutdown_with_summary_and_counts(
        &mut self,
        exitstatus: i32,
        summary_results: Option<Vec<TestResultRecord>>,
        testscollected: Option<usize>,
        testsfailed: Option<usize>,
        interrupted: &AtomicBool,
        on_live_log: &dyn Fn(&str, &str, &str),
    ) -> ShutdownOutput {
        if interrupted.load(Ordering::SeqCst) {
            self.kill_and_wait();
            return ShutdownOutput::default();
        }
        let mut out = ShutdownOutput::default();
        if self
            .send_cmd(&HostCommand::TeardownSession {
                exitstatus,
                summary_results,
                testscollected,
                testsfailed,
            })
            .is_ok()
        {
            loop {
                match self.read_event(Some(Duration::from_secs(15)), interrupted) {
                    Ok(ReadEventResult::Event(WorkerEvent::LiveLog {
                        nodeid,
                        phase,
                        line,
                    })) => on_live_log(&nodeid, &phase, &line),
                    Ok(ReadEventResult::Event(WorkerEvent::SessionDone {
                        errors,
                        terminal_summary,
                        testsuite_properties,
                        session_exitstatus,
                    })) => {
                        out = ShutdownOutput {
                            errors,
                            terminal_summary,
                            testsuite_properties,
                            session_exitstatus,
                        };
                        break;
                    }
                    _ => break,
                }
            }
        }
        let _ = self.send_cmd(&HostCommand::Shutdown);
        let _ = self.child.wait();
        out
    }

    pub(super) fn kill_and_wait(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

impl Drop for WorkerProcess {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
        if let Some(ref p) = self.cleanup_path {
            if !p.as_os_str().is_empty() {
                let _ = fs::remove_file(p);
            }
        }
    }
}
