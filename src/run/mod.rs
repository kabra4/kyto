//! Test-run orchestration: config, fallback checks, discovery, workers, reporting.

mod addopts;
mod collect_only;
mod delegate;
mod fixtures;
mod interrupt;
mod seed;
mod select;
mod stepwise;

pub use interrupt::install_interrupt_handler;

use anyhow::Result;
use std::collections::{BTreeSet, HashSet};
use std::fs;
use std::path::PathBuf;
use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::Instant;

use addopts::apply_addopts;
use collect_only::run_collect_only;
use delegate::fall_back;
use fixtures::run_show_fixtures;
use seed::{random_order_header, resolve_random_order, resolve_randomly_seed};
use select::{apply_static_deselect, static_nodeid_selected};

use crate::cache::{CacheStore, hash_bytes};
use crate::cli::{Cli, FallbackMode, TargetSpec, TbStyle};
use crate::config::KytoConfig;
use crate::coverage::CoverageSession;
use crate::discover::{
    DiscoveryHints, DoctestDiscoveryOptions, IgnoreRules, discover_tests,
    find_initial_conftests_for_addoption,
};
use crate::expr::FilterExpr;
use crate::fallback::{
    FallbackReason, PluginContext, PluginScanResult, check_initial_conftests_fallback,
    check_post_discovery_fallback, check_pre_discovery_fallback, delegate_to_pytest,
    scan_installed_pytest_plugins,
};
use crate::protocol::{DjangoOptions, TestOutcome};
use crate::reporter::{
    GithubAnnotator, JunitOptions, ReportFlags, TerminalReporter, write_junit_xml,
};
use crate::rewrite::rewrite_assertions;
use crate::testmon::TestmonSession;
use crate::worker::{
    WorkerFallbackRequired, WorkerInitError, build_worker_runtime_config, parse_custom_options,
    run_test_modules,
};
use crate::{doctor, exit_code, worker};

static COV_DIR_SEQ: AtomicUsize = AtomicUsize::new(0);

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

    // Apply CLI `-o` / `--override-ini` BEFORE reading `addopts` (matching pytest's
    // `determine_setup`), so `-o addopts=""` or `-o addopts="-x"` overrides config `addopts`.
    if !cli.override_ini.is_empty() {
        if let Err(err_msg) = config.apply_overrides(&cli.override_ini) {
            eprintln!("kyto: error: {err_msg}");
            return Ok(exit_code::USAGE_ERROR);
        }
    }

    let addopts_custom = if !config.addopts.is_empty() {
        // Preserve CLI `-W` / `-o` precedence over `addopts` by putting addopts values first.
        let cli_warnings = std::mem::take(&mut cli.pythonwarnings);
        let cli_overrides = std::mem::take(&mut cli.override_ini);
        let custom = apply_addopts(&mut cli, &config.addopts);
        cli.pythonwarnings.extend(cli_warnings);
        cli.override_ini.extend(cli_overrides);
        custom
    } else {
        Vec::new()
    };

    cli.strict_markers |= config_strict_markers(&config);

    if let Some(ref cov_cfg) = cli.cov_config {
        config.load_coveragerc_fallback(Some(cov_cfg))?;
    }

    let pctx = PluginContext::from_cli_config_and_env(&cli, &config);
    if pctx.is_disabled("warnings") {
        cli.disable_warnings = true;
    }
    if pctx.is_disabled("cov") {
        cli.no_cov = true;
    }
    if pctx.is_disabled("testmon") {
        cli.no_testmon = true;
        cli.testmon = false;
        cli.testmon_noselect = false;
        cli.testmon_nocollect = false;
        cli.testmon_forceselect = false;
    }
    if pctx.is_disabled("randomly") {
        cli.randomly = false;
        cli.randomly_seed = None;
        config.randomly = false;
        config.randomly_seed = None;
    }
    let junitxml_disabled = pctx.is_disabled("junitxml");
    if junitxml_disabled {
        cli.junitxml = None;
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

    if cli.verify && !cli.doctor {
        return crate::verify::run(&cli, resolved_py.as_ref(), fallback_mode);
    }

    // `kyto doctor` runs every check, even when `--fallback=never|always` would skip them.
    let check_fallback = fallback_mode == FallbackMode::Auto || cli.doctor;

    if fallback_mode == FallbackMode::Always && !cli.doctor {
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

    let plugin_scan = if check_fallback {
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

    // Native pytest-dotenv: its `.env` rules join the pytest-env rules that workers apply.
    let dotenv_active = native_plugin_active(
        "pytest-dotenv",
        &config,
        &pctx,
        check_fallback.then_some(&plugin_scan),
        resolved_py.as_ref(),
    );
    if dotenv_active {
        config.apply_dotenv(cli.envfile.as_deref());
    }

    let facts = doctor::Facts {
        config: &config,
        python: resolved_py.as_ref(),
        plugin_scan: &plugin_scan,
        pctx: &pctx,
        mode: fallback_mode,
    };

    if fallback_mode == FallbackMode::Always {
        // Only reached by `kyto doctor`; a real run delegated above.
        let reason = FallbackReason::new("fallback mode set to 'always'");
        return fall_back(&cli, &facts, &reason, &in_pdb);
    }

    // Pre-discovery automatic pytest fallback (explicit `-p`, `PYTEST_PLUGINS`, `required_plugins`,
    // third-party plugin INI/CLI flags, and eager/unknown `pytest11` entry points).
    if check_fallback {
        if let Some(reason) =
            check_pre_discovery_fallback(&cli, &config, &addopts_custom, &pctx, &plugin_scan)
        {
            return fall_back(&cli, &facts, &reason, &in_pdb);
        }
    }

    // `--envfile` needs pytest-dotenv (newer pytest-env has its own); without it, pytest decides.
    if cli.envfile.is_some() && !dotenv_active {
        if check_fallback {
            let reason = FallbackReason::new("--envfile without pytest-dotenv");
            return fall_back(&cli, &facts, &reason, &in_pdb);
        }
        eprintln!("kyto: error: unrecognized arguments: --envfile");
        return Ok(exit_code::USAGE_ERROR);
    }

    // Built-in pytest-recording / pytest-vcr: the installed one runs, and only its flags exist.
    let recording_active = native_plugin_active(
        "pytest-recording",
        &config,
        &pctx,
        check_fallback.then_some(&plugin_scan),
        resolved_py.as_ref(),
    );
    let pytest_vcr_active = native_plugin_active(
        "pytest-vcr",
        &config,
        &pctx,
        check_fallback.then_some(&plugin_scan),
        resolved_py.as_ref(),
    );
    if recording_active && pytest_vcr_active {
        eprintln!(
            "kyto: error: `pytest-recording` is incompatible with `pytest-vcr`. \
             Please, uninstall `pytest-vcr` in order to use `pytest-recording`."
        );
        return Ok(exit_code::INTERNAL_ERROR);
    }
    let mut stray_vcr_flags = Vec::new();
    if !recording_active {
        stray_vcr_flags.extend(cli.recording_flags());
    }
    if !pytest_vcr_active {
        stray_vcr_flags.extend(cli.pytest_vcr_flags());
    }
    if !stray_vcr_flags.is_empty() {
        if check_fallback {
            let reason = FallbackReason::new(format!(
                "{} without its plugin (pytest-recording / pytest-vcr)",
                stray_vcr_flags.join(", ")
            ));
            return fall_back(&cli, &facts, &reason, &in_pdb);
        }
        eprintln!(
            "kyto: error: unrecognized arguments: {}",
            stray_vcr_flags.join(" ")
        );
        return Ok(exit_code::USAGE_ERROR);
    }
    cli.vcr_plugin = if recording_active {
        Some("recording".to_string())
    } else if pytest_vcr_active {
        Some("vcr".to_string())
    } else {
        None
    };

    // Built-in HTTP / time mocking plugins: each installed one runs. With both freezegun
    // plugins installed, pytest-freezer's `freezer` wins.
    // Scan once here when the fallback scan was skipped, not once per plugin.
    let mock_scan = match (check_fallback, resolved_py.as_ref()) {
        (false, Some(py)) if !pctx.autoload_disabled => Some(scan_installed_pytest_plugins(
            &py.path,
            &config.rootdir,
            &config.pythonpath,
            false,
        )),
        _ => None,
    };
    cli.mock_plugins = MOCK_PLUGINS
        .iter()
        .filter(|(dist, module)| {
            native_plugin_active(
                dist,
                &config,
                &pctx,
                mock_scan
                    .as_ref()
                    .or(check_fallback.then_some(&plugin_scan)),
                resolved_py.as_ref(),
            ) || (pctx.autoload_disabled && pctx.is_explicitly_enabled(module))
        })
        .map(|(dist, _)| dist.to_string())
        .collect();
    if cli.mock_plugins.iter().any(|p| p == "pytest-freezer") {
        cli.mock_plugins.retain(|p| p != "pytest-freezegun");
    }

    // Built-in Hypothesis plugin: runs when `hypothesis` is installed; only then its flags exist.
    cli.hypothesis_active = native_plugin_active(
        "hypothesis",
        &config,
        &pctx,
        mock_scan
            .as_ref()
            .or(check_fallback.then_some(&plugin_scan)),
        resolved_py.as_ref(),
    ) || (pctx.autoload_disabled
        && HYPOTHESIS_PLUGIN_NAMES
            .iter()
            .any(|n| pctx.is_explicitly_enabled(n)));
    let stray_hypothesis_flags = if cli.hypothesis_active {
        Vec::new()
    } else {
        cli.hypothesis_flags()
    };
    if !stray_hypothesis_flags.is_empty() {
        if check_fallback {
            let reason = FallbackReason::new(format!(
                "{} without its plugin (hypothesis)",
                stray_hypothesis_flags.join(", ")
            ));
            return fall_back(&cli, &facts, &reason, &in_pdb);
        }
        eprintln!(
            "kyto: error: unrecognized arguments: {}",
            stray_hypothesis_flags.join(" ")
        );
        return Ok(exit_code::USAGE_ERROR);
    }

    // Built-in pytest-socket: runs when installed; only then its flags exist.
    cli.socket_active = native_plugin_active(
        "pytest-socket",
        &config,
        &pctx,
        mock_scan
            .as_ref()
            .or(check_fallback.then_some(&plugin_scan)),
        resolved_py.as_ref(),
    ) || (pctx.autoload_disabled
        && pctx.is_explicitly_enabled("pytest_socket"));
    let stray_socket_flags = if cli.socket_active {
        Vec::new()
    } else {
        cli.socket_flags()
    };
    if !stray_socket_flags.is_empty() {
        if check_fallback {
            let reason = FallbackReason::new(format!(
                "{} without its plugin (pytest-socket)",
                stray_socket_flags.join(", ")
            ));
            return fall_back(&cli, &facts, &reason, &in_pdb);
        }
        eprintln!(
            "kyto: error: unrecognized arguments: {}",
            stray_socket_flags.join(" ")
        );
        return Ok(exit_code::USAGE_ERROR);
    }

    // Built-in pytest-django flags (`-p no:django` turns the plugin off).
    let mut django_opts = cli.django_options(
        pctx.is_disabled("django"),
        pctx.is_explicitly_enabled("django"),
        config.fast_db,
        config.fast_pg,
    );

    // Resolve custom CLI options (`pytest_addoption`) when unknown flags were supplied on CLI or addopts.
    if !cli.pending_custom_tokens.is_empty() || !addopts_custom.is_empty() {
        let initial_scan = find_initial_conftests_for_addoption(&config, &initial_target_paths);

        if check_fallback {
            if let Some(reason) = check_initial_conftests_fallback(&initial_scan, &pctx) {
                return fall_back(&cli, &facts, &reason, &in_pdb);
            }
        }

        if !cli.pending_custom_tokens.is_empty() {
            if !initial_scan.has_addoption {
                let bad: Vec<&str> = cli.extra_args.iter().map(|s| s.as_str()).collect();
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
                &django_opts,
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

    let asyncio_disabled = pctx.is_disabled("asyncio");
    let anyio_disabled = pctx.is_disabled("anyio");
    let xdist_disabled = pctx.is_disabled("xdist");
    let doctest_disabled = pctx.is_disabled("doctest");
    let asyncio_explicitly_enabled = pctx.is_explicitly_enabled("asyncio");
    let anyio_explicitly_enabled = pctx.is_explicitly_enabled("anyio");

    let xdist_plan = match cli.resolve_xdist_plan(xdist_disabled) {
        Ok(p) => p,
        Err(err_msg) => {
            eprintln!("kyto: error: {err_msg}");
            return Ok(exit_code::USAGE_ERROR);
        }
    };

    let doctest_report = match cli.resolve_doctest_report() {
        Ok(r) => r,
        Err(err_msg) => {
            eprintln!("kyto: error: {err_msg}");
            return Ok(exit_code::USAGE_ERROR);
        }
    };

    // pytest-cov's `--cov-context` has one choice.
    if let Some(ctx) = cli.cov_context.as_deref().filter(|c| *c != "test") {
        eprintln!(
            "kyto: error: argument --cov-context: invalid choice: '{ctx}' (choose from 'test')"
        );
        return Ok(exit_code::USAGE_ERROR);
    }

    let junit_options = if cli.junitxml.is_some() {
        match JunitOptions::from_cli_and_config(&cli, &config) {
            Ok(opts) => Some(opts),
            Err(err_msg) => {
                eprintln!("kyto: error: {err_msg}");
                return Ok(exit_code::USAGE_ERROR);
            }
        }
    } else {
        None
    };

    if let Err(err_msg) = validate_async_options(&cli, &config, asyncio_disabled, anyio_disabled) {
        eprintln!("kyto: error: {err_msg}");
        return Ok(exit_code::USAGE_ERROR);
    }

    // pytest-shard: a bad value is a usage error; `id >= total` raises inside its
    // `pytest_collection_modifyitems`, which pytest reports as an internal error.
    let num_shards = match cli.resolve_shard() {
        Ok(s) if s.id >= s.total => {
            eprintln!(
                "kyto: error: --shard-id ({}) must be less than --num-shards ({})",
                s.id, s.total
            );
            return Ok(exit_code::INTERNAL_ERROR);
        }
        Ok(s) => s.total,
        Err(err_msg) => {
            eprintln!("kyto: error: {err_msg}");
            return Ok(exit_code::USAGE_ERROR);
        }
    };
    let sharded = num_shards > 1;
    cli.split = match crate::split::SplitOptions::from_cli(
        &cli,
        pctx.is_disabled("pytest-split") || pctx.is_disabled("pytest_split.plugin"),
    ) {
        Ok(opts) => opts,
        Err(message) => {
            eprintln!("kyto: error: {message}");
            return Ok(exit_code::USAGE_ERROR);
        }
    };
    cli.split.load_durations()?;
    if let Err(err_msg) = resolve_random_order(&mut cli, pctx.is_disabled("random_order")) {
        eprintln!("kyto: error: {err_msg}");
        return Ok(exit_code::USAGE_ERROR);
    }
    let random_order_lines = random_order_header(
        &cli,
        plugin_scan.installed.iter().any(|p| {
            crate::fallback::normalize_plugin_name(&p.dist_name) == "pytest-random-order"
                && !pctx.is_suppressed(&p.entry_point, &p.dist_name)
        }),
    );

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

    let cwd = std::env::current_dir().unwrap_or_else(|_| PathBuf::from("."));
    let ignore_rules = match IgnoreRules::new(&cwd, &cli.ignore, &cli.ignore_glob) {
        Ok(r) => r,
        Err(err) => {
            eprintln!("kyto: invalid --ignore-glob pattern: {err}");
            return Ok(exit_code::USAGE_ERROR);
        }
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

    // Doctor must not overwrite the saved seed that `--randomly-seed=last` replays.
    let randomly_seed = if cli.doctor {
        None
    } else {
        resolve_randomly_seed(&cli, &config, &cache)
    };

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

    let effective_asyncio_mode = cli
        .asyncio_mode
        .as_deref()
        .or(config.asyncio_mode.as_deref());
    let effective_anyio_mode = cli.anyio_mode.as_deref().or(config.anyio_mode.as_deref());
    let async_hints = DiscoveryHints {
        django_tags: django_may_be_active(
            &django_opts,
            &config,
            &plugin_scan,
            &pctx,
            check_fallback,
        ),
        asyncio_auto: !asyncio_disabled && effective_asyncio_mode != Some("strict"),
        anyio_auto: !anyio_disabled && effective_anyio_mode == Some("auto"),
        asyncio_disabled,
        anyio_disabled,
        hypothesis_marks: cli.hypothesis_active,
    };

    let doctest_opts = DoctestDiscoveryOptions {
        enabled: !doctest_disabled,
        modules: !doctest_disabled && cli.doctest_modules,
        globs: if doctest_disabled {
            Vec::new()
        } else {
            cli.doctest_glob.clone()
        },
    };

    // pytest-shard filters before `-k` / `-m` / `--deselect`, so only items in this shard count
    // as deselected. When sharded, the worker applies all of them in that order.
    let (static_k, static_m) = if sharded {
        (None, None)
    } else {
        (k_expr.as_ref(), m_expr.as_ref())
    };
    let disc_start = Instant::now();
    let mut discovery = match discover_tests(
        &config,
        &cli.targets,
        static_k,
        static_m,
        lf_filter,
        &ignore_rules,
        async_hints,
        &doctest_opts,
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
    if !sharded {
        apply_static_deselect(&mut discovery, &cli.deselect);
    }
    if cli.strict_markers {
        // Only the worker knows markers registered in `pytest_configure`, so modules with an
        // unregistered static marker must be imported, even for `--collect-only`.
        let registered = registered_markers(&config, &cli);
        for m in &mut discovery.modules {
            if m.items
                .iter()
                .flat_map(|it| &it.markers)
                .any(|mk| !registered.contains(mk.as_str()))
            {
                m.needs_runtime_collection = true;
            }
        }
    }

    // Debug helper: --show-rewrite prints Rust-rewritten Python for discovered files.
    if cli.show_rewrite && !cli.doctor {
        for m in &discovery.modules {
            if !m.kind.has_python_tests() {
                continue;
            }
            println!("# === {} ===", m.rel_path);
            let src = fs::read_to_string(&m.abs_path)?;
            println!("{}", rewrite_assertions(&src));
        }
        return Ok(exit_code::OK);
    }

    // Post-discovery automatic pytest fallback (AST `pytest_plugins`, unsupported conftest hooks,
    // unsupported built-in fixtures, and Tier-2 dormant plugins activated by discovered tests/config).
    if check_fallback {
        if let Some(reason) = check_post_discovery_fallback(
            &cli,
            &config,
            &addopts_custom,
            &discovery.fallback_signals,
            &pctx,
            &plugin_scan,
        ) {
            return fall_back(&cli, &facts, &reason, &in_pdb);
        }
    }

    if cli.doctor {
        if resolved_py.is_none() {
            if let Err(err) =
                worker::resolve_python_executable(cli.python.as_deref(), &config.rootdir)
            {
                let msg = format!("{err:#}");
                return Ok(doctor::report(&facts, doctor::Verdict::Broken(&msg)));
            }
        }
        let mut tests = 0usize;
        let mut runtime_files = 0usize;
        for m in &discovery.modules {
            if m.needs_runtime_collection {
                runtime_files += 1;
                continue;
            }
            for item in &m.items {
                tests += item
                    .static_nodeids()
                    .iter()
                    .filter(|nid| {
                        static_nodeid_selected(m, item, nid, k_expr.as_ref(), &cli.deselect)
                    })
                    .count();
            }
        }
        let verdict = doctor::Verdict::Native {
            tests,
            files: discovery.modules.len(),
            runtime_files,
        };
        return Ok(doctor::report(&facts, verdict));
    }

    let fallback_auto = fallback_mode == FallbackMode::Auto;
    let suppressed_plugins = pctx.suppressed_list();
    let anyio_active_in_suite = !anyio_disabled
        && (effective_anyio_mode.is_some()
            || discovery.fallback_signals.markers.contains("anyio")
            || discovery
                .fallback_signals
                .requested_fixtures
                .contains("anyio_backend")
            || discovery
                .fallback_signals
                .defined_fixtures
                .contains("anyio_backend")
            || discovery
                .fallback_signals
                .requested_fixtures
                .contains("anyio_backend_name")
            || discovery
                .fallback_signals
                .requested_fixtures
                .contains("anyio_backend_options"));

    if cli.fixtures {
        return run_show_fixtures(
            &cli,
            &config,
            resolved_py.as_ref(),
            plugin_scan.pytest_detected,
            fallback_auto,
            &suppressed_plugins,
            anyio_active_in_suite,
            asyncio_disabled,
            anyio_disabled,
            asyncio_explicitly_enabled,
            anyio_explicitly_enabled,
            xdist_plan,
            xdist_disabled,
            doctest_report,
            doctest_disabled,
            &django_opts,
            &discovery,
            &cache,
            &interrupted,
            &in_pdb,
        );
    }

    // Built-in pytest-testmon: deselect the tests no change can affect.
    let mut testmon = {
        let py = match &resolved_py {
            Some(r) => r.path.clone(),
            None => worker::resolve_python_executable(cli.python.as_deref(), &config.rootdir)
                .unwrap_or_else(|_| PathBuf::from("python3")),
        };
        let rescan;
        let site_packages = if plugin_scan.site_packages.is_empty() && cli.testmon_requested() {
            rescan = scan_installed_pytest_plugins(&py, &config.rootdir, &config.pythonpath, true);
            &rescan.site_packages
        } else {
            &plugin_scan.site_packages
        };
        TestmonSession::start(&cli, &config, &py, site_packages)?
    };
    if let Some(tm) = testmon.as_mut() {
        if cli.quiet > 0
            && let Some(why) = tm.auto_noselect_reason
        {
            eprintln!(
                "kyto: testmon is not deselecting anything because {why}; \
                 add --testmon-forceselect to run only affected tests"
            );
        }
        tm.apply_selection(&mut discovery);
        tm.prioritize(&mut discovery);
    }
    let testmon_header: Vec<String> = testmon.iter().map(|tm| tm.header.clone()).collect();

    let stepwise_plan = if cli.stepwise_enabled() {
        Some(stepwise::prepare(&cli, &cache, &mut discovery))
    } else {
        None
    };

    // --collect-only mode
    if cli.collect_only {
        let result = run_collect_only(
            &cli,
            &config,
            resolved_py.as_ref(),
            plugin_scan.pytest_detected,
            fallback_auto,
            &suppressed_plugins,
            anyio_active_in_suite,
            asyncio_disabled,
            anyio_disabled,
            asyncio_explicitly_enabled,
            anyio_explicitly_enabled,
            xdist_plan,
            xdist_disabled,
            doctest_report,
            doctest_disabled,
            &django_opts,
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
        cli.split.store(&[])?;
        return result;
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

    let has_controller_hooks = !discovery.all_conftests.is_empty()
        && (discovery.has_addoption_hook
            || discovery.has_configure_hook
            || discovery.has_session_hooks
            || discovery.has_logreport_hook
            || discovery.has_terminal_summary_hook
            || discovery.has_report_header_hook);

    if discovery.modules.is_empty() && !has_controller_hooks {
        cli.split.store(&[])?;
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
            xdist_plan.workers,
            xdist_plan
                .distributed
                .then(|| xdist_plan.dist_mode.as_str()),
            !cli.no_rewrite,
            discovery.total_files_scanned,
            discovery.cache_hits,
            discovery_dur,
            randomly_seed,
            &random_order_lines
                .iter()
                .chain(&testmon_header)
                .cloned()
                .collect::<Vec<_>>(),
        );
        let empty_elapsed = total_start.elapsed();
        reporter.print_final_summary(
            &[],
            0,
            discovery.static_deselected_count,
            empty_elapsed,
            false,
            interrupted.load(Ordering::SeqCst),
        );
        if let (Some(xml_path), Some(jopts)) = (&cli.junitxml, &junit_options) {
            write_junit_xml(xml_path, &[], &[], empty_elapsed, jopts)?;
        }
        // Every test unaffected: a testmon run with nothing to do passes.
        let testmon_deselected_all = testmon.as_ref().is_some_and(|tm| tm.deselected_any(0));
        if let Some(tm) = testmon.take() {
            let _ = tm.finish(&[], &HashSet::new());
        }
        return Ok(if interrupted.load(Ordering::SeqCst) {
            exit_code::INTERRUPTED_OR_ERROR
        } else if testmon_deselected_all {
            exit_code::OK
        } else {
            exit_code::NO_TESTS_COLLECTED
        });
    }

    // Set up coverage session & shard directory if `--cov` is enabled
    let cov_session: Option<CoverageSession> = if cli.coverage_enabled() {
        let seq = COV_DIR_SEQ.fetch_add(1, Ordering::Relaxed);
        let shard_dir =
            std::env::temp_dir().join(format!("kyto_cov_{}_{}", std::process::id(), seq));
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

    let use_session_mode = !xdist_plan.distributed
        && (cli.split.splits.is_some()
            || discovery.has_collection_modifyitems_hook
            || discovery.has_session_hooks
            || discovery.has_configure_hook
            || discovery.has_makereport_hook
            || discovery.has_logreport_hook
            || discovery.has_terminal_summary_hook
            || discovery.has_report_header_hook
            || discovery.has_scoped_parametrized_fixture
            || cli.interactive_debugger_enabled()
            || (randomly_seed.is_some() && !cli.randomly_dont_reorganize)
            || cli.random_order_shuffles());

    let python_exe = match &resolved_py {
        Some(r) => r.path.clone(),
        None => worker::resolve_python_executable(cli.python.as_deref(), &config.rootdir)?,
    };

    let mut timings = cache.load_timings();
    let xdist_plan = worker::cap_auto_workers(xdist_plan, &discovery.modules, num_shards, &timings);

    let django_active_for_turbo = !django_opts.disabled
        && (async_hints.django_tags
            || std::env::var_os("DJANGO_SETTINGS_MODULE").is_some_and(|v| !v.is_empty())
            || config
                .env
                .iter()
                .any(|r| r.key == "DJANGO_SETTINGS_MODULE" && !r.unset && !r.value.is_empty()));

    if django_opts.fast_db && django_active_for_turbo {
        django_opts.schema_hash = Some(worker::compute_django_schema_hash(
            &config.rootdir,
            &config.norecursedirs,
            config.config_source.as_deref(),
            django_opts.ds.as_deref(),
            django_opts.dc.as_deref(),
            django_opts.nomigrations,
        ));
    }

    let _fast_pg_guard = if django_opts.fast_pg && django_active_for_turbo {
        match worker::ensure_fast_pg_sidecar(&config.rootdir) {
            Ok(handle) => {
                django_opts.fast_pg_socket_dir =
                    Some(handle.info.socket_dir.to_string_lossy().to_string());
                django_opts.fast_pg_port = Some(handle.info.port);
                django_opts.fast_pg_user = Some(handle.info.user.clone());
                Some(handle)
            }
            Err(err) => {
                if cli.quiet < 2 {
                    eprintln!(
                        "kyto: warning: --fast-pg: {err:#}; falling back to configured database"
                    );
                }
                None
            }
        }
    } else {
        None
    };

    let mut runtime_cfg = build_worker_runtime_config(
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
        anyio_active_in_suite,
        asyncio_disabled,
        anyio_disabled,
        asyncio_explicitly_enabled,
        anyio_explicitly_enabled,
        xdist_plan,
        xdist_disabled,
        doctest_report,
        doctest_disabled,
        django_opts.clone(),
    )?;
    runtime_cfg.stepwise_start = stepwise_plan.as_ref().and_then(|p| p.start.clone());
    runtime_cfg.junitxml_disabled = junitxml_disabled;
    runtime_cfg.has_collection_modifyitems_hook = discovery.has_collection_modifyitems_hook;
    runtime_cfg.has_ignore_collect_hook = discovery.has_ignore_collect_hook;
    runtime_cfg.has_scoped_parametrized_fixture = discovery.has_scoped_parametrized_fixture;
    runtime_cfg.has_controller_hooks = has_controller_hooks;
    if let Some(tm) = &testmon {
        runtime_cfg.testmon_shard_dir = tm.collect.then(|| tm.shard_dir.clone()).flatten();
        runtime_cfg.testmon_deselect = tm.runtime_deselect();
    }

    let report_flags = ReportFlags::from_chars(cli.report_chars.as_deref(), cli.disable_warnings);
    let reporter = TerminalReporter::new(
        cli.color,
        cli.verbose,
        cli.quiet,
        xdist_plan.distributed && xdist_plan.workers > 1,
        cli.effective_show_capture(),
        report_flags,
    );

    let dist_label = xdist_plan
        .distributed
        .then(|| xdist_plan.dist_mode.as_str());
    let run_outcome = match run_test_modules(
        &runtime_cfg,
        &discovery.modules,
        &cache,
        &timings,
        Arc::clone(&interrupted),
        Arc::clone(&in_pdb),
        |report_header, actual_workers| {
            // Plugin header lines print after conftest ones (pytest calls the hook LIFO).
            let report_header: Vec<String> = report_header
                .iter()
                .chain(&random_order_lines)
                .chain(&testmon_header)
                .cloned()
                .collect();
            reporter.set_parallel(actual_workers > 1);
            reporter.print_header(
                &config.rootdir,
                config.config_source.as_deref(),
                &runtime_cfg.python_exe,
                actual_workers,
                dist_label,
                runtime_cfg.rewrite,
                discovery.total_files_scanned,
                discovery.cache_hits,
                discovery_dur,
                randomly_seed,
                &report_header,
            );
            if let Some(plan) = stepwise_plan.as_ref().filter(|_| cli.quiet == 0) {
                println!("stepwise: {}", plan.status);
            }
        },
        |recs| {
            reporter.on_test_results(recs);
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
    cli.split.store(&run_outcome.results)?;
    if let Some(annotator) =
        github_annotator(&cli, &config, &pctx, &plugin_scan, resolved_py.as_ref())
    {
        annotator.emit(&run_outcome.results, &run_outcome.warnings);
    }
    reporter.print_failures(&run_outcome.results);
    reporter.print_passes_output(&run_outcome.results);
    reporter.print_warnings_summary(&run_outcome.warnings);
    // pytest prints `pytest_terminal_summary` output after the warnings, before durations.
    print!("{}", run_outcome.terminal_summary);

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
    let lf_active = lf_filter.is_some();
    if !cli.no_cache {
        let updated_failed: Vec<String> = if lf_active {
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

    if let Some(plan) = stepwise_plan.as_ref().filter(|_| !cli.no_cache) {
        stepwise::save(&cli, &cache, plan, &run_outcome.results);
    }

    let testmon_deselected_all = testmon
        .as_ref()
        .is_some_and(|tm| tm.deselected_any(run_outcome.runtime_deselected));
    if let Some(tm) = testmon.take() {
        // Files that ran in full: a known test of theirs with no result is gone.
        let narrowed = run_outcome.interrupted
            || run_outcome.hit_maxfail
            || k_expr.is_some()
            || m_expr.is_some()
            || lf_active
            || stepwise_plan.is_some()
            || !cli.deselect.is_empty()
            || sharded
            || discovery.has_collection_modifyitems_hook;
        let complete_files: HashSet<&str> = if narrowed {
            HashSet::new()
        } else {
            discovery
                .modules
                .iter()
                .filter(|m| m.parse_error.is_none() && m.node_selectors.is_empty())
                .map(|m| m.rel_path.as_str())
                .collect()
        };
        if let Err(err) = tm.finish(&run_outcome.results, &complete_files) {
            eprintln!("kyto: warning: testmon: could not save data: {err:#}");
        }
    }

    if !cli.no_cache {
        let full_file_filter_clean = !run_outcome.interrupted
            && !run_outcome.hit_maxfail
            && k_expr.is_none()
            && m_expr.is_none()
            && !lf_active
            && stepwise_plan.is_none()
            && cli.deselect.is_empty()
            && !sharded
            && cli.split.splits.is_none()
            && !discovery.has_collection_modifyitems_hook
            && !discovery.has_ignore_collect_hook;
        let complete_files: HashSet<&str> = if full_file_filter_clean {
            discovery
                .modules
                .iter()
                .filter(|m| m.parse_error.is_none() && m.node_selectors.is_empty())
                .map(|m| m.rel_path.as_str())
                .collect()
        } else {
            HashSet::new()
        };
        if timings.record_run(&run_outcome.results, &complete_files) {
            let _ = cache.save_timings(&timings);
        }
    }

    // Write JUnit XML if requested
    if let (Some(xml_path), Some(jopts)) = (&cli.junitxml, &junit_options) {
        write_junit_xml(
            xml_path,
            &run_outcome.results,
            &run_outcome.testsuite_properties,
            total_elapsed,
            jopts,
        )?;
    }

    if run_outcome.interrupted {
        return Ok(exit_code::INTERRUPTED_OR_ERROR);
    }
    if let Some(code) = run_outcome.exitstatus_override {
        return Ok(code);
    }
    let non_subtest_count = run_outcome.results.iter().filter(|r| !r.is_subtest).count();
    if non_subtest_count == 0 {
        // pytest-testmon turns "no tests collected" into success when it deselected them.
        return Ok(if testmon_deselected_all {
            exit_code::OK
        } else {
            exit_code::NO_TESTS_COLLECTED
        });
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

/// `strict_markers` from config; unset falls back to `strict`, as in pytest.
fn config_strict_markers(config: &KytoConfig) -> bool {
    let get = |key: &str| {
        config.ini_values.get(key).and_then(|v| match v {
            serde_json::Value::Bool(b) => Some(*b),
            serde_json::Value::String(s) => Some(matches!(
                s.trim().to_ascii_lowercase().as_str(),
                "1" | "true" | "yes" | "on"
            )),
            _ => None,
        })
    };
    get("strict_markers")
        .or_else(|| get("strict"))
        .unwrap_or(false)
}

/// Marker names known without importing anything: config `markers` plus pytest's own and
/// those of plugins kyto implements (the VCR marks only while that plugin runs).
fn registered_markers<'a>(config: &'a KytoConfig, cli: &Cli) -> HashSet<&'a str> {
    let mut set: HashSet<&str> = BUILTIN_MARKERS.iter().copied().collect();
    if cli.hypothesis_active {
        set.insert("hypothesis");
    }
    if cli.socket_active {
        set.extend(["disable_socket", "enable_socket", "allow_hosts"]);
    }
    for plugin in &cli.mock_plugins {
        set.extend(match plugin.as_str() {
            "pytest-responses" => &["withoutresponses"][..],
            "respx" => &["respx"],
            "time-machine" => &["time_machine"],
            "pytest-freezer" | "pytest-freezegun" => &["freeze_time"],
            _ => &[],
        });
    }
    match cli.vcr_plugin.as_deref() {
        Some("recording") => {
            set.extend(["vcr", "block_network", "default_cassette", "allowed_hosts"]);
        }
        Some(_) => {
            set.insert("vcr");
        }
        None => {}
    }
    for line in &config.markers {
        let name = line.split(':').next().unwrap_or(line);
        let name = name.split('(').next().unwrap_or(name).trim();
        if !name.is_empty() {
            set.insert(name);
        }
    }
    set
}

fn validate_async_options(
    cli: &Cli,
    config: &KytoConfig,
    asyncio_disabled: bool,
    anyio_disabled: bool,
) -> std::result::Result<(), String> {
    const VALID_SCOPES: &[&str] = &["function", "class", "module", "package", "session"];
    if !asyncio_disabled {
        if let Some(mode) = cli
            .asyncio_mode
            .as_deref()
            .or(config.asyncio_mode.as_deref())
            && !matches!(mode, "auto" | "strict")
        {
            return Err(format!(
                "{mode:?} is not a valid asyncio_mode. Valid modes: auto, strict."
            ));
        }
        if let Some(scope) = config.asyncio_default_fixture_loop_scope.as_deref()
            && scope != "fixture-scope"
            && !VALID_SCOPES.contains(&scope)
        {
            return Err(format!(
                "{scope:?} is not a valid asyncio_default_fixture_loop_scope. Valid scopes are: {}.",
                VALID_SCOPES.join(", ")
            ));
        }
        if let Some(scope) = config.asyncio_default_test_loop_scope.as_deref()
            && !VALID_SCOPES.contains(&scope)
        {
            return Err(format!(
                "{scope:?} is not a valid asyncio_default_test_loop_scope. Valid scopes are: {}.",
                VALID_SCOPES.join(", ")
            ));
        }
    }
    if !anyio_disabled
        && let Some(mode) = cli.anyio_mode.as_deref().or(config.anyio_mode.as_deref())
        && !matches!(mode, "auto" | "strict")
    {
        return Err(format!(
            "{mode:?} is not a valid anyio_mode. Valid modes: auto, strict."
        ));
    }
    Ok(())
}

/// Keep in sync with `_BUILTIN_MARKERS` in the worker's `marks.py`.
const BUILTIN_MARKERS: &[&str] = &[
    "filterwarnings",
    "skip",
    "skipif",
    "xfail",
    "parametrize",
    "usefixtures",
    "tryfirst",
    "trylast",
    "timeout",
    "flaky",
    "no_cover",
    "asyncio",
    "anyio",
    "xdist_group",
    "fail_slow",
    "fail_slow_setup",
    "random_order",
];

/// Native `pytest-github-actions-annotate-failures`: active inside GitHub Actions when the plugin
/// is installed and not disabled (`-p no:...`), as with pytest.
fn github_annotator(
    cli: &Cli,
    config: &KytoConfig,
    pctx: &PluginContext,
    scan: &PluginScanResult,
    python: Option<&worker::ResolvedPython>,
) -> Option<GithubAnnotator> {
    const DIST: &str = "pytest-github-actions-annotate-failures";
    let annotator = GithubAnnotator::from_env(
        &config.rootdir,
        cli.exclude_warning_annotations,
        matches!(cli.tb, TbStyle::Long | TbStyle::Short),
    )?;
    if pctx.autoload_disabled {
        return pctx.is_explicitly_enabled(DIST).then_some(annotator);
    }
    let rescan;
    let scan = if scan.installed.is_empty() {
        // `--fallback=never` skips the plugin scan; it is a cheap file walk, so run it here.
        let py = python?;
        rescan =
            scan_installed_pytest_plugins(&py.path, &config.rootdir, &config.pythonpath, false);
        &rescan
    } else {
        scan
    };
    scan.installed
        .iter()
        .any(|p| {
            crate::fallback::normalize_plugin_name(&p.dist_name) == DIST
                && !pctx.is_suppressed(&p.entry_point, &p.dist_name)
        })
        .then_some(annotator)
}

/// Whether the built-in pytest-django plugin may run (the worker makes the final call).
/// Without a plugin scan (`--fallback=never`), assume it may.
fn django_may_be_active(
    opts: &DjangoOptions,
    config: &KytoConfig,
    scan: &PluginScanResult,
    pctx: &PluginContext,
    scanned: bool,
) -> bool {
    if opts.disabled {
        return false;
    }
    let configured = opts.explicitly_enabled
        || opts.ds.is_some()
        || opts.dc.is_some()
        || ["DJANGO_SETTINGS_MODULE", "DJANGO_CONFIGURATION"]
            .iter()
            .any(|k| {
                config
                    .ini_values
                    .get(*k)
                    .is_some_and(|v| v.as_str() != Some(""))
            });
    let installed = !pctx.autoload_disabled
        && (!scanned
            || scan
                .installed
                .iter()
                .any(|p| p.dist_name.eq_ignore_ascii_case("pytest-django")));
    configured || installed
}

/// `-p` names that load the Hypothesis plugin (entry point and module).
const HYPOTHESIS_PLUGIN_NAMES: &[&str] = &["hypothesispytest", "_hypothesis_pytestplugin"];

/// Built-in HTTP / time mocking plugins: (normalized distribution name, `-p` module name).
/// Keep in sync with `MOCK_PLUGINS` in the worker's `mock_plugins.py`.
const MOCK_PLUGINS: &[(&str, &str)] = &[
    ("pytest-responses", "pytest_responses"),
    ("requests-mock", "requests_mock.contrib._pytest_plugin"),
    ("respx", "respx.plugin"),
    ("time-machine", "time_machine"),
    ("pytest-freezer", "pytest_freezer"),
    ("pytest-freezegun", "pytest_freezegun"),
];

/// True when the `pytest11` plugin `dist` is installed and not disabled (`-p no:...`), so pytest
/// would load it. `scan` is `None` when the fallback scan was skipped (`--fallback=never`).
fn native_plugin_active(
    dist: &str,
    config: &KytoConfig,
    pctx: &PluginContext,
    scan: Option<&PluginScanResult>,
    python: Option<&worker::ResolvedPython>,
) -> bool {
    if pctx.autoload_disabled {
        return pctx.is_explicitly_enabled(dist);
    }
    let rescan;
    let scan = match scan {
        Some(scan) => scan,
        None => {
            let Some(py) = python else { return false };
            rescan =
                scan_installed_pytest_plugins(&py.path, &config.rootdir, &config.pythonpath, false);
            &rescan
        }
    };
    scan.installed.iter().any(|p| {
        crate::fallback::normalize_plugin_name(&p.dist_name) == dist
            && !pctx.is_suppressed(&p.entry_point, &p.dist_name)
    })
}
