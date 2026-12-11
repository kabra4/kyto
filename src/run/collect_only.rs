//! `--collect-only` mode: list selected tests without running them.

use anyhow::Result;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Instant;

use super::select::static_nodeid_selected;
use crate::cache::CacheStore;
use crate::cli::{Cli, DoctestReport, XdistPlan};
use crate::config::KytoConfig;
use crate::expr::FilterExpr;
use crate::fallback::{FallbackReason, delegate_to_pytest};
use crate::protocol::DjangoOptions;
use crate::worker::{
    ResolvedPython, WorkerFallbackRequired, WorkerInitError, build_worker_runtime_config,
    collect_dynamic_modules, collect_session_modules,
};
use crate::{discover, exit_code, worker};

#[allow(clippy::too_many_arguments)]
pub(super) fn run_collect_only(
    cli: &Cli,
    config: &KytoConfig,
    resolved_py: Option<&ResolvedPython>,
    pytest_detected: bool,
    fallback_auto: bool,
    suppressed_plugins: &[String],
    anyio_active_in_suite: bool,
    asyncio_disabled: bool,
    anyio_disabled: bool,
    asyncio_explicitly_enabled: bool,
    anyio_explicitly_enabled: bool,
    xdist_plan: XdistPlan,
    xdist_disabled: bool,
    doctest_report: DoctestReport,
    doctest_disabled: bool,
    django: &DjangoOptions,
    discovery: &discover::DiscoverySummary,
    cache: &CacheStore,
    discovery_dur: std::time::Duration,
    total_start: Instant,
    lf_filter: Option<&[String]>,
    k_expr: Option<&FilterExpr>,
    _m_expr: Option<&FilterExpr>,
    randomly_seed: Option<u64>,
    interrupted: &Arc<AtomicBool>,
    in_pdb: &Arc<AtomicBool>,
) -> Result<i32> {
    let needs_session_collect = cli.split.splits.is_some()
        || (!cli.static_collect
            && (discovery.has_collection_modifyitems_hook
                || discovery.has_session_hooks
                || discovery.has_ignore_collect_hook
                || discovery.has_scoped_parametrized_fixture
                || (randomly_seed.is_some() && !cli.randomly_dont_reorganize)
                || cli.random_order_shuffles()));

    if needs_session_collect {
        let mut errors: Vec<(String, String)> = Vec::new();
        let mut runnable_mods = Vec::new();
        for m in &discovery.modules {
            if let Some(ref err) = m.parse_error {
                errors.push((m.rel_path.clone(), err.clone()));
            } else {
                runnable_mods.push(m.clone());
            }
        }

        let python_exe = match resolved_py {
            Some(r) => r.path.clone(),
            None => worker::resolve_python_executable(cli.python.as_deref(), &config.rootdir)?,
        };
        let runtime_cfg = build_worker_runtime_config(
            cli,
            config,
            python_exe,
            discovery.all_conftests.clone(),
            lf_filter.map(|s| s.to_vec()),
            None,
            randomly_seed,
            Vec::new(),
            None,
            true,
            fallback_auto,
            suppressed_plugins.to_vec(),
            anyio_active_in_suite,
            asyncio_disabled,
            anyio_disabled,
            asyncio_explicitly_enabled,
            anyio_explicitly_enabled,
            xdist_plan,
            xdist_disabled,
            doctest_report,
            doctest_disabled,
            django.clone(),
        )?;
        let session_res =
            match collect_session_modules(&runtime_cfg, &runnable_mods, cache, interrupted) {
                Ok(r) => r,
                Err(err) => {
                    if let Some(fb) = err.downcast_ref::<WorkerFallbackRequired>() {
                        return delegate_to_pytest(
                            cli,
                            resolved_py,
                            pytest_detected,
                            &FallbackReason::new(fb.reason.clone()),
                            in_pdb,
                        );
                    }
                    if let Some(init_err) = err.downcast_ref::<WorkerInitError>() {
                        eprintln!("kyto: error: {}", init_err.message);
                        return Ok(if init_err.usage_error {
                            exit_code::USAGE_ERROR
                        } else {
                            exit_code::INTERRUPTED_OR_ERROR
                        });
                    }
                    return Err(err);
                }
            };
        if interrupted.load(Ordering::SeqCst) {
            return Ok(exit_code::INTERRUPTED_OR_ERROR);
        }
        errors.extend(session_res.errors);
        for nid in &session_res.nodeids {
            println!("{nid}");
        }
        for (file, err) in &errors {
            eprintln!("ERROR collecting {file}:\n{err}");
        }
        if cli.quiet == 0 {
            let total_deselected = discovery.static_deselected_count + session_res.deselected;
            if let Some(seed) = randomly_seed {
                println!("\nUsing --randomly-seed={seed}");
            }
            if let (Some(bucket), Some(seed)) = (&cli.random_order_bucket, &cli.random_order_seed) {
                println!(
                    "\nUsing --random-order-bucket={bucket}\nUsing --random-order-seed={seed}"
                );
            }
            println!(
                "\n{} tests collected{} in {:.3}s (rust AST scan: {:.1}ms, session hooks applied)",
                session_res.nodeids.len(),
                if total_deselected > 0 {
                    format!(" ({total_deselected} deselected)")
                } else {
                    String::new()
                },
                total_start.elapsed().as_secs_f64(),
                discovery_dur.as_secs_f64() * 1000.0,
            );
        }
        if let Some(code) = session_res.exitstatus_override {
            return Ok(code);
        }
        return if !errors.is_empty() {
            Ok(exit_code::INTERRUPTED_OR_ERROR)
        } else if session_res.nodeids.is_empty() {
            Ok(exit_code::NO_TESTS_COLLECTED)
        } else {
            Ok(exit_code::OK)
        };
    }

    // pytest-shard hashes the final node ids, so a sharded run collects every module in Python.
    let sharded = cli.resolve_shard().is_ok_and(|s| s.total > 1);
    let dynamic_mods: Vec<_> = if cli.static_collect && !sharded {
        Vec::new()
    } else {
        discovery
            .modules
            .iter()
            .filter(|m| m.parse_error.is_none() && (m.needs_runtime_collection || sharded))
            .cloned()
            .collect()
    };

    let dynamic_results = if !dynamic_mods.is_empty() {
        let python_exe = match resolved_py {
            Some(r) => r.path.clone(),
            None => worker::resolve_python_executable(cli.python.as_deref(), &config.rootdir)?,
        };
        let runtime_cfg = build_worker_runtime_config(
            cli,
            config,
            python_exe,
            discovery.all_conftests.clone(),
            lf_filter.map(|s| s.to_vec()),
            None,
            randomly_seed,
            Vec::new(),
            None,
            false,
            fallback_auto,
            suppressed_plugins.to_vec(),
            anyio_active_in_suite,
            asyncio_disabled,
            anyio_disabled,
            asyncio_explicitly_enabled,
            anyio_explicitly_enabled,
            xdist_plan,
            xdist_disabled,
            doctest_report,
            doctest_disabled,
            django.clone(),
        )?;
        match collect_dynamic_modules(&runtime_cfg, &dynamic_mods, cache, interrupted) {
            Ok(r) => r,
            Err(err) => {
                if let Some(fb) = err.downcast_ref::<WorkerFallbackRequired>() {
                    return delegate_to_pytest(
                        cli,
                        resolved_py,
                        pytest_detected,
                        &FallbackReason::new(fb.reason.clone()),
                        in_pdb,
                    );
                }
                if let Some(init_err) = err.downcast_ref::<WorkerInitError>() {
                    eprintln!("kyto: error: {}", init_err.message);
                    return Ok(if init_err.usage_error {
                        exit_code::USAGE_ERROR
                    } else {
                        exit_code::INTERRUPTED_OR_ERROR
                    });
                }
                return Err(err);
            }
        }
    } else {
        Default::default()
    };

    if interrupted.load(Ordering::SeqCst) {
        return Ok(exit_code::INTERRUPTED_OR_ERROR);
    }

    let mut all_nodeids: Vec<String> = Vec::new();
    let mut errors: Vec<(String, String)> = Vec::new();
    let mut runtime_deselected = 0usize;

    for m in &discovery.modules {
        if let Some(ref err) = m.parse_error {
            errors.push((m.rel_path.clone(), err.clone()));
            continue;
        }
        if let Some(dyn_res) = dynamic_results.get(&m.rel_path) {
            runtime_deselected += dyn_res.deselected;
            if let Some(ref err) = dyn_res.error {
                errors.push((m.rel_path.clone(), err.clone()));
            }
            all_nodeids.extend(dyn_res.nodeids.iter().cloned());
        } else {
            for item in &m.items {
                for nid in item.static_nodeids() {
                    if !static_nodeid_selected(m, item, &nid, k_expr, &cli.deselect) {
                        runtime_deselected += 1;
                        continue;
                    }
                    all_nodeids.push(nid);
                }
            }
        }
    }

    for nid in &all_nodeids {
        println!("{nid}");
    }
    for (file, err) in &errors {
        eprintln!("ERROR collecting {file}:\n{err}");
    }

    if cli.quiet == 0 {
        let total_deselected = discovery.static_deselected_count + runtime_deselected;
        println!(
            "\n{} tests collected{} in {:.3}s (rust AST scan: {:.1}ms, {} dynamic modules expanded)",
            all_nodeids.len(),
            if total_deselected > 0 {
                format!(" ({total_deselected} deselected)")
            } else {
                String::new()
            },
            total_start.elapsed().as_secs_f64(),
            discovery_dur.as_secs_f64() * 1000.0,
            dynamic_mods.len(),
        );
    }

    if !errors.is_empty() {
        Ok(exit_code::INTERRUPTED_OR_ERROR)
    } else if all_nodeids.is_empty() {
        Ok(exit_code::NO_TESTS_COLLECTED)
    } else {
        Ok(exit_code::OK)
    }
}
