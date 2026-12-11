//! testmon data on disk (`.kyto_cache/testmon*.json`) and file content hashes.

use anyhow::Result;
use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, HashMap};
use std::fs;
use std::path::Path;

use crate::cache::file_stat_key;

const SCHEMA_VERSION: u32 = 1;

#[derive(Debug, Default, Serialize, Deserialize)]
pub(super) struct TestmonDb {
    #[serde(rename = "v")]
    pub version: u32,
    #[serde(rename = "env", default)]
    pub environment: String,
    /// Fingerprint of the installed packages and interpreter.
    #[serde(rename = "pkg", default)]
    pub packages: String,
    /// Last seen stat and hash per file, so unchanged files are not read again.
    #[serde(rename = "files", default)]
    pub files: BTreeMap<String, FileState>,
    #[serde(rename = "tests", default)]
    pub tests: BTreeMap<String, TestRecord>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub(super) struct FileState {
    #[serde(rename = "m")]
    pub mtime_ns: u64,
    #[serde(rename = "s")]
    pub size: u64,
    #[serde(rename = "h")]
    pub hash: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub(super) struct TestRecord {
    #[serde(rename = "d")]
    pub deps: Vec<Dep>,
    #[serde(rename = "f", default)]
    pub failed: bool,
    #[serde(rename = "t", default)]
    pub duration: f64,
}

/// A file a test ran code in: the content hash its blocks were last checked against, and the
/// checksums of those blocks.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(
    from = "(String, String, Vec<u32>)",
    into = "(String, String, Vec<u32>)"
)]
pub(super) struct Dep {
    pub file: String,
    pub hash: String,
    pub blocks: Vec<u32>,
}

impl From<(String, String, Vec<u32>)> for Dep {
    fn from((file, hash, blocks): (String, String, Vec<u32>)) -> Self {
        Self { file, hash, blocks }
    }
}

impl From<Dep> for (String, String, Vec<u32>) {
    fn from(d: Dep) -> Self {
        (d.file, d.hash, d.blocks)
    }
}

impl TestmonDb {
    /// The saved data, or `None` when there is none (or it is from another schema).
    pub fn load(path: &Path) -> Option<Self> {
        let bytes = fs::read(path).ok()?;
        let db: Self = serde_json::from_slice(&bytes).ok()?;
        (db.version == SCHEMA_VERSION).then_some(db)
    }

    pub fn save(&mut self, path: &Path) -> Result<()> {
        self.version = SCHEMA_VERSION;
        if let Some(dir) = path.parent() {
            fs::create_dir_all(dir)?;
        }
        let tmp = path.with_extension(format!("json.{}.tmp", std::process::id()));
        fs::write(&tmp, serde_json::to_vec(self)?)?;
        if let Err(err) = fs::rename(&tmp, path) {
            let _ = fs::remove_file(&tmp);
            return Err(err.into());
        }
        Ok(())
    }
}

/// `testmon.json`, or `testmon-<env>.json` for a named environment.
pub(super) fn db_file_name(environment: &str) -> String {
    if environment.is_empty() {
        return "testmon.json".to_string();
    }
    let safe: String = environment
        .chars()
        .map(|c| {
            if c.is_ascii_alphanumeric() || c == '-' || c == '_' || c == '.' {
                c
            } else {
                '_'
            }
        })
        .take(64)
        .collect();
    let tag = &crate::cache::hash_bytes(environment.as_bytes())[..8];
    format!("testmon-{safe}-{tag}.json")
}

/// Current content hashes of files, by rootdir-relative path. A file whose stat matches the
/// saved one is not read.
#[derive(Default)]
pub(super) struct FileHashes {
    saved: HashMap<String, FileState>,
    current: HashMap<String, Option<FileState>>,
}

impl FileHashes {
    pub fn load(&mut self, db: &TestmonDb) {
        self.saved = db.files.clone().into_iter().collect();
    }

    /// Content hash of `rel` now; `None` when it is gone.
    pub fn current(&mut self, rootdir: &Path, rel: &str) -> Option<String> {
        if let Some(state) = self.current.get(rel) {
            return state.as_ref().map(|s| s.hash.clone());
        }
        let path = rootdir.join(rel);
        let state = file_stat_key(&path).and_then(|(secs, nanos, size)| {
            let mtime_ns = secs.saturating_mul(1_000_000_000) + u64::from(nanos);
            if let Some(saved) = self.saved.get(rel)
                && saved.mtime_ns == mtime_ns
                && saved.size == size
            {
                return Some(saved.clone());
            }
            let bytes = fs::read(&path).ok()?;
            Some(FileState {
                mtime_ns,
                size,
                hash: crate::cache::hash_bytes(&bytes)[..16].to_string(),
            })
        });
        let hash = state.as_ref().map(|s| s.hash.clone());
        self.current.insert(rel.to_string(), state);
        hash
    }

    /// Keep the stat of every file a known test depends on.
    pub fn store(&mut self, db: &mut TestmonDb) {
        let mut files = BTreeMap::new();
        for rec in db.tests.values() {
            for dep in &rec.deps {
                if files.contains_key(&dep.file) {
                    continue;
                }
                let state = match self.current.get(&dep.file) {
                    Some(s) => s.clone(),
                    None => self.saved.get(&dep.file).cloned(),
                };
                if let Some(s) = state {
                    files.insert(dep.file.clone(), s);
                }
            }
        }
        db.files = files;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn db_round_trips_and_rejects_other_schemas() {
        let tmp = tempfile::tempdir().unwrap();
        let path = tmp.path().join(".kyto_cache").join(db_file_name(""));
        let mut db = TestmonDb {
            packages: "pkgs".into(),
            ..Default::default()
        };
        db.tests.insert(
            "t.py::test_a".into(),
            TestRecord {
                deps: vec![Dep {
                    file: "t.py".into(),
                    hash: "abc".into(),
                    blocks: vec![1, 2],
                }],
                failed: true,
                duration: 0.5,
            },
        );
        db.save(&path).unwrap();
        let loaded = TestmonDb::load(&path).unwrap();
        assert_eq!(loaded.packages, "pkgs");
        let rec = &loaded.tests["t.py::test_a"];
        assert!(rec.failed);
        assert_eq!(rec.deps[0].blocks, vec![1, 2]);

        fs::write(&path, br#"{"v": 999}"#).unwrap();
        assert!(TestmonDb::load(&path).is_none());
    }

    #[test]
    fn env_names_get_their_own_file() {
        assert_eq!(db_file_name(""), "testmon.json");
        let a = db_file_name("py3.12/linux");
        assert!(
            a.starts_with("testmon-py3.12_linux-") && a.ends_with(".json"),
            "{a}"
        );
        assert_ne!(a, db_file_name("py3.12_linux"));
    }

    #[test]
    fn file_hashes_reuse_saved_stat_and_see_changes() {
        let tmp = tempfile::tempdir().unwrap();
        fs::write(tmp.path().join("a.py"), "x = 1\n").unwrap();
        let mut hashes = FileHashes::default();
        let h1 = hashes.current(tmp.path(), "a.py").unwrap();
        assert!(hashes.current(tmp.path(), "missing.py").is_none());

        let mut db = TestmonDb::default();
        db.tests.insert(
            "a.py::t".into(),
            TestRecord {
                deps: vec![Dep {
                    file: "a.py".into(),
                    hash: h1.clone(),
                    blocks: vec![],
                }],
                failed: false,
                duration: 0.0,
            },
        );
        hashes.store(&mut db);
        assert_eq!(db.files["a.py"].hash, h1);

        // A saved stat that matches is trusted without reading the file.
        let mut fake = db.files["a.py"].clone();
        fake.hash = "from-stat".into();
        db.files.insert("a.py".into(), fake);
        let mut again = FileHashes::default();
        again.load(&db);
        assert_eq!(again.current(tmp.path(), "a.py").unwrap(), "from-stat");

        // New content (and size) is read and hashed.
        fs::write(tmp.path().join("a.py"), "x = 22\n").unwrap();
        let mut changed = FileHashes::default();
        changed.load(&db);
        let h2 = changed.current(tmp.path(), "a.py").unwrap();
        assert_ne!(h2, h1);
        assert_ne!(h2, "from-stat");
    }
}
