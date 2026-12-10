//! Worker-side option parsing and dynamic/session collection (`--collect-only`).

use anyhow::Result;
use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Duration;

use crate::cache::CacheStore;
use crate::config::KytoConfig;
use crate::discover::SelectedModule;
use crate::ipc::IpcTransportKind;
use crate::protocol::{ConftestPayload, DjangoOptions, HostCommand, WorkerEvent};

use super::config::WorkerRuntimeConfig;
use super::payload::{prepare_conftest_payloads, prepare_module_payloads};
use super::process::{ReadEventResult, WorkerProcess};
use super::results::{
    DynamicCollectionResult, FixtureListing, ParsedCustomOptions, SessionCollectionResult,
};
use super::script::ensure_worker_script;

/// Parse & disambiguate unknown CLI options against `conftest.py`'s `pytest_addoption(parser)`.
pub fn parse_custom_options(
    python_exe: &Path,
    config: &KytoConfig,
    conftest_paths: &[PathBuf],
    tokens: &[String],
    django: &DjangoOptions,
    interrupted: &AtomicBool,
) -> Result<ParsedCustomOptions> {
    let worker_script = ensure_worker_script()?;
    let mut worker = WorkerProcess::spawn_raw(
        python_exe,
        &config.rootdir,
        true,
        false,
        IpcTransportKind::default_for_platform(),
        &worker_script,
        interrupted,
    )?;

    let conftests: Vec<ConftestPayload> = conftest_paths
        .iter()
        .map(|p| ConftestPayload {
            abs_path: p.to_string_lossy().to_string(),
            rewritten_source: None,
        })
        .collect();

    worker.send_cmd(&HostCommand::ParseOptions {
        rootdir: config.rootdir.to_string_lossy().to_string(),
        pythonpath: config.pythonpath.clone(),
        conftests,
        tokens: tokens.to_vec(),
        ini_values: config.ini_values.clone(),
        config_file: config
            .config_source
            .as_ref()
            .map(|p| p.to_string_lossy().to_string()),
        env_vars: config.env.clone(),
        import_mode: config
            .import_mode
            .clone()
            .unwrap_or_else(|| "prepend".to_string()),
        django: django.clone(),
    })?;

    let result = match worker.read_event(Some(Duration::from_secs(20)), interrupted)? {
        ReadEventResult::Event(WorkerEvent::OptionsParsed {
            ok,
            error,
            consumed_args,
            remaining_targets,
        }) => ParsedCustomOptions {
            ok,
            error,
            consumed_args,
            remaining_targets,
        },
        _ => ParsedCustomOptions {
            ok: false,
            error: Some("worker exited unexpectedly while parsing custom options".into()),
            consumed_args: Vec::new(),
            remaining_targets: Vec::new(),
        },
    };

    let _ = worker.send_cmd(&HostCommand::Shutdown);
    let _ = worker.child.wait();
    Ok(result)
}

/// Run dynamic runtime collection for modules that have non-literal `@parametrize` or hooks.
pub fn collect_dynamic_modules(
    cfg: &WorkerRuntimeConfig,
    modules: &[SelectedModule],
    cache: &CacheStore,
    interrupted: &Arc<AtomicBool>,
) -> Result<HashMap<String, DynamicCollectionResult>> {
    if modules.is_empty() && cfg.conftests.is_empty() {
        return Ok(HashMap::new());
    }
    let worker_script = ensure_worker_script()?;
    let initial_conftests = prepare_conftest_payloads(&cfg.conftests, false, cache);
    let jobs = prepare_module_payloads(modules, false, cache);
    let mut worker = WorkerProcess::spawn(
        cfg,
        &worker_script,
        &initial_conftests,
        "collect",
        false,
        interrupted,
    )?;
    let mut out = HashMap::new();

    for job in jobs {
        if interrupted.load(Ordering::SeqCst) {
            worker.kill_and_wait();
            break;
        }
        worker.send_cmd(&HostCommand::CollectModule {
            rel_path: job.rel_path.clone(),
            abs_path: job.abs_path,
            rewritten_source: None,
            conftests: job.conftests,
            allowed_base_nodeids: job.allowed_base_nodeids,
            node_selectors: job.node_selectors,
            kind: job.kind,
        })?;
        loop {
            match worker.read_event(Some(Duration::from_secs(30)), interrupted)? {
                ReadEventResult::Event(WorkerEvent::Warning(_))
                | ReadEventResult::Event(WorkerEvent::LiveLog { .. }) => continue,
                ReadEventResult::Event(WorkerEvent::Collected {
                    rel_path,
                    nodeids,
                    deselected,
                    error,
                }) => {
                    out.insert(
                        rel_path.clone(),
                        DynamicCollectionResult {
                            rel_path,
                            nodeids,
                            deselected,
                            error,
                        },
                    );
                    break;
                }
                ReadEventResult::Interrupted => {
                    worker.kill_and_wait();
                    return Ok(out);
                }
                _ => {
                    out.insert(
                        job.rel_path.clone(),
                        DynamicCollectionResult {
                            rel_path: job.rel_path,
                            nodeids: Vec::new(),
                            deselected: 0,
                            error: Some("worker exited unexpectedly during collection".into()),
                        },
                    );
                    let _ = worker.shutdown_gracefully(0, interrupted);
                    return Ok(out);
                }
            }
        }
    }

    let _ = worker.shutdown_gracefully(0, interrupted);
    Ok(out)
}

/// Collect all modules in a single session so `pytest_collection_modifyitems` and `--randomly`
/// operate globally across all test modules during `--collect-only`.
pub fn collect_session_modules(
    cfg: &WorkerRuntimeConfig,
    modules: &[SelectedModule],
    cache: &CacheStore,
    interrupted: &Arc<AtomicBool>,
) -> Result<SessionCollectionResult> {
    if modules.is_empty() && cfg.conftests.is_empty() {
        return Ok(SessionCollectionResult {
            nodeids: Vec::new(),
            deselected: 0,
            errors: Vec::new(),
            exitstatus_override: None,
        });
    }
    let worker_script = ensure_worker_script()?;
    let initial_conftests = prepare_conftest_payloads(&cfg.conftests, false, cache);
    let payloads = prepare_module_payloads(modules, false, cache);
    let mut worker = WorkerProcess::spawn(
        cfg,
        &worker_script,
        &initial_conftests,
        "collect",
        false,
        interrupted,
    )?;

    worker.send_cmd(&HostCommand::CollectSession { modules: payloads })?;

    let res = loop {
        match worker.read_event(Some(Duration::from_secs(60)), interrupted)? {
            ReadEventResult::Event(WorkerEvent::Warning(_))
            | ReadEventResult::Event(WorkerEvent::LiveLog { .. }) => continue,
            ReadEventResult::Event(WorkerEvent::SessionCollected {
                nodeids,
                deselected,
                errors,
            }) => {
                break SessionCollectionResult {
                    nodeids,
                    deselected,
                    errors,
                    exitstatus_override: None,
                };
            }
            ReadEventResult::Interrupted => {
                worker.kill_and_wait();
                return Ok(SessionCollectionResult {
                    nodeids: Vec::new(),
                    deselected: 0,
                    errors: Vec::new(),
                    exitstatus_override: None,
                });
            }
            _ => {
                break SessionCollectionResult {
                    nodeids: Vec::new(),
                    deselected: 0,
                    errors: vec![(
                        "session".into(),
                        "worker exited unexpectedly during session collection".into(),
                    )],
                    exitstatus_override: None,
                };
            }
        }
    };

    let exit_code = if !res.errors.is_empty() {
        2
    } else if res.nodeids.is_empty() {
        5
    } else {
        0
    };
    let mut res = res;
    let shutdown = worker.shutdown_gracefully(exit_code, interrupted);
    res.exitstatus_override = shutdown.session_exitstatus;
    Ok(res)
}

/// `--fixtures`: import the modules in one worker and return every fixture they can see.
pub fn list_fixtures(
    cfg: &WorkerRuntimeConfig,
    modules: &[SelectedModule],
    cache: &CacheStore,
    interrupted: &Arc<AtomicBool>,
) -> Result<FixtureListing> {
    let worker_script = ensure_worker_script()?;
    let initial_conftests = prepare_conftest_payloads(&cfg.conftests, false, cache);
    let payloads = prepare_module_payloads(modules, false, cache);
    let mut worker = WorkerProcess::spawn(
        cfg,
        &worker_script,
        &initial_conftests,
        "collect",
        false,
        interrupted,
    )?;
    worker.send_cmd(&HostCommand::ShowFixtures { modules: payloads })?;
    let res = loop {
        match worker.read_event(Some(Duration::from_secs(60)), interrupted)? {
            ReadEventResult::Event(WorkerEvent::Warning(_))
            | ReadEventResult::Event(WorkerEvent::LiveLog { .. }) => continue,
            ReadEventResult::Event(WorkerEvent::FixturesListed { fixtures, errors }) => {
                break FixtureListing { fixtures, errors };
            }
            ReadEventResult::Interrupted => {
                worker.kill_and_wait();
                return Ok(FixtureListing::default());
            }
            _ => {
                break FixtureListing {
                    fixtures: Vec::new(),
                    errors: vec![(
                        "session".into(),
                        "worker exited unexpectedly while listing fixtures".into(),
                    )],
                };
            }
        }
    };
    let code = if res.errors.is_empty() { 0 } else { 2 };
    let _ = worker.shutdown_gracefully(code, interrupted);
    Ok(res)
}
