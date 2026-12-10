//! File system walking: test files, conftest.py lookup, and rootdir-relative paths.

use anyhow::{Context, Result};
use globset::{GlobBuilder, GlobSet, GlobSetBuilder};
use ignore::WalkBuilder;
use std::fs;
use std::path::{Path, PathBuf};

use crate::config::{absolutize, canonicalize_lossy};
use crate::protocol::ModuleKind;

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

/// Doctest file discovery configuration (`--doctest-modules`, `--doctest-glob`, `-p no:doctest`).
#[derive(Debug, Clone)]
pub(super) struct DoctestWalkRules {
    pub enabled: bool,
    pub modules: bool,
    rootdir: PathBuf,
    basename_globs: Option<GlobSet>,
    path_globs: Option<GlobSet>,
}

impl DoctestWalkRules {
    pub fn new(rootdir: &Path, enabled: bool, modules: bool, globs: &[String]) -> Result<Self> {
        if !enabled {
            return Ok(Self {
                enabled: false,
                modules: false,
                rootdir: rootdir.to_path_buf(),
                basename_globs: None,
                path_globs: None,
            });
        }
        let effective: Vec<&str> = if globs.is_empty() {
            vec!["test*.txt"]
        } else {
            globs.iter().map(String::as_str).collect()
        };
        let mut base_b = GlobSetBuilder::new();
        let mut has_base = false;
        let mut path_b = GlobSetBuilder::new();
        let mut has_path = false;
        for raw in effective {
            let pat = raw.replace('\\', "/");
            if pat.contains('/') {
                let trimmed = pat.strip_prefix("./").unwrap_or(&pat);
                let g1 = GlobBuilder::new(trimmed)
                    .literal_separator(false)
                    .backslash_escape(false)
                    .case_insensitive(cfg!(windows))
                    .build()
                    .with_context(|| format!("invalid --doctest-glob pattern: {raw}"))?;
                path_b.add(g1);
                if !trimmed.starts_with('*') && !trimmed.starts_with('/') {
                    let g2 = GlobBuilder::new(&format!("*/{trimmed}"))
                        .literal_separator(false)
                        .backslash_escape(false)
                        .case_insensitive(cfg!(windows))
                        .build()
                        .with_context(|| format!("invalid --doctest-glob pattern: {raw}"))?;
                    path_b.add(g2);
                }
                has_path = true;
            } else {
                let g = GlobBuilder::new(&pat)
                    .literal_separator(false)
                    .backslash_escape(false)
                    .case_insensitive(cfg!(windows))
                    .build()
                    .with_context(|| format!("invalid --doctest-glob pattern: {raw}"))?;
                base_b.add(g);
                has_base = true;
            }
        }
        Ok(Self {
            enabled: true,
            modules,
            rootdir: canonicalize_lossy(rootdir),
            basename_globs: if has_base {
                Some(base_b.build()?)
            } else {
                None
            },
            path_globs: if has_path {
                Some(path_b.build()?)
            } else {
                None
            },
        })
    }

    pub fn matches_textfile(&self, abs_path: &Path) -> bool {
        if !self.enabled {
            return false;
        }
        if let Some(ref bg) = self.basename_globs {
            if let Some(name) = abs_path.file_name().and_then(|n| n.to_str()) {
                if bg.is_match(name) {
                    return true;
                }
            }
        }
        if let Some(ref pg) = self.path_globs {
            let rel = make_rel_path(&self.rootdir, abs_path);
            if pg.is_match(&rel) || pg.is_match(abs_path.to_string_lossy().replace('\\', "/")) {
                return true;
            }
        }
        false
    }

    pub fn matches_explicit_textfile(&self, abs_path: &Path) -> bool {
        if !self.enabled {
            return false;
        }
        let ext = abs_path
            .extension()
            .and_then(|e| e.to_str())
            .map(|e| e.to_ascii_lowercase());
        if matches!(ext.as_deref(), Some("txt" | "rst")) {
            return true;
        }
        self.matches_textfile(abs_path)
    }
}

/// Match pytest's `_is_setup_py` and `_is_main_py` exclusions for `--doctest-modules`.
pub(super) fn is_excluded_doctest_py(path: &Path) -> bool {
    let Some(name) = path.file_name().and_then(|n| n.to_str()) else {
        return false;
    };
    if name == "__main__.py" {
        return true;
    }
    if name == "setup.py" {
        if let Ok(bytes) = fs::read(path) {
            return bytes
                .windows(b"setuptools".len())
                .any(|w| w == b"setuptools")
                || bytes.windows(b"distutils".len()).any(|w| w == b"distutils");
        }
    }
    false
}

pub(super) fn walk_test_files_and_conftests(
    dir: &Path,
    file_globs: &GlobSet,
    norecurse_globs: &GlobSet,
    ignore_rules: &IgnoreRules,
    doctest_rules: &DoctestWalkRules,
) -> Result<(Vec<(PathBuf, ModuleKind)>, Vec<PathBuf>)> {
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
        let is_py = name.ends_with(".py");
        if name == "conftest.py" {
            let canon = canonicalize_lossy(entry.path());
            if doctest_rules.modules {
                found.push((canon.clone(), ModuleKind::DoctestModule));
            }
            conftests.push(canon);
        } else if file_globs.is_match(name.as_ref()) {
            let canon = canonicalize_lossy(entry.path());
            let kind = if is_py && doctest_rules.modules && !is_excluded_doctest_py(&canon) {
                ModuleKind::PythonTestAndDoctest
            } else {
                ModuleKind::PythonTest
            };
            found.push((canon, kind));
        } else if is_py && doctest_rules.modules {
            let canon = canonicalize_lossy(entry.path());
            if !is_excluded_doctest_py(&canon) {
                found.push((canon, ModuleKind::DoctestModule));
            }
        } else if !is_py && doctest_rules.enabled {
            let canon = canonicalize_lossy(entry.path());
            if doctest_rules.matches_textfile(&canon) {
                found.push((canon, ModuleKind::DoctestTextfile));
            }
        }
    }

    found.sort_by(|a, b| a.0.cmp(&b.0));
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
