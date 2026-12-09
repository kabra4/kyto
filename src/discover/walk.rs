//! File system walking: test files, conftest.py lookup, and rootdir-relative paths.

use anyhow::Result;
use globset::GlobSet;
use ignore::WalkBuilder;
use std::path::{Path, PathBuf};

use crate::config::canonicalize_lossy;

pub(super) fn walk_test_files_and_conftests(
    dir: &Path,
    file_globs: &GlobSet,
    norecurse_globs: &GlobSet,
) -> Result<(Vec<PathBuf>, Vec<PathBuf>)> {
    let mut found = Vec::new();
    let mut conftests = Vec::new();
    let norecurse = norecurse_globs.clone();

    let walker = WalkBuilder::new(dir)
        .standard_filters(false)
        .hidden(false)
        .filter_entry(move |entry| {
            if entry.depth() == 0 {
                return true;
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
