//! Module/conftest payload preparation (assert rewriting with cache) and coverage shard paths.

use rayon::prelude::*;
use std::collections::{HashMap, HashSet};
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicUsize, Ordering};

use crate::cache::{CacheStore, hash_bytes};
use crate::discover::SelectedModule;
use crate::protocol::{ConftestPayload, ModulePayload};
use crate::rewrite::rewrite_assertions;

static SHARD_SEQ: AtomicUsize = AtomicUsize::new(0);

pub(super) fn prepare_conftest_payloads(
    conftests: &[PathBuf],
    rewrite_enabled: bool,
    cache: &CacheStore,
) -> Vec<ConftestPayload> {
    if !rewrite_enabled {
        return conftests
            .iter()
            .map(|p| ConftestPayload {
                abs_path: p.to_string_lossy().to_string(),
                rewritten_source: None,
            })
            .collect();
    }
    conftests
        .par_iter()
        .map(|path| {
            let rw = fs::read(path).ok().map(|bytes| {
                let hash = hash_bytes(&bytes);
                if let Some(cached) = cache.get_rewritten(&hash) {
                    return cached;
                }
                let src = String::from_utf8_lossy(&bytes);
                let out = rewrite_assertions(&src);
                cache.put_rewritten(&hash, &out);
                out
            });
            ConftestPayload {
                abs_path: path.to_string_lossy().to_string(),
                rewritten_source: rw,
            }
        })
        .collect()
}

/// Prepare rewritten Python sources for all selected modules and ancestor conftests in parallel.
pub(super) fn prepare_module_payloads(
    modules: &[SelectedModule],
    rewrite_enabled: bool,
    cache: &CacheStore,
) -> Vec<ModulePayload> {
    if !rewrite_enabled {
        return modules
            .iter()
            .map(|m| ModulePayload {
                rel_path: m.rel_path.clone(),
                abs_path: m.abs_path.to_string_lossy().to_string(),
                rewritten_source: None,
                conftests: m
                    .conftests
                    .iter()
                    .map(|p| ConftestPayload {
                        abs_path: p.to_string_lossy().to_string(),
                        rewritten_source: None,
                    })
                    .collect(),
                allowed_base_nodeids: if m.has_dynamic_tests {
                    Vec::new()
                } else {
                    m.items.iter().map(|i| i.base_nodeid.clone()).collect()
                },
                node_selectors: m.node_selectors.clone(),
                kind: m.kind,
            })
            .collect();
    }

    let mut unique_files: HashSet<PathBuf> = HashSet::new();
    for m in modules {
        if m.kind.has_python_tests() {
            unique_files.insert(m.abs_path.clone());
        }
        for cf in &m.conftests {
            unique_files.insert(cf.clone());
        }
    }

    let rewritten_map: HashMap<PathBuf, Option<String>> = unique_files
        .into_par_iter()
        .map(|path| {
            let Ok(bytes) = fs::read(&path) else {
                return (path, None);
            };
            let hash = hash_bytes(&bytes);
            if let Some(cached) = cache.get_rewritten(&hash) {
                return (path, Some(cached));
            }
            let src = String::from_utf8_lossy(&bytes);
            let rw = rewrite_assertions(&src);
            cache.put_rewritten(&hash, &rw);
            (path, Some(rw))
        })
        .collect();

    modules
        .iter()
        .map(|m| ModulePayload {
            rel_path: m.rel_path.clone(),
            abs_path: m.abs_path.to_string_lossy().to_string(),
            rewritten_source: if m.kind.has_python_tests() {
                rewritten_map.get(&m.abs_path).cloned().flatten()
            } else {
                None
            },
            conftests: m
                .conftests
                .iter()
                .map(|p| ConftestPayload {
                    abs_path: p.to_string_lossy().to_string(),
                    rewritten_source: rewritten_map.get(p).cloned().flatten(),
                })
                .collect(),
            allowed_base_nodeids: if m.has_dynamic_tests {
                Vec::new()
            } else {
                m.items.iter().map(|i| i.base_nodeid.clone()).collect()
            },
            node_selectors: m.node_selectors.clone(),
            kind: m.kind,
        })
        .collect()
}

pub(super) fn next_shard_path(shard_dir: Option<&Path>, worker_id: &str) -> Option<String> {
    let dir = shard_dir?;
    let seq = SHARD_SEQ.fetch_add(1, Ordering::Relaxed);
    let path = dir.join(format!(
        "shard_{}_{}_{}.json",
        worker_id,
        std::process::id(),
        seq
    ));
    Some(path.to_string_lossy().to_string())
}
