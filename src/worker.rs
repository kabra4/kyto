use anyhow::{Context, Result, bail};
use rayon::prelude::*;
use std::collections::{HashMap, HashSet, VecDeque};
use std::fs;
use std::io::{BufRead, BufReader, Write};
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use crate::cache::{CacheStore, hash_bytes};
use crate::config::AmerimConfig;
use crate::discover::SelectedModule;
use crate::ipc::{IpcListener, IpcStream, IpcTransportKind};
use crate::protocol::{ConftestPayload, HostCommand, TestOutcome, TestResultRecord, WorkerEvent};
use crate::rewrite::rewrite_assertions;

const WORKER_SCRIPT: &str = include_str!("python/worker.py");
const INTERRUPT_POLL_INTERVAL: Duration = Duration::from_millis(75);

#[derive(Debug, Clone)]
pub struct WorkerRuntimeConfig {
    pub python_exe: PathBuf,
    pub rootdir: PathBuf,
    pub pythonpath: Vec<String>,
    pub capture: bool,
    pub tb_style: String,
    pub xfail_strict: bool,
    pub rewrite: bool,
    pub k_expr: Option<String>,
    pub m_expr: Option<String>,
    pub lastfailed_only: Option<Vec<String>>,
    pub failed_first: Option<Vec<String>>,
    pub workers: usize,
    pub timeout: Option<f64>,
    pub reruns: usize,
    pub maxfail: Option<usize>,
    pub ipc_kind: IpcTransportKind,
}

#[derive(Debug, Clone)]
pub struct RunOutcome {
    pub python_version: String,
    pub pytest_version: Option<String>,
    pub results: Vec<TestResultRecord>,
    pub runtime_deselected: usize,
    pub hit_maxfail: bool,
    pub interrupted: bool,
}

#[derive(Debug, Clone)]
pub struct DynamicCollectionResult {
    pub rel_path: String,
    pub nodeids: Vec<String>,
    pub deselected: usize,
    pub error: Option<String>,
}

/// Resolve the Python interpreter to use for test worker processes (macOS, Linux, Windows).
pub fn resolve_python_executable(explicit: Option<&Path>, rootdir: &Path) -> Result<PathBuf> {
    if let Some(p) = explicit {
        if p.exists() {
            return Ok(p.to_path_buf());
        }
        if let Some(found) = find_in_path(p) {
            return Ok(found);
        }
        bail!("specified Python interpreter not found: {}", p.display());
    }

    let venv_candidates: &[&str] = if cfg!(windows) {
        &["Scripts/python.exe", "Scripts/python3.exe", "bin/python"]
    } else {
        &["bin/python", "bin/python3", "Scripts/python.exe"]
    };

    // 1. Active virtual environment ($VIRTUAL_ENV)
    if let Ok(venv) = std::env::var("VIRTUAL_ENV") {
        for cand in venv_candidates {
            let p = PathBuf::from(&venv).join(cand);
            if p.is_file() {
                return Ok(p);
            }
        }
    }

    // 2. Local .venv / venv walking up from rootdir
    let mut cur = Some(rootdir);
    while let Some(dir) = cur {
        for venv_name in [".venv", "venv"] {
            for cand in venv_candidates {
                let p = dir.join(venv_name).join(cand);
                if p.is_file() {
                    return Ok(p);
                }
            }
        }
        cur = dir.parent();
    }

    // 3. Virtualenv that `amerim` itself is installed into (sibling python next to `amerim` binary)
    if let Ok(exe) = std::env::current_exe() {
        if let Some(bin_dir) = exe.parent() {
            let is_venv = bin_dir
                .parent()
                .map(|p| p.join("pyvenv.cfg").is_file())
                .unwrap_or(false);
            if is_venv {
                let sibling_names: &[&str] = if cfg!(windows) {
                    &["python.exe", "python3.exe"]
                } else {
                    &["python", "python3"]
                };
                for name in sibling_names {
                    let p = bin_dir.join(name);
                    if p.is_file() {
                        return Ok(p);
                    }
                }
            }
        }
    }

    // 4. System python in PATH
    let path_names: &[&str] = if cfg!(windows) {
        &["python.exe", "python3.exe", "py.exe", "python"]
    } else {
        &["python3", "python"]
    };
    for name in path_names {
        if let Some(found) = find_in_path(Path::new(name)) {
            return Ok(found);
        }
    }

    bail!("could not locate a Python interpreter (pass --python <path>)")
}

fn find_in_path(cmd: &Path) -> Option<PathBuf> {
    let path_var = std::env::var_os("PATH")?;
    for dir in std::env::split_paths(&path_var) {
        let cand = dir.join(cmd);
        if cand.is_file() {
            return Some(cand);
        }
        #[cfg(windows)]
        if cand.extension().is_none() {
            let with_exe = cand.with_extension("exe");
            if with_exe.is_file() {
                return Some(with_exe);
            }
        }
    }
    None
}

/// Materialize the embedded `worker.py` into a content-hashed path in the temp directory.
fn ensure_worker_script() -> Result<PathBuf> {
    let hash = &hash_bytes(WORKER_SCRIPT.as_bytes())[..16];
    let path = std::env::temp_dir().join(format!("amerim_worker_{hash}.py"));
    if !path.is_file() {
        let tmp = std::env::temp_dir().join(format!(
            "amerim_worker_{hash}_{}.py.tmp",
            std::process::id()
        ));
        fs::write(&tmp, WORKER_SCRIPT)
            .with_context(|| format!("failed to write embedded worker to {}", tmp.display()))?;
        if fs::rename(&tmp, &path).is_err() {
            // On Windows, rename fails if another process just created `path`.
            let _ = fs::remove_file(&tmp);
        }
    }
    Ok(path)
}

#[derive(Debug, Clone)]
struct PreparedModuleJob {
    rel_path: String,
    abs_path: String,
    rewritten_source: Option<String>,
    conftests: Vec<ConftestPayload>,
    allowed_base_nodeids: Vec<String>,
    node_selectors: Vec<String>,
}

/// Prepare rewritten Python sources for all selected modules and ancestor conftests in parallel.
fn prepare_module_jobs(
    modules: &[SelectedModule],
    rewrite_enabled: bool,
    cache: &CacheStore,
) -> Vec<PreparedModuleJob> {
    if !rewrite_enabled {
        return modules
            .iter()
            .map(|m| PreparedModuleJob {
                rel_path: m.rel_path.clone(),
                abs_path: m.abs_path.to_string_lossy().to_string(),
                rewritten_source: None,
                conftests: m
                    .conftests
                    .iter()
                    .map(|p| ConftestPayload {
                        abs_path: p.to_string_lossy().to_string(),
                        rewritten_source: None,
                    })
                    .collect(),
                allowed_base_nodeids: m.items.iter().map(|i| i.base_nodeid.clone()).collect(),
                node_selectors: m.node_selectors.clone(),
            })
            .collect();
    }

    let mut unique_files: HashSet<PathBuf> = HashSet::new();
    for m in modules {
        unique_files.insert(m.abs_path.clone());
        for cf in &m.conftests {
            unique_files.insert(cf.clone());
        }
    }

    let rewritten_map: HashMap<PathBuf, Option<String>> = unique_files
        .into_par_iter()
        .map(|path| {
            let Ok(bytes) = fs::read(&path) else {
                return (path, None);
            };
            let hash = hash_bytes(&bytes);
            if let Some(cached) = cache.get_rewritten(&hash) {
                return (path, Some(cached));
            }
            let src = String::from_utf8_lossy(&bytes);
            let rw = rewrite_assertions(&src);
            cache.put_rewritten(&hash, &rw);
            (path, Some(rw))
        })
        .collect();

    modules
        .iter()
        .map(|m| PreparedModuleJob {
            rel_path: m.rel_path.clone(),
            abs_path: m.abs_path.to_string_lossy().to_string(),
            rewritten_source: rewritten_map.get(&m.abs_path).cloned().flatten(),
            conftests: m
                .conftests
                .iter()
                .map(|p| ConftestPayload {
                    abs_path: p.to_string_lossy().to_string(),
                    rewritten_source: rewritten_map.get(p).cloned().flatten(),
                })
                .collect(),
            allowed_base_nodeids: m.items.iter().map(|i| i.base_nodeid.clone()).collect(),
            node_selectors: m.node_selectors.clone(),
        })
        .collect()
}

enum ReadEventResult {
    Event(WorkerEvent),
    Timeout,
    Interrupted,
    Eof,
}

struct WorkerProcess {
    child: Child,
    cleanup_path: Option<PathBuf>,
    reader: BufReader<IpcStream>,
    writer: IpcStream,
    python_version: String,
    pytest_version: Option<String>,
}

impl WorkerProcess {
    fn spawn(
        cfg: &WorkerRuntimeConfig,
        worker_script: &Path,
        interrupted: &AtomicBool,
    ) -> Result<Self> {
        let (mut listener, auth_token) = IpcListener::bind(cfg.ipc_kind)?;
        let endpoint = listener.endpoint().to_string();

        let mut cmd = Command::new(&cfg.python_exe);
        cmd.arg("-u")
            .arg(worker_script)
            .arg(&endpoint)
            .env("AMERIM_IPC_TOKEN", &auth_token)
            .current_dir(&cfg.rootdir)
            .stdin(Stdio::null());

        if cfg.capture {
            cmd.stdout(Stdio::null()).stderr(Stdio::piped());
        } else {
            cmd.stdout(Stdio::inherit()).stderr(Stdio::inherit());
        }

        let mut child = cmd.spawn().with_context(|| {
            format!(
                "failed to spawn Python worker using {}",
                cfg.python_exe.display()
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
                    std::thread::sleep(Duration::from_millis(5));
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
            python_version: String::new(),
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
        })?;

        Ok(worker)
    }

    fn send_cmd(&mut self, cmd: &HostCommand) -> Result<()> {
        let mut line = serde_json::to_string(cmd)?;
        line.push('\n');
        self.writer.write_all(line.as_bytes())?;
        self.writer.flush()?;
        Ok(())
    }

    /// Interruptible event read: polls in short chunks so `Ctrl+C` wakes up and kills workers
    /// immediately even if Python is blocked in `time.sleep` or C code.
    fn read_event(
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

            self.reader.get_ref().set_read_timeout(Some(step_timeout))?;

            match self.reader.read_line(&mut line) {
                Ok(0) => {
                    if interrupted.load(Ordering::SeqCst) {
                        return Ok(ReadEventResult::Interrupted);
                    }
                    return Ok(ReadEventResult::Eof);
                }
                Ok(_) => {
                    if line.ends_with('\n') {
                        let ev: WorkerEvent = serde_json::from_str(line.trim()).with_context(
                            || format!("invalid JSON from worker: {}", line.trim()),
                        )?;
                        return Ok(ReadEventResult::Event(ev));
                    }
                    // Partial line received right at timeout boundary; continue reading rest.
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

    fn shutdown_gracefully(&mut self, interrupted: &AtomicBool) -> Vec<TestResultRecord> {
        if interrupted.load(Ordering::SeqCst) {
            self.kill_and_wait();
            return Vec::new();
        }
        let mut teardown_errors = Vec::new();
        if self.send_cmd(&HostCommand::TeardownSession).is_ok() {
            if let Ok(ReadEventResult::Event(WorkerEvent::SessionDone { errors })) =
                self.read_event(Some(Duration::from_secs(15)), interrupted)
            {
                teardown_errors = errors;
            }
        }
        let _ = self.send_cmd(&HostCommand::Shutdown);
        let _ = self.child.wait();
        teardown_errors
    }

    fn kill_and_wait(&mut self) {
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

/// Run dynamic runtime collection for modules that have non-literal `@parametrize` or hooks.
pub fn collect_dynamic_modules(
    cfg: &WorkerRuntimeConfig,
    modules: &[SelectedModule],
    cache: &CacheStore,
    interrupted: &Arc<AtomicBool>,
) -> Result<HashMap<String, DynamicCollectionResult>> {
    if modules.is_empty() {
        return Ok(HashMap::new());
    }
    let worker_script = ensure_worker_script()?;
    let jobs = prepare_module_jobs(modules, false, cache);
    let mut worker = WorkerProcess::spawn(cfg, &worker_script, interrupted)?;
    let mut out = HashMap::new();

    for job in jobs {
        if interrupted.load(Ordering::SeqCst) {
            worker.kill_and_wait();
            break;
        }
        worker.send_cmd(&HostCommand::CollectModule {
            rel_path: job.rel_path.clone(),
            abs_path: job.abs_path,
            rewritten_source: None,
            conftests: job.conftests,
            allowed_base_nodeids: job.allowed_base_nodeids,
            node_selectors: job.node_selectors,
        })?;
        match worker.read_event(Some(Duration::from_secs(30)), interrupted)? {
            ReadEventResult::Event(WorkerEvent::Collected {
                rel_path,
                nodeids,
                deselected,
                error,
            }) => {
                out.insert(
                    rel_path.clone(),
                    DynamicCollectionResult {
                        rel_path,
                        nodeids,
                        deselected,
                        error,
                    },
                );
            }
            ReadEventResult::Interrupted => {
                worker.kill_and_wait();
                break;
            }
            _ => {
                out.insert(
                    job.rel_path.clone(),
                    DynamicCollectionResult {
                        rel_path: job.rel_path,
                        nodeids: Vec::new(),
                        deselected: 0,
                        error: Some("worker exited unexpectedly during collection".into()),
                    },
                );
                break;
            }
        }
    }

    let _ = worker.shutdown_gracefully(interrupted);
    Ok(out)
}

/// Execute all selected modules across a pool of warm Python worker processes,
/// streaming every test result to `on_result` as soon as it completes.
pub fn run_test_modules<F>(
    cfg: &WorkerRuntimeConfig,
    modules: &[SelectedModule],
    cache: &CacheStore,
    interrupted: Arc<AtomicBool>,
    on_result: F,
) -> Result<RunOutcome>
where
    F: Fn(&TestResultRecord) + Send + Sync,
{
    let worker_script = ensure_worker_script()?;

    let mut initial_results: Vec<TestResultRecord> = Vec::new();
    let mut runnable: Vec<SelectedModule> = Vec::new();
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
                reruns: 0,
                reason: None,
            };
            on_result(&rec);
            initial_results.push(rec);
        } else {
            runnable.push(m.clone());
        }
    }

    if runnable.is_empty() {
        return Ok(RunOutcome {
            python_version: detect_python_version_fallback(&cfg.python_exe),
            pytest_version: None,
            results: initial_results,
            runtime_deselected: 0,
            hit_maxfail: false,
            interrupted: interrupted.load(Ordering::SeqCst),
        });
    }

    let jobs = prepare_module_jobs(&runnable, cfg.rewrite, cache);
    let num_workers = cfg.workers.min(jobs.len()).max(1);

    let queue = Arc::new(Mutex::new(VecDeque::from(jobs)));
    let results_acc = Arc::new(Mutex::new(initial_results));
    let deselected_acc = Arc::new(AtomicUsize::new(0));
    let failures_count = Arc::new(AtomicUsize::new(0));
    let stop_flag = Arc::new(AtomicBool::new(false));
    let runtime_info: Arc<Mutex<Option<(String, Option<String>)>>> = Arc::new(Mutex::new(None));
    let on_result_ref = &on_result;
    let first_err: Arc<Mutex<Option<anyhow::Error>>> = Arc::new(Mutex::new(None));

    std::thread::scope(|scope| {
        for _ in 0..num_workers {
            let queue = Arc::clone(&queue);
            let results_acc = Arc::clone(&results_acc);
            let deselected_acc = Arc::clone(&deselected_acc);
            let failures_count = Arc::clone(&failures_count);
            let stop_flag = Arc::clone(&stop_flag);
            let interrupted = Arc::clone(&interrupted);
            let runtime_info = Arc::clone(&runtime_info);
            let first_err = Arc::clone(&first_err);
            let worker_script = worker_script.clone();

            scope.spawn(move || {
                let mut worker = match WorkerProcess::spawn(cfg, &worker_script, &interrupted) {
                    Ok(w) => w,
                    Err(e) => {
                        if !interrupted.load(Ordering::SeqCst) {
                            let mut guard = first_err.lock().unwrap();
                            if guard.is_none() {
                                *guard = Some(e);
                            }
                        }
                        stop_flag.store(true, Ordering::SeqCst);
                        return;
                    }
                };

                {
                    let mut info = runtime_info.lock().unwrap();
                    if info.is_none() {
                        *info = Some((
                            worker.python_version.clone(),
                            worker.pytest_version.clone(),
                        ));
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
                            match WorkerProcess::spawn(cfg, &worker_script, &interrupted) {
                                Ok(w) => worker = w,
                                Err(_) => break,
                            }
                            continue;
                        }

                        let mut active_test: Option<(String, Instant)> = None;

                        loop {
                            let read_timeout = match (&active_test, timeout_dur) {
                                (Some((_, started)), Some(limit)) => {
                                    let elapsed = started.elapsed();
                                    Some(limit.saturating_sub(elapsed).max(Duration::from_millis(1)))
                                }
                                (None, Some(limit)) => Some(limit.max(Duration::from_secs(30))),
                                (_, None) => None,
                            };

                            match worker.read_event(read_timeout, &interrupted) {
                                Ok(ReadEventResult::Event(WorkerEvent::TestStart { nodeid })) => {
                                    active_test = Some((nodeid, Instant::now()));
                                }
                                Ok(ReadEventResult::Event(WorkerEvent::TestResult(rec))) => {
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
                                    let rec = TestResultRecord {
                                        nodeid: timed_out_id.clone(),
                                        outcome: TestOutcome::Failed,
                                        duration_ms: limit_secs * 1000.0,
                                        setup_duration_ms: 0.0,
                                        teardown_duration_ms: 0.0,
                                        phase: "call".into(),
                                        message: format!(
                                            "TimeoutError: test exceeded {:.2}s timeout",
                                            limit_secs
                                        ),
                                        longrepr: format!(
                                            "Failed: Timeout (> {:.2}s) while running {}",
                                            limit_secs, timed_out_id
                                        ),
                                        stdout: String::new(),
                                        stderr: String::new(),
                                        reruns: 0,
                                        reason: None,
                                    };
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
                                    match WorkerProcess::spawn(cfg, &worker_script, &interrupted) {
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
                                    let rec = TestResultRecord {
                                        nodeid: crashed_id.clone(),
                                        outcome: TestOutcome::Error,
                                        duration_ms: 0.0,
                                        setup_duration_ms: 0.0,
                                        teardown_duration_ms: 0.0,
                                        phase: "call".into(),
                                        message: "WorkerCrashed: Python worker exited unexpectedly"
                                            .into(),
                                        longrepr: format!(
                                            "Worker process exited unexpectedly while running {}",
                                            crashed_id
                                        ),
                                        stdout: String::new(),
                                        stderr: String::new(),
                                        reruns: 0,
                                        reason: None,
                                    };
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
                                    match WorkerProcess::spawn(cfg, &worker_script, &interrupted) {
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

                let td_errors = worker.shutdown_gracefully(&interrupted);
                for rec in td_errors {
                    on_result_ref(&rec);
                    results_acc.lock().unwrap().push(rec);
                }
            });
        }
    });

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

    Ok(RunOutcome {
        python_version,
        pytest_version,
        results,
        runtime_deselected: deselected_acc.load(Ordering::Relaxed),
        hit_maxfail: stop_flag.load(Ordering::SeqCst),
        interrupted: was_interrupted,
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

pub fn build_worker_runtime_config(
    cli: &crate::cli::Cli,
    config: &AmerimConfig,
    lastfailed_only: Option<Vec<String>>,
    failed_first: Option<Vec<String>>,
) -> Result<WorkerRuntimeConfig> {
    let python_exe = resolve_python_executable(cli.python.as_deref(), &config.rootdir)?;
    Ok(WorkerRuntimeConfig {
        python_exe,
        rootdir: config.rootdir.clone(),
        pythonpath: config.pythonpath.clone(),
        capture: cli.effective_capture(),
        tb_style: cli.tb.as_str().to_string(),
        xfail_strict: config.xfail_strict,
        rewrite: !cli.no_rewrite,
        k_expr: cli.keyword.clone(),
        m_expr: cli.mark.clone(),
        lastfailed_only,
        failed_first,
        workers: cli.effective_workers(),
        timeout: cli.timeout.or(config.timeout),
        reruns: cli.reruns,
        maxfail: cli.effective_maxfail(),
        ipc_kind: IpcTransportKind::default_for_platform(),
    })
}
