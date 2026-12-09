pub mod cache;
pub mod cli;
pub mod config;
pub mod discover;
pub mod expr;
pub mod ipc;
pub mod protocol;
pub mod reporter;
pub mod rewrite;
pub mod worker;

use anyhow::Result;
use std::collections::{BTreeSet, HashSet};
use std::fs;
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, OnceLock};
use std::time::Instant;

use crate::cache::{CacheStore, hash_bytes};
use crate::cli::{Cli, TargetSpec};
use crate::config::AmerimConfig;
use crate::discover::discover_tests;
use crate::expr::FilterExpr;
use crate::protocol::TestOutcome;
use crate::reporter::{TerminalReporter, write_junit_xml};
use crate::rewrite::rewrite_assertions;
use crate::worker::{
    build_worker_runtime_config, collect_dynamic_modules, run_test_modules,
};

pub mod exit_code {
    pub const OK: i32 = 0;
    pub const TESTS_FAILED: i32 = 1;
    pub const INTERRUPTED_OR_ERROR: i32 = 2;
    pub const USAGE_ERROR: i32 = 4;
    pub const NO_TESTS_COLLECTED: i32 = 5;
}

static INTERRUPT_FLAG: OnceLock<Arc<AtomicBool>> = OnceLock::new();

/// Install a process-wide `Ctrl+C` (`SIGINT`) handler once.
/// First interrupt requests graceful worker shutdown + partial summary (exit code 2);
/// second interrupt terminates immediately with code 130.
pub fn install_interrupt_handler() -> Arc<AtomicBool> {
    let flag = INTERRUPT_FLAG
        .get_or_init(|| {
            let f = Arc::new(AtomicBool::new(false));
            let handler_flag = Arc::clone(&f);
            let _ = ctrlc::set_handler(move || {
                let already = handler_flag.swap(true, Ordering::SeqCst);
                if already {
                    std::process::exit(130);
                }
            });
            f
        })
        .clone();
    flag.store(false, Ordering::SeqCst);
    flag
}

/// Apply recognized pytest `addopts` flags when the user didn't explicitly set them on the CLI.
fn apply_addopts(cli: &mut Cli, addopts: &[String]) {
    let mut i = 0;
    while i < addopts.len() {
        let tok = addopts[i].as_str();
        match tok {
            "-q" | "--quiet" if cli.quiet == 0 && cli.verbose == 0 => cli.quiet += 1,
            "-v" | "--verbose" if cli.verbose == 0 && cli.quiet == 0 => cli.verbose += 1,
            "-x" | "--exitfirst" => cli.exitfirst = true,
            "-s" | "--capture=no" => cli.no_capture = true,
            "--tb=short" => cli.tb = crate::cli::TbStyle::Short,
            "--tb=long" => cli.tb = crate::cli::TbStyle::Long,
            "--tb=line" => cli.tb = crate::cli::TbStyle::Line,
            "--tb=no" => cli.tb = crate::cli::TbStyle::No,
            _ if tok.starts_with("--maxfail=") && cli.maxfail.is_none() => {
                if let Ok(n) = tok["--maxfail=".len()..].parse::<usize>() {
                    cli.maxfail = Some(n);
                }
            }
            _ if tok.starts_with("-n") && cli.numprocesses.is_none() => {
                if tok == "-n" && i + 1 < addopts.len() {
                    cli.numprocesses = Some(addopts[i + 1].clone());
                    i += 1;
                } else if tok.len() > 2 {
                    cli.numprocesses = Some(tok[2..].to_string());
                }
            }
            _ => {}
        }
        i += 1;
    }
}

pub fn run(mut cli: Cli) -> Result<i32> {
    let total_start = Instant::now();
    let interrupted = install_interrupt_handler();

    let target_paths: Vec<PathBuf> = cli
        .targets
        .iter()
        .map(|s| TargetSpec::parse(s).path)
        .collect();

    let config = AmerimConfig::load(
        cli.rootdir.as_deref(),
        cli.config_file.as_deref(),
        &target_paths,
    )?;

    if !config.addopts.is_empty() {
        apply_addopts(&mut cli, &config.addopts);
    }

    // Parse -k and -m expressions early so syntax errors return exit code 4 (UsageError).
    let k_expr = match &cli.keyword {
        Some(s) => match FilterExpr::parse(s) {
            Ok(e) => Some(e),
            Err(err) => {
                eprintln!("amerim: invalid -k expression: {err}");
                return Ok(exit_code::USAGE_ERROR);
            }
        },
        None => None,
    };
    let m_expr = match &cli.mark {
        Some(s) => match FilterExpr::parse(s) {
            Ok(e) => Some(e),
            Err(err) => {
                eprintln!("amerim: invalid -m expression: {err}");
                return Ok(exit_code::USAGE_ERROR);
            }
        },
        None => None,
    };

    // Fingerprint discovery-relevant config fields so config changes invalidate discovery cache.
    let cfg_fp = hash_bytes(
        format!(
            "{:?}|{:?}|{:?}|{:?}",
            config.python_files,
            config.python_classes,
            config.python_functions,
            config.norecursedirs
        )
        .as_bytes(),
    );
    let mut cache = CacheStore::open(&config.rootdir, !cli.no_cache, cfg_fp);

    let prev_lastfailed = if cli.last_failed || cli.failed_first {
        cache.load_lastfailed()
    } else {
        Vec::new()
    };

    // If --lf is set and there were no previous failures, pytest runs all tests unless empty.
    // Match pytest's default `--lfnf=all` behavior when cache is empty!
    let lf_filter: Option<&[String]> = if cli.last_failed && !prev_lastfailed.is_empty() {
        Some(&prev_lastfailed)
    } else {
        None
    };

    let disc_start = Instant::now();
    let mut discovery = match discover_tests(
        &config,
        &cli.targets,
        k_expr.as_ref(),
        m_expr.as_ref(),
        lf_filter,
        &mut cache,
    ) {
        Ok(d) => d,
        Err(err) => {
            eprintln!("amerim: {err}");
            return Ok(exit_code::USAGE_ERROR);
        }
    };
    let discovery_dur = disc_start.elapsed();
    let _ = cache.save_discovery();

    // Debug helper: --show-rewrite prints Rust-rewritten Python for discovered files.
    if cli.show_rewrite {
        for m in &discovery.modules {
            println!("# === {} ===", m.rel_path);
            let src = fs::read_to_string(&m.abs_path)?;
            println!("{}", rewrite_assertions(&src));
        }
        return Ok(exit_code::OK);
    }

    // --collect-only mode
    if cli.collect_only {
        return run_collect_only(
            &cli,
            &config,
            &discovery,
            &cache,
            discovery_dur,
            total_start,
            lf_filter,
            k_expr.as_ref(),
            m_expr.as_ref(),
            &interrupted,
        );
    }

    // Order modules failed-first when --ff is enabled.
    if cli.failed_first && !prev_lastfailed.is_empty() {
        let failed_files: HashSet<&str> = prev_lastfailed
            .iter()
            .filter_map(|id| id.split("::").next())
            .collect();
        discovery
            .modules
            .sort_by_key(|m| if failed_files.contains(m.rel_path.as_str()) { 0 } else { 1 });
    }

    if discovery.modules.is_empty() {
        let reporter = TerminalReporter::new(cli.color, cli.verbose, cli.quiet, false);
        let py = worker::resolve_python_executable(cli.python.as_deref(), &config.rootdir)
            .unwrap_or_else(|_| PathBuf::from("python3"));
        reporter.print_header(
            &config.rootdir,
            config.config_source.as_deref(),
            &py,
            cli.effective_workers(),
            !cli.no_rewrite,
            discovery.total_files_scanned,
            discovery.cache_hits,
            discovery_dur,
        );
        reporter.print_final_summary(
            &[],
            discovery.static_deselected_count,
            total_start.elapsed(),
            false,
            interrupted.load(Ordering::SeqCst),
        );
        return Ok(if interrupted.load(Ordering::SeqCst) {
            exit_code::INTERRUPTED_OR_ERROR
        } else {
            exit_code::NO_TESTS_COLLECTED
        });
    }

    let runtime_cfg = build_worker_runtime_config(
        &cli,
        &config,
        lf_filter.map(|s| s.to_vec()),
        if cli.failed_first && !prev_lastfailed.is_empty() {
            Some(prev_lastfailed.clone())
        } else {
            None
        },
    )?;

    let effective_workers = runtime_cfg.workers.min(discovery.modules.len()).max(1);
    let reporter = TerminalReporter::new(cli.color, cli.verbose, cli.quiet, effective_workers > 1);
    reporter.print_header(
        &config.rootdir,
        config.config_source.as_deref(),
        &runtime_cfg.python_exe,
        effective_workers,
        runtime_cfg.rewrite,
        discovery.total_files_scanned,
        discovery.cache_hits,
        discovery_dur,
    );

    let run_outcome = run_test_modules(
        &runtime_cfg,
        &discovery.modules,
        &cache,
        Arc::clone(&interrupted),
        |rec| {
            reporter.on_test_result(rec);
        },
    )?;

    reporter.finish_progress_line();
    reporter.print_failures(&run_outcome.results);

    if let Some(dur_limit) = cli.durations {
        reporter.print_durations(&run_outcome.results, dur_limit);
    }

    reporter.print_short_summary(&run_outcome.results);

    let total_deselected = discovery.static_deselected_count + run_outcome.runtime_deselected;
    let total_elapsed = total_start.elapsed();
    reporter.print_final_summary(
        &run_outcome.results,
        total_deselected,
        total_elapsed,
        run_outcome.hit_maxfail,
        run_outcome.interrupted,
    );

    // Update lastfailed cache for `--lf` / `--ff`
    if !cli.no_cache {
        let updated_failed: Vec<String> = if lf_filter.is_some() {
            let mut set: BTreeSet<String> = prev_lastfailed.into_iter().collect();
            for r in &run_outcome.results {
                if r.outcome.is_failure() {
                    set.insert(r.nodeid.clone());
                } else if r.outcome == TestOutcome::Passed {
                    set.remove(&r.nodeid);
                }
            }
            set.into_iter().collect()
        } else {
            run_outcome
                .results
                .iter()
                .filter(|r| r.outcome.is_failure())
                .map(|r| r.nodeid.clone())
                .collect()
        };
        let _ = cache.save_lastfailed(&updated_failed);
    }

    // Write JUnit XML if requested
    if let Some(ref xml_path) = cli.junitxml {
        write_junit_xml(xml_path, &run_outcome.results, total_elapsed)?;
    }

    if run_outcome.interrupted {
        return Ok(exit_code::INTERRUPTED_OR_ERROR);
    }
    if run_outcome.results.is_empty() {
        return Ok(exit_code::NO_TESTS_COLLECTED);
    }
    let has_collect_err = run_outcome
        .results
        .iter()
        .any(|r| r.phase == "collect" && r.outcome == TestOutcome::Error);
    let has_failures = run_outcome.results.iter().any(|r| r.outcome.is_failure());

    if has_collect_err && !run_outcome.results.iter().any(|r| r.phase != "collect") {
        Ok(exit_code::INTERRUPTED_OR_ERROR)
    } else if has_failures {
        Ok(exit_code::TESTS_FAILED)
    } else {
        Ok(exit_code::OK)
    }
}

#[allow(clippy::too_many_arguments)]
fn run_collect_only(
    cli: &Cli,
    config: &AmerimConfig,
    discovery: &discover::DiscoverySummary,
    cache: &CacheStore,
    discovery_dur: std::time::Duration,
    total_start: Instant,
    lf_filter: Option<&[String]>,
    k_expr: Option<&FilterExpr>,
    _m_expr: Option<&FilterExpr>,
    interrupted: &Arc<AtomicBool>,
) -> Result<i32> {
    let dynamic_mods: Vec<_> = if cli.static_collect {
        Vec::new()
    } else {
        discovery
            .modules
            .iter()
            .filter(|m| m.parse_error.is_none() && m.needs_runtime_collection)
            .cloned()
            .collect()
    };

    let dynamic_results = if !dynamic_mods.is_empty() {
        let runtime_cfg =
            build_worker_runtime_config(cli, config, lf_filter.map(|s| s.to_vec()), None)?;
        collect_dynamic_modules(&runtime_cfg, &dynamic_mods, cache, interrupted)?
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
                    // Apply fine-grained -k and explicit selector on static expanded IDs
                    if let Some(ke) = k_expr {
                        let ml: Vec<String> =
                            item.markers.iter().map(|x| x.to_ascii_lowercase()).collect();
                        if !ke.eval_keywords(&nid.to_ascii_lowercase(), &ml) {
                            runtime_deselected += 1;
                            continue;
                        }
                    }
                    if !m.node_selectors.is_empty() {
                        let tail = nid.split_once("::").map(|(_, r)| r).unwrap_or(&nid);
                        let ok = m.node_selectors.iter().any(|sel| {
                            tail == sel
                                || tail.starts_with(&format!("{sel}["))
                                || item.class_name.as_deref() == Some(sel.as_str())
                        });
                        if !ok {
                            runtime_deselected += 1;
                            continue;
                        }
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
