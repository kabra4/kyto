use anyhow::{Context, Result, bail};
use rayon::prelude::*;
use std::collections::{HashMap, HashSet, VecDeque};
use std::fmt;
use std::fs;
use std::io::{BufRead, BufReader, Write};
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use crate::cache::{CacheStore, hash_bytes};
use crate::config::{KytoConfig, EnvRule};
use crate::discover::SelectedModule;
use crate::ipc::{IpcListener, IpcStream, IpcTransportKind};
use crate::protocol::{
    ConftestPayload, HostCommand, ModulePayload, TestOutcome, TestResultRecord, WarningRecord,
    WorkerEvent,
};
use crate::rewrite::rewrite_assertions;

const WORKER_SCRIPT: &str = include_str!("python/worker.py");
const INTERRUPT_POLL_INTERVAL: Duration = Duration::from_millis(75);
static SHARD_SEQ: AtomicUsize = AtomicUsize::new(0);

#[derive(Debug, Clone)]
pub struct WorkerInitError {
    pub message: String,
    pub usage_error: bool,
}

impl fmt::Display for WorkerInitError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{}", self.message)
    }
}

impl std::error::Error for WorkerInitError {}

#[derive(Debug, Clone)]
pub struct WorkerFallbackRequired {
    pub reason: String,
}

impl fmt::Display for WorkerFallbackRequired {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{}", self.reason)
    }
}

impl std::error::Error for WorkerFallbackRequired {}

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
    pub conftests: Vec<PathBuf>,
    pub extra_args: Vec<String>,
    pub raw_args: Vec<String>,
    pub ini_values: HashMap<String, serde_json::Value>,
    pub config_file: Option<String>,
    pub env_vars: Vec<EnvRule>,
    pub randomly_seed: Option<u64>,
    pub randomly_reorganize: bool,
    pub randomly_reset_seed: bool,
    pub cov_enabled: bool,
    pub cov_source_roots: Vec<String>,
    pub cov_omit: Vec<String>,
    pub cov_shard_dir: Option<PathBuf>,
    pub use_session_mode: bool,
    pub import_mode: String,
    pub filterwarnings: Vec<String>,
    pub pythonwarnings: Vec<String>,
    pub pdb: bool,
    pub pdbcls: Option<String>,
    pub trace: bool,
    pub log_cli_level: Option<String>,
    pub log_cli_format: Option<String>,
    pub log_cli_date_format: Option<String>,
    pub log_level: Option<String>,
    pub log_format: Option<String>,
    pub log_date_format: Option<String>,
    pub fallback_auto: bool,
    pub suppressed_plugins: Vec<String>,
}

#[derive(Debug, Clone)]
pub struct RunOutcome {
    pub python_version: String,
    pub pytest_version: Option<String>,
    pub results: Vec<TestResultRecord>,
    pub warnings: Vec<WarningRecord>,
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

#[derive(Debug, Clone)]
pub struct SessionCollectionResult {
    pub nodeids: Vec<String>,
    pub deselected: usize,
    pub errors: Vec<(String, String)>,
}

#[derive(Debug, Clone)]
pub struct ParsedCustomOptions {
    pub ok: bool,
    pub error: Option<String>,
    pub consumed_args: Vec<String>,
    pub remaining_targets: Vec<String>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PythonSource {
    Explicit,
    ActiveVenv,
    LocalVenv,
    SiblingVenv,
    SystemPath,
}

#[derive(Debug, Clone)]
pub struct ResolvedPython {
    pub path: PathBuf,
    pub source: PythonSource,
}

impl ResolvedPython {
    pub fn is_explicit_or_venv(&self) -> bool {
        !matches!(self.source, PythonSource::SystemPath)
    }
}

/// Resolve the Python interpreter to use for test worker processes (macOS, Linux, Windows).
pub fn resolve_python_executable(explicit: Option<&Path>, rootdir: &Path) -> Result<PathBuf> {
    resolve_python(explicit, rootdir).map(|r| r.path)
}

/// Check whether `path` refers to an existing executable file (also checking `.exe` on Windows
/// when no extension was provided).
fn existing_executable_file(path: &Path) -> Option<PathBuf> {
    if path.is_file() {
        return Some(path.to_path_buf());
    }
    #[cfg(windows)]
    if path.extension().is_none() {
        let with_exe = path.with_extension("exe");
        if with_exe.is_file() {
            return Some(with_exe);
        }
    }
    None
}

/// Convert `path` into an absolute path rooted at `base` (when relative), canonicalizing the
/// parent directory so `.` / `..` / parent symlinks are normalized without dereferencing the
/// executable filename itself. Preserving the executable symlink is essential for Python virtual
/// environments (PEP 405), where `.venv/bin/python` is a symlink to the base interpreter and
/// Python locates `pyvenv.cfg` relative to `argv[0]`.
fn absolutize_executable(base: &Path, path: &Path) -> PathBuf {
    let joined = if path.is_absolute() {
        path.to_path_buf()
    } else {
        base.join(path)
    };
    if let (Some(parent), Some(file_name)) = (joined.parent(), joined.file_name()) {
        if !parent.as_os_str().is_empty() {
            if let Ok(canon_parent) = fs::canonicalize(parent) {
                return canon_parent.join(file_name);
            }
        }
    }
    joined
}

/// Resolve the Python interpreter along with how it was discovered.
pub fn resolve_python(explicit: Option<&Path>, rootdir: &Path) -> Result<ResolvedPython> {
    let cwd = std::env::current_dir().unwrap_or_else(|_| PathBuf::from("."));
    resolve_python_with_cwd(explicit, rootdir, &cwd)
}

fn resolve_python_with_cwd(
    explicit: Option<&Path>,
    rootdir: &Path,
    cwd: &Path,
) -> Result<ResolvedPython> {
    if let Some(p) = explicit {
        if p.is_absolute() {
            if let Some(found) = existing_executable_file(p) {
                return Ok(ResolvedPython {
                    path: found,
                    source: PythonSource::Explicit,
                });
            }
            bail!("specified Python interpreter not found: {}", p.display());
        }

        let has_path_component = p.components().count() > 1
            || p.parent()
                .is_some_and(|parent| !parent.as_os_str().is_empty());

        // Resolve relative `--python` paths (e.g. `.venv/bin/python`, `./myvenv/bin/python`)
        // against invocation CWD so spawning workers with `.current_dir(rootdir)` works even
        // when `-c <other_dir>` changes `rootdir`.
        if let Some(found) = existing_executable_file(&cwd.join(p)) {
            return Ok(ResolvedPython {
                path: absolutize_executable(cwd, &found),
                source: PythonSource::Explicit,
            });
        }

        if has_path_component {
            if let Some(found) = existing_executable_file(&rootdir.join(p)) {
                return Ok(ResolvedPython {
                    path: absolutize_executable(rootdir, &found),
                    source: PythonSource::Explicit,
                });
            }
            bail!("specified Python interpreter not found: {}", p.display());
        }

        // Bare command name (e.g. `python3`, `python3.13`): look up on PATH, then `rootdir` fallback.
        if let Some(found) = find_in_path(p) {
            let resolved = if found.is_absolute() {
                found
            } else {
                absolutize_executable(cwd, &found)
            };
            return Ok(ResolvedPython {
                path: resolved,
                source: PythonSource::Explicit,
            });
        }
        if let Some(found) = existing_executable_file(&rootdir.join(p)) {
            return Ok(ResolvedPython {
                path: absolutize_executable(rootdir, &found),
                source: PythonSource::Explicit,
            });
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
                let resolved = if p.is_absolute() {
                    p
                } else {
                    absolutize_executable(cwd, &p)
                };
                return Ok(ResolvedPython {
                    path: resolved,
                    source: PythonSource::ActiveVenv,
                });
            }
        }
    }

    // 2. Local .venv / venv walking up from rootdir
    let abs_root = if rootdir.is_absolute() {
        rootdir.to_path_buf()
    } else {
        cwd.join(rootdir)
    };
    let mut cur = Some(abs_root.as_path());
    while let Some(dir) = cur {
        for venv_name in [".venv", "venv"] {
            for cand in venv_candidates {
                let p = dir.join(venv_name).join(cand);
                if p.is_file() {
                    return Ok(ResolvedPython {
                        path: absolutize_executable(cwd, &p),
                        source: PythonSource::LocalVenv,
                    });
                }
            }
        }
        cur = dir.parent();
    }

    // 3. Virtualenv that `kyto` itself is installed into (sibling python next to `kyto` binary)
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
                        return Ok(ResolvedPython {
                            path: p,
                            source: PythonSource::SiblingVenv,
                        });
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
            let resolved = if found.is_absolute() {
                found
            } else {
                absolutize_executable(cwd, &found)
            };
            return Ok(ResolvedPython {
                path: resolved,
                source: PythonSource::SystemPath,
            });
        }
    }

    bail!("could not locate a Python interpreter (pass --python <path>)")
}

pub fn find_in_path(cmd: &Path) -> Option<PathBuf> {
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
    let path = std::env::temp_dir().join(format!("kyto_worker_{hash}.py"));
    if !path.is_file() {
        let tmp = std::env::temp_dir().join(format!(
            "kyto_worker_{hash}_{}.py.tmp",
            std::process::id()
        ));
        fs::write(&tmp, WORKER_SCRIPT)
            .with_context(|| format!("failed to write embedded worker to {}", tmp.display()))?;
        if fs::rename(&tmp, &path).is_err() {
            let _ = fs::remove_file(&tmp);
        }
    }
    Ok(path)
}

fn prepare_conftest_payloads(
    conftests: &[PathBuf],
    rewrite_enabled: bool,
    cache: &CacheStore,
) -> Vec<ConftestPayload> {
    if !rewrite_enabled {
        return conftests
            .iter()
            .map(|p| ConftestPayload {
                abs_path: p.to_string_lossy().to_string(),
                rewritten_source: None,
            })
            .collect();
    }
    conftests
        .par_iter()
        .map(|path| {
            let rw = fs::read(path).ok().map(|bytes| {
                let hash = hash_bytes(&bytes);
                if let Some(cached) = cache.get_rewritten(&hash) {
                    return cached;
                }
                let src = String::from_utf8_lossy(&bytes);
                let out = rewrite_assertions(&src);
                cache.put_rewritten(&hash, &out);
                out
            });
            ConftestPayload {
                abs_path: path.to_string_lossy().to_string(),
                rewritten_source: rw,
            }
        })
        .collect()
}

/// Prepare rewritten Python sources for all selected modules and ancestor conftests in parallel.
fn prepare_module_payloads(
    modules: &[SelectedModule],
    rewrite_enabled: bool,
    cache: &CacheStore,
) -> Vec<ModulePayload> {
    if !rewrite_enabled {
        return modules
            .iter()
            .map(|m| ModulePayload {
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
        .map(|m| ModulePayload {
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

fn next_shard_path(shard_dir: Option<&Path>, worker_id: &str) -> Option<String> {
    let dir = shard_dir?;
    let seq = SHARD_SEQ.fetch_add(1, Ordering::Relaxed);
    let path = dir.join(format!(
        "shard_{}_{}_{}.json",
        worker_id,
        std::process::id(),
        seq
    ));
    Some(path.to_string_lossy().to_string())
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
    fn spawn_raw(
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
            format!("failed to spawn Python worker using {}", python_exe.display())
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

        Ok(worker)
    }

    fn spawn(
        cfg: &WorkerRuntimeConfig,
        worker_script: &Path,
        initial_conftests: &[ConftestPayload],
        worker_id: &str,
        inherit_tty: bool,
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

        let cov_shard_path = if cfg.cov_enabled {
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
            cov_enabled: cfg.cov_enabled,
            cov_source_roots: cfg.cov_source_roots.clone(),
            cov_omit: cfg.cov_omit.clone(),
            cov_shard_path,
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
        })?;

        match worker.read_event(Some(Duration::from_secs(30)), interrupted)? {
            ReadEventResult::Event(WorkerEvent::InitOk) => Ok(worker),
            ReadEventResult::Event(WorkerEvent::FallbackRequired { reason }) => {
                worker.kill_and_wait();
                Err(anyhow::Error::new(WorkerFallbackRequired { reason }))
            }
            ReadEventResult::Event(WorkerEvent::InitError {
                message,
                usage_error,
            }) => {
                worker.kill_and_wait();
                Err(anyhow::Error::new(WorkerInitError {
                    message,
                    usage_error,
                }))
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

    fn shutdown_gracefully(
        &mut self,
        exitstatus: i32,
        interrupted: &AtomicBool,
    ) -> Vec<TestResultRecord> {
        if interrupted.load(Ordering::SeqCst) {
            self.kill_and_wait();
            return Vec::new();
        }
        let mut teardown_errors = Vec::new();
        if self
            .send_cmd(&HostCommand::TeardownSession { exitstatus })
            .is_ok()
        {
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

/// Parse & disambiguate unknown CLI options against `conftest.py`'s `pytest_addoption(parser)`.
pub fn parse_custom_options(
    python_exe: &Path,
    config: &KytoConfig,
    conftest_paths: &[PathBuf],
    tokens: &[String],
    interrupted: &AtomicBool,
) -> Result<ParsedCustomOptions> {
    let worker_script = ensure_worker_script()?;
    let mut worker = WorkerProcess::spawn_raw(
        python_exe,
        &config.rootdir,
        true,
        false,
        IpcTransportKind::default_for_platform(),
        &worker_script,
        interrupted,
    )?;

    let conftests: Vec<ConftestPayload> = conftest_paths
        .iter()
        .map(|p| ConftestPayload {
            abs_path: p.to_string_lossy().to_string(),
            rewritten_source: None,
        })
        .collect();

    worker.send_cmd(&HostCommand::ParseOptions {
        rootdir: config.rootdir.to_string_lossy().to_string(),
        pythonpath: config.pythonpath.clone(),
        conftests,
        tokens: tokens.to_vec(),
        ini_values: config.ini_values.clone(),
        config_file: config
            .config_source
            .as_ref()
            .map(|p| p.to_string_lossy().to_string()),
        env_vars: config.env.clone(),
        import_mode: config
            .import_mode
            .clone()
            .unwrap_or_else(|| "prepend".to_string()),
    })?;

    let result = match worker.read_event(Some(Duration::from_secs(20)), interrupted)? {
        ReadEventResult::Event(WorkerEvent::OptionsParsed {
            ok,
            error,
            consumed_args,
            remaining_targets,
        }) => ParsedCustomOptions {
            ok,
            error,
            consumed_args,
            remaining_targets,
        },
        _ => ParsedCustomOptions {
            ok: false,
            error: Some("worker exited unexpectedly while parsing custom options".into()),
            consumed_args: Vec::new(),
            remaining_targets: Vec::new(),
        },
    };

    let _ = worker.send_cmd(&HostCommand::Shutdown);
    let _ = worker.child.wait();
    Ok(result)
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
    let initial_conftests = prepare_conftest_payloads(&cfg.conftests, false, cache);
    let jobs = prepare_module_payloads(modules, false, cache);
    let mut worker = WorkerProcess::spawn(cfg, &worker_script, &initial_conftests, "collect", false, interrupted)?;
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

    let _ = worker.shutdown_gracefully(0, interrupted);
    Ok(out)
}

/// Collect all modules in a single session so `pytest_collection_modifyitems` and `--randomly`
/// operate globally across all test modules during `--collect-only`.
pub fn collect_session_modules(
    cfg: &WorkerRuntimeConfig,
    modules: &[SelectedModule],
    cache: &CacheStore,
    interrupted: &Arc<AtomicBool>,
) -> Result<SessionCollectionResult> {
    if modules.is_empty() {
        return Ok(SessionCollectionResult {
            nodeids: Vec::new(),
            deselected: 0,
            errors: Vec::new(),
        });
    }
    let worker_script = ensure_worker_script()?;
    let initial_conftests = prepare_conftest_payloads(&cfg.conftests, false, cache);
    let payloads = prepare_module_payloads(modules, false, cache);
    let mut worker =
        WorkerProcess::spawn(cfg, &worker_script, &initial_conftests, "collect", false, interrupted)?;

    worker.send_cmd(&HostCommand::CollectSession { modules: payloads })?;

    let res = match worker.read_event(Some(Duration::from_secs(60)), interrupted)? {
        ReadEventResult::Event(WorkerEvent::SessionCollected {
            nodeids,
            deselected,
            errors,
        }) => SessionCollectionResult {
            nodeids,
            deselected,
            errors,
        },
        ReadEventResult::Interrupted => {
            worker.kill_and_wait();
            return Ok(SessionCollectionResult {
                nodeids: Vec::new(),
                deselected: 0,
                errors: Vec::new(),
            });
        }
        _ => SessionCollectionResult {
            nodeids: Vec::new(),
            deselected: 0,
            errors: vec![(
                "session".into(),
                "worker exited unexpectedly during session collection".into(),
            )],
        },
    };

    let exit_code = if !res.errors.is_empty() {
        2
    } else if res.nodeids.is_empty() {
        5
    } else {
        0
    };
    let _ = worker.shutdown_gracefully(exit_code, interrupted);
    Ok(res)
}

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
    R: Fn() + Send + Sync,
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
        on_ready();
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

    std::thread::scope(|scope| {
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

            scope.spawn(move || {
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

                if !ready_emitted.swap(true, Ordering::SeqCst) {
                    on_ready_ref();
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
                let td_errors = worker.shutdown_gracefully(exitstatus, &interrupted);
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
    let warnings = Arc::try_unwrap(warnings_acc).unwrap().into_inner().unwrap();

    Ok(RunOutcome {
        python_version,
        pytest_version,
        results,
        warnings,
        runtime_deselected: deselected_acc.load(Ordering::Relaxed),
        hit_maxfail: stop_flag.load(Ordering::SeqCst),
        interrupted: was_interrupted,
    })
}

#[allow(clippy::too_many_arguments)]
fn run_single_session<R, F, L, P>(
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
    R: Fn(),
    F: Fn(&TestResultRecord),
    L: Fn(&str, &str, &str),
    P: Fn(),
{
    let mut worker =
        WorkerProcess::spawn(cfg, worker_script, initial_conftests, "master", true, &interrupted)?;
    on_ready();
    let mut results: Vec<TestResultRecord> = Vec::with_capacity(parse_error_records.len());
    for rec in parse_error_records {
        on_result(&rec);
        results.push(rec);
    }
    let python_version = worker.python_version.clone();
    let pytest_version = worker.pytest_version.clone();
    let timeout_dur = cfg.timeout.map(Duration::from_secs_f64);

    let mut completed_nodeids: Vec<String> = Vec::new();
    let mut warnings: Vec<WarningRecord> = Vec::new();
    let mut failures_count = results
        .iter()
        .filter(|r| !r.is_subtest && r.outcome.is_failure())
        .count();
    let mut deselected_total = 0usize;
    let mut hit_maxfail = false;
    let mut retries_for_crash = 0usize;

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
                    on_result(&rec);
                    results.push(rec);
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
                    on_result(&rec);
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
                    on_result(&rec);
                    results.push(rec);

                    worker.kill_and_wait();
                    if retries_for_crash >= 3 || hit_maxfail || interrupted.load(Ordering::SeqCst) {
                        break 'session_loop;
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
                        Err(_) => break 'session_loop,
                    }
                    continue 'session_loop;
                }
                Ok(ReadEventResult::Event(_)) => {}
            }
        }
    }

    let was_interrupted = interrupted.load(Ordering::SeqCst);
    let exitstatus = if was_interrupted {
        2
    } else if results.iter().filter(|r| !r.is_subtest).count() == 0 {
        5
    } else if failures_count > 0 {
        1
    } else {
        0
    };

    let td_errors = worker.shutdown_gracefully(exitstatus, &interrupted);
    for rec in td_errors {
        on_result(&rec);
        results.push(rec);
    }

    Ok(RunOutcome {
        python_version,
        pytest_version,
        results,
        warnings,
        runtime_deselected: deselected_total,
        hit_maxfail,
        interrupted: was_interrupted,
    })
}

fn make_timeout_record(nodeid: &str, limit_secs: f64) -> TestResultRecord {
    TestResultRecord {
        nodeid: nodeid.to_string(),
        outcome: TestOutcome::Failed,
        duration_ms: limit_secs * 1000.0,
        setup_duration_ms: 0.0,
        teardown_duration_ms: 0.0,
        phase: "call".into(),
        message: format!("TimeoutError: test exceeded {:.2}s timeout", limit_secs),
        longrepr: format!(
            "Failed: Timeout (> {:.2}s) while running {}",
            limit_secs, nodeid
        ),
        stdout: String::new(),
        stderr: String::new(),
        caplog: String::new(),
        reruns: 0,
        reason: None,
        location: None,
        is_subtest: false,
        subtest_context: None,
        subtest_passed_count: 0,
    }
}

fn make_crash_record(nodeid: &str) -> TestResultRecord {
    TestResultRecord {
        nodeid: nodeid.to_string(),
        outcome: TestOutcome::Error,
        duration_ms: 0.0,
        setup_duration_ms: 0.0,
        teardown_duration_ms: 0.0,
        phase: "call".into(),
        message: "WorkerCrashed: Python worker exited unexpectedly".into(),
        longrepr: format!(
            "Worker process exited unexpectedly while running {}",
            nodeid
        ),
        stdout: String::new(),
        stderr: String::new(),
        caplog: String::new(),
        reruns: 0,
        reason: None,
        location: None,
        is_subtest: false,
        subtest_context: None,
        subtest_passed_count: 0,
    }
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

#[allow(clippy::too_many_arguments)]
pub fn build_worker_runtime_config(
    cli: &crate::cli::Cli,
    config: &KytoConfig,
    python_exe: PathBuf,
    conftests: Vec<PathBuf>,
    lastfailed_only: Option<Vec<String>>,
    failed_first: Option<Vec<String>>,
    randomly_seed: Option<u64>,
    cov_source_roots: Vec<String>,
    cov_shard_dir: Option<PathBuf>,
    use_session_mode: bool,
    fallback_auto: bool,
    suppressed_plugins: Vec<String>,
) -> Result<WorkerRuntimeConfig> {
    let import_mode = cli
        .import_mode
        .map(|m| m.as_str().to_string())
        .or_else(|| config.import_mode.clone())
        .unwrap_or_else(|| "prepend".to_string());
    let log_cli_level = cli.log_cli_level.clone().or_else(|| {
        if config.log_cli {
            Some(
                config
                    .log_cli_level
                    .clone()
                    .unwrap_or_else(|| "INFO".to_string()),
            )
        } else {
            None
        }
    });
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
        conftests,
        extra_args: cli.extra_args.clone(),
        raw_args: cli.raw_args.clone(),
        ini_values: config.ini_values.clone(),
        config_file: config
            .config_source
            .as_ref()
            .map(|p| p.to_string_lossy().to_string()),
        env_vars: config.env.clone(),
        randomly_seed,
        randomly_reorganize: !cli.randomly_dont_reorganize,
        randomly_reset_seed: !cli.randomly_dont_reset_seed,
        cov_enabled: cov_shard_dir.is_some(),
        cov_source_roots,
        cov_omit: config.coverage.omit.clone(),
        cov_shard_dir,
        use_session_mode,
        import_mode,
        filterwarnings: config.filterwarnings.clone(),
        pythonwarnings: cli.pythonwarnings.clone(),
        pdb: cli.pdb,
        pdbcls: cli.pdbcls.clone(),
        trace: cli.trace,
        log_cli_level,
        log_cli_format: cli
            .log_cli_format
            .clone()
            .or_else(|| config.log_cli_format.clone()),
        log_cli_date_format: cli
            .log_cli_date_format
            .clone()
            .or_else(|| config.log_cli_date_format.clone()),
        log_level: cli.log_level.clone().or_else(|| config.log_level.clone()),
        log_format: cli.log_format.clone().or_else(|| config.log_format.clone()),
        log_date_format: cli
            .log_date_format
            .clone()
            .or_else(|| config.log_date_format.clone()),
        fallback_auto,
        suppressed_plugins,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn resolves_relative_python_against_cwd_when_rootdir_differs() {
        let cwd_dir = tempfile::TempDir::new().unwrap();
        let other_rootdir = tempfile::TempDir::new().unwrap();

        let bin_dir = cwd_dir.path().join(".venv").join("bin");
        fs::create_dir_all(&bin_dir).unwrap();
        let py_file = bin_dir.join("python");
        fs::write(&py_file, "").unwrap();

        let expected = fs::canonicalize(&bin_dir).unwrap().join("python");

        let resolved = resolve_python_with_cwd(
            Some(Path::new(".venv/bin/python")),
            other_rootdir.path(),
            cwd_dir.path(),
        )
        .unwrap();
        assert_eq!(resolved.source, PythonSource::Explicit);
        assert!(resolved.path.is_absolute());
        assert_eq!(resolved.path, expected);

        // Leading `./` is also normalized cleanly against CWD
        let resolved_dot = resolve_python_with_cwd(
            Some(Path::new("./.venv/bin/python")),
            other_rootdir.path(),
            cwd_dir.path(),
        )
        .unwrap();
        assert_eq!(resolved_dot.source, PythonSource::Explicit);
        assert!(resolved_dot.path.is_absolute());
        assert_eq!(resolved_dot.path, expected);
    }

    #[test]
    fn resolves_relative_python_falling_back_to_rootdir() {
        let cwd_dir = tempfile::TempDir::new().unwrap();
        let rootdir = tempfile::TempDir::new().unwrap();

        let bin_dir = rootdir.path().join("venv").join("bin");
        fs::create_dir_all(&bin_dir).unwrap();
        fs::write(bin_dir.join("python"), "").unwrap();

        let expected = fs::canonicalize(&bin_dir).unwrap().join("python");

        let resolved = resolve_python_with_cwd(
            Some(Path::new("venv/bin/python")),
            rootdir.path(),
            cwd_dir.path(),
        )
        .unwrap();
        assert_eq!(resolved.source, PythonSource::Explicit);
        assert!(resolved.path.is_absolute());
        assert_eq!(resolved.path, expected);
    }

    #[test]
    fn keeps_absolute_python_as_is_and_handles_local_file_and_missing() {
        let cwd_dir = tempfile::TempDir::new().unwrap();
        let other_rootdir = tempfile::TempDir::new().unwrap();

        let local_py = cwd_dir.path().join("custom_py");
        fs::write(&local_py, "").unwrap();

        // Absolute path stays as-is
        let abs_res =
            resolve_python_with_cwd(Some(&local_py), other_rootdir.path(), cwd_dir.path()).unwrap();
        assert_eq!(abs_res.source, PythonSource::Explicit);
        assert_eq!(abs_res.path, local_py);

        // Bare filename present in CWD resolves to absolute path in CWD
        let bare_res = resolve_python_with_cwd(
            Some(Path::new("custom_py")),
            other_rootdir.path(),
            cwd_dir.path(),
        )
        .unwrap();
        assert_eq!(bare_res.source, PythonSource::Explicit);
        assert!(bare_res.path.is_absolute());
        assert_eq!(
            bare_res.path,
            fs::canonicalize(cwd_dir.path()).unwrap().join("custom_py")
        );

        // Directory with matching name is NOT treated as an executable
        fs::create_dir_all(cwd_dir.path().join("dir_not_python")).unwrap();
        let dir_err = resolve_python_with_cwd(
            Some(Path::new("dir_not_python")),
            other_rootdir.path(),
            cwd_dir.path(),
        );
        assert!(dir_err.is_err());

        // Missing relative path errors cleanly
        let missing = resolve_python_with_cwd(
            Some(Path::new("missing_venv/bin/python")),
            other_rootdir.path(),
            cwd_dir.path(),
        );
        assert!(missing.is_err());
    }

    #[cfg(unix)]
    #[test]
    fn preserves_venv_python_symlink_when_resolving_relative_path() {
        let base_dir = tempfile::TempDir::new().unwrap();
        let cwd_dir = tempfile::TempDir::new().unwrap();
        let other_rootdir = tempfile::TempDir::new().unwrap();

        let real_py = base_dir.path().join("real_python3");
        fs::write(&real_py, "").unwrap();

        let venv_bin = cwd_dir.path().join(".venv").join("bin");
        fs::create_dir_all(&venv_bin).unwrap();
        let venv_py = venv_bin.join("python");
        std::os::unix::fs::symlink(&real_py, &venv_py).unwrap();

        let resolved = resolve_python_with_cwd(
            Some(Path::new(".venv/bin/python")),
            other_rootdir.path(),
            cwd_dir.path(),
        )
        .unwrap();
        let expected = fs::canonicalize(&venv_bin).unwrap().join("python");
        assert!(resolved.path.is_absolute());
        assert_eq!(resolved.path, expected);
        assert_ne!(resolved.path, fs::canonicalize(&real_py).unwrap());
    }
}
