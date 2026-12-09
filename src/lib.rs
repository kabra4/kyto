pub mod cache;
pub mod cli;
pub mod config;
pub mod coverage;
pub mod discover;
pub mod expr;
pub mod fallback;
pub mod ipc;
pub mod protocol;
pub mod reporter;
pub mod rewrite;
pub mod worker;

use anyhow::Result;
use std::collections::hash_map::RandomState;
use std::collections::{BTreeSet, HashSet};
use std::fs;
use std::hash::{BuildHasher, Hasher};
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{Arc, OnceLock};
use std::time::{Instant, SystemTime, UNIX_EPOCH};

use crate::cache::{CacheStore, hash_bytes};
use crate::cli::{Cli, FallbackMode, ImportMode, ShowCapture, TargetSpec};
use crate::config::KytoConfig;
use crate::coverage::CoverageSession;
use crate::discover::{discover_tests, find_initial_conftests_for_addoption};
use crate::expr::FilterExpr;
use crate::fallback::{
    FallbackReason, PluginContext, PluginScanResult, check_initial_conftests_fallback,
    check_post_discovery_fallback, check_pre_discovery_fallback, delegate_to_pytest,
    scan_installed_pytest_plugins,
};
use crate::protocol::TestOutcome;
use crate::reporter::{ReportFlags, TerminalReporter, write_junit_xml};
use crate::rewrite::rewrite_assertions;
use crate::worker::{
    ResolvedPython, WorkerFallbackRequired, WorkerInitError, build_worker_runtime_config,
    collect_dynamic_modules, collect_session_modules, parse_custom_options, run_test_modules,
};

pub mod exit_code {
    pub const OK: i32 = 0;
    pub const TESTS_FAILED: i32 = 1;
    pub const INTERRUPTED_OR_ERROR: i32 = 2;
    pub const USAGE_ERROR: i32 = 4;
    pub const NO_TESTS_COLLECTED: i32 = 5;
}

static INTERRUPT_FLAG: OnceLock<Arc<AtomicBool>> = OnceLock::new();
static IN_PDB_FLAG: OnceLock<Arc<AtomicBool>> = OnceLock::new();
static COV_DIR_SEQ: AtomicUsize = AtomicUsize::new(0);

/// Install a process-wide `Ctrl+C` (`SIGINT`) handler once.
/// First interrupt requests graceful worker shutdown + partial summary (exit code 2);
/// second interrupt terminates immediately with code 130.
/// While inside an interactive debugger (`--pdb` / `breakpoint()`), SIGINT is passed
/// through to the Python debugger instead of aborting the test runner.
pub fn install_interrupt_handler() -> (Arc<AtomicBool>, Arc<AtomicBool>) {
    let in_pdb = IN_PDB_FLAG
        .get_or_init(|| Arc::new(AtomicBool::new(false)))
        .clone();
    in_pdb.store(false, Ordering::SeqCst);

    let in_pdb_for_handler = Arc::clone(&in_pdb);
    let flag = INTERRUPT_FLAG
        .get_or_init(|| {
            let f = Arc::new(AtomicBool::new(false));
            let handler_flag = Arc::clone(&f);
            let _ = ctrlc::set_handler(move || {
                if in_pdb_for_handler.load(Ordering::SeqCst) {
                    return;
                }
                let already = handler_flag.swap(true, Ordering::SeqCst);
                if already {
                    std::process::exit(130);
                }
            });
            f
        })
        .clone();
    flag.store(false, Ordering::SeqCst);
    (flag, in_pdb)
}

/// Apply recognized pytest `addopts` flags when the user didn't explicitly set them on the CLI.
/// Returns any unrecognized custom option tokens from `addopts` (for `pytest_addoption`).
fn apply_addopts(cli: &mut Cli, addopts: &[String]) -> Vec<String> {
    let mut custom_tokens = Vec::new();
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
            "--cov-branch" => cli.cov_branch = true,
            "--no-cov" => cli.no_cov = true,
            "--randomly" => cli.randomly = true,
            "--randomly-dont-reorganize" => cli.randomly_dont_reorganize = true,
            "--randomly-dont-reset-seed" => cli.randomly_dont_reset_seed = true,
            "--pdb" => cli.pdb = true,
            "--trace" => cli.trace = true,
            "--disable-warnings" | "--disable-pytest-warnings" => cli.disable_warnings = true,
            "--no-fallback" => cli.no_fallback = true,
            "--fallback" if i + 1 < addopts.len() && cli.fallback.is_none() => {
                if let Some(m) = FallbackMode::parse_str(&addopts[i + 1]) {
                    cli.fallback = Some(m);
                }
                i += 1;
            }
            _ if tok.starts_with("--fallback=") && cli.fallback.is_none() => {
                if let Some(m) = FallbackMode::parse_str(&tok["--fallback=".len()..]) {
                    cli.fallback = Some(m);
                }
            }
            "-p" if i + 1 < addopts.len() => {
                cli.plugins.push(addopts[i + 1].clone());
                i += 1;
            }
            _ if tok.starts_with("-p") && tok.len() > 2 => {
                cli.plugins.push(tok[2..].to_string());
            }
            "--pdbcls" if i + 1 < addopts.len() && cli.pdbcls.is_none() => {
                cli.pdbcls = Some(addopts[i + 1].clone());
                i += 1;
            }
            _ if tok.starts_with("--pdbcls=") && cli.pdbcls.is_none() => {
                cli.pdbcls = Some(tok["--pdbcls=".len()..].to_string());
            }
            "-r" if i + 1 < addopts.len() && cli.report_chars.is_none() => {
                cli.report_chars = Some(addopts[i + 1].clone());
                i += 1;
            }
            _ if tok.starts_with("-r") && tok.len() > 2 && cli.report_chars.is_none() => {
                cli.report_chars = Some(tok[2..].to_string());
            }
            "-W" | "--pythonwarnings" if i + 1 < addopts.len() => {
                cli.pythonwarnings.push(addopts[i + 1].clone());
                i += 1;
            }
            _ if tok.starts_with("-W") && tok.len() > 2 => {
                cli.pythonwarnings.push(tok[2..].to_string());
            }
            _ if tok.starts_with("--pythonwarnings=") => {
                cli.pythonwarnings
                    .push(tok["--pythonwarnings=".len()..].to_string());
            }
            "--import-mode" if i + 1 < addopts.len() && cli.import_mode.is_none() => {
                if let Some(m) = ImportMode::parse_str(&addopts[i + 1]) {
                    cli.import_mode = Some(m);
                }
                i += 1;
            }
            _ if tok.starts_with("--import-mode=") && cli.import_mode.is_none() => {
                if let Some(m) = ImportMode::parse_str(&tok["--import-mode=".len()..]) {
                    cli.import_mode = Some(m);
                }
            }
            "--show-capture" if i + 1 < addopts.len() && cli.show_capture.is_none() => {
                if let Some(sc) = ShowCapture::parse_str(&addopts[i + 1]) {
                    cli.show_capture = Some(sc);
                }
                i += 1;
            }
            _ if tok.starts_with("--show-capture=") && cli.show_capture.is_none() => {
                if let Some(sc) = ShowCapture::parse_str(&tok["--show-capture=".len()..]) {
                    cli.show_capture = Some(sc);
                }
            }
            "--log-cli-level" if i + 1 < addopts.len() && cli.log_cli_level.is_none() => {
                cli.log_cli_level = Some(addopts[i + 1].clone());
                i += 1;
            }
            _ if tok.starts_with("--log-cli-level=") && cli.log_cli_level.is_none() => {
                cli.log_cli_level = Some(tok["--log-cli-level=".len()..].to_string());
            }
            "--log-level" if i + 1 < addopts.len() && cli.log_level.is_none() => {
                cli.log_level = Some(addopts[i + 1].clone());
                i += 1;
            }
            _ if tok.starts_with("--log-level=") && cli.log_level.is_none() => {
                cli.log_level = Some(tok["--log-level=".len()..].to_string());
            }
            "-m" if i + 1 < addopts.len() && cli.mark.is_none() => {
                cli.mark = Some(addopts[i + 1].clone());
                i += 1;
            }
            _ if tok.starts_with("-m") && tok.len() > 2 && cli.mark.is_none() => {
                cli.mark = Some(tok[2..].to_string());
            }
            "-k" if i + 1 < addopts.len() && cli.keyword.is_none() => {
                cli.keyword = Some(addopts[i + 1].clone());
                i += 1;
            }
            _ if tok.starts_with("-k") && tok.len() > 2 && cli.keyword.is_none() => {
                cli.keyword = Some(tok[2..].to_string());
            }
            "--timeout" if i + 1 < addopts.len() && cli.timeout.is_none() => {
                if let Ok(v) = addopts[i + 1].parse::<f64>() {
                    cli.timeout = Some(v);
                }
                i += 1;
            }
            _ if tok.starts_with("--timeout=") && cli.timeout.is_none() => {
                if let Ok(v) = tok["--timeout=".len()..].parse::<f64>() {
                    cli.timeout = Some(v);
                }
            }
            "--cov" => {
                if i + 1 < addopts.len() && !addopts[i + 1].starts_with('-') {
                    cli.cov.push(addopts[i + 1].clone());
                    i += 1;
                } else {
                    cli.cov.push(".".to_string());
                }
            }
            _ if tok.starts_with("--cov=") => {
                cli.cov.push(tok["--cov=".len()..].to_string());
            }
            "--cov-report" if i + 1 < addopts.len() => {
                cli.cov_report.push(addopts[i + 1].clone());
                i += 1;
            }
            _ if tok.starts_with("--cov-report=") => {
                cli.cov_report
                    .push(tok["--cov-report=".len()..].to_string());
            }
            "--cov-fail-under" if i + 1 < addopts.len() && cli.cov_fail_under.is_none() => {
                if let Ok(v) = addopts[i + 1].parse::<f64>() {
                    cli.cov_fail_under = Some(v);
                }
                i += 1;
            }
            _ if tok.starts_with("--cov-fail-under=") && cli.cov_fail_under.is_none() => {
                if let Ok(v) = tok["--cov-fail-under=".len()..].parse::<f64>() {
                    cli.cov_fail_under = Some(v);
                }
            }
            "--randomly-seed" if i + 1 < addopts.len() && cli.randomly_seed.is_none() => {
                cli.randomly_seed = Some(addopts[i + 1].clone());
                i += 1;
            }
            _ if tok.starts_with("--randomly-seed=") && cli.randomly_seed.is_none() => {
                cli.randomly_seed = Some(tok["--randomly-seed=".len()..].to_string());
            }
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
            _ => {
                // Preserve unknown tokens from `addopts` for `pytest_addoption`
                if tok.starts_with('-') || !custom_tokens.is_empty() {
                    custom_tokens.push(tok.to_string());
                }
            }
        }
        i += 1;
    }
    custom_tokens
}

fn generate_random_seed() -> u64 {
    let nanos = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_nanos() as u64)
        .unwrap_or(0);
    let rs = RandomState::new();
    let mut h = rs.build_hasher();
    h.write_u64(nanos);
    h.write_u32(std::process::id());
    // Use 32-bit unsigned range matching `pytest-randomly`
    h.finish() & 0xFFFF_FFFF
}

fn resolve_randomly_seed(cli: &Cli, config: &KytoConfig, cache: &CacheStore) -> Option<u64> {
    let enabled = cli.randomly_enabled() || config.randomly || config.randomly_seed.is_some();
    if !enabled {
        return None;
    }
    let spec = cli
        .randomly_seed
        .as_deref()
        .or(config.randomly_seed.as_deref())
        .unwrap_or("default");

    let seed = match spec.trim() {
        "" | "default" => generate_random_seed(),
        "last" => cache.load_randomly_seed().unwrap_or_else(generate_random_seed),
        other => {
            if let Ok(n) = other.parse::<u64>() {
                n
            } else if let Ok(n) = other.parse::<i64>() {
                n as u64
            } else {
                // Deterministic string seed hash
                let hash = blake3::hash(other.as_bytes());
                let bytes = hash.as_bytes();
                u32::from_le_bytes([bytes[0], bytes[1], bytes[2], bytes[3]]) as u64
            }
        }
    };
    let _ = cache.save_randomly_seed(seed);
    Some(seed)
}

pub fn run(mut cli: Cli) -> Result<i32> {
    let total_start = Instant::now();
    let (interrupted, in_pdb) = install_interrupt_handler();

    let initial_target_paths: Vec<PathBuf> = cli
        .targets
        .iter()
        .map(|s| TargetSpec::parse(s).path)
        .collect();

    let mut config = KytoConfig::load(
        cli.rootdir.as_deref(),
        cli.config_file.as_deref(),
        &initial_target_paths,
    )?;

    if let Some(ref cov_cfg) = cli.cov_config {
        config.load_coveragerc_fallback(Some(cov_cfg))?;
    }

    let addopts_custom = if !config.addopts.is_empty() {
        // Preserve CLI `-W` precedence over `addopts` `-W` by putting addopts warnings first.
        let cli_warnings = std::mem::take(&mut cli.pythonwarnings);
        let custom = apply_addopts(&mut cli, &config.addopts);
        cli.pythonwarnings.extend(cli_warnings);
        custom
    } else {
        Vec::new()
    };

    let pctx = PluginContext::from_cli_config_and_env(&cli, &config);
    if pctx.is_disabled("warnings") {
        cli.disable_warnings = true;
    }
    if pctx.is_disabled("cov") {
        cli.no_cov = true;
    }
    if pctx.is_disabled("randomly") {
        cli.randomly = false;
        cli.randomly_seed = None;
        config.randomly = false;
        config.randomly_seed = None;
    }

    let fallback_mode = cli.effective_fallback_mode(config.fallback);
    let resolved_py = match worker::resolve_python(cli.python.as_deref(), &config.rootdir) {
        Ok(r) => Some(r),
        Err(err) => {
            if cli.python.is_some() {
                return Err(err);
            }
            None
        }
    };

    if fallback_mode == FallbackMode::Always {
        let pytest_detected = resolved_py
            .as_ref()
            .map(|py| {
                scan_installed_pytest_plugins(&py.path, &config.rootdir, &config.pythonpath, true)
                    .pytest_detected
            })
            .unwrap_or(false);
        return delegate_to_pytest(
            &cli,
            resolved_py.as_ref(),
            pytest_detected,
            &FallbackReason::new("fallback mode set to 'always'"),
            &in_pdb,
        );
    }

    let plugin_scan = if fallback_mode == FallbackMode::Auto {
        resolved_py
            .as_ref()
            .map(|py| {
                scan_installed_pytest_plugins(
                    &py.path,
                    &config.rootdir,
                    &config.pythonpath,
                    pctx.autoload_disabled,
                )
            })
            .unwrap_or_default()
    } else {
        PluginScanResult::default()
    };

    // Pre-discovery automatic pytest fallback (explicit `-p`, `PYTEST_PLUGINS`, `required_plugins`,
    // third-party plugin INI/CLI flags, and eager/unknown `pytest11` entry points).
    if fallback_mode == FallbackMode::Auto {
        if let Some(reason) =
            check_pre_discovery_fallback(&cli, &config, &addopts_custom, &pctx, &plugin_scan)
        {
            return delegate_to_pytest(
                &cli,
                resolved_py.as_ref(),
                plugin_scan.pytest_detected,
                &reason,
                &in_pdb,
            );
        }
    }

    // Resolve custom CLI options (`pytest_addoption`) when unknown flags were supplied on CLI or addopts.
    if !cli.pending_custom_tokens.is_empty() || !addopts_custom.is_empty() {
        let initial_scan = find_initial_conftests_for_addoption(&config, &initial_target_paths);

        if fallback_mode == FallbackMode::Auto {
            if let Some(reason) = check_initial_conftests_fallback(&initial_scan, &pctx) {
                return delegate_to_pytest(
                    &cli,
                    resolved_py.as_ref(),
                    plugin_scan.pytest_detected,
                    &reason,
                    &in_pdb,
                );
            }
        }

        if !cli.pending_custom_tokens.is_empty() {
            if !initial_scan.has_addoption {
                let bad: Vec<&str> = cli
                    .extra_args
                    .iter()
                    .map(|s| s.as_str())
                    .collect();
                eprintln!("kyto: error: unrecognized arguments: {}", bad.join(" "));
                return Ok(exit_code::USAGE_ERROR);
            }
            let py = match &resolved_py {
                Some(r) => r.path.clone(),
                None => worker::resolve_python_executable(cli.python.as_deref(), &config.rootdir)?,
            };
            let mut combined_tokens = addopts_custom.clone();
            combined_tokens.extend(cli.pending_custom_tokens.iter().cloned());
            let parsed = parse_custom_options(
                &py,
                &config,
                &initial_scan.conftests,
                &combined_tokens,
                &interrupted,
            )?;
            if !parsed.ok {
                eprintln!(
                    "kyto: error: {}",
                    parsed
                        .error
                        .unwrap_or_else(|| "invalid custom option".to_string())
                );
                return Ok(exit_code::USAGE_ERROR);
            }
            // Replace heuristic target list with exact argparse-disambiguated targets + any `--` forced targets!
            let mut resolved_targets = parsed.remaining_targets;
            resolved_targets.append(&mut cli.forced_targets);
            cli.targets = resolved_targets;
            cli.extra_args = parsed.consumed_args;
            cli.pending_custom_tokens.clear();
        } else if initial_scan.has_addoption {
            // Only addopts had custom flags; forward them to pytest_addoption.
            cli.extra_args = addopts_custom.clone();
        }
    }

    // Parse -k and -m expressions early so syntax errors return exit code 4 (UsageError).
    let k_expr = match &cli.keyword {
        Some(s) => match FilterExpr::parse(s) {
            Ok(e) => Some(e),
            Err(err) => {
                eprintln!("kyto: invalid -k expression: {err}");
                return Ok(exit_code::USAGE_ERROR);
            }
        },
        None => None,
    };
    let m_expr = match &cli.mark {
        Some(s) => match FilterExpr::parse(s) {
            Ok(e) => Some(e),
            Err(err) => {
                eprintln!("kyto: invalid -m expression: {err}");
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

    let randomly_seed = resolve_randomly_seed(&cli, &config, &cache);

    let prev_lastfailed = if cli.last_failed || cli.failed_first {
        cache.load_lastfailed()
    } else {
        Vec::new()
    };

    // If --lf is set and there were no previous failures, match pytest's default `--lfnf=all` behavior.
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
            eprintln!("kyto: {err}");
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

    // Post-discovery automatic pytest fallback (AST `pytest_plugins`, unsupported conftest hooks,
    // unsupported built-in fixtures, and Tier-2 dormant plugins activated by discovered tests/config).
    if fallback_mode == FallbackMode::Auto {
        if let Some(reason) = check_post_discovery_fallback(
            &cli,
            &config,
            &addopts_custom,
            &discovery.fallback_signals,
            &pctx,
            &plugin_scan,
        ) {
            return delegate_to_pytest(
                &cli,
                resolved_py.as_ref(),
                plugin_scan.pytest_detected,
                &reason,
                &in_pdb,
            );
        }
    }

    let fallback_auto = fallback_mode == FallbackMode::Auto;
    let suppressed_plugins = pctx.suppressed_list();

    // --collect-only mode
    if cli.collect_only {
        return run_collect_only(
            &cli,
            &config,
            resolved_py.as_ref(),
            plugin_scan.pytest_detected,
            fallback_auto,
            &suppressed_plugins,
            &discovery,
            &cache,
            discovery_dur,
            total_start,
            lf_filter,
            k_expr.as_ref(),
            m_expr.as_ref(),
            randomly_seed,
            &interrupted,
            &in_pdb,
        );
    }

    // Order modules failed-first when --ff is enabled.
    if cli.failed_first && !prev_lastfailed.is_empty() {
        let failed_files: HashSet<&str> = prev_lastfailed
            .iter()
            .filter_map(|id| id.split("::").next())
            .collect();
        discovery.modules.sort_by_key(|m| {
            if failed_files.contains(m.rel_path.as_str()) {
                0
            } else {
                1
            }
        });
    }

    if discovery.modules.is_empty() {
        let report_flags =
            ReportFlags::from_chars(cli.report_chars.as_deref(), cli.disable_warnings);
        let reporter = TerminalReporter::new(
            cli.color,
            cli.verbose,
            cli.quiet,
            false,
            cli.effective_show_capture(),
            report_flags,
        );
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
            randomly_seed,
        );
        reporter.print_final_summary(
            &[],
            0,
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

    // Set up coverage session & shard directory if `--cov` is enabled
    let cov_session: Option<CoverageSession> = if cli.coverage_enabled() {
        let seq = COV_DIR_SEQ.fetch_add(1, Ordering::Relaxed);
        let shard_dir = std::env::temp_dir().join(format!(
            "kyto_cov_{}_{}",
            std::process::id(),
            seq
        ));
        match CoverageSession::from_cli_and_config(&cli, &config, shard_dir) {
            Ok(cs) => Some(cs),
            Err(err) => {
                eprintln!("kyto: error: {err}");
                return Ok(exit_code::USAGE_ERROR);
            }
        }
    } else {
        None
    };

    let use_session_mode = cli.effective_workers() == 1
        && (discovery.has_collection_modifyitems_hook
            || discovery.has_session_hooks
            || discovery.has_configure_hook
            || discovery.has_makereport_hook
            || discovery.has_scoped_parametrized_fixture
            || cli.interactive_debugger_enabled()
            || (randomly_seed.is_some() && !cli.randomly_dont_reorganize));

    let python_exe = match &resolved_py {
        Some(r) => r.path.clone(),
        None => worker::resolve_python_executable(cli.python.as_deref(), &config.rootdir)?,
    };

    let runtime_cfg = build_worker_runtime_config(
        &cli,
        &config,
        python_exe,
        discovery.all_conftests.clone(),
        lf_filter.map(|s| s.to_vec()),
        if cli.failed_first && !prev_lastfailed.is_empty() {
            Some(prev_lastfailed.clone())
        } else {
            None
        },
        randomly_seed,
        cov_session
            .as_ref()
            .map(|c| c.source_root_strings())
            .unwrap_or_default(),
        cov_session.as_ref().map(|c| c.shard_dir.clone()),
        use_session_mode,
        fallback_auto,
        suppressed_plugins.clone(),
    )?;

    let effective_workers = runtime_cfg.workers.min(discovery.modules.len()).max(1);
    let report_flags = ReportFlags::from_chars(cli.report_chars.as_deref(), cli.disable_warnings);
    let reporter = TerminalReporter::new(
        cli.color,
        cli.verbose,
        cli.quiet,
        effective_workers > 1,
        cli.effective_show_capture(),
        report_flags,
    );

    let run_outcome = match run_test_modules(
        &runtime_cfg,
        &discovery.modules,
        &cache,
        Arc::clone(&interrupted),
        Arc::clone(&in_pdb),
        || {
            reporter.print_header(
                &config.rootdir,
                config.config_source.as_deref(),
                &runtime_cfg.python_exe,
                effective_workers,
                runtime_cfg.rewrite,
                discovery.total_files_scanned,
                discovery.cache_hits,
                discovery_dur,
                randomly_seed,
            );
        },
        |rec| {
            reporter.on_test_result(rec);
        },
        |nodeid, phase, line| {
            reporter.on_live_log(nodeid, phase, line);
        },
        || {
            reporter.on_pdb_enter();
        },
    ) {
        Ok(o) => o,
        Err(err) => {
            if let Some(cs) = &cov_session {
                let _ = fs::remove_dir_all(&cs.shard_dir);
            }
            if let Some(fb) = err.downcast_ref::<WorkerFallbackRequired>() {
                return delegate_to_pytest(
                    &cli,
                    resolved_py.as_ref(),
                    plugin_scan.pytest_detected,
                    &FallbackReason::new(fb.reason.clone()),
                    &in_pdb,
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

    reporter.finish_progress_line();
    reporter.print_failures(&run_outcome.results);
    reporter.print_passes_output(&run_outcome.results);
    reporter.print_warnings_summary(&run_outcome.warnings);

    if let Some(dur_limit) = cli.durations {
        reporter.print_durations(&run_outcome.results, dur_limit);
    }

    reporter.print_short_summary(&run_outcome.results);

    // Finalize coverage shards and emit coverage reports (unless interrupted)
    let mut cov_threshold_ok = true;
    if let Some(ref cs) = cov_session {
        if !run_outcome.interrupted {
            let (_, passed_cov) = cs.finalize_and_report(reporter.use_color, cli.quiet)?;
            cov_threshold_ok = passed_cov;
        } else {
            let _ = fs::remove_dir_all(&cs.shard_dir);
        }
    }

    let total_deselected = discovery.static_deselected_count + run_outcome.runtime_deselected;
    let total_elapsed = total_start.elapsed();
    reporter.print_final_summary(
        &run_outcome.results,
        run_outcome.warnings.len(),
        total_deselected,
        total_elapsed,
        run_outcome.hit_maxfail,
        run_outcome.interrupted,
    );

    // Update lastfailed cache for `--lf` / `--ff` (parent test nodeids only)
    if !cli.no_cache {
        let updated_failed: Vec<String> = if lf_filter.is_some() {
            let mut set: BTreeSet<String> = prev_lastfailed.into_iter().collect();
            for r in &run_outcome.results {
                if r.is_subtest {
                    continue;
                }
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
                .filter(|r| !r.is_subtest && r.outcome.is_failure())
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
    let non_subtest_count = run_outcome.results.iter().filter(|r| !r.is_subtest).count();
    if non_subtest_count == 0 {
        return Ok(exit_code::NO_TESTS_COLLECTED);
    }
    let has_collect_err = run_outcome
        .results
        .iter()
        .any(|r| r.phase == "collect" && r.outcome == TestOutcome::Error);
    let has_failures = run_outcome.results.iter().any(|r| r.outcome.is_failure());

    if has_collect_err && !run_outcome.results.iter().any(|r| r.phase != "collect") {
        Ok(exit_code::INTERRUPTED_OR_ERROR)
    } else if has_failures || !cov_threshold_ok {
        Ok(exit_code::TESTS_FAILED)
    } else {
        Ok(exit_code::OK)
    }
}

#[allow(clippy::too_many_arguments)]
fn run_collect_only(
    cli: &Cli,
    config: &KytoConfig,
    resolved_py: Option<&ResolvedPython>,
    pytest_detected: bool,
    fallback_auto: bool,
    suppressed_plugins: &[String],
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
    let needs_session_collect = !cli.static_collect
        && (discovery.has_collection_modifyitems_hook
            || discovery.has_scoped_parametrized_fixture
            || (randomly_seed.is_some() && !cli.randomly_dont_reorganize));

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
        )?;
        let session_res = match collect_session_modules(
            &runtime_cfg,
            &runnable_mods,
            cache,
            interrupted,
        ) {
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
        return if !errors.is_empty() {
            Ok(exit_code::INTERRUPTED_OR_ERROR)
        } else if session_res.nodeids.is_empty() {
            Ok(exit_code::NO_TESTS_COLLECTED)
        } else {
            Ok(exit_code::OK)
        };
    }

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
