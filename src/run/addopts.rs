//! Applies config `addopts` flags onto the parsed CLI, keeping CLI precedence.

use std::path::PathBuf;

use crate::cli::{CaptureMode, Cli, ColorWhen, FallbackMode, ImportMode, ShowCapture, TbStyle};

fn cli_has_flag(raw_args: &[String], flag: &str) -> bool {
    let prefix = format!("{flag}=");
    for arg in raw_args {
        if arg == "--" {
            break;
        }
        if arg == flag || arg.starts_with(&prefix) {
            return true;
        }
    }
    false
}

/// `--ds` / `--dc` / `--liveserver` from addopts; a value given on the CLI wins.
fn set_django_value(cli: &mut Cli, flag: &str, value: &str) {
    let slot = match flag {
        "--ds" => &mut cli.ds,
        "--dc" => &mut cli.dc,
        _ => &mut cli.liveserver,
    };
    if slot.is_none() {
        *slot = Some(value.to_string());
    }
}

fn set_split_value(cli: &mut Cli, flag: &str, value: &str) {
    if cli_has_flag(&cli.raw_args, flag) { return; }
    if flag == "--durations-path" {
        cli.durations_path = Some(value.into());
        return;
    }
    let slot = match flag {
        "--splits" => &mut cli.splits,
        "--group" => &mut cli.split_group,
        _ => &mut cli.splitting_algorithm,
    };
    *slot = Some(value.into());
}

/// pytest-recording / pytest-vcr value flags from addopts; a value given on the CLI wins.
/// Returns false for a record mode the plugin rejects, so pytest reports it.
fn set_vcr_value(cli: &mut Cli, flag: &str, value: &str) -> bool {
    const VCR_MODES: &[&str] = &["once", "new_episodes", "none", "all"];
    let (slot, valid) = match flag {
        "--record-mode" => (
            &mut cli.record_mode,
            VCR_MODES.contains(&value) || value == "rewrite",
        ),
        "--allowed-hosts" => (&mut cli.allowed_hosts, true),
        "--vcr-record" => (&mut cli.vcr_record, VCR_MODES.contains(&value)),
        _ => (&mut cli.vcr_record_mode, VCR_MODES.contains(&value)),
    };
    if !valid {
        return false;
    }
    if slot.is_none() {
        *slot = Some(value.to_string());
    }
    true
}

/// Hypothesis value flags from addopts; a value given on the CLI wins. Returns false for a
/// verbosity the plugin rejects, so pytest reports it.
fn set_hypothesis_value(cli: &mut Cli, flag: &str, value: &str) -> bool {
    const VERBOSITY: &[&str] = &["quiet", "normal", "verbose", "debug"];
    let (slot, valid) = match flag {
        "--hypothesis-profile" => (&mut cli.hypothesis_profile, true),
        "--hypothesis-seed" => (&mut cli.hypothesis_seed, true),
        _ => (&mut cli.hypothesis_verbosity, VERBOSITY.contains(&value)),
    };
    if !valid {
        return false;
    }
    if slot.is_none() {
        *slot = Some(value.to_string());
    }
    true
}

fn parse_tb_style(s: &str) -> Option<TbStyle> {
    match s.trim().to_ascii_lowercase().as_str() {
        "short" => Some(TbStyle::Short),
        "long" => Some(TbStyle::Long),
        "line" => Some(TbStyle::Line),
        "no" => Some(TbStyle::No),
        _ => None,
    }
}

fn parse_capture_mode(s: &str) -> Option<CaptureMode> {
    match s.trim().to_ascii_lowercase().as_str() {
        "sys" => Some(CaptureMode::Sys),
        "no" => Some(CaptureMode::No),
        _ => None,
    }
}

fn parse_color_when(s: &str) -> Option<ColorWhen> {
    match s.trim().to_ascii_lowercase().as_str() {
        "auto" => Some(ColorWhen::Auto),
        "yes" => Some(ColorWhen::Yes),
        "no" => Some(ColorWhen::No),
        _ => None,
    }
}

/// Apply recognized pytest `addopts` flags when the user didn't explicitly set them on the CLI.
/// Returns any unrecognized custom option tokens from `addopts` (for `pytest_addoption`).
pub(super) fn apply_addopts(cli: &mut Cli, addopts: &[String]) -> Vec<String> {
    let cli_had_verbosity = cli.verbose > 0 || cli.quiet > 0;
    let cli_had_maxfail = cli.exitfirst || cli.maxfail.is_some();
    let cli_had_capture = cli.no_capture || cli.capture.is_some();
    let cli_had_tb = cli_has_flag(&cli.raw_args, "--tb") || cli.tb != TbStyle::Short;
    let cli_had_color = cli_has_flag(&cli.raw_args, "--color") || cli.color != ColorWhen::Auto;
    let cli_had_reruns = cli_has_flag(&cli.raw_args, "--reruns") || cli.reruns != 0;
    let cli_had_fallback = cli.fallback.is_some() || cli.no_fallback;
    let cli_had_migrations_flag = cli.nomigrations || cli.migrations;
    let cli_had_fast_db_flag = cli.fast_db || cli.no_fast_db;
    let cli_had_fast_pg_flag = cli.fast_pg || cli.no_fast_pg;

    let mut custom_tokens = Vec::new();
    let mut i = 0;
    while i < addopts.len() {
        let tok = addopts[i].as_str();
        match tok {
            "-q" | "--quiet" => {
                if !cli_had_verbosity {
                    cli.quiet = cli.quiet.saturating_add(1);
                }
            }
            "-v" | "--verbose" => {
                if !cli_had_verbosity {
                    cli.verbose = cli.verbose.saturating_add(1);
                }
            }
            "-x" | "--exitfirst" => {
                if !cli_had_maxfail {
                    cli.exitfirst = true;
                }
            }
            "-s" => {
                if !cli_had_capture {
                    cli.no_capture = true;
                }
            }
            "--capture" if i + 1 < addopts.len() => {
                if !cli_had_capture {
                    if let Some(mode) = parse_capture_mode(&addopts[i + 1]) {
                        cli.capture = Some(mode);
                        cli.no_capture = matches!(mode, CaptureMode::No);
                    }
                }
                i += 1;
            }
            _ if tok.starts_with("--capture=") => {
                if !cli_had_capture {
                    if let Some(mode) = parse_capture_mode(&tok["--capture=".len()..]) {
                        cli.capture = Some(mode);
                        cli.no_capture = matches!(mode, CaptureMode::No);
                    }
                }
            }
            "--tb" if i + 1 < addopts.len() => {
                if !cli_had_tb {
                    if let Some(tb) = parse_tb_style(&addopts[i + 1]) {
                        cli.tb = tb;
                    }
                }
                i += 1;
            }
            _ if tok.starts_with("--tb=") => {
                if !cli_had_tb {
                    if let Some(tb) = parse_tb_style(&tok["--tb=".len()..]) {
                        cli.tb = tb;
                    }
                }
            }
            "--color" if i + 1 < addopts.len() => {
                if !cli_had_color {
                    if let Some(c) = parse_color_when(&addopts[i + 1]) {
                        cli.color = c;
                    }
                }
                i += 1;
            }
            _ if tok.starts_with("--color=") => {
                if !cli_had_color {
                    if let Some(c) = parse_color_when(&tok["--color=".len()..]) {
                        cli.color = c;
                    }
                }
            }
            "--durations" if i + 1 < addopts.len() => {
                if cli.durations.is_none() {
                    if let Ok(n) = addopts[i + 1].parse::<usize>() {
                        cli.durations = Some(n);
                    }
                }
                i += 1;
            }
            _ if tok.starts_with("--durations=") => {
                if cli.durations.is_none() {
                    if let Ok(n) = tok["--durations=".len()..].parse::<usize>() {
                        cli.durations = Some(n);
                    }
                }
            }
            "--reruns" if i + 1 < addopts.len() => {
                if !cli_had_reruns {
                    if let Ok(n) = addopts[i + 1].parse::<usize>() {
                        cli.reruns = n;
                    }
                }
                i += 1;
            }
            _ if tok.starts_with("--reruns=") => {
                if !cli_had_reruns {
                    if let Ok(n) = tok["--reruns=".len()..].parse::<usize>() {
                        cli.reruns = n;
                    }
                }
            }
            "--junitxml" | "--junit-xml" if i + 1 < addopts.len() => {
                if cli.junitxml.is_none() {
                    cli.junitxml = Some(PathBuf::from(&addopts[i + 1]));
                }
                i += 1;
            }
            _ if tok.starts_with("--junitxml=") => {
                if cli.junitxml.is_none() {
                    cli.junitxml = Some(PathBuf::from(&tok["--junitxml=".len()..]));
                }
            }
            _ if tok.starts_with("--junit-xml=") => {
                if cli.junitxml.is_none() {
                    cli.junitxml = Some(PathBuf::from(&tok["--junit-xml=".len()..]));
                }
            }
            "--junitprefix" | "--junit-prefix" if i + 1 < addopts.len() => {
                if cli.junit_prefix.is_none() {
                    cli.junit_prefix = Some(addopts[i + 1].clone());
                }
                i += 1;
            }
            _ if tok.starts_with("--junitprefix=") => {
                if cli.junit_prefix.is_none() {
                    cli.junit_prefix = Some(tok["--junitprefix=".len()..].to_string());
                }
            }
            _ if tok.starts_with("--junit-prefix=") => {
                if cli.junit_prefix.is_none() {
                    cli.junit_prefix = Some(tok["--junit-prefix=".len()..].to_string());
                }
            }
            "-o" | "--override-ini" if i + 1 < addopts.len() => {
                cli.override_ini.push(addopts[i + 1].clone());
                i += 1;
            }
            _ if tok.starts_with("-o") && tok.len() > 2 => {
                cli.override_ini.push(tok[2..].to_string());
            }
            _ if tok.starts_with("--override-ini=") => {
                cli.override_ini
                    .push(tok["--override-ini=".len()..].to_string());
            }
            "--ignore" if i + 1 < addopts.len() => {
                cli.ignore.push(PathBuf::from(&addopts[i + 1]));
                i += 1;
            }
            _ if tok.starts_with("--ignore=") => {
                cli.ignore.push(PathBuf::from(&tok["--ignore=".len()..]));
            }
            "--ignore-glob" if i + 1 < addopts.len() => {
                cli.ignore_glob.push(addopts[i + 1].clone());
                i += 1;
            }
            _ if tok.starts_with("--ignore-glob=") => {
                cli.ignore_glob
                    .push(tok["--ignore-glob=".len()..].to_string());
            }
            "--deselect" if i + 1 < addopts.len() => {
                cli.deselect.push(addopts[i + 1].clone());
                i += 1;
            }
            _ if tok.starts_with("--deselect=") => {
                cli.deselect.push(tok["--deselect=".len()..].to_string());
            }
            "--strict-markers" => cli.strict_markers = true,
            "-l" | "--showlocals" => cli.showlocals = true,
            "--sw" | "--stepwise" => cli.stepwise = true,
            "--sw-skip" | "--stepwise-skip" => cli.stepwise_skip = true,
            "--sw-reset" | "--stepwise-reset" => cli.stepwise_reset = true,
            "--setup-show" => cli.setup_show = true,
            "--asyncio-debug" => cli.asyncio_debug = true,
            "--reuse-db" => cli.reuse_db = true,
            "--create-db" => cli.create_db = true,
            "--fail-on-template-vars" => cli.fail_on_template_vars = true,
            // `--nomigrations` / `--migrations`: the CLI wins over addopts (last flag wins in pytest).
            "--nomigrations" | "--no-migrations" => {
                if !cli_had_migrations_flag {
                    cli.nomigrations = true;
                    cli.migrations = false;
                }
            }
            "--migrations" => {
                if !cli_had_migrations_flag {
                    cli.nomigrations = false;
                    cli.migrations = true;
                }
            }
            "--fast-db" => {
                if !cli_had_fast_db_flag {
                    cli.fast_db = true;
                    cli.no_fast_db = false;
                }
            }
            "--no-fast-db" => {
                if !cli_had_fast_db_flag {
                    cli.fast_db = false;
                    cli.no_fast_db = true;
                }
            }
            "--fast-pg" => {
                if !cli_had_fast_pg_flag {
                    cli.fast_pg = true;
                    cli.no_fast_pg = false;
                }
            }
            "--no-fast-pg" => {
                if !cli_had_fast_pg_flag {
                    cli.fast_pg = false;
                    cli.no_fast_pg = true;
                }
            }
            "--ds" | "--dc" | "--liveserver" if i + 1 < addopts.len() => {
                set_django_value(cli, tok, &addopts[i + 1]);
                i += 1;
            }
            _ if tok.starts_with("--ds=")
                || tok.starts_with("--dc=")
                || tok.starts_with("--liveserver=") =>
            {
                let (flag, value) = tok.split_once('=').unwrap_or((tok, ""));
                set_django_value(cli, flag, value);
            }
            "--asyncio-mode" if i + 1 < addopts.len() => {
                if cli.asyncio_mode.is_none() {
                    cli.asyncio_mode = Some(addopts[i + 1].clone());
                }
                i += 1;
            }
            _ if tok.starts_with("--asyncio-mode=") => {
                if cli.asyncio_mode.is_none() {
                    cli.asyncio_mode = Some(tok["--asyncio-mode=".len()..].to_string());
                }
            }
            "--anyio-mode" if i + 1 < addopts.len() => {
                if cli.anyio_mode.is_none() {
                    cli.anyio_mode = Some(addopts[i + 1].clone());
                }
                i += 1;
            }
            _ if tok.starts_with("--anyio-mode=") => {
                if cli.anyio_mode.is_none() {
                    cli.anyio_mode = Some(tok["--anyio-mode=".len()..].to_string());
                }
            }
            "--doctest-modules" => cli.doctest_modules = true,
            "--doctest-ignore-import-errors" => cli.doctest_ignore_import_errors = true,
            "--doctest-continue-on-failure" => cli.doctest_continue_on_failure = true,
            "--doctest-glob" if i + 1 < addopts.len() => {
                cli.doctest_glob.push(addopts[i + 1].clone());
                i += 1;
            }
            _ if tok.starts_with("--doctest-glob=") => {
                cli.doctest_glob
                    .push(tok["--doctest-glob=".len()..].to_string());
            }
            "--doctest-report" if i + 1 < addopts.len() => {
                if cli.doctest_report.is_none() {
                    cli.doctest_report = Some(addopts[i + 1].clone());
                }
                i += 1;
            }
            _ if tok.starts_with("--doctest-report=") => {
                if cli.doctest_report.is_none() {
                    cli.doctest_report = Some(tok["--doctest-report=".len()..].to_string());
                }
            }
            "--lf" | "--last-failed" => cli.last_failed = true,
            "--ff" | "--failed-first" => cli.failed_first = true,
            "--collect-only" | "--co" => cli.collect_only = true,
            "--static-collect" => cli.static_collect = true,
            "--no-cache" => cli.no_cache = true,
            "--no-rewrite" => cli.no_rewrite = true,
            "--cov-branch" => cli.cov_branch = true,
            "--no-cov" => cli.no_cov = true,
            "--testmon" => cli.testmon = true,
            "--testmon-noselect" => cli.testmon_noselect = true,
            "--testmon-nocollect" => cli.testmon_nocollect = true,
            "--testmon-forceselect" => cli.testmon_forceselect = true,
            "--no-testmon" => cli.no_testmon = true,
            "--testmon-singleprocess" => cli.testmon_singleprocess = true,
            "--testmon-env" if i + 1 < addopts.len() => {
                if cli.testmon_env.is_none() {
                    cli.testmon_env = Some(addopts[i + 1].clone());
                }
                i += 1;
            }
            _ if tok.starts_with("--testmon-env=") => {
                if cli.testmon_env.is_none() {
                    cli.testmon_env = Some(tok["--testmon-env=".len()..].to_string());
                }
            }
            "--cov-context" if i + 1 < addopts.len() => {
                if cli.cov_context.is_none() {
                    cli.cov_context = Some(addopts[i + 1].clone());
                }
                i += 1;
            }
            _ if tok.starts_with("--cov-context=") => {
                if cli.cov_context.is_none() {
                    cli.cov_context = Some(tok["--cov-context=".len()..].to_string());
                }
            }
            "--randomly" => cli.randomly = true,
            "--randomly-dont-reorganize" => cli.randomly_dont_reorganize = true,
            "--randomly-dont-reset-seed" => cli.randomly_dont_reset_seed = true,
            "--random-order" => cli.random_order = true,
            "--pdb" => cli.pdb = true,
            "--trace" => cli.trace = true,
            "--disable-warnings" | "--disable-pytest-warnings" => cli.disable_warnings = true,
            "--old-summary" => cli.old_summary = true,
            "--force-sugar" => cli.force_sugar = true,
            "--sugar-no-trace" => cli.sugar_no_trace = true,
            "--rich" => cli.rich = true,
            "--exclude-warning-annotations" => cli.exclude_warning_annotations = true,
            "--sugar-trace-dir" if i + 1 < addopts.len() => {
                cli.sugar_trace_dir = Some(addopts[i + 1].clone());
                i += 1;
            }
            _ if tok.starts_with("--sugar-trace-dir=") => {
                cli.sugar_trace_dir = Some(tok["--sugar-trace-dir=".len()..].to_string());
            }
            "--envfile" if i + 1 < addopts.len() => {
                if cli.envfile.is_none() {
                    cli.envfile = Some(addopts[i + 1].clone());
                }
                i += 1;
            }
            _ if tok.starts_with("--envfile=") => {
                if cli.envfile.is_none() {
                    cli.envfile = Some(tok["--envfile=".len()..].to_string());
                }
            }
            "--hypothesis-show-statistics" => cli.hypothesis_show_statistics = true,
            "--hypothesis-explain" => cli.hypothesis_explain = true,
            "--hypothesis-profile" | "--hypothesis-seed" | "--hypothesis-verbosity"
                if i + 1 < addopts.len() =>
            {
                if !set_hypothesis_value(cli, tok, &addopts[i + 1]) {
                    custom_tokens.push(tok.to_string());
                    custom_tokens.push(addopts[i + 1].clone());
                }
                i += 1;
            }
            _ if tok.starts_with("--hypothesis-profile=")
                || tok.starts_with("--hypothesis-seed=")
                || tok.starts_with("--hypothesis-verbosity=") =>
            {
                let (flag, value) = tok.split_once('=').unwrap_or((tok, ""));
                if !set_hypothesis_value(cli, flag, value) {
                    custom_tokens.push(tok.to_string());
                }
            }
            "--store-durations" => cli.store_durations = true,
            "--clean-durations" => cli.clean_durations = true,
            "--splits" | "--group" | "--splitting-algorithm" | "--durations-path"
                if i + 1 < addopts.len() =>
            {
                set_split_value(cli, tok, &addopts[i + 1]);
                i += 1;
            }
            _ if [
                "--splits=",
                "--group=",
                "--splitting-algorithm=",
                "--durations-path=",
            ]
            .iter()
            .any(|prefix| tok.starts_with(prefix)) =>
            {
                let (flag, value) = tok.split_once('=').unwrap();
                set_split_value(cli, flag, value);
            }
            "--disable-socket" => cli.disable_socket = true,
            "--force-enable-socket" => cli.force_enable_socket = true,
            "--allow-unix-socket" => cli.allow_unix_socket = true,
            "--allow-hosts" if i + 1 < addopts.len() => {
                if cli.allow_hosts.is_none() {
                    cli.allow_hosts = Some(addopts[i + 1].clone());
                }
                i += 1;
            }
            _ if tok.starts_with("--allow-hosts=") => {
                if cli.allow_hosts.is_none() {
                    cli.allow_hosts = Some(tok["--allow-hosts=".len()..].to_string());
                }
            }
            "--block-network" => cli.block_network = true,
            "--allow-private-ips" => cli.allow_private_ips = true,
            "--disable-recording" => cli.disable_recording = true,
            "--disable-vcr" => cli.disable_vcr = true,
            "--record-mode" | "--allowed-hosts" | "--vcr-record" | "--vcr-record-mode"
                if i + 1 < addopts.len() =>
            {
                if !set_vcr_value(cli, tok, &addopts[i + 1]) {
                    custom_tokens.push(tok.to_string());
                    custom_tokens.push(addopts[i + 1].clone());
                }
                i += 1;
            }
            _ if tok.starts_with("--record-mode=")
                || tok.starts_with("--allowed-hosts=")
                || tok.starts_with("--vcr-record=")
                || tok.starts_with("--vcr-record-mode=") =>
            {
                let (flag, value) = tok.split_once('=').unwrap_or((tok, ""));
                if !set_vcr_value(cli, flag, value) {
                    custom_tokens.push(tok.to_string());
                }
            }
            "--no-fallback" => {
                if !cli_had_fallback {
                    cli.no_fallback = true;
                }
            }
            "--fallback" if i + 1 < addopts.len() => {
                if !cli_had_fallback {
                    if let Some(m) = FallbackMode::parse_str(&addopts[i + 1]) {
                        cli.fallback = Some(m);
                    }
                }
                i += 1;
            }
            _ if tok.starts_with("--fallback=") => {
                if !cli_had_fallback {
                    if let Some(m) = FallbackMode::parse_str(&tok["--fallback=".len()..]) {
                        cli.fallback = Some(m);
                    }
                }
            }
            "-p" if i + 1 < addopts.len() => {
                cli.plugins.push(addopts[i + 1].clone());
                i += 1;
            }
            _ if tok.starts_with("-p") && tok.len() > 2 => {
                cli.plugins.push(tok[2..].to_string());
            }
            "--pdbcls" if i + 1 < addopts.len() => {
                if cli.pdbcls.is_none() {
                    cli.pdbcls = Some(addopts[i + 1].clone());
                }
                i += 1;
            }
            _ if tok.starts_with("--pdbcls=") => {
                if cli.pdbcls.is_none() {
                    cli.pdbcls = Some(tok["--pdbcls=".len()..].to_string());
                }
            }
            "-r" if i + 1 < addopts.len() => {
                if cli.report_chars.is_none() {
                    cli.report_chars = Some(addopts[i + 1].clone());
                }
                i += 1;
            }
            _ if tok.starts_with("-r") && tok.len() > 2 => {
                if cli.report_chars.is_none() {
                    cli.report_chars = Some(tok[2..].to_string());
                }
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
            "--import-mode" if i + 1 < addopts.len() => {
                if cli.import_mode.is_none() {
                    if let Some(m) = ImportMode::parse_str(&addopts[i + 1]) {
                        cli.import_mode = Some(m);
                    }
                }
                i += 1;
            }
            _ if tok.starts_with("--import-mode=") => {
                if cli.import_mode.is_none() {
                    if let Some(m) = ImportMode::parse_str(&tok["--import-mode=".len()..]) {
                        cli.import_mode = Some(m);
                    }
                }
            }
            "--show-capture" if i + 1 < addopts.len() => {
                if cli.show_capture.is_none() {
                    if let Some(sc) = ShowCapture::parse_str(&addopts[i + 1]) {
                        cli.show_capture = Some(sc);
                    }
                }
                i += 1;
            }
            _ if tok.starts_with("--show-capture=") => {
                if cli.show_capture.is_none() {
                    if let Some(sc) = ShowCapture::parse_str(&tok["--show-capture=".len()..]) {
                        cli.show_capture = Some(sc);
                    }
                }
            }
            "--log-cli-level" if i + 1 < addopts.len() => {
                if cli.log_cli_level.is_none() {
                    cli.log_cli_level = Some(addopts[i + 1].clone());
                }
                i += 1;
            }
            _ if tok.starts_with("--log-cli-level=") => {
                if cli.log_cli_level.is_none() {
                    cli.log_cli_level = Some(tok["--log-cli-level=".len()..].to_string());
                }
            }
            "--log-cli-format" if i + 1 < addopts.len() => {
                if cli.log_cli_format.is_none() {
                    cli.log_cli_format = Some(addopts[i + 1].clone());
                }
                i += 1;
            }
            _ if tok.starts_with("--log-cli-format=") => {
                if cli.log_cli_format.is_none() {
                    cli.log_cli_format = Some(tok["--log-cli-format=".len()..].to_string());
                }
            }
            "--log-cli-date-format" if i + 1 < addopts.len() => {
                if cli.log_cli_date_format.is_none() {
                    cli.log_cli_date_format = Some(addopts[i + 1].clone());
                }
                i += 1;
            }
            _ if tok.starts_with("--log-cli-date-format=") => {
                if cli.log_cli_date_format.is_none() {
                    cli.log_cli_date_format =
                        Some(tok["--log-cli-date-format=".len()..].to_string());
                }
            }
            "--log-level" if i + 1 < addopts.len() => {
                if cli.log_level.is_none() {
                    cli.log_level = Some(addopts[i + 1].clone());
                }
                i += 1;
            }
            _ if tok.starts_with("--log-level=") => {
                if cli.log_level.is_none() {
                    cli.log_level = Some(tok["--log-level=".len()..].to_string());
                }
            }
            "--log-format" if i + 1 < addopts.len() => {
                if cli.log_format.is_none() {
                    cli.log_format = Some(addopts[i + 1].clone());
                }
                i += 1;
            }
            _ if tok.starts_with("--log-format=") => {
                if cli.log_format.is_none() {
                    cli.log_format = Some(tok["--log-format=".len()..].to_string());
                }
            }
            "--log-date-format" if i + 1 < addopts.len() => {
                if cli.log_date_format.is_none() {
                    cli.log_date_format = Some(addopts[i + 1].clone());
                }
                i += 1;
            }
            _ if tok.starts_with("--log-date-format=") => {
                if cli.log_date_format.is_none() {
                    cli.log_date_format = Some(tok["--log-date-format=".len()..].to_string());
                }
            }
            "-m" if i + 1 < addopts.len() => {
                if cli.mark.is_none() {
                    cli.mark = Some(addopts[i + 1].clone());
                }
                i += 1;
            }
            _ if tok.starts_with("-m") && tok.len() > 2 => {
                if cli.mark.is_none() {
                    cli.mark = Some(tok[2..].to_string());
                }
            }
            "-k" if i + 1 < addopts.len() => {
                if cli.keyword.is_none() {
                    cli.keyword = Some(addopts[i + 1].clone());
                }
                i += 1;
            }
            _ if tok.starts_with("-k") && tok.len() > 2 => {
                if cli.keyword.is_none() {
                    cli.keyword = Some(tok[2..].to_string());
                }
            }
            "--timeout" if i + 1 < addopts.len() => {
                if cli.timeout.is_none() {
                    if let Ok(v) = addopts[i + 1].parse::<f64>() {
                        cli.timeout = Some(v);
                    }
                }
                i += 1;
            }
            _ if tok.starts_with("--timeout=") => {
                if cli.timeout.is_none() {
                    if let Ok(v) = tok["--timeout=".len()..].parse::<f64>() {
                        cli.timeout = Some(v);
                    }
                }
            }
            "--fail-slow" | "--fail-slow-setup" if i + 1 < addopts.len() => {
                set_fail_slow(cli, tok, &addopts[i + 1]);
                i += 1;
            }
            _ if tok.starts_with("--fail-slow=") || tok.starts_with("--fail-slow-setup=") => {
                if let Some((flag, value)) = tok.split_once('=') {
                    set_fail_slow(cli, flag, value);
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
            "--cov-fail-under" if i + 1 < addopts.len() => {
                if cli.cov_fail_under.is_none() {
                    if let Ok(v) = addopts[i + 1].parse::<f64>() {
                        cli.cov_fail_under = Some(v);
                    }
                }
                i += 1;
            }
            _ if tok.starts_with("--cov-fail-under=") => {
                if cli.cov_fail_under.is_none() {
                    if let Ok(v) = tok["--cov-fail-under=".len()..].parse::<f64>() {
                        cli.cov_fail_under = Some(v);
                    }
                }
            }
            "--cov-config" if i + 1 < addopts.len() => {
                if cli.cov_config.is_none() {
                    cli.cov_config = Some(PathBuf::from(&addopts[i + 1]));
                }
                i += 1;
            }
            _ if tok.starts_with("--cov-config=") => {
                if cli.cov_config.is_none() {
                    cli.cov_config = Some(PathBuf::from(&tok["--cov-config=".len()..]));
                }
            }
            "--randomly-seed" if i + 1 < addopts.len() => {
                if cli.randomly_seed.is_none() {
                    cli.randomly_seed = Some(addopts[i + 1].clone());
                }
                i += 1;
            }
            _ if tok.starts_with("--randomly-seed=") => {
                if cli.randomly_seed.is_none() {
                    cli.randomly_seed = Some(tok["--randomly-seed=".len()..].to_string());
                }
            }
            "--random-order-bucket" if i + 1 < addopts.len() => {
                if cli.random_order_bucket.is_none() {
                    cli.random_order_bucket = Some(addopts[i + 1].clone());
                }
                i += 1;
            }
            _ if tok.starts_with("--random-order-bucket=") => {
                if cli.random_order_bucket.is_none() {
                    cli.random_order_bucket =
                        Some(tok["--random-order-bucket=".len()..].to_string());
                }
            }
            "--random-order-seed" if i + 1 < addopts.len() => {
                if cli.random_order_seed.is_none() {
                    cli.random_order_seed = Some(addopts[i + 1].clone());
                }
                i += 1;
            }
            _ if tok.starts_with("--random-order-seed=") => {
                if cli.random_order_seed.is_none() {
                    cli.random_order_seed = Some(tok["--random-order-seed=".len()..].to_string());
                }
            }
            "--maxfail" if i + 1 < addopts.len() => {
                if !cli_had_maxfail && cli.maxfail.is_none() {
                    if let Ok(n) = addopts[i + 1].parse::<usize>() {
                        cli.maxfail = Some(n);
                    }
                }
                i += 1;
            }
            _ if tok.starts_with("--maxfail=") => {
                if !cli_had_maxfail && cli.maxfail.is_none() {
                    if let Ok(n) = tok["--maxfail=".len()..].parse::<usize>() {
                        cli.maxfail = Some(n);
                    }
                }
            }
            "-n" | "--numprocesses" if i + 1 < addopts.len() => {
                if cli.numprocesses.is_none() {
                    cli.numprocesses = Some(addopts[i + 1].clone());
                }
                i += 1;
            }
            _ if tok.starts_with("-n") && tok.len() > 2 => {
                if cli.numprocesses.is_none() {
                    cli.numprocesses = Some(tok[2..].to_string());
                }
            }
            _ if tok.starts_with("--numprocesses=") => {
                if cli.numprocesses.is_none() {
                    cli.numprocesses = Some(tok["--numprocesses=".len()..].to_string());
                }
            }
            "--dist" if i + 1 < addopts.len() => {
                if cli.dist.is_none() {
                    cli.dist = Some(addopts[i + 1].clone());
                }
                i += 1;
            }
            _ if tok.starts_with("--dist=") => {
                if cli.dist.is_none() {
                    cli.dist = Some(tok["--dist=".len()..].to_string());
                }
            }
            "--maxprocesses" if i + 1 < addopts.len() => {
                if cli.maxprocesses.is_none() {
                    cli.maxprocesses = Some(addopts[i + 1].clone());
                }
                i += 1;
            }
            _ if tok.starts_with("--maxprocesses=") => {
                if cli.maxprocesses.is_none() {
                    cli.maxprocesses = Some(tok["--maxprocesses=".len()..].to_string());
                }
            }
            "--shard-id" if i + 1 < addopts.len() => {
                if cli.shard_id.is_none() {
                    cli.shard_id = Some(addopts[i + 1].clone());
                }
                i += 1;
            }
            _ if tok.starts_with("--shard-id=") => {
                if cli.shard_id.is_none() {
                    cli.shard_id = Some(tok["--shard-id=".len()..].to_string());
                }
            }
            "--num-shards" if i + 1 < addopts.len() => {
                if cli.num_shards.is_none() {
                    cli.num_shards = Some(addopts[i + 1].clone());
                }
                i += 1;
            }
            _ if tok.starts_with("--num-shards=") => {
                if cli.num_shards.is_none() {
                    cli.num_shards = Some(tok["--num-shards=".len()..].to_string());
                }
            }
            _ if tok.starts_with('-')
                && !tok.starts_with("--")
                && tok.len() > 2
                && tok[1..]
                    .chars()
                    .all(|c| matches!(c, 'v' | 'q' | 'x' | 's' | 'l')) =>
            {
                for ch in tok[1..].chars() {
                    match ch {
                        'l' => cli.showlocals = true,
                        'v' if !cli_had_verbosity => cli.verbose = cli.verbose.saturating_add(1),
                        'q' if !cli_had_verbosity => cli.quiet = cli.quiet.saturating_add(1),
                        'x' if !cli_had_maxfail => cli.exitfirst = true,
                        's' if !cli_had_capture => cli.no_capture = true,
                        _ => {}
                    }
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

/// `--fail-slow` / `--fail-slow-setup` from addopts; a value given on the CLI wins.
fn set_fail_slow(cli: &mut Cli, flag: &str, value: &str) {
    let slot = if flag == "--fail-slow" {
        &mut cli.fail_slow
    } else {
        &mut cli.fail_slow_setup
    };
    if slot.is_none() {
        *slot = crate::cli::parse_fail_slow_duration(value).ok();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn parse_cli(args: &[&str]) -> Cli {
        let argv: Vec<String> = std::iter::once("kyto")
            .chain(args.iter().copied())
            .map(String::from)
            .collect();
        Cli::parse_from_with_extra_args(&argv).unwrap()
    }

    fn to_strings(items: &[&str]) -> Vec<String> {
        items.iter().map(|s| s.to_string()).collect()
    }

    #[test]
    fn apply_addopts_handles_durations_and_cli_precedence() {
        // `--durations=5` form (including alongside unknown/strict flags like langchain-core)
        let mut cli = parse_cli(&[]);
        let custom = apply_addopts(
            &mut cli,
            &to_strings(&[
                "--snapshot-warn-unused",
                "--strict-markers",
                "--strict-config",
                "--durations=5",
            ]),
        );
        assert_eq!(cli.durations, Some(5));
        assert!(cli.strict_markers);
        assert_eq!(custom, vec!["--snapshot-warn-unused", "--strict-config"]);

        // Space-separated `--durations 10` form
        let mut cli_space = parse_cli(&[]);
        let custom_space = apply_addopts(&mut cli_space, &to_strings(&["--durations", "10"]));
        assert_eq!(cli_space.durations, Some(10));
        assert!(custom_space.is_empty());

        // `--durations=0` (show all durations)
        let mut cli_zero = parse_cli(&[]);
        let custom_zero = apply_addopts(&mut cli_zero, &to_strings(&["--durations=0"]));
        assert_eq!(cli_zero.durations, Some(0));
        assert!(custom_zero.is_empty());

        // CLI `--durations` takes precedence over both `--durations=N` and `--durations N` in addopts
        // without leaking the addopts flag into `custom_tokens`
        let mut cli_override = parse_cli(&["--durations=3"]);
        let custom_override = apply_addopts(
            &mut cli_override,
            &to_strings(&["--durations=5", "--durations", "10"]),
        );
        assert_eq!(cli_override.durations, Some(3));
        assert!(custom_override.is_empty());
    }

    #[test]
    fn apply_addopts_supports_cli_parity_flags_and_preserves_cli_precedence() {
        let mut cli = parse_cli(&[]);
        let custom = apply_addopts(
            &mut cli,
            &to_strings(&[
                "-vvx",
                "--tb",
                "line",
                "--maxfail",
                "4",
                "--capture",
                "no",
                "--color=yes",
                "--junitxml",
                "out/junit.xml",
                "--reruns=2",
                "--lf",
                "--ff",
                "--numprocesses=4",
                "--cov-config=.coveragerc.ci",
                "--log-cli-format=%(message)s",
                "--log-cli-date-format=%H:%M:%S",
                "--log-format=%(levelname)s",
                "--log-date-format=%Y-%m-%d",
                "--no-cache",
                "--no-rewrite",
                "--co",
                "--static-collect",
            ]),
        );
        assert!(custom.is_empty());
        assert_eq!(cli.verbose, 2);
        assert!(cli.exitfirst);
        assert_eq!(cli.maxfail, Some(4));
        assert_eq!(cli.tb, TbStyle::Line);
        assert!(!cli.effective_capture());
        assert_eq!(cli.capture, Some(CaptureMode::No));
        assert_eq!(cli.color, ColorWhen::Yes);
        assert_eq!(cli.junitxml, Some(PathBuf::from("out/junit.xml")));
        assert_eq!(cli.reruns, 2);
        assert!(cli.last_failed);
        assert!(cli.failed_first);
        assert_eq!(cli.numprocesses.as_deref(), Some("4"));
        assert_eq!(cli.cov_config, Some(PathBuf::from(".coveragerc.ci")));
        assert_eq!(cli.log_cli_format.as_deref(), Some("%(message)s"));
        assert_eq!(cli.log_cli_date_format.as_deref(), Some("%H:%M:%S"));
        assert_eq!(cli.log_format.as_deref(), Some("%(levelname)s"));
        assert_eq!(cli.log_date_format.as_deref(), Some("%Y-%m-%d"));
        assert!(cli.no_cache);
        assert!(cli.no_rewrite);
        assert!(cli.collect_only);
        assert!(cli.static_collect);

        // Explicit CLI flags (even when matching defaults) override addopts and never leak
        let mut cli_explicit = parse_cli(&[
            "-q",
            "--tb=short",
            "--color=auto",
            "--reruns=0",
            "--capture=sys",
            "--maxfail=2",
            "-m",
            "unit",
            "--fallback=always",
        ]);
        let custom_explicit = apply_addopts(
            &mut cli_explicit,
            &to_strings(&[
                "-v",
                "--tb",
                "long",
                "--color",
                "no",
                "--reruns",
                "5",
                "-s",
                "--capture=no",
                "-x",
                "--maxfail=9",
                "-m",
                "integration",
                "--no-fallback",
            ]),
        );
        assert!(custom_explicit.is_empty());
        assert_eq!(cli_explicit.quiet, 1);
        assert_eq!(cli_explicit.verbose, 0);
        assert_eq!(cli_explicit.tb, TbStyle::Short);
        assert_eq!(cli_explicit.color, ColorWhen::Auto);
        assert_eq!(cli_explicit.reruns, 0);
        assert!(cli_explicit.effective_capture());
        assert!(!cli_explicit.exitfirst);
        assert_eq!(cli_explicit.maxfail, Some(2));
        assert_eq!(cli_explicit.mark.as_deref(), Some("unit"));
        assert_eq!(cli_explicit.fallback, Some(FallbackMode::Always));
        assert!(!cli_explicit.no_fallback);

        // Async flags in addopts and CLI precedence
        let mut cli_async = parse_cli(&[]);
        let custom_async = apply_addopts(
            &mut cli_async,
            &to_strings(&[
                "--asyncio-mode=auto",
                "--asyncio-debug",
                "--anyio-mode",
                "auto",
            ]),
        );
        assert!(custom_async.is_empty());
        assert_eq!(cli_async.asyncio_mode.as_deref(), Some("auto"));
        assert!(cli_async.asyncio_debug);
        assert_eq!(cli_async.anyio_mode.as_deref(), Some("auto"));

        let mut cli_async_ovr = parse_cli(&["--asyncio-mode=strict", "--anyio-mode=strict"]);
        let custom_async_ovr = apply_addopts(
            &mut cli_async_ovr,
            &to_strings(&["--asyncio-mode=auto", "--anyio-mode=auto"]),
        );
        assert!(custom_async_ovr.is_empty());
        assert_eq!(cli_async_ovr.asyncio_mode.as_deref(), Some("strict"));
        assert_eq!(cli_async_ovr.anyio_mode.as_deref(), Some("strict"));

        // xdist scheduling flags in addopts and CLI precedence
        let mut cli_xdist = parse_cli(&[]);
        let custom_xdist = apply_addopts(
            &mut cli_xdist,
            &to_strings(&["-n", "auto", "--dist=loadscope", "--maxprocesses", "3"]),
        );
        assert!(custom_xdist.is_empty());
        assert_eq!(cli_xdist.numprocesses.as_deref(), Some("auto"));
        assert_eq!(cli_xdist.dist.as_deref(), Some("loadscope"));
        assert_eq!(cli_xdist.maxprocesses.as_deref(), Some("3"));

        let mut cli_xdist_ovr = parse_cli(&["-n", "0", "--dist=loadgroup", "--maxprocesses=2"]);
        let custom_xdist_ovr = apply_addopts(
            &mut cli_xdist_ovr,
            &to_strings(&["-n", "4", "--dist", "loadfile", "--maxprocesses=8"]),
        );
        assert!(custom_xdist_ovr.is_empty());
        assert_eq!(cli_xdist_ovr.numprocesses.as_deref(), Some("0"));
        assert_eq!(cli_xdist_ovr.dist.as_deref(), Some("loadgroup"));
        assert_eq!(cli_xdist_ovr.maxprocesses.as_deref(), Some("2"));

        // pytest-shard flags in addopts and CLI precedence
        let mut cli_shard = parse_cli(&[]);
        let custom_shard = apply_addopts(
            &mut cli_shard,
            &to_strings(&["--shard-id", "1", "--num-shards=3"]),
        );
        assert!(custom_shard.is_empty());
        assert_eq!(cli_shard.shard_id.as_deref(), Some("1"));
        assert_eq!(cli_shard.num_shards.as_deref(), Some("3"));

        let mut cli_shard_ovr = parse_cli(&["--shard-id=2", "--num-shards", "4"]);
        let custom_shard_ovr = apply_addopts(
            &mut cli_shard_ovr,
            &to_strings(&["--shard-id=0", "--num-shards", "8"]),
        );
        assert!(custom_shard_ovr.is_empty());
        assert_eq!(cli_shard_ovr.shard_id.as_deref(), Some("2"));
        assert_eq!(cli_shard_ovr.num_shards.as_deref(), Some("4"));

        // doctest flags in addopts and CLI precedence
        let mut cli_dt = parse_cli(&[]);
        let custom_dt = apply_addopts(
            &mut cli_dt,
            &to_strings(&[
                "--doctest-modules",
                "--doctest-glob=*.rst",
                "--doctest-glob",
                "*.md",
                "--doctest-report=cdiff",
                "--doctest-ignore-import-errors",
                "--doctest-continue-on-failure",
            ]),
        );
        assert!(custom_dt.is_empty());
        assert!(cli_dt.doctest_modules);
        assert_eq!(cli_dt.doctest_glob, vec!["*.rst", "*.md"]);
        assert_eq!(cli_dt.doctest_report.as_deref(), Some("cdiff"));
        assert!(cli_dt.doctest_ignore_import_errors);
        assert!(cli_dt.doctest_continue_on_failure);

        let mut cli_dt_ovr = parse_cli(&["--doctest-report=none", "--doctest-glob=*.txt"]);
        let custom_dt_ovr = apply_addopts(
            &mut cli_dt_ovr,
            &to_strings(&["--doctest-report", "ndiff", "--doctest-glob=*.rst"]),
        );
        assert!(custom_dt_ovr.is_empty());
        assert_eq!(cli_dt_ovr.doctest_report.as_deref(), Some("none"));
        assert_eq!(cli_dt_ovr.doctest_glob, vec!["*.txt", "*.rst"]);
    }

    #[test]
    fn django_flags_from_addopts_keep_cli_precedence() {
        let mut cli = parse_cli(&[]);
        let custom = apply_addopts(
            &mut cli,
            &to_strings(&[
                "--ds=proj.settings",
                "--dc",
                "Dev",
                "--reuse-db",
                "--create-db",
                "--nomigrations",
                "--liveserver=localhost:8081",
                "--fail-on-template-vars",
            ]),
        );
        assert!(custom.is_empty(), "{custom:?}");
        let opts = cli.django_options(false, false, false, false);
        assert_eq!(opts.ds.as_deref(), Some("proj.settings"));
        assert_eq!(opts.dc.as_deref(), Some("Dev"));
        assert!(opts.reuse_db && opts.create_db && opts.nomigrations && opts.fail_on_template_vars);
        assert_eq!(opts.liveserver.as_deref(), Some("localhost:8081"));

        // CLI values win over addopts; `--migrations` on the CLI beats `--nomigrations` in addopts.
        let mut cli_ovr = parse_cli(&[
            "--ds",
            "cli.settings",
            "--migrations",
            "--no-fast-db",
            "--no-fast-pg",
        ]);
        let custom_ovr = apply_addopts(
            &mut cli_ovr,
            &to_strings(&[
                "--ds=ini.settings",
                "--no-migrations",
                "--fast-db",
                "--fast-pg",
            ]),
        );
        assert!(custom_ovr.is_empty());
        let opts = cli_ovr.django_options(false, false, true, true);
        assert_eq!(opts.ds.as_deref(), Some("cli.settings"));
        assert!(!opts.nomigrations);
        assert!(!opts.fast_db);
        assert!(!opts.fast_pg);

        // On the CLI the last of `--nomigrations` / `--migrations` wins, like pytest.
        assert!(
            parse_cli(&["--migrations", "--nomigrations"])
                .django_options(false, false, false, false)
                .nomigrations
        );
        assert!(
            !parse_cli(&["--nomigrations", "--migrations"])
                .django_options(false, false, false, false)
                .nomigrations
        );
        assert!(
            parse_cli(&["--no-fast-db", "--fast-db"])
                .django_options(false, false, false, false)
                .fast_db
        );
        assert!(
            !parse_cli(&["--fast-db", "--no-fast-db"])
                .django_options(false, false, true, false)
                .fast_db
        );
        assert!(
            parse_cli(&["--no-fast-pg", "--fast-pg"])
                .django_options(false, false, false, false)
                .fast_pg
        );
        assert!(
            !parse_cli(&["--fast-pg", "--no-fast-pg"])
                .django_options(false, false, false, true)
                .fast_pg
        );
    }

    #[test]
    fn applies_testmon_and_cov_context_flags_from_addopts() {
        let mut cli = parse_cli(&["--testmon-env", "cli"]);
        let custom = apply_addopts(
            &mut cli,
            &to_strings(&[
                "--testmon",
                "--testmon-forceselect",
                "--testmon-env=ini",
                "--cov-context",
                "test",
                "--cov",
            ]),
        );
        assert!(custom.is_empty(), "{custom:?}");
        assert!(cli.testmon && cli.testmon_forceselect && cli.testmon_requested());
        assert_eq!(cli.testmon_env.as_deref(), Some("cli"));
        assert!(cli.cov_contexts());

        let mut off = parse_cli(&["--no-testmon"]);
        apply_addopts(&mut off, &to_strings(&["--testmon", "--testmon-nocollect"]));
        assert!(off.testmon_nocollect && !off.testmon_requested());
    }

    #[test]
    fn applies_socket_flags_from_addopts_with_cli_precedence() {
        let mut cli = parse_cli(&[]);
        let custom = apply_addopts(
            &mut cli,
            &to_strings(&[
                "--disable-socket",
                "--force-enable-socket",
                "--allow-unix-socket",
                "--allow-hosts",
                "127.0.0.1",
            ]),
        );
        assert!(custom.is_empty(), "{custom:?}");
        assert!(cli.disable_socket && cli.force_enable_socket && cli.allow_unix_socket);
        assert_eq!(cli.allow_hosts.as_deref(), Some("127.0.0.1"));

        // The CLI value wins over addopts.
        let mut cli_ovr = parse_cli(&["--allow-hosts=a"]);
        let custom_ovr = apply_addopts(&mut cli_ovr, &to_strings(&["--allow-hosts=b"]));
        assert!(custom_ovr.is_empty());
        assert_eq!(cli_ovr.allow_hosts.as_deref(), Some("a"));
    }

    #[test]
    fn applies_vcr_flags_from_addopts_with_cli_precedence() {
        let mut cli = parse_cli(&[]);
        let custom = apply_addopts(
            &mut cli,
            &to_strings(&[
                "--record-mode=rewrite",
                "--block-network",
                "--allowed-hosts",
                "localhost,127.0.0.1",
                "--allow-private-ips",
                "--disable-recording",
                "--vcr-record",
                "none",
                "--vcr-record-mode=all",
                "--disable-vcr",
            ]),
        );
        assert!(custom.is_empty(), "{custom:?}");
        assert_eq!(cli.record_mode.as_deref(), Some("rewrite"));
        assert!(cli.block_network && cli.allow_private_ips && cli.disable_recording);
        assert_eq!(cli.allowed_hosts.as_deref(), Some("localhost,127.0.0.1"));
        assert_eq!(cli.vcr_record.as_deref(), Some("none"));
        assert_eq!(cli.vcr_record_mode.as_deref(), Some("all"));
        assert!(cli.disable_vcr);

        // The CLI value wins over addopts.
        let mut cli_ovr = parse_cli(&["--record-mode", "once", "--allowed-hosts=a"]);
        let custom_ovr = apply_addopts(
            &mut cli_ovr,
            &to_strings(&["--record-mode", "all", "--allowed-hosts=b"]),
        );
        assert!(custom_ovr.is_empty());
        assert_eq!(cli_ovr.record_mode.as_deref(), Some("once"));
        assert_eq!(cli_ovr.allowed_hosts.as_deref(), Some("a"));

        // A mode the plugin rejects stays a custom token, so pytest reports it.
        let mut cli_bad = parse_cli(&[]);
        let custom_bad = apply_addopts(
            &mut cli_bad,
            &to_strings(&["--record-mode", "sometimes", "--vcr-record=rewrite"]),
        );
        assert_eq!(
            custom_bad,
            to_strings(&["--record-mode", "sometimes", "--vcr-record=rewrite"])
        );
        assert!(cli_bad.record_mode.is_none() && cli_bad.vcr_record.is_none());
    }

    #[test]
    fn applies_hypothesis_flags_from_addopts_with_cli_precedence() {
        let mut cli = parse_cli(&[]);
        let custom = apply_addopts(
            &mut cli,
            &to_strings(&[
                "--hypothesis-profile",
                "ci",
                "--hypothesis-seed=42",
                "--hypothesis-verbosity",
                "verbose",
                "--hypothesis-show-statistics",
                "--hypothesis-explain",
            ]),
        );
        assert!(custom.is_empty(), "{custom:?}");
        assert_eq!(cli.hypothesis_profile.as_deref(), Some("ci"));
        assert_eq!(cli.hypothesis_seed.as_deref(), Some("42"));
        assert_eq!(cli.hypothesis_verbosity.as_deref(), Some("verbose"));
        assert!(cli.hypothesis_show_statistics && cli.hypothesis_explain);

        // The CLI value wins over addopts.
        let mut cli_ovr = parse_cli(&["--hypothesis-seed", "1"]);
        let custom_ovr = apply_addopts(&mut cli_ovr, &to_strings(&["--hypothesis-seed=2"]));
        assert!(custom_ovr.is_empty());
        assert_eq!(cli_ovr.hypothesis_seed.as_deref(), Some("1"));

        // A verbosity the plugin rejects stays a custom token, so pytest reports it.
        let mut cli_bad = parse_cli(&[]);
        let custom_bad = apply_addopts(&mut cli_bad, &to_strings(&["--hypothesis-verbosity=loud"]));
        assert_eq!(custom_bad, to_strings(&["--hypothesis-verbosity=loud"]));
        assert!(cli_bad.hypothesis_verbosity.is_none());
    }

    #[test]
    fn applies_junit_and_override_ini_flags_from_addopts_with_cli_precedence() {
        let mut cli = parse_cli(&[]);
        let custom = apply_addopts(
            &mut cli,
            &to_strings(&[
                "--junit-xml=from_addopts.xml",
                "--junit-prefix=suite_pfx",
                "-o",
                "a=1",
                "-ob=2",
                "--override-ini=c=3",
            ]),
        );
        assert!(custom.is_empty(), "{custom:?}");
        assert_eq!(cli.junitxml, Some(PathBuf::from("from_addopts.xml")));
        assert_eq!(cli.junit_prefix.as_deref(), Some("suite_pfx"));
        assert_eq!(cli.override_ini, vec!["a=1", "b=2", "c=3"]);

        let mut cli_ovr = parse_cli(&["--junitxml=cli.xml", "--junitprefix=cli_pfx"]);
        let custom_ovr = apply_addopts(
            &mut cli_ovr,
            &to_strings(&["--junit-xml", "addopts.xml", "--junit-prefix=add_pfx"]),
        );
        assert!(custom_ovr.is_empty());
        assert_eq!(cli_ovr.junitxml, Some(PathBuf::from("cli.xml")));
        assert_eq!(cli_ovr.junit_prefix.as_deref(), Some("cli_pfx"));
    }
}
