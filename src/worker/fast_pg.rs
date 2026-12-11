//! Managed ephemeral RAM/Unix-socket PostgreSQL sidecar (`--fast-pg`).
//!
//! Spawns or reuses a local, non-durable PostgreSQL cluster tuned for fast test execution:
//! - PGDATA in `/dev/shm/kyto-pg-<uid>/<project_hash>` (Linux RAM disk when >= 256 MiB free)
//!   or `<rootdir>/.kyto_cache/pg` (macOS or constrained `/dev/shm`), overridable via
//!   `KYTO_FAST_PG_DIR`.
//! - Unix domain socket only (`listen_addresses = ''`, `0700` socket dir, `--auth=trust`).
//! - Durability/background overhead disabled: `fsync=off`, `synchronous_commit=off`,
//!   `full_page_writes=off`, `jit=off`, `autovacuum=off`, `track_activities=off`,
//!   `track_counts=off`, `shared_buffers=512MB`.
//!
//! Warm reuse checks `kyto-pg.json`, `postmaster.pid`, and a PostgreSQL wire-protocol
//! `SSLRequest` probe over the Unix socket (~0.15 ms, zero subprocess spawns).

use anyhow::Result;
use std::path::{Path, PathBuf};

/// Connection details for a running managed `--fast-pg` sidecar.
#[derive(Debug, Clone)]
pub struct FastPgInfo {
    pub data_dir: PathBuf,
    pub socket_dir: PathBuf,
    pub port: u16,
    pub user: String,
    pub reused: bool,
    pub in_ram: bool,
}

/// RAII handle for a managed `--fast-pg` sidecar.
///
/// By default the sidecar stays warm across consecutive `kyto --fast-pg` runs so subsequent runs
/// pay ~0 ms startup and retain `--fast-db` template DBs in RAM. Set `KYTO_FAST_PG_STOP_ON_EXIT=1`
/// to stop the cluster when the handle drops.
#[derive(Debug)]
pub struct FastPgHandle {
    pub info: FastPgInfo,
    #[cfg(unix)]
    pg_ctl: Option<PathBuf>,
    #[cfg(unix)]
    stop_on_exit: bool,
}

#[cfg(unix)]
impl Drop for FastPgHandle {
    fn drop(&mut self) {
        if self.stop_on_exit {
            let _ = unix_impl::stop_cluster(&self.info.data_dir, self.pg_ctl.as_deref());
        }
    }
}

/// Ensure the managed ephemeral PostgreSQL sidecar is running for `rootdir`.
///
/// Returns `Err` with a human-readable diagnostic when PostgreSQL binaries cannot be located,
/// the platform is unsupported (Windows), the process is running as root, or startup fails, so
/// callers can warn and fall back cleanly to the project's configured database.
pub fn ensure_fast_pg_sidecar(rootdir: &Path) -> Result<FastPgHandle> {
    #[cfg(unix)]
    {
        unix_impl::ensure_fast_pg_sidecar(rootdir)
    }
    #[cfg(not(unix))]
    {
        let _ = rootdir;
        anyhow::bail!("managed Unix-socket PostgreSQL sidecar is only supported on Unix");
    }
}

#[cfg(unix)]
mod unix_impl {
    use super::{FastPgHandle, FastPgInfo};
    use crate::cache::hash_bytes;
    use crate::worker::find_in_path;
    use anyhow::{Context, Result, bail};
    use serde::{Deserialize, Serialize};
    use std::fs::{self, OpenOptions};
    use std::io::{Read, Write};
    use std::os::unix::fs::{MetadataExt, PermissionsExt};
    use std::os::unix::net::UnixStream;
    use std::path::{Path, PathBuf};
    use std::process::{Command, Stdio};
    use std::time::{Duration, Instant};

    pub(super) const DEFAULT_PG_PORT: u16 = 5432;
    pub(super) const DEFAULT_PG_USER: &str = "postgres";
    const DEFAULT_SHARED_BUFFERS: &str = "512MB";
    const FALLBACK_SHARED_BUFFERS: &str = "128MB";
    const META_FILE_NAME: &str = "kyto-pg.json";
    const META_VERSION: u32 = 1;
    // macOS `sun_path` max is 104 bytes; keep socket path comfortably underneath.
    const MAX_UNIX_SOCKET_PATH_BYTES: usize = 96;
    // Minimum free space on `/dev/shm` (in KiB) required before placing PGDATA in RAM disk.
    #[cfg(target_os = "linux")]
    const MIN_SHM_FREE_KIB: u64 = 256 * 1024;
    // PostgreSQL Protocol 3.0 SSLRequest message (8 bytes: length=8, code=80877103).
    const PG_SSL_REQUEST: [u8; 8] = [0x00, 0x00, 0x00, 0x08, 0x04, 0xd2, 0x16, 0x2f];

    #[derive(Debug, Clone, Serialize, Deserialize)]
    struct ClusterMeta {
        version: u32,
        pg_major: String,
        socket_dir: String,
        port: u16,
        user: String,
        shared_buffers: String,
        #[serde(default)]
        pg_ctl: Option<String>,
    }

    #[derive(Debug, Clone)]
    pub(crate) struct PgBinaries {
        pub(crate) initdb: PathBuf,
        pub(crate) pg_ctl: PathBuf,
        pub(crate) major_version: String,
    }

    fn effective_uid() -> u32 {
        unsafe extern "C" {
            fn geteuid() -> u32;
        }
        // SAFETY: POSIX `geteuid()` is infallible and thread-safe.
        unsafe { geteuid() }
    }

    pub(crate) fn pid_alive(pid: u32) -> bool {
        if pid == 0 || pid > i32::MAX as u32 {
            return false;
        }
        unsafe extern "C" {
            fn kill(pid: i32, sig: i32) -> i32;
        }
        // SAFETY: signal 0 checks process existence without delivering a signal.
        let rc = unsafe { kill(pid as i32, 0) };
        if rc == 0 {
            return true;
        }
        std::io::Error::last_os_error().kind() == std::io::ErrorKind::PermissionDenied
    }

    fn stop_on_exit_env() -> bool {
        std::env::var("KYTO_FAST_PG_STOP_ON_EXIT")
            .map(|v| {
                matches!(
                    v.trim().to_ascii_lowercase().as_str(),
                    "1" | "true" | "yes" | "on"
                )
            })
            .unwrap_or(false)
    }

    fn configured_shared_buffers() -> String {
        if let Ok(val) = std::env::var("KYTO_FAST_PG_SHARED_BUFFERS") {
            let trimmed = val.trim();
            if !trimmed.is_empty()
                && trimmed
                    .bytes()
                    .all(|b| b.is_ascii_alphanumeric() || b == b' ')
            {
                return trimmed.to_string();
            }
        }
        DEFAULT_SHARED_BUFFERS.to_string()
    }

    pub(super) fn ensure_fast_pg_sidecar(rootdir: &Path) -> Result<FastPgHandle> {
        let uid = effective_uid();
        if uid == 0 {
            bail!("refusing to start PostgreSQL as root (uid=0)");
        }

        let canonical_root = fs::canonicalize(rootdir).unwrap_or_else(|_| rootdir.to_path_buf());
        let project_hash = hash_bytes(canonical_root.to_string_lossy().as_bytes());
        let project_tag = &project_hash[..12];

        let (data_dir, in_ram) = resolve_data_dir(&canonical_root, uid, project_tag)?;
        let shared_buffers = configured_shared_buffers();
        let stop_on_exit = stop_on_exit_env();

        // Fast path (~0.15 ms, 0 subprocesses): reuse already-running healthy cluster.
        if let Some(handle) =
            try_reuse_running_cluster(&data_dir, in_ram, &shared_buffers, stop_on_exit, None)
        {
            return Ok(handle);
        }

        // Cold / recovery path: serialize init/start across concurrent kyto invocations.
        let lock_dir = data_dir.parent().unwrap_or(Path::new("/tmp"));
        fs::create_dir_all(lock_dir)
            .with_context(|| format!("failed to create directory {}", lock_dir.display()))?;
        let lock_name = format!(
            ".kyto-pg-{}.lock",
            data_dir
                .file_name()
                .and_then(|s| s.to_str())
                .unwrap_or(project_tag)
        );
        let _lock = FileLock::acquire(&lock_dir.join(lock_name), Duration::from_secs(20))?;

        // Re-check under the lock in case a sibling process just started the cluster.
        if let Some(handle) =
            try_reuse_running_cluster(&data_dir, in_ram, &shared_buffers, stop_on_exit, None)
        {
            return Ok(handle);
        }

        let bins = discover_pg_binaries()?;
        // Also re-check with known `bins.major_version` so we catch PG major-version upgrades.
        if let Some(handle) = try_reuse_running_cluster(
            &data_dir,
            in_ram,
            &shared_buffers,
            stop_on_exit,
            Some(&bins.major_version),
        ) {
            return Ok(handle);
        }

        let socket_dir = resolve_socket_dir(&data_dir, uid)?;
        let existing_meta = read_cluster_meta(&data_dir);
        let postmaster_pid = read_postmaster_pid(&data_dir);

        let mut need_reinit = false;
        if let Some(pid) = postmaster_pid {
            if pid_alive(pid) {
                // Alive PID whose socket failed our probe (e.g. version upgrade or hung server).
                let _ = stop_cluster(&data_dir, Some(&bins.pg_ctl));
                if read_postmaster_pid(&data_dir).is_some() {
                    need_reinit = true;
                }
            } else {
                // Stale postmaster.pid indicates an unclean crash. Because we run with
                // `fsync=off` and UNLOGGED tables, wipe and re-init cleanly instead of
                // starting on crash-recovered/truncated data.
                need_reinit = true;
            }
        }

        if !need_reinit && data_dir.join("PG_VERSION").is_file() {
            let disk_major = fs::read_to_string(data_dir.join("PG_VERSION"))
                .map(|s| s.trim().to_string())
                .unwrap_or_default();
            let meta_ok = existing_meta
                .as_ref()
                .is_some_and(|m| m.version == META_VERSION && m.pg_major == bins.major_version);
            if disk_major != bins.major_version || !meta_ok {
                need_reinit = true;
            }
        } else if !data_dir.join("PG_VERSION").is_file() {
            need_reinit = true;
        }

        if need_reinit {
            safe_reset_data_dir(&data_dir)?;
            run_initdb(&bins.initdb, &data_dir)?;
        }

        ensure_private_dir(&socket_dir, uid)?;
        if need_reinit {
            let sock = socket_path(&socket_dir, DEFAULT_PG_PORT);
            let _ = fs::remove_file(&sock);
            let _ = fs::remove_file(socket_dir.join(format!(".s.PGSQL.{DEFAULT_PG_PORT}.lock")));
        }

        let effective_buffers = start_cluster_with_config(
            &bins,
            &data_dir,
            &socket_dir,
            DEFAULT_PG_PORT,
            &shared_buffers,
        )?;

        let meta = ClusterMeta {
            version: META_VERSION,
            pg_major: bins.major_version,
            socket_dir: socket_dir.to_string_lossy().to_string(),
            port: DEFAULT_PG_PORT,
            user: DEFAULT_PG_USER.to_string(),
            shared_buffers: effective_buffers,
            pg_ctl: Some(bins.pg_ctl.to_string_lossy().to_string()),
        };
        write_cluster_meta(&data_dir, &meta)?;

        if !probe_pg_unix_socket(&socket_dir, DEFAULT_PG_PORT) {
            bail!(
                "managed PostgreSQL started but Unix socket probe failed at {}",
                socket_path(&socket_dir, DEFAULT_PG_PORT).display()
            );
        }

        Ok(FastPgHandle {
            info: FastPgInfo {
                data_dir,
                socket_dir,
                port: DEFAULT_PG_PORT,
                user: DEFAULT_PG_USER.to_string(),
                reused: false,
                in_ram,
            },
            pg_ctl: Some(bins.pg_ctl),
            stop_on_exit,
        })
    }

    fn try_reuse_running_cluster(
        data_dir: &Path,
        in_ram: bool,
        expected_buffers: &str,
        stop_on_exit: bool,
        expected_major: Option<&str>,
    ) -> Option<FastPgHandle> {
        let meta = read_cluster_meta(data_dir)?;
        if meta.version != META_VERSION {
            return None;
        }
        if let Some(major) = expected_major
            && meta.pg_major != major
        {
            return None;
        }
        // Only reject on shared_buffers mismatch when explicitly overridden via env.
        if std::env::var_os("KYTO_FAST_PG_SHARED_BUFFERS").is_some()
            && meta.shared_buffers != expected_buffers
        {
            return None;
        }
        let pid = read_postmaster_pid(data_dir)?;
        if !pid_alive(pid) {
            return None;
        }
        let socket_dir = PathBuf::from(&meta.socket_dir);
        if !probe_pg_unix_socket(&socket_dir, meta.port) {
            return None;
        }
        Some(FastPgHandle {
            info: FastPgInfo {
                data_dir: data_dir.to_path_buf(),
                socket_dir,
                port: meta.port,
                user: meta.user,
                reused: true,
                in_ram,
            },
            pg_ctl: meta.pg_ctl.map(PathBuf::from),
            stop_on_exit,
        })
    }

    fn resolve_data_dir(
        canonical_root: &Path,
        uid: u32,
        project_tag: &str,
    ) -> Result<(PathBuf, bool)> {
        if let Ok(explicit) = std::env::var("KYTO_FAST_PG_DIR") {
            let trimmed = explicit.trim();
            if !trimmed.is_empty() {
                let p = PathBuf::from(trimmed);
                let in_ram = p.starts_with("/dev/shm");
                return Ok((p, in_ram));
            }
        }

        let cache_pg = canonical_root.join(".kyto_cache").join("pg");

        #[cfg(target_os = "linux")]
        {
            let shm_user_root = PathBuf::from(format!("/dev/shm/kyto-pg-{uid}"));
            let shm_pg = shm_user_root.join(project_tag);
            // Fast path: reuse existing cluster location without invoking `df`.
            if shm_pg.join(META_FILE_NAME).is_file() {
                return Ok((shm_pg, true));
            }
            if cache_pg.join(META_FILE_NAME).is_file() {
                return Ok((cache_pg, false));
            }
            if shm_has_enough_space(Path::new("/dev/shm"), MIN_SHM_FREE_KIB)
                && ensure_private_dir(&shm_user_root, uid).is_ok()
            {
                return Ok((shm_pg, true));
            }
        }

        let _ = (uid, project_tag);
        Ok((cache_pg, false))
    }

    #[cfg(target_os = "linux")]
    fn shm_has_enough_space(shm_dir: &Path, min_kib: u64) -> bool {
        if !shm_dir.is_dir() {
            return false;
        }
        let Ok(out) = Command::new("df")
            .args(["-Pk"])
            .arg(shm_dir)
            .stdin(Stdio::null())
            .stderr(Stdio::null())
            .output()
        else {
            return false;
        };
        if !out.status.success() {
            return false;
        }
        parse_df_pk_available_kib(&String::from_utf8_lossy(&out.stdout))
            .is_some_and(|avail| avail >= min_kib)
    }

    #[cfg(any(target_os = "linux", test))]
    pub(crate) fn parse_df_pk_available_kib(df_stdout: &str) -> Option<u64> {
        // POSIX `df -Pk`: header line + data line(s): Filesystem 1024-blocks Used Available Capacity Mounted
        let line = df_stdout.lines().skip(1).find(|l| !l.trim().is_empty())?;
        let cols: Vec<&str> = line.split_whitespace().collect();
        // If filesystem name wrapped onto its own line, handle 5-column continuation line too.
        if cols.len() >= 4 {
            cols[3].parse::<u64>().ok()
        } else {
            None
        }
    }

    pub(crate) fn resolve_socket_dir(data_dir: &Path, uid: u32) -> Result<PathBuf> {
        let local_sock = data_dir.join("sock");
        let candidate = socket_path(&local_sock, DEFAULT_PG_PORT);
        if candidate.as_os_str().len() <= MAX_UNIX_SOCKET_PATH_BYTES {
            return Ok(local_sock);
        }
        let hash = hash_bytes(data_dir.to_string_lossy().as_bytes());
        let short_dir = PathBuf::from(format!("/tmp/kyto-pg-{uid}-{}", &hash[..12]));
        Ok(short_dir)
    }

    fn socket_path(socket_dir: &Path, port: u16) -> PathBuf {
        socket_dir.join(format!(".s.PGSQL.{port}"))
    }

    fn ensure_private_dir(dir: &Path, expected_uid: u32) -> Result<()> {
        fs::create_dir_all(dir)
            .with_context(|| format!("failed to create directory {}", dir.display()))?;
        let meta = fs::symlink_metadata(dir)
            .with_context(|| format!("failed to stat {}", dir.display()))?;
        if meta.file_type().is_symlink() || !meta.is_dir() {
            bail!("{} is not a regular directory", dir.display());
        }
        if meta.uid() != expected_uid {
            bail!(
                "{} is owned by uid {}, expected {}",
                dir.display(),
                meta.uid(),
                expected_uid
            );
        }
        fs::set_permissions(dir, fs::Permissions::from_mode(0o700))
            .with_context(|| format!("failed to chmod 0700 {}", dir.display()))?;
        Ok(())
    }

    fn probe_pg_unix_socket(socket_dir: &Path, port: u16) -> bool {
        let sock = socket_path(socket_dir, port);
        let Ok(mut stream) = UnixStream::connect(&sock) else {
            return false;
        };
        let timeout = Some(Duration::from_millis(250));
        let _ = stream.set_read_timeout(timeout);
        let _ = stream.set_write_timeout(timeout);
        if stream.write_all(&PG_SSL_REQUEST).is_err() {
            return false;
        }
        let mut resp = [0u8; 1];
        matches!(stream.read_exact(&mut resp), Ok(()) if resp[0] == b'N' || resp[0] == b'S')
    }

    fn read_postmaster_pid(data_dir: &Path) -> Option<u32> {
        let content = fs::read_to_string(data_dir.join("postmaster.pid")).ok()?;
        content.lines().next()?.trim().parse::<u32>().ok()
    }

    fn read_cluster_meta(data_dir: &Path) -> Option<ClusterMeta> {
        let bytes = fs::read(data_dir.join(META_FILE_NAME)).ok()?;
        serde_json::from_slice(&bytes).ok()
    }

    fn write_cluster_meta(data_dir: &Path, meta: &ClusterMeta) -> Result<()> {
        let tmp = data_dir.join(format!("{META_FILE_NAME}.{}.tmp", std::process::id()));
        let json = serde_json::to_vec_pretty(meta)?;
        fs::write(&tmp, json)?;
        fs::rename(&tmp, data_dir.join(META_FILE_NAME))?;
        Ok(())
    }

    fn safe_reset_data_dir(data_dir: &Path) -> Result<()> {
        if data_dir.exists() {
            let is_empty = fs::read_dir(data_dir)
                .map(|mut rd| rd.next().is_none())
                .unwrap_or(false);
            // Also allow wiping a directory that only holds our own `sock`/`initdb.log` leftovers
            // from an aborted earlier init.
            let is_managed = data_dir.join(META_FILE_NAME).is_file()
                || data_dir.join("PG_VERSION").is_file()
                || data_dir.join("postgresql.conf").is_file()
                || data_dir.join("initdb.log").is_file();
            if !is_empty && !is_managed {
                bail!(
                    "refusing to wipe non-empty unmanaged directory {}",
                    data_dir.display()
                );
            }
            fs::remove_dir_all(data_dir)
                .with_context(|| format!("failed to reset {}", data_dir.display()))?;
        }
        fs::create_dir_all(data_dir)
            .with_context(|| format!("failed to create {}", data_dir.display()))?;
        fs::set_permissions(data_dir, fs::Permissions::from_mode(0o700))?;
        Ok(())
    }

    fn run_initdb(initdb: &Path, data_dir: &Path) -> Result<()> {
        let log_parent = data_dir.parent().unwrap_or(Path::new("/tmp"));
        let log_path = log_parent.join(format!(".kyto-initdb-{}.log", std::process::id()));
        let run_once = |no_locale: bool| -> Result<(bool, String)> {
            let log_file = OpenOptions::new()
                .create(true)
                .write(true)
                .truncate(true)
                .open(&log_path)?;
            let log_err = log_file.try_clone()?;
            let mut cmd = Command::new(initdb);
            cmd.arg("-D")
                .arg(data_dir)
                .arg("-U")
                .arg(DEFAULT_PG_USER)
                .arg("--auth=trust")
                .arg("--no-sync")
                .arg("--encoding=UTF8");
            if no_locale {
                cmd.arg("--no-locale");
            }
            let status = cmd
                .stdin(Stdio::null())
                .stdout(Stdio::from(log_file))
                .stderr(Stdio::from(log_err))
                .status()
                .with_context(|| format!("failed to execute {}", initdb.display()))?;
            let output = fs::read_to_string(&log_path).unwrap_or_default();
            let _ = fs::remove_file(&log_path);
            Ok((status.success(), output))
        };

        let (ok, output) = run_once(false)?;
        if ok {
            return Ok(());
        }
        // Minimal Linux containers often have `LANG=C`/`POSIX`, causing an encoding mismatch with
        // `--encoding=UTF8`; retry with `--no-locale` after resetting the partial dir.
        if output.contains("encoding mismatch") || output.contains("locale") {
            safe_reset_data_dir(data_dir)?;
            let (ok2, output2) = run_once(true)?;
            if ok2 {
                return Ok(());
            }
            bail!("initdb failed:\n{}", tail_lines(&output2, 12));
        }
        bail!("initdb failed:\n{}", tail_lines(&output, 12));
    }

    pub(crate) fn render_pg_auto_conf(
        socket_dir: &Path,
        port: u16,
        shared_buffers: &str,
    ) -> String {
        let escaped_sock = socket_dir.to_string_lossy().replace('\'', "''");
        let escaped_bufs = shared_buffers.replace('\'', "''");
        format!(
            "# Managed by kyto --fast-pg (ephemeral non-durable test cluster)\n\
listen_addresses = ''\n\
unix_socket_directories = '{escaped_sock}'\n\
unix_socket_permissions = 0700\n\
port = {port}\n\
fsync = off\n\
synchronous_commit = off\n\
full_page_writes = off\n\
jit = off\n\
autovacuum = off\n\
track_activities = off\n\
track_counts = off\n\
shared_buffers = '{escaped_bufs}'\n\
max_connections = 200\n\
wal_level = minimal\n\
max_wal_senders = 0\n\
checkpoint_timeout = '1h'\n\
max_wal_size = '4GB'\n\
max_locks_per_transaction = 256\n\
logging_collector = off\n"
        )
    }

    fn start_cluster_with_config(
        bins: &PgBinaries,
        data_dir: &Path,
        socket_dir: &Path,
        port: u16,
        shared_buffers: &str,
    ) -> Result<String> {
        let try_start = |bufs: &str| -> Result<(bool, String)> {
            let conf = render_pg_auto_conf(socket_dir, port, bufs);
            fs::write(data_dir.join("postgresql.auto.conf"), conf)?;

            let ctl_log_path = data_dir.join("pg_ctl.log");
            let pg_log_path = data_dir.join("postgres.log");
            // IMPORTANT: redirect pg_ctl stdout/stderr to a regular file (never a pipe) so the
            // background postgres postmaster never holds open parent stdout/stderr pipes.
            let ctl_out = OpenOptions::new()
                .create(true)
                .write(true)
                .truncate(true)
                .open(&ctl_log_path)?;
            let ctl_err = ctl_out.try_clone()?;

            let status = Command::new(&bins.pg_ctl)
                .arg("-D")
                .arg(data_dir)
                .arg("-l")
                .arg(&pg_log_path)
                .arg("-w")
                .arg("-t")
                .arg("15")
                .arg("start")
                .stdin(Stdio::null())
                .stdout(Stdio::from(ctl_out))
                .stderr(Stdio::from(ctl_err))
                .status()
                .with_context(|| format!("failed to execute {}", bins.pg_ctl.display()))?;

            if status.success() {
                return Ok((true, String::new()));
            }
            let mut msg = fs::read_to_string(&ctl_log_path).unwrap_or_default();
            if let Ok(pg_log) = fs::read_to_string(&pg_log_path)
                && !pg_log.trim().is_empty()
            {
                msg.push('\n');
                msg.push_str(&tail_lines(&pg_log, 15));
            }
            Ok((false, msg))
        };

        let (ok, err_msg) = try_start(shared_buffers)?;
        if ok {
            return Ok(shared_buffers.to_string());
        }
        // On memory-constrained containers, retry once with 128MB shared_buffers when default 512MB
        // failed due to shared memory allocation limits.
        if shared_buffers == DEFAULT_SHARED_BUFFERS
            && std::env::var_os("KYTO_FAST_PG_SHARED_BUFFERS").is_none()
            && (err_msg.contains("shared memory")
                || err_msg.contains("Cannot allocate memory")
                || err_msg.contains("shmget")
                || err_msg.contains("mmap"))
        {
            let (ok2, err_msg2) = try_start(FALLBACK_SHARED_BUFFERS)?;
            if ok2 {
                return Ok(FALLBACK_SHARED_BUFFERS.to_string());
            }
            bail!("pg_ctl start failed:\n{}", tail_lines(&err_msg2, 15));
        }

        bail!("pg_ctl start failed:\n{}", tail_lines(&err_msg, 15));
    }

    pub(super) fn stop_cluster(data_dir: &Path, pg_ctl_hint: Option<&Path>) -> Result<()> {
        let pg_ctl = match pg_ctl_hint.filter(|p| p.is_file()) {
            Some(p) => p.to_path_buf(),
            None => discover_pg_binaries()?.pg_ctl,
        };
        let status = Command::new(&pg_ctl)
            .args(["-D"])
            .arg(data_dir)
            .args(["-m", "fast", "-w", "-t", "5", "stop"])
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .status();
        if !matches!(status, Ok(s) if s.success()) {
            let _ = Command::new(&pg_ctl)
                .args(["-D"])
                .arg(data_dir)
                .args(["-m", "immediate", "-w", "-t", "5", "stop"])
                .stdin(Stdio::null())
                .stdout(Stdio::null())
                .stderr(Stdio::null())
                .status();
        }
        Ok(())
    }

    pub(crate) fn discover_pg_binaries() -> Result<PgBinaries> {
        if let Ok(explicit) = std::env::var("KYTO_PG_BIN") {
            let trimmed = explicit.trim();
            if !trimmed.is_empty() {
                let dir = PathBuf::from(trimmed);
                return binaries_from_dir(&dir).with_context(|| {
                    format!(
                        "KYTO_PG_BIN={} does not contain initdb, postgres, and pg_ctl",
                        dir.display()
                    )
                });
            }
        }

        // 1. Check PATH first.
        for tool in ["postgres", "initdb", "pg_ctl"] {
            if let Some(found) = find_in_path(Path::new(tool))
                && let Some(dir) = found.parent()
                && let Ok(bins) = binaries_from_dir(dir)
            {
                return Ok(bins);
            }
        }

        // 2. Scan standard Linux & macOS package locations (newest PG major version first).
        for dir in standard_pg_bin_dirs() {
            if let Ok(bins) = binaries_from_dir(&dir) {
                return Ok(bins);
            }
        }

        bail!(
            "could not find PostgreSQL binaries (initdb, postgres, pg_ctl) on PATH or in standard \
             Homebrew/Postgres.app/Linux system directories (set KYTO_PG_BIN to override)"
        );
    }

    fn binaries_from_dir(dir: &Path) -> Result<PgBinaries> {
        let initdb = dir.join("initdb");
        let postgres = dir.join("postgres");
        let pg_ctl = dir.join("pg_ctl");
        if !(is_executable_file(&initdb)
            && is_executable_file(&postgres)
            && is_executable_file(&pg_ctl))
        {
            bail!("missing initdb/postgres/pg_ctl in {}", dir.display());
        }
        let major_version = query_pg_major_version(&postgres)?;
        Ok(PgBinaries {
            initdb,
            pg_ctl,
            major_version,
        })
    }

    fn is_executable_file(path: &Path) -> bool {
        fs::metadata(path)
            .map(|m| m.is_file() && (m.permissions().mode() & 0o111) != 0)
            .unwrap_or(false)
    }

    fn query_pg_major_version(postgres: &Path) -> Result<String> {
        let out = Command::new(postgres)
            .arg("--version")
            .stdin(Stdio::null())
            .stderr(Stdio::null())
            .output()
            .with_context(|| format!("failed to run {} --version", postgres.display()))?;
        if !out.status.success() {
            bail!("{} --version exited with {}", postgres.display(), out.status);
        }
        let stdout = String::from_utf8_lossy(&out.stdout);
        parse_pg_major_version(&stdout)
            .with_context(|| format!("could not parse PostgreSQL version from {stdout:?}"))
    }

    pub(crate) fn parse_pg_major_version(version_output: &str) -> Option<String> {
        // e.g. "postgres (PostgreSQL) 16.4 (Homebrew)" or "postgres (PostgreSQL) 17.2 (Debian 17.2-1)"
        let token = version_output
            .split_whitespace()
            .find(|tok| tok.chars().next().is_some_and(|c| c.is_ascii_digit()))?;
        let major = token.split('.').next()?;
        if !major.is_empty() && major.chars().all(|c| c.is_ascii_digit()) {
            Some(major.to_string())
        } else {
            None
        }
    }

    fn standard_pg_bin_dirs() -> Vec<PathBuf> {
        let mut dirs: Vec<(u32, PathBuf)> = Vec::new();

        // Linux Debian/Ubuntu: `/usr/lib/postgresql/<major>/bin`
        collect_versioned_bin_dirs(Path::new("/usr/lib/postgresql"), "", &mut dirs);
        // Linux RHEL/Fedora/PGDG: `/usr/pgsql-<major>/bin`
        collect_versioned_bin_dirs(Path::new("/usr"), "pgsql-", &mut dirs);

        // macOS Homebrew keg-only installs (Apple Silicon & Intel)
        for brew_opt in ["/opt/homebrew/opt", "/usr/local/opt"] {
            collect_versioned_bin_dirs(Path::new(brew_opt), "postgresql@", &mut dirs);
            let unversioned = Path::new(brew_opt).join("postgresql").join("bin");
            if unversioned.is_dir() {
                dirs.push((u32::MAX - 1, unversioned));
            }
        }
        // macOS Postgres.app & EDB installer
        let pg_app = PathBuf::from("/Applications/Postgres.app/Contents/Versions/latest/bin");
        if pg_app.is_dir() {
            dirs.push((u32::MAX - 2, pg_app));
        }
        collect_versioned_bin_dirs(Path::new("/Library/PostgreSQL"), "", &mut dirs);

        // Sort newest major version first.
        dirs.sort_by(|a, b| b.0.cmp(&a.0).then_with(|| a.1.cmp(&b.1)));
        dirs.into_iter().map(|(_, p)| p).collect()
    }

    fn collect_versioned_bin_dirs(parent: &Path, prefix: &str, out: &mut Vec<(u32, PathBuf)>) {
        let Ok(entries) = fs::read_dir(parent) else {
            return;
        };
        for entry in entries.flatten() {
            let name = entry.file_name();
            let Some(name_str) = name.to_str() else {
                continue;
            };
            let Some(rest) = name_str.strip_prefix(prefix) else {
                continue;
            };
            let ver_str = rest.split('.').next().unwrap_or("");
            let Ok(ver) = ver_str.parse::<u32>() else {
                continue;
            };
            let bin = entry.path().join("bin");
            if bin.is_dir() {
                out.push((ver, bin));
            }
        }
    }

    fn tail_lines(text: &str, max_lines: usize) -> String {
        let lines: Vec<&str> = text.lines().collect();
        let start = lines.len().saturating_sub(max_lines);
        lines[start..].join("\n")
    }

    /// Simple cross-process exclusive lock file with stale-PID recovery.
    struct FileLock {
        path: PathBuf,
    }

    impl FileLock {
        fn acquire(path: &Path, timeout: Duration) -> Result<Self> {
            let deadline = Instant::now() + timeout;
            loop {
                match OpenOptions::new().write(true).create_new(true).open(path) {
                    Ok(mut file) => {
                        let _ = write!(file, "{}\n", std::process::id());
                        return Ok(Self {
                            path: path.to_path_buf(),
                        });
                    }
                    Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => {
                        // Reap stale lock held by a dead process.
                        if let Ok(content) = fs::read_to_string(path)
                            && let Ok(holder_pid) = content.trim().parse::<u32>()
                            && !pid_alive(holder_pid)
                        {
                            let _ = fs::remove_file(path);
                            continue;
                        }
                        if Instant::now() >= deadline {
                            bail!(
                                "timed out waiting for fast-pg lock {}",
                                path.display()
                            );
                        }
                        std::thread::sleep(Duration::from_millis(25));
                    }
                    Err(e) => {
                        return Err(e)
                            .with_context(|| format!("failed to acquire lock {}", path.display()));
                    }
                }
            }
        }
    }

    impl Drop for FileLock {
        fn drop(&mut self) {
            let _ = fs::remove_file(&self.path);
        }
    }

    #[cfg(test)]
    mod tests {
        use super::*;

        #[test]
        fn parses_postgres_major_versions() {
            assert_eq!(
                parse_pg_major_version("postgres (PostgreSQL) 16.4 (Homebrew)"),
                Some("16".to_string())
            );
            assert_eq!(
                parse_pg_major_version("postgres (PostgreSQL) 17.2 (Debian 17.2-1.pgdg120+1)"),
                Some("17".to_string())
            );
            assert_eq!(
                parse_pg_major_version("postgres (PostgreSQL) 15.10"),
                Some("15".to_string())
            );
            assert_eq!(parse_pg_major_version("not a version"), None);
        }

        #[test]
        fn parses_df_pk_available_kib() {
            let sample = "Filesystem     1024-blocks  Used Available Capacity Mounted on\n\
                          tmpfs              4096000  1024   4094976       1% /dev/shm\n";
            assert_eq!(parse_df_pk_available_kib(sample), Some(4_094_976));
            assert_eq!(parse_df_pk_available_kib(""), None);
        }

        #[test]
        fn socket_dir_stays_within_unix_sun_path_limit() {
            let short = PathBuf::from("/dev/shm/kyto-pg-1000/abcdef012345");
            let resolved_short = resolve_socket_dir(&short, 1000).unwrap();
            assert_eq!(resolved_short, short.join("sock"));
            assert!(
                socket_path(&resolved_short, DEFAULT_PG_PORT)
                    .as_os_str()
                    .len()
                    <= MAX_UNIX_SOCKET_PATH_BYTES
            );

            // Deep path exceeding macOS's 104-byte sun_path limit falls back to `/tmp/kyto-pg-...`
            let deep = PathBuf::from(
                "/Users/developer/very/deep/nested/worktree/path/with/lots/of/segments/.kyto_cache/pg",
            );
            let resolved_deep = resolve_socket_dir(&deep, 501).unwrap();
            assert!(
                resolved_deep
                    .to_string_lossy()
                    .starts_with("/tmp/kyto-pg-501-"),
                "got {}",
                resolved_deep.display()
            );
            assert!(
                socket_path(&resolved_deep, DEFAULT_PG_PORT)
                    .as_os_str()
                    .len()
                    <= MAX_UNIX_SOCKET_PATH_BYTES
            );
        }

        #[test]
        fn renders_expected_fast_pg_tuning_config() {
            let conf = render_pg_auto_conf(Path::new("/tmp/kyto's sock"), 5432, "512MB");
            assert!(conf.contains("listen_addresses = ''"));
            assert!(conf.contains("unix_socket_directories = '/tmp/kyto''s sock'"));
            assert!(conf.contains("fsync = off"));
            assert!(conf.contains("synchronous_commit = off"));
            assert!(conf.contains("full_page_writes = off"));
            assert!(conf.contains("jit = off"));
            assert!(conf.contains("autovacuum = off"));
            assert!(conf.contains("track_activities = off"));
            assert!(conf.contains("track_counts = off"));
            assert!(conf.contains("shared_buffers = '512MB'"));
            assert!(conf.contains("wal_level = minimal"));
            assert!(conf.contains("max_wal_senders = 0"));
        }

        #[test]
        fn file_lock_reaps_stale_dead_pid() {
            let tmp = tempfile::tempdir().unwrap();
            let lock_path = tmp.path().join("test.lock");
            // PID 99999999 is virtually guaranteed not to exist.
            fs::write(&lock_path, "99999999\n").unwrap();
            let lock = FileLock::acquire(&lock_path, Duration::from_secs(2)).unwrap();
            assert!(lock_path.is_file());
            drop(lock);
            assert!(!lock_path.exists());
        }
    }
}
