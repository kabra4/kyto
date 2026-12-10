//! Content-addressed Django schema hashing and cross-worker template DB coordination
//! for `--fast-db`.

use globset::{Glob, GlobSet, GlobSetBuilder};
use ignore::WalkBuilder;
use rayon::prelude::*;
use std::collections::{HashMap, HashSet};
use std::fs;
use std::path::{Component, Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Condvar, Mutex};
use std::time::Duration;

const SCHEMA_HASH_VERSION: &[u8] = b"kyto-django-schema-v1\0";

const MANDATORY_SKIP_DIRS: &[&str] = &[
    ".git",
    ".hg",
    ".svn",
    ".venv",
    "venv",
    ".tox",
    ".nox",
    ".mypy_cache",
    ".ruff_cache",
    ".pytest_cache",
    ".kyto_cache",
    "__pycache__",
    "node_modules",
    "build",
    "dist",
    "target",
];

const ROOT_CONFIG_FILES: &[&str] = &[
    "pyproject.toml",
    "pytest.ini",
    "setup.cfg",
    "kyto.toml",
    "tox.ini",
    ".env",
    ".env.test",
];

/// Compute a deterministic content-addressed `blake3` hash of Django schema-affecting
/// files under `rootdir` (`**/migrations/**/*.py`, `**/models*.py`, `**/models/**/*.py`,
/// settings/app/router/backend modules, and root config files).
pub fn compute_django_schema_hash(
    rootdir: &Path,
    norecursedirs: &[String],
    config_source: Option<&Path>,
    ds: Option<&str>,
    dc: Option<&str>,
    nomigrations: bool,
) -> String {
    let skip_globs = build_skip_globset(norecursedirs);
    let mut matched: Vec<(String, PathBuf)> = Vec::new();

    let walker = WalkBuilder::new(rootdir)
        .standard_filters(false)
        .follow_links(false)
        .filter_entry(move |entry| {
            if entry.depth() == 0 {
                return true;
            }
            if entry.file_type().is_some_and(|ft| ft.is_dir()) {
                let name = entry.file_name().to_string_lossy();
                if MANDATORY_SKIP_DIRS.contains(&name.as_ref()) {
                    return false;
                }
                if let Some(ref gs) = skip_globs
                    && gs.is_match(name.as_ref())
                {
                    return false;
                }
            }
            true
        })
        .build();

    for entry in walker.flatten() {
        if !entry.file_type().is_some_and(|ft| ft.is_file()) {
            continue;
        }
        let path = entry.path();
        let Ok(rel) = path.strip_prefix(rootdir) else {
            continue;
        };
        if is_schema_relevant_path(rel) {
            matched.push((normalize_rel_path(rel), path.to_path_buf()));
        }
    }

    // If an explicit `-c` config file outside rootdir was provided, include it as well.
    if let Some(cfg_path) = config_source
        && cfg_path.is_file()
        && cfg_path.strip_prefix(rootdir).is_err()
    {
        let key = format!("__external_config__/{}", cfg_path.to_string_lossy());
        matched.push((key, cfg_path.to_path_buf()));
    }

    // Parallel blake3 hashing of matched files, then deterministic sort by normalized rel path.
    let mut hashed: Vec<(String, [u8; 32])> = matched
        .into_par_iter()
        .filter_map(|(rel, abs)| {
            let bytes = fs::read(&abs).ok()?;
            Some((rel, *blake3::hash(&bytes).as_bytes()))
        })
        .collect();
    hashed.sort_by(|a, b| a.0.cmp(&b.0));

    let mut hasher = blake3::Hasher::new();
    hasher.update(SCHEMA_HASH_VERSION);
    update_kv(&mut hasher, b"ds", ds.unwrap_or(""));
    update_kv(&mut hasher, b"dc", dc.unwrap_or(""));
    update_kv(
        &mut hasher,
        b"env_ds",
        &std::env::var("DJANGO_SETTINGS_MODULE").unwrap_or_default(),
    );
    update_kv(
        &mut hasher,
        b"env_dc",
        &std::env::var("DJANGO_CONFIGURATION").unwrap_or_default(),
    );
    update_kv(
        &mut hasher,
        b"env_db_migrate",
        &std::env::var("DATABASE_MIGRATE").unwrap_or_default(),
    );
    update_kv(
        &mut hasher,
        b"nomigrations",
        if nomigrations { "1" } else { "0" },
    );

    for (rel, digest) in hashed {
        hasher.update(rel.as_bytes());
        hasher.update(b"\0");
        hasher.update(&digest);
    }

    hasher.finalize().to_hex()[..32].to_string()
}

fn update_kv(hasher: &mut blake3::Hasher, key: &[u8], val: &str) {
    hasher.update(key);
    hasher.update(b"=");
    hasher.update(val.as_bytes());
    hasher.update(b"\0");
}

fn build_skip_globset(norecursedirs: &[String]) -> Option<GlobSet> {
    if norecursedirs.is_empty() {
        return None;
    }
    let mut builder = GlobSetBuilder::new();
    let mut any = false;
    for pat in norecursedirs {
        if let Ok(g) = Glob::new(pat) {
            builder.add(g);
            any = true;
        }
    }
    if !any {
        return None;
    }
    builder.build().ok()
}

fn normalize_rel_path(rel: &Path) -> String {
    let mut out = String::new();
    for (idx, comp) in rel.components().enumerate() {
        if idx > 0 {
            out.push('/');
        }
        out.push_str(&comp.as_os_str().to_string_lossy());
    }
    out
}

/// Returns true if `rel` (relative to `rootdir`) can affect the Django database schema.
pub(crate) fn is_schema_relevant_path(rel: &Path) -> bool {
    let Some(file_name) = rel.file_name().and_then(|s| s.to_str()) else {
        return false;
    };

    // Root-level configuration files (pyproject.toml, pytest.ini, .env, etc.).
    let mut depth = 0usize;
    let mut in_migrations = false;
    let mut in_models_dir = false;
    let mut in_settings_dir = false;
    let mut in_backend_dir = false;

    for comp in rel.components() {
        if let Component::Normal(os) = comp {
            depth += 1;
            if let Some(s) = os.to_str() {
                match s {
                    "migrations" => in_migrations = true,
                    "models" => in_models_dir = true,
                    "settings" => in_settings_dir = true,
                    "postgresql_backend" | "db_backends" | "backends" => in_backend_dir = true,
                    _ => {}
                }
            }
        }
    }

    if depth == 1 && ROOT_CONFIG_FILES.contains(&file_name) {
        return true;
    }

    if !file_name.ends_with(".py") {
        return false;
    }

    if in_migrations || in_models_dir || in_settings_dir || in_backend_dir {
        return true;
    }

    let stem = &file_name[..file_name.len() - 3];
    matches!(
        stem,
        "models" | "settings" | "apps" | "routers" | "db_routers" | "db_names"
    ) || stem.starts_with("models_")
        || stem.ends_with("_models")
        || stem.starts_with("settings_")
        || stem.ends_with("_settings")
}

/// Coordination grant sent back to a worker requesting template DB readiness.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) struct DjangoDbGrant {
    /// `"build"` (create/verify template and report `DjangoDbBuilt`), `"clone"` (template is
    /// ready to clone or reuse), or `"fallback"` (template build failed or interrupted).
    pub(super) role: String,
    /// True for at most one worker per `scope_id` per run so stale hash cleanup runs once.
    pub(super) prune_stale: bool,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum TemplateSlot {
    Building { owner_worker: usize },
    Ready,
    Failed,
}

#[derive(Default)]
struct CoordInner {
    slots: HashMap<String, TemplateSlot>,
    pruned_scopes: HashSet<String>,
}

/// Coordinates parallel workers so at most one worker builds a given golden template DB on a
/// cache miss while all sibling workers wait and then clone in parallel.
#[derive(Default)]
pub(super) struct DjangoDbCoordinator {
    inner: Mutex<CoordInner>,
    ready_cv: Condvar,
}

impl DjangoDbCoordinator {
    pub(super) fn new() -> Arc<Self> {
        Arc::new(Self::default())
    }

    pub(super) fn acquire(
        &self,
        worker_idx: usize,
        key: &str,
        scope_id: &str,
        interrupted: &AtomicBool,
    ) -> DjangoDbGrant {
        let mut guard = self.inner.lock().unwrap();
        loop {
            if interrupted.load(Ordering::SeqCst) {
                return DjangoDbGrant {
                    role: "fallback".to_string(),
                    prune_stale: false,
                };
            }
            match guard.slots.get(key).copied() {
                None => {
                    guard.slots.insert(
                        key.to_string(),
                        TemplateSlot::Building {
                            owner_worker: worker_idx,
                        },
                    );
                    let prune_stale = guard.pruned_scopes.insert(scope_id.to_string());
                    return DjangoDbGrant {
                        role: "build".to_string(),
                        prune_stale,
                    };
                }
                Some(TemplateSlot::Ready) => {
                    let prune_stale = guard.pruned_scopes.insert(scope_id.to_string());
                    return DjangoDbGrant {
                        role: "clone".to_string(),
                        prune_stale,
                    };
                }
                Some(TemplateSlot::Failed) => {
                    return DjangoDbGrant {
                        role: "fallback".to_string(),
                        prune_stale: false,
                    };
                }
                Some(TemplateSlot::Building { owner_worker }) if owner_worker == worker_idx => {
                    return DjangoDbGrant {
                        role: "build".to_string(),
                        prune_stale: false,
                    };
                }
                Some(TemplateSlot::Building { .. }) => {
                    let (g, _) = self
                        .ready_cv
                        .wait_timeout(guard, Duration::from_millis(50))
                        .unwrap();
                    guard = g;
                }
            }
        }
    }

    pub(super) fn complete(&self, key: &str, ok: bool) {
        let mut guard = self.inner.lock().unwrap();
        guard.slots.insert(
            key.to_string(),
            if ok {
                TemplateSlot::Ready
            } else {
                TemplateSlot::Failed
            },
        );
        self.ready_cv.notify_all();
    }

    /// Fail any in-flight template builds owned by `worker_idx` (e.g. on crash, timeout, or exit)
    /// so waiting workers wake up immediately and never deadlock.
    pub(super) fn release_worker(&self, worker_idx: usize) {
        let mut guard = self.inner.lock().unwrap();
        let mut changed = false;
        for slot in guard.slots.values_mut() {
            if matches!(*slot, TemplateSlot::Building { owner_worker } if owner_worker == worker_idx)
            {
                *slot = TemplateSlot::Failed;
                changed = true;
            }
        }
        if changed {
            self.ready_cv.notify_all();
        }
    }
}

/// RAII guard that releases any in-flight template build locks if a worker thread exits early.
pub(super) struct WorkerCoordGuard {
    coord: Arc<DjangoDbCoordinator>,
    worker_idx: usize,
}

impl WorkerCoordGuard {
    pub(super) fn new(coord: Arc<DjangoDbCoordinator>, worker_idx: usize) -> Self {
        Self { coord, worker_idx }
    }
}

impl Drop for WorkerCoordGuard {
    fn drop(&mut self) {
        self.coord.release_worker(self.worker_idx);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::thread;

    fn write_file(root: &Path, rel: &str, content: &str) {
        let p = root.join(rel);
        fs::create_dir_all(p.parent().unwrap()).unwrap();
        fs::write(p, content).unwrap();
    }

    #[test]
    fn schema_hash_reacts_to_models_migrations_and_settings_only() {
        let tmp = tempfile::tempdir().unwrap();
        let d = tmp.path();
        write_file(d, "polls/models.py", "class Q: pass\n");
        write_file(d, "polls/migrations/0001_initial.py", "ops = []\n");
        write_file(d, "myproj/settings.py", "INSTALLED_APPS = ['polls']\n");
        write_file(d, "tests/test_polls.py", "def test_a(): pass\n");
        write_file(d, ".venv/lib/models.py", "ignored = 1\n");

        let h1 = compute_django_schema_hash(d, &[], None, Some("myproj.settings"), None, false);
        assert_eq!(h1.len(), 32);

        // Editing an unrelated test file or .venv file must not change the schema hash.
        write_file(d, "tests/test_polls.py", "def test_a(): assert 1 == 1\n");
        write_file(d, ".venv/lib/models.py", "ignored = 2\n");
        let h2 = compute_django_schema_hash(d, &[], None, Some("myproj.settings"), None, false);
        assert_eq!(h1, h2);

        // Editing a migration changes the hash.
        write_file(d, "polls/migrations/0001_initial.py", "ops = [1]\n");
        let h3 = compute_django_schema_hash(d, &[], None, Some("myproj.settings"), None, false);
        assert_ne!(h1, h3);

        // Adding a model inside a models/ package changes the hash.
        write_file(d, "polls/models/extra.py", "class Extra: pass\n");
        let h4 = compute_django_schema_hash(d, &[], None, Some("myproj.settings"), None, false);
        assert_ne!(h3, h4);

        // Editing settings changes the hash.
        write_file(
            d,
            "myproj/settings.py",
            "INSTALLED_APPS = ['polls', 'other']\n",
        );
        let h5 = compute_django_schema_hash(d, &[], None, Some("myproj.settings"), None, false);
        assert_ne!(h4, h5);

        // Flipping nomigrations changes the hash.
        let h6 = compute_django_schema_hash(d, &[], None, Some("myproj.settings"), None, true);
        assert_ne!(h5, h6);
    }

    #[test]
    fn coordinator_elects_one_builder_and_wakes_cloners() {
        let coord = DjangoDbCoordinator::new();
        let interrupted = Arc::new(AtomicBool::new(false));

        let g0 = coord.acquire(0, "tpl_a", "scope_a", &interrupted);
        assert_eq!(g0.role, "build");
        assert!(g0.prune_stale);

        let coord_c1 = Arc::clone(&coord);
        let int_c1 = Arc::clone(&interrupted);
        let t1 = thread::spawn(move || coord_c1.acquire(1, "tpl_a", "scope_a", &int_c1));

        let coord_c2 = Arc::clone(&coord);
        let int_c2 = Arc::clone(&interrupted);
        let t2 = thread::spawn(move || coord_c2.acquire(2, "tpl_a", "scope_a", &int_c2));

        thread::sleep(Duration::from_millis(20));
        coord.complete("tpl_a", true);

        let g1 = t1.join().unwrap();
        let g2 = t2.join().unwrap();
        assert_eq!(g1.role, "clone");
        assert!(!g1.prune_stale);
        assert_eq!(g2.role, "clone");
        assert!(!g2.prune_stale);
    }

    #[test]
    fn coordinator_unblocks_waiters_when_builder_crashes() {
        let coord = DjangoDbCoordinator::new();
        let interrupted = Arc::new(AtomicBool::new(false));

        let g0 = coord.acquire(0, "tpl_b", "scope_b", &interrupted);
        assert_eq!(g0.role, "build");

        let coord_c1 = Arc::clone(&coord);
        let int_c1 = Arc::clone(&interrupted);
        let t1 = thread::spawn(move || coord_c1.acquire(1, "tpl_b", "scope_b", &int_c1));

        thread::sleep(Duration::from_millis(20));
        coord.release_worker(0);

        let g1 = t1.join().unwrap();
        assert_eq!(g1.role, "fallback");
    }
}
