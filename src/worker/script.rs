//! Embedded Python worker (`src/python/kyto_worker` package + entry script) and its temp-dir materialization.

use anyhow::{Context, Result};
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicUsize, Ordering};

use crate::cache::hash_bytes;

/// Entry script written next to the package; the worker is launched as `python <entry> <endpoint>`.
const WORKER_ENTRY_NAME: &str = "kyto_worker_entry.py";
const WORKER_ENTRY: &str = include_str!("../python/kyto_worker_entry.py");
const WORKER_PACKAGE_NAME: &str = "kyto_worker";

macro_rules! worker_file {
    ($name:literal) => {
        (
            $name,
            include_str!(concat!("../python/kyto_worker/", $name)),
        )
    };
}

/// Every file of the `kyto_worker` package, embedded at compile time. Keep in sync with
/// `src/python/kyto_worker/` (the `embeds_every_package_file` test fails otherwise).
const WORKER_PACKAGE_FILES: &[(&str, &str)] = &[
    worker_file!("__init__.py"),
    worker_file!("assert_explain.py"),
    worker_file!("assert_runtime.py"),
    worker_file!("async_runtime.py"),
    worker_file!("capture.py"),
    worker_file!("config.py"),
    worker_file!("cov_tracer.py"),
    worker_file!("django_asserts.py"),
    worker_file!("django_dirty_flush.py"),
    worker_file!("django_fast_db.py"),
    worker_file!("django_fast_pg.py"),
    worker_file!("django_plugin.py"),
    worker_file!("django_shim.py"),
    worker_file!("django_tx_pool.py"),
    worker_file!("doctest_runner.py"),
    worker_file!("fail_slow.py"),
    worker_file!("filter_expr.py"),
    worker_file!("fixtures.py"),
    worker_file!("hooks.py"),
    worker_file!("loaders.py"),
    worker_file!("hypothesis_plugin.py"),
    worker_file!("log_capture.py"),
    worker_file!("main.py"),
    worker_file!("marks.py"),
    worker_file!("mock_plugins.py"),
    worker_file!("mocker.py"),
    worker_file!("monkeypatch.py"),
    worker_file!("nodes.py"),
    worker_file!("options.py"),
    worker_file!("outcomes.py"),
    worker_file!("plugins.py"),
    worker_file!("rewriter.py"),
    worker_file!("runner.py"),
    worker_file!("runner_builtins.py"),
    worker_file!("runner_collect.py"),
    worker_file!("runner_commands.py"),
    worker_file!("runner_execute.py"),
    worker_file!("runner_fixtures.py"),
    worker_file!("runner_import.py"),
    worker_file!("runner_init.py"),
    worker_file!("runner_pdb.py"),
    worker_file!("runner_warnings.py"),
    worker_file!("runner_xunit.py"),
    worker_file!("session_helpers.py"),
    worker_file!("shim.py"),
    worker_file!("shim_types.py"),
    worker_file!("socket_plugin.py"),
    worker_file!("split_plugin.py"),
    worker_file!("state.py"),
    worker_file!("subtests.py"),
    worker_file!("terminal.py"),
    worker_file!("tmp_cache.py"),
    worker_file!("tracebacks.py"),
    worker_file!("vcr_plugin.py"),
    worker_file!("warnings_util.py"),
];

static MATERIALIZE_SEQ: AtomicUsize = AtomicUsize::new(0);

/// Materialize the embedded worker into a content-hashed directory in the temp directory and
/// return the path of its entry script.
///
/// The tree is written to a unique `*.tmp` sibling and renamed into place, so readers only ever
/// see a complete directory. Losing the rename race to another process is fine: same hash, same
/// content.
pub(super) fn ensure_worker_script() -> Result<PathBuf> {
    let hash = worker_tree_hash();
    let hash = &hash[..16];
    let root = std::env::temp_dir().join(format!("kyto_worker_{hash}"));
    if root.is_dir() {
        return Ok(root.join(WORKER_ENTRY_NAME));
    }
    let tmp = std::env::temp_dir().join(format!(
        "kyto_worker_{hash}_{}_{}.tmp",
        std::process::id(),
        MATERIALIZE_SEQ.fetch_add(1, Ordering::Relaxed)
    ));
    if let Err(e) = write_worker_tree(&tmp) {
        let _ = fs::remove_dir_all(&tmp);
        return Err(e);
    }
    if fs::rename(&tmp, &root).is_err() {
        if root.is_dir() {
            // Another process won the race.
            let _ = fs::remove_dir_all(&tmp);
        } else {
            // Rename refused (e.g. a scanner holding a handle on Windows): run from the tmp copy.
            return Ok(tmp.join(WORKER_ENTRY_NAME));
        }
    }
    Ok(root.join(WORKER_ENTRY_NAME))
}

/// Hash of every embedded file name and content.
fn worker_tree_hash() -> String {
    let mut buf: Vec<u8> = Vec::new();
    let files = std::iter::once((WORKER_ENTRY_NAME, WORKER_ENTRY))
        .chain(WORKER_PACKAGE_FILES.iter().copied());
    for (name, content) in files {
        buf.extend_from_slice(name.as_bytes());
        buf.push(0);
        buf.extend_from_slice(&(content.len() as u64).to_le_bytes());
        buf.extend_from_slice(content.as_bytes());
    }
    hash_bytes(&buf)
}

fn write_worker_tree(dir: &Path) -> Result<()> {
    let pkg = dir.join(WORKER_PACKAGE_NAME);
    fs::create_dir_all(&pkg)
        .with_context(|| format!("failed to create embedded worker dir {}", pkg.display()))?;
    let entry = dir.join(WORKER_ENTRY_NAME);
    fs::write(&entry, WORKER_ENTRY)
        .with_context(|| format!("failed to write embedded worker to {}", entry.display()))?;
    for (name, content) in WORKER_PACKAGE_FILES {
        let path = pkg.join(name);
        fs::write(&path, content)
            .with_context(|| format!("failed to write embedded worker to {}", path.display()))?;
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::BTreeSet;

    #[test]
    fn embeds_every_package_file() {
        let pkg_dir = Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("src/python")
            .join(WORKER_PACKAGE_NAME);
        let on_disk: BTreeSet<String> = fs::read_dir(&pkg_dir)
            .unwrap()
            .map(|e| e.unwrap().file_name().to_string_lossy().into_owned())
            .filter(|n| n.ends_with(".py"))
            .collect();
        let embedded: BTreeSet<String> = WORKER_PACKAGE_FILES
            .iter()
            .map(|(n, _)| n.to_string())
            .collect();
        assert_eq!(
            on_disk,
            embedded,
            "WORKER_PACKAGE_FILES in src/worker/script.rs must list every .py file in {}",
            pkg_dir.display()
        );
        assert_eq!(
            embedded.len(),
            WORKER_PACKAGE_FILES.len(),
            "duplicate entries"
        );
    }

    #[test]
    fn materializes_complete_worker_tree() {
        let entry = ensure_worker_script().unwrap();
        assert_eq!(entry.file_name().unwrap(), WORKER_ENTRY_NAME);
        let root = entry.parent().unwrap();
        assert_eq!(fs::read_to_string(&entry).unwrap(), WORKER_ENTRY);
        for (name, content) in WORKER_PACKAGE_FILES {
            let got = fs::read_to_string(root.join(WORKER_PACKAGE_NAME).join(name)).unwrap();
            assert_eq!(&got, content, "{name}");
        }
        // Second call reuses the same directory.
        assert_eq!(ensure_worker_script().unwrap(), entry);
    }
}
