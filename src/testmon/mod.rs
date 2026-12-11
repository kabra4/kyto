//! Built-in pytest-testmon: run only the tests that changed code can affect.
//!
//! Each run records, per test, the blocks (function bodies and module-level code, see
//! [`blocks`]) of the project's files that the test ran. The next run deselects every test
//! whose blocks are all still there, unless it failed last time. Data lives in
//! `.kyto_cache/testmon*.json`; installed packages changing (or the Python) reruns everything.

mod blocks;
mod store;

pub use blocks::FileBlocks;

use anyhow::Result;
use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet};
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicUsize, Ordering};

use crate::cli::{Cli, TargetSpec};
use crate::config::{KytoConfig, canonicalize_lossy};
use crate::discover::{DiscoverySummary, make_rel_path};
use crate::protocol::{ModuleKind, TestResultRecord};
use store::{Dep, FileHashes, TestRecord, TestmonDb};

static SHARD_DIR_SEQ: AtomicUsize = AtomicUsize::new(0);

/// One run's testmon state: what to deselect, and what to record afterwards.
pub struct TestmonSession {
    rootdir: PathBuf,
    db_path: PathBuf,
    db: TestmonDb,
    hashes: FileHashes,
    /// Deselect unaffected tests (off with `-k`, `-m`, `--lf`, node ids, `--testmon-noselect`).
    pub select: bool,
    /// Trace the tests and save what they ran (off with `--testmon-nocollect` or a debugger).
    pub collect: bool,
    /// Known tests that are unaffected and passed last time.
    stable: BTreeSet<String>,
    /// Known tests that must run (affected, or failed last time).
    to_run: HashSet<String>,
    /// Tests deselected while collecting (static, whole modules), counted for the summary.
    static_deselected: usize,
    /// Where workers append the per-test code objects they ran.
    pub shard_dir: Option<PathBuf>,
    pub header: String,
    /// Why selection was turned off on its own (`-k`, `-m`, `--lf`, node ids); shown even
    /// under `-q`, where the header is hidden.
    pub auto_noselect_reason: Option<&'static str>,
}

impl TestmonSession {
    /// The testmon state for this run, or `None` when testmon is not asked for.
    /// `site_packages` fingerprints the installed packages.
    pub fn start(
        cli: &Cli,
        config: &KytoConfig,
        python: &Path,
        site_packages: &[PathBuf],
    ) -> Result<Option<Self>> {
        if cli.no_testmon {
            let mentioned = cli.testmon
                || cli.testmon_noselect
                || cli.testmon_nocollect
                || cli.testmon_forceselect;
            return Ok(
                mentioned.then(|| Self::disabled(config, "deactivated through --no-testmon"))
            );
        }
        if !cli.testmon_requested() {
            return Ok(None);
        }

        let mut deactivated = Vec::new();
        let collect = if cli.testmon_nocollect {
            deactivated.push("collection deactivated, ".to_string());
            false
        } else if cli.interactive_debugger_enabled() {
            deactivated.push(
                "collection automatically deactivated because it's not compatible with debugger, "
                    .to_string(),
            );
            false
        } else {
            true
        };
        let noselect_reason = if cli.testmon_forceselect {
            None
        } else if cli.testmon_noselect {
            Some(None)
        } else if cli.keyword.is_some() {
            Some(Some("-k was used"))
        } else if cli.mark.is_some() {
            Some(Some("-m was used"))
        } else if cli.last_failed {
            Some(Some("--lf was used"))
        } else if cli
            .targets
            .iter()
            .any(|t| TargetSpec::parse(t).node_suffix.is_some())
        {
            Some(Some("you selected tests manually"))
        } else {
            None
        };
        let auto_noselect_reason = noselect_reason.flatten();
        let select = match noselect_reason {
            None => true,
            Some(None) => {
                deactivated.push("selection deactivated, ".to_string());
                false
            }
            Some(Some(why)) => {
                deactivated.push(format!(
                    "selection automatically deactivated because {why}, "
                ));
                false
            }
        };

        let environment = match cli.testmon_env.as_deref().filter(|e| !e.is_empty()) {
            Some(env) => env.to_string(),
            None => match ini_string(config, "environment_expression") {
                Some(expr) => eval_environment(python, &config.rootdir, &expr),
                None => String::new(),
            },
        };
        let ignored: HashSet<String> = ini_list(config, "testmon_ignore_dependencies")
            .iter()
            .map(|n| crate::fallback::normalize_plugin_name(n))
            .collect();
        let packages = packages_fingerprint(python, site_packages, &ignored);

        let db_path = config
            .rootdir
            .join(crate::cache::CACHE_DIR_NAME)
            .join(store::db_file_name(&environment));
        let loaded = TestmonDb::load(&db_path);
        let new_db = loaded.is_none();
        let mut db = loaded.unwrap_or_default();
        let packages_changed = !new_db && db.packages != packages;
        if packages_changed {
            db.tests.clear();
        }
        db.environment = environment.clone();
        db.packages = packages;

        let mut session = Self {
            rootdir: config.rootdir.clone(),
            db_path,
            db,
            hashes: FileHashes::default(),
            select,
            collect,
            stable: BTreeSet::new(),
            to_run: HashSet::new(),
            static_deselected: 0,
            shard_dir: None,
            header: String::new(),
            auto_noselect_reason,
        };
        session.hashes.load(&session.db);
        session.classify();

        if collect {
            let seq = SHARD_DIR_SEQ.fetch_add(1, Ordering::Relaxed);
            let dir =
                std::env::temp_dir().join(format!("kyto_testmon_{}_{}", std::process::id(), seq));
            fs::create_dir_all(&dir)?;
            session.shard_dir = Some(dir);
        }

        // Same words as pytest-testmon's header line.
        let mut msg = format!("testmon: {}", deactivated.concat());
        if select {
            if new_db {
                msg.push_str("new DB, ");
            } else if packages_changed {
                msg.push_str(
                    "The packages installed in your Python environment have been changed. \
                     All tests have to be re-executed. ",
                );
            } else {
                let all_files: BTreeSet<&str> =
                    session.db.tests.keys().map(|n| home_file(n)).collect();
                let unstable: BTreeSet<&str> =
                    session.to_run.iter().map(|n| home_file(n)).collect();
                let mut changed = unstable.iter().copied().collect::<Vec<_>>().join(", ");
                if changed.is_empty() || changed.len() > 100 {
                    changed = unstable.len().to_string();
                }
                let unchanged = all_files.difference(&unstable).count();
                msg.push_str(&format!(
                    "changed files: {changed}, unchanged files: {unchanged}, "
                ));
            }
        }
        if !environment.is_empty() {
            msg.push_str(&format!("environment: {environment}"));
        }
        session.header = msg;
        Ok(Some(session))
    }

    fn disabled(config: &KytoConfig, why: &str) -> Self {
        Self {
            rootdir: config.rootdir.clone(),
            db_path: PathBuf::new(),
            db: TestmonDb::default(),
            hashes: FileHashes::default(),
            select: false,
            collect: false,
            stable: BTreeSet::new(),
            to_run: HashSet::new(),
            static_deselected: 0,
            shard_dir: None,
            header: format!("testmon: {why}"),
            auto_noselect_reason: None,
        }
    }

    /// Split the known tests into stable ones and ones that must run.
    fn classify(&mut self) {
        let mut blocks_cache: HashMap<String, Option<FileBlocks>> = HashMap::new();
        let rootdir = self.rootdir.clone();
        let mut gone = Vec::new();
        for (nodeid, rec) in self.db.tests.iter_mut() {
            if !rootdir.join(home_file(nodeid)).is_file() {
                gone.push(nodeid.clone());
                continue;
            }
            let mut affected = false;
            for dep in rec.deps.iter_mut() {
                let current = self.hashes.current(&rootdir, &dep.file);
                match current {
                    Some(h) if h == dep.hash => {}
                    None => affected = true,
                    Some(h) => {
                        let blocks = blocks_cache
                            .entry(dep.file.clone())
                            .or_insert_with(|| read_blocks(&rootdir.join(&dep.file)));
                        if blocks.as_ref().is_some_and(|b| b.matches(&dep.blocks)) {
                            // Checked against this version: next time the hash says so.
                            dep.hash = h;
                        } else {
                            affected = true;
                        }
                    }
                }
                if affected {
                    break;
                }
            }
            if affected || rec.failed {
                self.to_run.insert(nodeid.clone());
            } else {
                self.stable.insert(nodeid.clone());
            }
        }
        for nodeid in gone {
            self.db.tests.remove(&nodeid);
        }
    }

    /// Deselect stable tests that discovery found statically, and whole files whose known
    /// tests are all stable (they are not even imported). What only the worker can see is
    /// deselected there, by node id ([`Self::runtime_deselect`]).
    pub fn apply_selection(&mut self, discovery: &mut DiscoverySummary) {
        if !self.select || self.stable.is_empty() {
            return;
        }
        // Known tests per file, and whether all of them are stable.
        let mut by_file: HashMap<&str, (usize, bool)> = HashMap::new();
        for nodeid in self.db.tests.keys() {
            let e = by_file.entry(home_file(nodeid)).or_insert((0, true));
            e.0 += 1;
            if !self.stable.contains(nodeid) {
                e.1 = false;
            }
        }
        let mut deselected = 0usize;
        let mut remove = Vec::new();
        for (idx, m) in discovery.modules.iter_mut().enumerate() {
            if m.parse_error.is_some() {
                continue;
            }
            let file_stable = by_file
                .get(m.rel_path.as_str())
                .copied()
                .filter(|(_, all)| *all)
                .map(|(n, _)| n);
            if m.items.is_empty() {
                // Collected at runtime only: skip the file if all its known tests are stable.
                if let Some(n) = file_stable {
                    deselected += n;
                    remove.push(idx);
                }
                continue;
            }
            let stable = &self.stable;
            let known_tests = &self.db.tests;
            let mut dropped = 0usize;
            let kept: Vec<_> = m
                .items
                .iter()
                .filter(|it| {
                    let ids = it.static_nodeids();
                    // Only when the known ids of this test are exactly the static ones
                    // (no runtime parametrization that discovery can't see).
                    let base = it.base_nodeid.as_str();
                    let known = known_tests
                        .range(base.to_string()..)
                        .map(|(k, _)| k)
                        .take_while(|k| k.starts_with(base))
                        .filter(|k| k.len() == base.len() || k[base.len()..].starts_with('['))
                        .count();
                    let all_stable = ids.iter().all(|id| stable.contains(id));
                    if all_stable && known == ids.len() {
                        dropped += ids.len();
                        false
                    } else {
                        true
                    }
                })
                .cloned()
                .collect();
            if dropped == 0 {
                continue;
            }
            if kept.is_empty() {
                // An empty item list makes the worker collect the whole file.
                if m.kind == ModuleKind::PythonTestAndDoctest {
                    m.kind = ModuleKind::DoctestModule;
                } else if m.has_dynamic_tests && file_stable.is_none() {
                    // Generated tests may be affected: leave the file to the worker.
                    continue;
                } else {
                    remove.push(idx);
                }
            }
            m.items = kept;
            deselected += dropped;
        }
        for idx in remove.into_iter().rev() {
            discovery.modules.remove(idx);
        }
        discovery.static_deselected_count += deselected;
        discovery.static_selected_count =
            discovery.static_selected_count.saturating_sub(deselected);
        self.static_deselected = deselected;
    }

    /// Node ids the worker deselects when it collects them.
    pub fn runtime_deselect(&self) -> Vec<String> {
        if self.select {
            self.stable.iter().cloned().collect()
        } else {
            Vec::new()
        }
    }

    /// `--testmon-noselect`: files with tests to run go first.
    pub fn prioritize(&self, discovery: &mut DiscoverySummary) {
        if self.select || self.db.tests.is_empty() {
            return;
        }
        let known: HashSet<&str> = self.db.tests.keys().map(|n| home_file(n)).collect();
        let urgent: HashSet<&str> = self.to_run.iter().map(|n| home_file(n)).collect();
        discovery.modules.sort_by_key(|m| {
            let f = m.rel_path.as_str();
            // Unknown files (new tests) count as urgent too.
            !urgent.contains(f) && known.contains(f)
        });
    }

    /// Whether testmon deselected tests this run (a run with none left still passes).
    pub fn deselected_any(&self, runtime_deselected: usize) -> bool {
        self.select && (self.static_deselected > 0 || runtime_deselected > 0)
    }

    /// Record what the tests that ran depend on, prune tests that are gone, and save.
    /// `complete_files`: files that ran in full (the run was not cut short or narrowed), so a
    /// known test of theirs that was due to run but produced no result no longer exists.
    pub fn finish(
        mut self,
        results: &[TestResultRecord],
        complete_files: &HashSet<&str>,
    ) -> Result<()> {
        let Some(shard_dir) = self.shard_dir.take() else {
            return Ok(());
        };
        let traced = read_shards(&shard_dir);
        let _ = fs::remove_dir_all(&shard_dir);

        // Outcome and duration per test.
        let mut outcomes: BTreeMap<&str, (bool, f64)> = BTreeMap::new();
        for r in results {
            if r.phase == "collect" {
                continue;
            }
            let e = outcomes.entry(r.nodeid.as_str()).or_insert((false, 0.0));
            e.0 |= r.outcome.is_failure();
            if !r.is_subtest {
                e.1 += (r.duration_ms + r.setup_duration_ms + r.teardown_duration_ms) / 1000.0;
            }
        }

        let rootdir = self.rootdir.clone();
        // Workers report real paths; compare them with the real rootdir.
        let real_root = canonicalize_lossy(&rootdir);
        let mut rel_paths: HashMap<&str, Option<String>> = HashMap::new();
        let mut blocks_cache: HashMap<String, Option<FileBlocks>> = HashMap::new();
        for (&nodeid, &(failed, duration)) in &outcomes {
            // No trace (its worker died before writing it): unknown, so it runs next time.
            let Some(files) = traced.get(nodeid) else {
                self.db.tests.remove(nodeid);
                continue;
            };
            let home = home_file(nodeid).to_string();
            let mut lines: BTreeMap<String, Vec<usize>> = BTreeMap::new();
            lines.entry(home.clone()).or_default();
            for (abs, code_lines) in files {
                let rel = rel_paths.entry(abs.as_str()).or_insert_with(|| {
                    let real = canonicalize_lossy(Path::new(abs));
                    real.starts_with(&real_root)
                        .then(|| make_rel_path(&real_root, &real))
                });
                if let Some(rel) = rel {
                    lines.entry(rel.clone()).or_default().extend(code_lines);
                }
            }
            let mut deps = Vec::with_capacity(lines.len());
            for (rel, code_lines) in lines {
                let Some(hash) = self.hashes.current(&rootdir, &rel) else {
                    continue;
                };
                let blocks = blocks_cache
                    .entry(rel.clone())
                    .or_insert_with(|| read_blocks(&rootdir.join(&rel)));
                let Some(blocks) = blocks else { continue };
                deps.push(Dep {
                    file: rel,
                    hash,
                    blocks: blocks.fingerprint(&code_lines),
                });
            }
            self.db.tests.insert(
                nodeid.to_string(),
                TestRecord {
                    deps,
                    failed,
                    duration,
                },
            );
        }

        for nodeid in &self.to_run {
            if complete_files.contains(home_file(nodeid)) && !outcomes.contains_key(nodeid.as_str())
            {
                self.db.tests.remove(nodeid);
            }
        }
        self.hashes.store(&mut self.db);
        self.db.save(&self.db_path)
    }
}

impl Drop for TestmonSession {
    fn drop(&mut self) {
        if let Some(dir) = self.shard_dir.take() {
            let _ = fs::remove_dir_all(dir);
        }
    }
}

/// The test file of a node id.
fn home_file(nodeid: &str) -> &str {
    nodeid.split("::").next().unwrap_or(nodeid)
}

fn read_blocks(path: &Path) -> Option<FileBlocks> {
    let source = fs::read_to_string(path).ok()?;
    FileBlocks::parse(&source)
}

/// `{nodeid: {abs path: code object first lines}}` from the workers' JSON-lines shards.
fn read_shards(dir: &Path) -> HashMap<String, HashMap<String, Vec<usize>>> {
    #[derive(serde::Deserialize)]
    struct Line {
        t: String,
        f: HashMap<String, Vec<usize>>,
    }
    let mut out: HashMap<String, HashMap<String, Vec<usize>>> = HashMap::new();
    let Ok(entries) = fs::read_dir(dir) else {
        return out;
    };
    for ent in entries.flatten() {
        let Ok(text) = fs::read_to_string(ent.path()) else {
            continue;
        };
        for line in text.lines() {
            let Ok(rec) = serde_json::from_str::<Line>(line) else {
                continue;
            };
            let files = out.entry(rec.t).or_default();
            for (file, lines) in rec.f {
                files.entry(file).or_default().extend(lines);
            }
        }
    }
    out
}

/// Hash of the installed distributions (`name-version` of each `*.dist-info` / `*.egg-info`)
/// and the interpreter: when it changes, every test reruns.
fn packages_fingerprint(
    python: &Path,
    site_packages: &[PathBuf],
    ignored: &HashSet<String>,
) -> String {
    let mut names = BTreeSet::new();
    for dir in site_packages {
        let Ok(entries) = fs::read_dir(dir) else {
            continue;
        };
        for ent in entries.flatten() {
            let name = ent.file_name().to_string_lossy().to_string();
            let Some(base) = name
                .strip_suffix(".dist-info")
                .or_else(|| name.strip_suffix(".egg-info"))
            else {
                continue;
            };
            let dist = base.split('-').next().unwrap_or(base);
            let norm = crate::fallback::normalize_plugin_name(dist);
            if norm == "pytest-testmon" || ignored.contains(&norm) {
                continue;
            }
            names.insert(base.to_string());
        }
    }
    let mut text = python.to_string_lossy().to_string();
    for n in names {
        text.push('\n');
        text.push_str(&n);
    }
    crate::cache::hash_bytes(text.as_bytes())[..16].to_string()
}

/// pytest-testmon's `environment_expression` ini value, evaluated by Python with `os`, `sys`,
/// `hashlib` and `md5` in scope. An error gives its repr, as in pytest-testmon.
fn eval_environment(python: &Path, rootdir: &Path, expr: &str) -> String {
    const SCRIPT: &str = "import hashlib, os, sys\n\
def md5(s):\n    return hashlib.md5(s.encode()).hexdigest()\n\
try:\n    r = str(eval(sys.argv[1], {'os': os, 'sys': sys, 'hashlib': hashlib, 'md5': md5}))\n\
except Exception as e:\n    r = repr(e)\n\
sys.stdout.write(r)\n";
    std::process::Command::new(python)
        .args(["-c", SCRIPT, expr])
        .current_dir(rootdir)
        .output()
        .ok()
        .map(|o| String::from_utf8_lossy(&o.stdout).to_string())
        .unwrap_or_default()
}

fn ini_string(config: &KytoConfig, key: &str) -> Option<String> {
    match config.ini_values.get(key)? {
        serde_json::Value::String(s) if !s.trim().is_empty() => Some(s.trim().to_string()),
        _ => None,
    }
}

/// An ini value of type `args`: a TOML list, or whitespace-separated words.
fn ini_list(config: &KytoConfig, key: &str) -> Vec<String> {
    match config.ini_values.get(key) {
        Some(serde_json::Value::Array(items)) => items
            .iter()
            .filter_map(|v| v.as_str().map(str::to_string))
            .collect(),
        Some(serde_json::Value::String(s)) => s.split_whitespace().map(str::to_string).collect(),
        _ => Vec::new(),
    }
}
