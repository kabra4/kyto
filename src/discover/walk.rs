//! File system walking: test files, conftest.py lookup, and rootdir-relative paths.

use anyhow::Result;
use globset::{GlobBuilder, GlobSet, GlobSetBuilder};
use ignore::WalkBuilder;
use std::path::{Path, PathBuf};

use crate::config::{absolutize, canonicalize_lossy};

/// `--ignore` / `--ignore-glob`: paths skipped while walking target directories. Like pytest,
/// paths given explicitly as targets are never ignored.
#[derive(Debug, Clone, Default)]
pub struct IgnoreRules {
    paths: Vec<PathBuf>,
    globs: Option<GlobSet>,
}

impl IgnoreRules {
    /// Paths and globs are relative to `cwd`, as in pytest. Globs use `fnmatch` rules: `*`
    /// also matches `/`, and the pattern must match the whole absolute path.
    pub fn new(cwd: &Path, paths: &[PathBuf], globs: &[String]) -> Result<Self> {
        let cwd = canonicalize_lossy(cwd);
        let paths = paths
            .iter()
            .map(|p| canonicalize_lossy(&absolutize(&cwd, p)))
            .collect();
        let globs = if globs.is_empty() {
            None
        } else {
            let mut b = GlobSetBuilder::new();
            for g in globs {
                let g = g.strip_prefix("./").unwrap_or(g);
                let abs = absolutize(&cwd, Path::new(g));
                let glob = GlobBuilder::new(&abs.to_string_lossy())
                    .literal_separator(false)
                    .backslash_escape(false)
                    .case_insensitive(cfg!(windows))
                    .build()?;
                b.add(glob);
            }
            Some(b.build()?)
        };
        Ok(Self { paths, globs })
    }

    pub fn is_empty(&self) -> bool {
        self.paths.is_empty() && self.globs.is_none()
    }

    pub fn is_ignored(&self, path: &Path) -> bool {
        self.paths.iter().any(|p| p == path)
            || self.globs.as_ref().is_some_and(|g| g.is_match(path))
    }
}

pub(super) fn walk_test_files_and_conftests(
    dir: &Path,
    file_globs: &GlobSet,
    norecurse_globs: &GlobSet,
    ignore_rules: &IgnoreRules,
) -> Result<(Vec<PathBuf>, Vec<PathBuf>)> {
    let mut found = Vec::new();
    let mut conftests = Vec::new();
    let norecurse = norecurse_globs.clone();
    let walk_rules = ignore_rules.clone();

    let walker = WalkBuilder::new(dir)
        .standard_filters(false)
        .hidden(false)
        .filter_entry(move |entry| {
            if entry.depth() == 0 {
                return true;
            }
            if walk_rules.is_ignored(entry.path()) {
                return false;
            }
            let name = entry.file_name().to_string_lossy();
            if entry.file_type().map(|ft| ft.is_dir()).unwrap_or(false) {
                if norecurse.is_match(name.as_ref()) {
                    return false;
                }
            }
            true
        })
        .build();

    for entry in walker {
        let Ok(entry) = entry else { continue };
        if !entry.file_type().map(|ft| ft.is_file()).unwrap_or(false) {
            continue;
        }
        let name = entry.file_name().to_string_lossy();
        if name == "conftest.py" {
            conftests.push(canonicalize_lossy(entry.path()));
        } else if file_globs.is_match(name.as_ref()) {
            found.push(canonicalize_lossy(entry.path()));
        }
    }

    found.sort();
    conftests.sort();
    Ok((found, conftests))
}

pub fn find_ancestor_conftests(rootdir: &Path, file_path: &Path) -> Vec<PathBuf> {
    let mut dirs = Vec::new();
    let mut cur = file_path.parent();
    while let Some(d) = cur {
        dirs.push(d.to_path_buf());
        if d == rootdir {
            break;
        }
        cur = d.parent();
    }
    dirs.reverse();

    let mut conftests = Vec::new();
    for d in dirs {
        let cf = d.join("conftest.py");
        if cf.is_file() {
            conftests.push(canonicalize_lossy(&cf));
        }
    }
    conftests
}

pub fn make_rel_path(rootdir: &Path, abs: &Path) -> String {
    let rel = abs.strip_prefix(rootdir).unwrap_or(abs);
    rel.to_string_lossy().replace('\\', "/")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn ignore_rules_match_paths_and_fnmatch_globs() {
        let tmp = tempfile::tempdir().unwrap();
        let root = canonicalize_lossy(tmp.path());
        fs_setup(&root);
        let rules = IgnoreRules::new(
            &root,
            &[PathBuf::from("tests/a/")],
            &["*_slow.py".to_string(), "./tests/b/*".to_string()],
        )
        .unwrap();
        assert!(rules.is_ignored(&root.join("tests/a")));
        assert!(!rules.is_ignored(&root.join("tests/a/test_x.py")));
        // `*` crosses directories, as in fnmatch.
        assert!(rules.is_ignored(&root.join("tests/deep/er/test_z_slow.py")));
        assert!(rules.is_ignored(&root.join("tests/b/test_y.py")));
        assert!(!rules.is_ignored(&root.join("tests/c/test_y.py")));
        assert!(IgnoreRules::default().is_empty());
    }

    fn fs_setup(root: &Path) {
        std::fs::create_dir_all(root.join("tests/a")).unwrap();
    }
}
