use anyhow::Result;
use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, HashMap, HashSet};
use std::fs;
use std::path::{Path, PathBuf};
use std::time::UNIX_EPOCH;

use crate::discover::FileDiscovery;
use crate::protocol::TestResultRecord;

pub const CACHE_DIR_NAME: &str = ".kyto_cache";
const DISCOVERY_SCHEMA_VERSION: u32 = 10;
const REWRITE_SCHEMA_VERSION: u32 = 2;
const TIMINGS_SCHEMA_VERSION: u32 = 1;
/// Exponential moving average weight for newly observed durations (`0.7 * new + 0.3 * prev`).
const TIMING_EMA_ALPHA: f64 = 0.7;

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct CachedFileEntry {
    pub mtime_secs: u64,
    pub mtime_nanos: u32,
    pub size: u64,
    pub content_hash: String,
    pub discovery: FileDiscovery,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
struct DiscoveryCacheFile {
    version: u32,
    config_fingerprint: String,
    entries: HashMap<String, CachedFileEntry>,
}

/// `--sw` state: the test to resume from and the test count of the run that saved it.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct StepwiseState {
    pub last_failed: Option<String>,
    pub last_test_count: Option<usize>,
}

/// Persisted per-test and per-file durations in `.kyto_cache/timings.json` for duration-guided
/// LPT (Longest Processing Time first) scheduling.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct TimingsCache {
    pub version: u32,
    /// Smoothed total duration (setup + call + teardown) in milliseconds per test nodeid.
    #[serde(default)]
    pub tests: BTreeMap<String, f64>,
    /// Smoothed total duration in milliseconds per test file (`rel_path`).
    #[serde(default)]
    pub files: BTreeMap<String, f64>,
}

impl Default for TimingsCache {
    fn default() -> Self {
        Self {
            version: TIMINGS_SCHEMA_VERSION,
            tests: BTreeMap::new(),
            files: BTreeMap::new(),
        }
    }
}

impl TimingsCache {
    pub fn is_empty(&self) -> bool {
        self.tests.is_empty() && self.files.is_empty()
    }

    /// Estimate the duration of a single test nodeid in milliseconds.
    /// Falls back to the mean of recorded parametrized siblings (`nodeid_prefix[...]`) when exact
    /// nodeid history is missing.
    pub fn estimate_test_ms(&self, nodeid: &str) -> Option<f64> {
        if let Some(&ms) = self.tests.get(nodeid) {
            return Some(ms);
        }
        let bracket = nodeid.find('[')?;
        let prefix = &nodeid[..=bracket];
        let mut sum = 0.0;
        let mut count = 0usize;
        for (k, &v) in self.tests.range(prefix.to_string()..) {
            if !k.starts_with(prefix) {
                break;
            }
            sum += v;
            count += 1;
        }
        (count > 0).then(|| sum / count as f64)
    }

    /// Estimate the total duration of a test file (`rel_path`) in milliseconds.
    pub fn estimate_file_ms(&self, rel_path: &str) -> Option<f64> {
        if let Some(&ms) = self.files.get(rel_path) {
            return Some(ms);
        }
        self.sum_tests_for_file(rel_path)
    }

    fn sum_tests_for_file(&self, rel_path: &str) -> Option<f64> {
        let mut sum = 0.0;
        let mut count = 0usize;
        if let Some(&v) = self.tests.get(rel_path) {
            sum += v;
            count += 1;
        }
        let prefix = format!("{rel_path}::");
        for (k, &v) in self.tests.range(prefix.clone()..) {
            if !k.starts_with(&prefix) {
                break;
            }
            sum += v;
            count += 1;
        }
        (count > 0).then_some(sum)
    }

    /// Merge newly measured test durations from a run into the cache.
    ///
    /// Files listed in `complete_files` (no `-k`/`-m`/`--lf`/`--sw`/sharding/node_selectors/early
    /// stop) update their `files[rel_path]` entry via EMA and prune stale per-test keys for tests
    /// that no longer exist in that file. Partial file runs update only the executed per-test keys
    /// and never shrink an existing full-file duration.
    pub fn record_run(
        &mut self,
        results: &[TestResultRecord],
        complete_files: &HashSet<&str>,
    ) -> bool {
        let mut collect_error_files: HashSet<&str> = HashSet::new();
        let mut per_test: HashMap<&str, (f64, usize)> = HashMap::new();

        for r in results {
            if r.is_subtest {
                continue;
            }
            if r.phase == "collect" {
                let rel = r.nodeid.split("::").next().unwrap_or(r.nodeid.as_str());
                collect_error_files.insert(rel);
                continue;
            }
            let total = r.setup_duration_ms + r.duration_ms + r.teardown_duration_ms;
            if !total.is_finite() {
                continue;
            }
            let clamped = total.max(0.0);
            let entry = per_test.entry(r.nodeid.as_str()).or_insert((0.0, 0));
            entry.0 += clamped;
            entry.1 += 1;
        }

        if per_test.is_empty() {
            return false;
        }

        let mut by_file: HashMap<&str, Vec<(&str, f64)>> = HashMap::new();
        for (nodeid, (sum, count)) in per_test {
            let rel = nodeid.split("::").next().unwrap_or(nodeid);
            by_file
                .entry(rel)
                .or_default()
                .push((nodeid, sum / count as f64));
        }

        self.version = TIMINGS_SCHEMA_VERSION;
        for (rel_path, entries) in by_file {
            let mut file_obs_ms = 0.0;
            let mut seen_in_file: HashSet<&str> = HashSet::with_capacity(entries.len());
            for &(nodeid, obs_ms) in &entries {
                file_obs_ms += obs_ms;
                seen_in_file.insert(nodeid);
                let prev = self.tests.get(nodeid).copied();
                self.tests
                    .insert(nodeid.to_string(), round_ms(ema_ms(prev, obs_ms)));
            }

            let is_complete =
                complete_files.contains(rel_path) && !collect_error_files.contains(rel_path);
            if is_complete {
                let prev_file = self.files.get(rel_path).copied();
                self.files.insert(
                    rel_path.to_string(),
                    round_ms(ema_ms(prev_file, file_obs_ms)),
                );

                // Prune renamed/deleted tests within this completely executed file.
                let prefix = format!("{rel_path}::");
                let stale: Vec<String> = self
                    .tests
                    .range(prefix.clone()..)
                    .take_while(|(k, _)| k.starts_with(&prefix))
                    .filter(|(k, _)| !seen_in_file.contains(k.as_str()))
                    .map(|(k, _)| k.clone())
                    .collect();
                for k in stale {
                    self.tests.remove(&k);
                }
                if self.tests.contains_key(rel_path) && !seen_in_file.contains(rel_path) {
                    self.tests.remove(rel_path);
                }
            } else if let Some(known_sum) = self.sum_tests_for_file(rel_path) {
                let rounded = round_ms(known_sum);
                let replace = self
                    .files
                    .get(rel_path)
                    .is_none_or(|&existing| rounded > existing);
                if replace {
                    self.files.insert(rel_path.to_string(), rounded);
                }
            }
        }
        true
    }

    fn sanitize(&mut self) {
        self.tests.retain(|_, v| v.is_finite() && *v >= 0.0);
        self.files.retain(|_, v| v.is_finite() && *v >= 0.0);
    }
}

fn ema_ms(prev: Option<f64>, observed: f64) -> f64 {
    let obs = observed.max(0.0);
    match prev {
        Some(old) if old.is_finite() && old >= 0.0 => {
            TIMING_EMA_ALPHA * obs + (1.0 - TIMING_EMA_ALPHA) * old
        }
        _ => obs,
    }
}

fn round_ms(v: f64) -> f64 {
    (v.max(0.0) * 1000.0).round() / 1000.0
}

pub struct CacheStore {
    root: PathBuf,
    enabled: bool,
    config_fingerprint: String,
    discovery_entries: HashMap<String, CachedFileEntry>,
    dirty: bool,
}

impl CacheStore {
    pub fn open(rootdir: &Path, enabled: bool, config_fingerprint: String) -> Self {
        let root = rootdir.join(CACHE_DIR_NAME);
        let mut discovery_entries = HashMap::new();

        if enabled {
            let path = root.join("discovery.json");
            if let Ok(bytes) = fs::read(&path) {
                if let Ok(parsed) = serde_json::from_slice::<DiscoveryCacheFile>(&bytes) {
                    if parsed.version == DISCOVERY_SCHEMA_VERSION
                        && parsed.config_fingerprint == config_fingerprint
                    {
                        discovery_entries = parsed.entries;
                    }
                }
            }
        }

        Self {
            root,
            enabled,
            config_fingerprint,
            discovery_entries,
            dirty: false,
        }
    }

    pub fn lookup_by_stat(
        &self,
        rel_path: &str,
        mtime_secs: u64,
        mtime_nanos: u32,
        size: u64,
    ) -> Option<&CachedFileEntry> {
        if !self.enabled {
            return None;
        }
        let entry = self.discovery_entries.get(rel_path)?;
        if entry.mtime_secs == mtime_secs && entry.mtime_nanos == mtime_nanos && entry.size == size
        {
            Some(entry)
        } else {
            None
        }
    }

    pub fn lookup_by_hash(&self, rel_path: &str, hash: &str) -> Option<&CachedFileEntry> {
        if !self.enabled {
            return None;
        }
        let entry = self.discovery_entries.get(rel_path)?;
        if entry.content_hash == hash {
            Some(entry)
        } else {
            None
        }
    }

    pub fn insert(&mut self, rel_path: String, entry: CachedFileEntry) {
        if !self.enabled {
            return;
        }
        self.discovery_entries.insert(rel_path, entry);
        self.dirty = true;
    }

    pub fn save_discovery(&mut self) -> Result<()> {
        if !self.enabled || !self.dirty {
            return Ok(());
        }
        fs::create_dir_all(&self.root)?;
        let cache_file = DiscoveryCacheFile {
            version: DISCOVERY_SCHEMA_VERSION,
            config_fingerprint: self.config_fingerprint.clone(),
            entries: self.discovery_entries.clone(),
        };
        let json = serde_json::to_vec(&cache_file)?;
        let tmp = self.root.join("discovery.json.tmp");
        let dst = self.root.join("discovery.json");
        fs::write(&tmp, json)?;
        fs::rename(&tmp, &dst)?;
        self.dirty = false;
        Ok(())
    }

    pub fn load_lastfailed(&self) -> Vec<String> {
        let path = self.root.join("lastfailed.json");
        let Ok(bytes) = fs::read(&path) else {
            return Vec::new();
        };
        serde_json::from_slice(&bytes).unwrap_or_default()
    }

    pub fn save_lastfailed(&self, failed_nodeids: &[String]) -> Result<()> {
        fs::create_dir_all(&self.root)?;
        let path = self.root.join("lastfailed.json");
        let json = serde_json::to_vec_pretty(failed_nodeids)?;
        fs::write(path, json)?;
        Ok(())
    }

    pub fn load_stepwise(&self) -> StepwiseState {
        fs::read(self.root.join("stepwise.json"))
            .ok()
            .and_then(|b| serde_json::from_slice(&b).ok())
            .unwrap_or_default()
    }

    pub fn save_stepwise(&self, state: &StepwiseState) -> Result<()> {
        fs::create_dir_all(&self.root)?;
        fs::write(
            self.root.join("stepwise.json"),
            serde_json::to_vec_pretty(state)?,
        )?;
        Ok(())
    }

    pub fn get_rewritten(&self, content_hash: &str) -> Option<String> {
        if !self.enabled {
            return None;
        }
        let path = self
            .root
            .join("rewritten")
            .join(format!("v{REWRITE_SCHEMA_VERSION}_{content_hash}.py"));
        fs::read_to_string(path).ok()
    }

    pub fn put_rewritten(&self, content_hash: &str, rewritten: &str) {
        if !self.enabled {
            return;
        }
        let dir = self.root.join("rewritten");
        if fs::create_dir_all(&dir).is_ok() {
            let path = dir.join(format!("v{REWRITE_SCHEMA_VERSION}_{content_hash}.py"));
            let _ = fs::write(path, rewritten);
        }
    }

    pub fn cache_dir(&self) -> &Path {
        &self.root
    }

    pub fn load_randomly_seed(&self) -> Option<u64> {
        let path = self.root.join("randomly_seed.txt");
        let text = fs::read_to_string(path).ok()?;
        text.trim().parse::<u64>().ok()
    }

    pub fn save_randomly_seed(&self, seed: u64) -> Result<()> {
        if !self.enabled {
            return Ok(());
        }
        fs::create_dir_all(&self.root)?;
        let path = self.root.join("randomly_seed.txt");
        fs::write(path, seed.to_string())?;
        Ok(())
    }

    pub fn load_timings(&self) -> TimingsCache {
        if !self.enabled {
            return TimingsCache::default();
        }
        let path = self.root.join("timings.json");
        let Ok(bytes) = fs::read(&path) else {
            return TimingsCache::default();
        };
        let Ok(mut parsed) = serde_json::from_slice::<TimingsCache>(&bytes) else {
            return TimingsCache::default();
        };
        if parsed.version != TIMINGS_SCHEMA_VERSION {
            return TimingsCache::default();
        }
        parsed.sanitize();
        parsed
    }

    pub fn save_timings(&self, timings: &TimingsCache) -> Result<()> {
        if !self.enabled {
            return Ok(());
        }
        fs::create_dir_all(&self.root)?;
        let json = serde_json::to_vec(timings)?;
        let tmp = self
            .root
            .join(format!("timings.json.{}.tmp", std::process::id()));
        let dst = self.root.join("timings.json");
        fs::write(&tmp, json)?;
        if let Err(err) = fs::rename(&tmp, &dst) {
            let _ = fs::remove_file(&tmp);
            return Err(err.into());
        }
        Ok(())
    }
}

pub fn file_stat_key(path: &Path) -> Option<(u64, u32, u64)> {
    let meta = fs::metadata(path).ok()?;
    let modified = meta.modified().ok()?.duration_since(UNIX_EPOCH).ok()?;
    Some((modified.as_secs(), modified.subsec_nanos(), meta.len()))
}

pub fn hash_bytes(bytes: &[u8]) -> String {
    blake3::hash(bytes).to_hex().to_string()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn make_rec(nodeid: &str, setup_ms: f64, call_ms: f64, teardown_ms: f64) -> TestResultRecord {
        serde_json::from_value(serde_json::json!({
            "nodeid": nodeid,
            "outcome": "passed",
            "duration_ms": call_ms,
            "setup_duration_ms": setup_ms,
            "teardown_duration_ms": teardown_ms,
        }))
        .unwrap()
    }

    #[test]
    fn timings_cache_persists_ema_prunes_stale_and_respects_no_cache() {
        let tmp = tempfile::tempdir().unwrap();
        let store = CacheStore::open(tmp.path(), true, String::new());
        assert!(store.load_timings().is_empty());

        let mut timings = store.load_timings();
        let complete: HashSet<&str> = ["a.py", "b.py"].into_iter().collect();
        let run1 = vec![
            make_rec("a.py::test_slow", 10.0, 190.0, 0.0),
            make_rec("a.py::test_old", 0.0, 20.0, 0.0),
            make_rec("b.py::test_p[1]", 0.0, 40.0, 0.0),
            make_rec("b.py::test_p[2]", 0.0, 60.0, 0.0),
        ];
        assert!(timings.record_run(&run1, &complete));
        assert_eq!(timings.tests["a.py::test_slow"], 200.0);
        assert_eq!(timings.tests["a.py::test_old"], 20.0);
        assert_eq!(timings.files["a.py"], 220.0);
        assert_eq!(timings.files["b.py"], 100.0);
        // Parametrized sibling fallback averages recorded siblings.
        assert_eq!(timings.estimate_test_ms("b.py::test_p[3]"), Some(50.0));
        store.save_timings(&timings).unwrap();

        let mut loaded = store.load_timings();
        assert_eq!(loaded, timings);

        // Run 2: `a.py` runs completely with `test_old` removed and `test_slow` faster (100ms).
        // `b.py` runs partially (not in `complete_files`), so its file total does not shrink.
        let complete2: HashSet<&str> = ["a.py"].into_iter().collect();
        let run2 = vec![
            make_rec("a.py::test_slow", 0.0, 100.0, 0.0),
            make_rec("b.py::test_p[1]", 0.0, 40.0, 0.0),
        ];
        assert!(loaded.record_run(&run2, &complete2));
        // EMA: 0.7 * 100 + 0.3 * 200 = 130
        assert_eq!(loaded.tests["a.py::test_slow"], 130.0);
        assert!(!loaded.tests.contains_key("a.py::test_old"));
        // File EMA: 0.7 * 100 + 0.3 * 220 = 136
        assert_eq!(loaded.files["a.py"], 136.0);
        // Partial run of `b.py` keeps full 100ms file total and sibling `test_p[2]`.
        assert_eq!(loaded.files["b.py"], 100.0);
        assert_eq!(loaded.tests["b.py::test_p[2]"], 60.0);

        // `--dist=each` duplicate nodeids average rather than double-counting.
        let mut each_timings = TimingsCache::default();
        let each_complete: HashSet<&str> = ["c.py"].into_iter().collect();
        each_timings.record_run(
            &[
                make_rec("c.py::test_1", 0.0, 100.0, 0.0),
                make_rec("c.py::test_1", 0.0, 120.0, 0.0),
            ],
            &each_complete,
        );
        assert_eq!(each_timings.tests["c.py::test_1"], 110.0);
        assert_eq!(each_timings.files["c.py"], 110.0);

        // Disabled cache (`--no-cache`) neither loads nor writes.
        let disabled = CacheStore::open(tmp.path(), false, String::new());
        assert!(disabled.load_timings().is_empty());
        disabled.save_timings(&each_timings).unwrap();
        assert_eq!(store.load_timings(), timings);
    }
}
