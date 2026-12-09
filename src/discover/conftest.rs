//! Early conftest.py scan for `pytest_addoption`, `pytest_plugins`, and unsupported hooks.

use std::collections::BTreeSet;
use std::fs;
use std::path::PathBuf;

use super::model::InitialConftestScan;
use super::parse::parse_file_discovery;
use super::walk::{find_ancestor_conftests, make_rel_path};
use crate::config::{KytoConfig, absolutize, canonicalize_lossy};

/// Quickly locate initial `conftest.py` files (rootdir, testpaths, candidate targets, and ancestors)
/// and report whether any of them statically define `pytest_addoption`, `pytest_plugins`, or
/// unsupported pytest hooks.
pub fn find_initial_conftests_for_addoption(
    config: &KytoConfig,
    candidate_targets: &[PathBuf],
) -> InitialConftestScan {
    let cwd = std::env::current_dir().unwrap_or_else(|_| PathBuf::from("."));
    let mut paths: BTreeSet<PathBuf> = BTreeSet::new();

    let root_cf = config.rootdir.join("conftest.py");
    if root_cf.is_file() {
        paths.insert(canonicalize_lossy(&root_cf));
    }

    let mut dirs_to_check: Vec<PathBuf> = Vec::new();
    for tp in &config.testpaths {
        dirs_to_check.push(config.rootdir.join(tp));
    }
    for t in candidate_targets {
        let abs = absolutize(&cwd, t);
        if abs.exists() {
            dirs_to_check.push(canonicalize_lossy(&abs));
        }
    }
    if dirs_to_check.is_empty() {
        dirs_to_check.push(config.rootdir.clone());
    }

    for p in dirs_to_check {
        let start_dir = if p.is_file() {
            p.parent().unwrap_or(&config.rootdir).to_path_buf()
        } else {
            p.clone()
        };
        for cf in find_ancestor_conftests(&config.rootdir, &start_dir.join("__placeholder__.py")) {
            paths.insert(cf);
        }
        // Also check 1-level child conftest.py inside rootdir/testpaths if running from root
        if start_dir.is_dir() {
            if let Ok(entries) = fs::read_dir(&start_dir) {
                for ent in entries.flatten() {
                    let ep = ent.path();
                    if ep.is_dir() {
                        let sub_cf = ep.join("conftest.py");
                        if sub_cf.is_file() {
                            paths.insert(canonicalize_lossy(&sub_cf));
                        }
                    }
                }
            }
        }
    }

    let mut ordered: Vec<PathBuf> = paths.into_iter().collect();
    ordered.sort_by_key(|p| (p.components().count(), p.clone()));

    let Ok(cg) = config.build_class_globset() else {
        return InitialConftestScan {
            conftests: ordered,
            has_addoption: false,
            pytest_plugins: Vec::new(),
            unsupported_hooks: Vec::new(),
        };
    };
    let Ok(fg) = config.build_function_globset() else {
        return InitialConftestScan {
            conftests: ordered,
            has_addoption: false,
            pytest_plugins: Vec::new(),
            unsupported_hooks: Vec::new(),
        };
    };

    let mut any_addoption = false;
    let mut pytest_plugins = Vec::new();
    let mut unsupported_hooks = Vec::new();
    for cf in &ordered {
        if let Ok(bytes) = fs::read(cf) {
            let src = String::from_utf8_lossy(&bytes);
            let rel = make_rel_path(&config.rootdir, cf);
            let disc = parse_file_discovery(&rel, "", &src, &cg, &fg);
            if disc.has_addoption_hook {
                any_addoption = true;
            }
            if !disc.pytest_plugins.is_empty() || disc.has_dynamic_pytest_plugins {
                pytest_plugins.push((
                    disc.file_rel.clone(),
                    disc.pytest_plugins,
                    disc.has_dynamic_pytest_plugins,
                ));
            }
            if !disc.unsupported_hooks.is_empty() {
                unsupported_hooks.push((disc.file_rel, disc.unsupported_hooks));
            }
        }
    }

    InitialConftestScan {
        conftests: ordered,
        has_addoption: any_addoption,
        pytest_plugins,
        unsupported_hooks,
    }
}
