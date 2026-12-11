//! Coverage collection: resolves source roots, finds target `.py` files, and merges worker shards.

use anyhow::{Context, Result};
use globset::{Glob, GlobSet, GlobSetBuilder};
use ignore::WalkBuilder;
use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::fs;
use std::path::{Path, PathBuf};

use crate::config::{KytoConfig, absolutize, canonicalize_lossy};
use crate::discover::make_rel_path;

#[derive(Debug, Clone, Serialize, Deserialize)]
struct CoverageShardFile {
    #[serde(default)]
    files: HashMap<String, Vec<usize>>,
}

pub fn resolve_cov_source_roots(specs: &[String], config: &KytoConfig) -> Vec<PathBuf> {
    let cwd = std::env::current_dir().unwrap_or_else(|_| config.rootdir.clone());
    let mut roots: Vec<PathBuf> = Vec::new();
    let mut seen: BTreeSet<PathBuf> = BTreeSet::new();

    let mut search_bases: Vec<PathBuf> = vec![config.rootdir.clone()];
    for pp in &config.pythonpath {
        search_bases.push(absolutize(&config.rootdir, Path::new(pp)));
    }
    let src_dir = config.rootdir.join("src");
    if src_dir.is_dir() {
        search_bases.push(src_dir);
    }
    if cwd != config.rootdir {
        search_bases.push(cwd.clone());
    }

    for raw in specs {
        let mut resolved: Option<PathBuf> = None;

        // 1. Direct path relative to rootdir or cwd
        let direct_root = absolutize(&config.rootdir, Path::new(raw));
        if direct_root.exists() {
            resolved = Some(canonicalize_lossy(&direct_root));
        } else {
            let direct_cwd = absolutize(&cwd, Path::new(raw));
            if direct_cwd.exists() {
                resolved = Some(canonicalize_lossy(&direct_cwd));
            }
        }

        // 2. Dotted module/package lookup in rootdir, pythonpath, src/
        if resolved.is_none() {
            let rel_mod = raw.replace('.', "/");
            for base in &search_bases {
                let cand_dir = base.join(&rel_mod);
                if cand_dir.is_dir() {
                    resolved = Some(canonicalize_lossy(&cand_dir));
                    break;
                }
                let cand_py = base.join(format!("{rel_mod}.py"));
                if cand_py.is_file() {
                    resolved = Some(canonicalize_lossy(&cand_py));
                    break;
                }
            }
        }

        // 3. Fallback: keep rootdir-relative path even if nonexistent so we don't silently drop spec
        let final_path = resolved.unwrap_or_else(|| canonicalize_lossy(&direct_root));
        if seen.insert(final_path.clone()) {
            roots.push(final_path);
        }
    }

    if roots.is_empty() {
        roots.push(canonicalize_lossy(&config.rootdir));
    }
    roots
}

fn build_optional_globset(patterns: &[String]) -> Result<Option<GlobSet>> {
    if patterns.is_empty() {
        return Ok(None);
    }
    let mut b = GlobSetBuilder::new();
    for pat in patterns {
        b.add(Glob::new(pat).with_context(|| format!("invalid coverage glob: {pat}"))?);
    }
    Ok(Some(b.build()?))
}

pub(super) fn collect_target_py_files(
    rootdir: &Path,
    source_roots: &[PathBuf],
    omit_patterns: &[String],
    include_patterns: &[String],
    norecursedirs: &[String],
) -> Result<Vec<PathBuf>> {
    let mut omit_builder = GlobSetBuilder::new();
    for pat in omit_patterns {
        if let Ok(g) = Glob::new(pat) {
            omit_builder.add(g);
        }
    }
    let omit_globs = omit_builder.build()?;
    let include_globs = build_optional_globset(include_patterns)?;

    let mut norecurse_builder = GlobSetBuilder::new();
    for pat in norecursedirs {
        if let Ok(g) = Glob::new(pat) {
            norecurse_builder.add(g);
        }
    }
    // Always skipped, even when the user overrides `norecursedirs` (which replaces the defaults).
    for extra in [
        "site-packages",
        "dist-packages",
        "htmlcov",
        crate::cache::CACHE_DIR_NAME,
    ] {
        let _ = Glob::new(extra).map(|g| norecurse_builder.add(g));
    }
    let norecurse = norecurse_builder.build()?;

    let mut files: BTreeSet<PathBuf> = BTreeSet::new();
    for root in source_roots {
        if root.is_file() {
            if root.extension().and_then(|e| e.to_str()) == Some("py") {
                files.insert(canonicalize_lossy(root));
            }
            continue;
        }
        if !root.is_dir() {
            continue;
        }
        let nr = norecurse.clone();
        let walker = WalkBuilder::new(root)
            .standard_filters(false)
            .hidden(false)
            .filter_entry(move |entry| {
                if entry.depth() == 0 {
                    return true;
                }
                if entry.file_type().map(|ft| ft.is_dir()).unwrap_or(false) {
                    let name = entry.file_name().to_string_lossy();
                    if nr.is_match(name.as_ref()) {
                        return false;
                    }
                }
                true
            })
            .build();

        for entry in walker.flatten() {
            if !entry.file_type().map(|ft| ft.is_file()).unwrap_or(false) {
                continue;
            }
            let p = entry.path();
            if p.extension().and_then(|e| e.to_str()) != Some("py") {
                continue;
            }
            let canon = canonicalize_lossy(p);
            let rel = make_rel_path(rootdir, &canon);
            let abs_str = canon.to_string_lossy();
            if omit_globs.is_match(&rel) || omit_globs.is_match(abs_str.as_ref()) {
                continue;
            }
            if let Some(ref inc) = include_globs {
                if !inc.is_match(&rel) && !inc.is_match(abs_str.as_ref()) {
                    continue;
                }
            }
            files.insert(canon);
        }
    }

    Ok(files.into_iter().collect())
}

pub(super) fn merge_coverage_shards(
    shard_dir: &Path,
) -> Result<(HashMap<PathBuf, BTreeSet<usize>>, usize)> {
    let mut merged: HashMap<PathBuf, BTreeSet<usize>> = HashMap::new();
    let mut count = 0usize;

    let Ok(entries) = fs::read_dir(shard_dir) else {
        return Ok((merged, 0));
    };

    for entry in entries.flatten() {
        let p = entry.path();
        if p.extension().and_then(|e| e.to_str()) != Some("json") {
            continue;
        }
        let Ok(bytes) = fs::read(&p) else { continue };
        let Ok(shard) = serde_json::from_slice::<CoverageShardFile>(&bytes) else {
            continue;
        };
        count += 1;
        for (file_str, lines) in shard.files {
            let canon = canonicalize_lossy(Path::new(&file_str));
            let set = merged.entry(canon).or_default();
            for ln in lines {
                set.insert(ln);
            }
        }
    }

    Ok((merged, count))
}

/// Per-test contexts (`--cov-context=test`): `{file: {line: contexts}}` from the workers'
/// `*.ctx.jsonl` shards (one JSON object per context: `{"c": label, "f": {file: lines}}`).
pub(super) fn merge_context_shards(
    shard_dir: &Path,
) -> HashMap<PathBuf, BTreeMap<usize, BTreeSet<String>>> {
    #[derive(Deserialize)]
    struct ContextLines {
        c: String,
        f: HashMap<String, Vec<usize>>,
    }
    let mut merged: HashMap<PathBuf, BTreeMap<usize, BTreeSet<String>>> = HashMap::new();
    let mut canon_cache: HashMap<String, PathBuf> = HashMap::new();
    let Ok(entries) = fs::read_dir(shard_dir) else {
        return merged;
    };
    for entry in entries.flatten() {
        let p = entry.path();
        if !p.to_string_lossy().ends_with(".ctx.jsonl") {
            continue;
        }
        let Ok(text) = fs::read_to_string(&p) else {
            continue;
        };
        for line in text.lines() {
            let Ok(rec) = serde_json::from_str::<ContextLines>(line) else {
                continue;
            };
            for (file, lines) in rec.f {
                let canon = canon_cache
                    .entry(file)
                    .or_insert_with_key(|f| canonicalize_lossy(Path::new(f)))
                    .clone();
                let by_line = merged.entry(canon).or_default();
                for ln in lines {
                    by_line.entry(ln).or_default().insert(rec.c.clone());
                }
            }
        }
    }
    merged
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn merges_context_shards_by_file_and_line() {
        let tmp = tempfile::TempDir::new().unwrap();
        let src_file = tmp.path().join("mod.py");
        fs::write(&src_file, "a = 1\nb = 2\n").unwrap();
        let file = src_file.to_string_lossy().replace('\\', "\\\\");
        fs::write(
            tmp.path().join("shard_gw0.json.ctx.jsonl"),
            format!(
                "{{\"c\":\"\",\"f\":{{\"{file}\":[1]}}}}\n{{\"c\":\"t.py::a|run\",\"f\":{{\"{file}\":[1,2]}}}}\n"
            ),
        )
        .unwrap();
        fs::write(
            tmp.path().join("shard_gw1.json.ctx.jsonl"),
            format!("{{\"c\":\"t.py::b|setup\",\"f\":{{\"{file}\":[2]}}}}\n"),
        )
        .unwrap();
        let merged = merge_context_shards(tmp.path());
        let by_line = &merged[&canonicalize_lossy(&src_file)];
        let names = |ln: usize| by_line[&ln].iter().cloned().collect::<Vec<_>>();
        assert_eq!(names(1), vec!["", "t.py::a|run"]);
        assert_eq!(names(2), vec!["t.py::a|run", "t.py::b|setup"]);
    }

    #[test]
    fn merges_multiple_worker_shards() {
        let tmp = tempfile::TempDir::new().unwrap();
        let src_file = tmp.path().join("mod.py");
        fs::write(&src_file, "a = 1\nb = 2\nc = 3\n").unwrap();
        let canon = canonicalize_lossy(&src_file);

        let shard_dir = tmp.path().join("shards");
        fs::create_dir_all(&shard_dir).unwrap();
        fs::write(
            shard_dir.join("shard_0.json"),
            serde_json::to_string(&CoverageShardFile {
                files: HashMap::from([(canon.to_string_lossy().to_string(), vec![1, 2])]),
            })
            .unwrap(),
        )
        .unwrap();
        fs::write(
            shard_dir.join("shard_1.json"),
            serde_json::to_string(&CoverageShardFile {
                files: HashMap::from([(canon.to_string_lossy().to_string(), vec![2, 3])]),
            })
            .unwrap(),
        )
        .unwrap();

        let (merged, count) = merge_coverage_shards(&shard_dir).unwrap();
        assert_eq!(count, 2);
        let lines: Vec<usize> = merged.get(&canon).unwrap().iter().copied().collect();
        assert_eq!(lines, vec![1, 2, 3]);
    }
}
