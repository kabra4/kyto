//! Config file discovery (rootdir and config file lookup) and path helpers.

use std::fs;
use std::path::{Path, PathBuf};

pub(super) fn common_target_dir(cwd: &Path, target_paths: &[PathBuf]) -> Option<PathBuf> {
    let mut dirs: Vec<PathBuf> = Vec::new();
    for raw in target_paths {
        let p = absolutize(cwd, raw);
        if p.is_file() {
            if let Some(parent) = p.parent() {
                dirs.push(canonicalize_lossy(parent));
            }
        } else if p.exists() {
            dirs.push(canonicalize_lossy(&p));
        }
    }
    let first = dirs.first()?.clone();
    if dirs.len() == 1 {
        return Some(first);
    }
    let mut common = first;
    for d in &dirs[1..] {
        while !d.starts_with(&common) {
            if !common.pop() {
                return Some(cwd.to_path_buf());
            }
        }
    }
    Some(common)
}

pub(super) fn find_root_and_config(start: &Path, fallback: &Path) -> (PathBuf, Option<PathBuf>) {
    let mut cur = Some(start);
    let mut git_root: Option<PathBuf> = None;

    while let Some(dir) = cur {
        for dedicated in [
            "pytest.ini",
            ".pytest.ini",
            "pytest.toml",
            ".pytest.toml",
            "kyto.toml",
        ] {
            let p = dir.join(dedicated);
            if p.is_file() {
                return (dir.to_path_buf(), Some(p));
            }
        }

        let pyproject = dir.join("pyproject.toml");
        if pyproject.is_file() {
            if let Ok(text) = fs::read_to_string(&pyproject) {
                if pyproject_has_pytest_or_kyto_config(&text) {
                    return (dir.to_path_buf(), Some(pyproject));
                }
            }
        }

        for ini_name in ["tox.ini", "setup.cfg"] {
            let p = dir.join(ini_name);
            if p.is_file() {
                if let Ok(text) = fs::read_to_string(&p) {
                    if text.contains("[pytest]") || text.contains("[tool:pytest]") {
                        return (dir.to_path_buf(), Some(p));
                    }
                }
            }
        }

        if git_root.is_none() && (dir.join(".git").exists() || dir.join("pyproject.toml").is_file())
        {
            git_root = Some(dir.to_path_buf());
        }

        cur = dir.parent();
    }

    (git_root.unwrap_or_else(|| fallback.to_path_buf()), None)
}

pub(super) fn pyproject_has_pytest_or_kyto_config(text: &str) -> bool {
    if let Ok(doc) = toml::from_str::<toml::Value>(text) {
        let Some(tool) = doc.get("tool").and_then(|t| t.as_table()) else {
            return false;
        };
        if tool.get("kyto").and_then(|v| v.as_table()).is_some()
            || tool.get("pytest_env").and_then(|v| v.as_table()).is_some()
        {
            return true;
        }
        if let Some(pytest_tbl) = tool.get("pytest").and_then(|v| v.as_table()) {
            if pytest_tbl
                .get("ini_options")
                .and_then(|v| v.as_table())
                .is_some()
            {
                return true;
            }
            if pytest_tbl.keys().any(|k| k.as_str() != "ini_options") {
                return true;
            }
        }
        return false;
    }

    // Malformed TOML fallback: only match explicit uncommented table headers so
    // `apply_toml` can surface the TOML parse error to the user.
    text.lines().any(|line| {
        let trimmed = line.trim();
        matches!(
            trimmed,
            "[tool.pytest]" | "[tool.pytest.ini_options]" | "[tool.kyto]" | "[tool.pytest_env]"
        )
    })
}

pub fn absolutize(base: &Path, p: &Path) -> PathBuf {
    if p.is_absolute() {
        p.to_path_buf()
    } else {
        base.join(p)
    }
}

pub fn canonicalize_lossy(p: &Path) -> PathBuf {
    fs::canonicalize(p).unwrap_or_else(|_| p.to_path_buf())
}
