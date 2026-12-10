use anyhow::Result;
use serde::{Deserialize, Serialize};
use std::collections::HashMap;
use std::fs;
use std::path::{Path, PathBuf};
use std::time::UNIX_EPOCH;

use crate::discover::FileDiscovery;

pub const CACHE_DIR_NAME: &str = ".kyto_cache";
const DISCOVERY_SCHEMA_VERSION: u32 = 10;
const REWRITE_SCHEMA_VERSION: u32 = 2;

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
}

pub fn file_stat_key(path: &Path) -> Option<(u64, u32, u64)> {
    let meta = fs::metadata(path).ok()?;
    let modified = meta.modified().ok()?.duration_since(UNIX_EPOCH).ok()?;
    Some((modified.as_secs(), modified.subsec_nanos(), meta.len()))
}

pub fn hash_bytes(bytes: &[u8]) -> String {
    blake3::hash(bytes).to_hex().to_string()
}
