//! Pre- and post-discovery checks that decide whether to fall back to `pytest`.

use super::{
    DormantPluginSpec, FallbackReason, PluginContext, PluginScanResult, PluginTier,
    classify_plugin, find_dormant_spec, is_builtin_supported_plugin, strip_requirement_specifier,
};
use crate::cli::Cli;
use crate::config::KytoConfig;
use crate::discover::{DiscoveryFallbackSignals, InitialConftestScan};

/// Check known unsupported pytest / third-party plugin CLI flags.
/// Returns `Some((plugin_ids, label))`.
/// Does NOT trigger on arbitrary unknown flags (which may belong to `pytest_addoption` or be typos).
fn match_unsupported_cli_flag(flag: &str) -> Option<(&'static [&'static str], &'static str)> {
    let name = flag.split('=').next().unwrap_or(flag);
    match name {
        // Unsupported pytest core features. Some flags below (`--ignore`, `--deselect`, `-l`,
        // `-o`, `--override-ini`, `--sw`, `--fixtures`, `--setup-show`, `--doctest-modules`,
        // `--doctest-glob`, `--doctest-continue-on-failure`, `--doctest-ignore-import-errors`,
        // `--doctest-report`) are native kyto flags: clap parses them, so they never reach this
        // list from the CLI or `addopts`. They still arrive here from `PYTEST_ADDOPTS`, which kyto
        // does not apply, so pytest must run them. `--doctest-cython` belongs to `pytest-cython`
        // and always falls back.
        "--doctest-modules"
        | "--doctest-glob"
        | "--doctest-continue-on-failure"
        | "--doctest-ignore-import-errors"
        | "--doctest-report" => Some((&["doctest"], "doctest mode")),
        "--doctest-cython" => Some((&["pytest-cython", "cython"], "pytest-cython doctest mode")),
        "--fixtures" | "--funcargs" | "--fixtures-per-test" => {
            Some((&[], "pytest fixture listing"))
        }
        "--markers" => Some((&[], "pytest marker listing")),
        "--setup-only" | "--setup-show" | "--setup-plan" => {
            Some((&["setuponly"], "pytest setup introspection"))
        }
        "--stepwise" | "--sw" | "--stepwise-skip" | "--sw-skip" | "--stepwise-reset"
        | "--sw-reset" => Some((&["stepwise"], "pytest stepwise mode")),
        "--runxfail" => Some((&[], "--runxfail")),
        "--ignore" | "--ignore-glob" => Some((&[], "pytest --ignore filtering")),
        "--deselect" => Some((&[], "pytest --deselect filtering")),
        "-l" | "--showlocals" => Some((&[], "pytest --showlocals")),
        "-o" | "--override-ini" => Some((&[], "pytest --override-ini")),
        "--pyargs" => Some((&[], "pytest --pyargs")),
        "--noconftest" | "--confcutdir" => Some((&[], "pytest conftest selection")),
        "--basetemp" => Some((&[], "pytest --basetemp")),
        "--nf" | "--new-first" => Some((&[], "pytest --new-first")),
        "--lfnf" | "--last-failed-no-failures" => Some((&[], "pytest --lfnf")),
        "--cache-clear" | "--cache-show" => Some((&[], "pytest cache management")),
        "--continue-on-collection-errors" => Some((&[], "pytest --continue-on-collection-errors")),
        "--assert" => Some((&[], "pytest --assert mode")),
        "--full-trace" => Some((&[], "pytest --full-trace")),
        "--durations-min" => Some((&[], "pytest --durations-min")),
        // Native xdist flags (parsed by clap/addopts; only arrive here from PYTEST_ADDOPTS)
        "--dist" | "--maxprocesses" => {
            Some((&["xdist", "pytest-xdist"], "pytest-xdist scheduling"))
        }
        // Unsupported xdist / forked flags
        "--tx" | "--rsyncdir" | "--looponfail" => Some((
            &["xdist", "pytest-xdist"],
            "unsupported pytest-xdist option",
        )),
        "--forked" | "--boxed" => Some((&["forked", "pytest-forked"], "pytest-forked")),
        // Native pytest-django flags (parsed by clap/addopts; only arrive here from PYTEST_ADDOPTS)
        "--ds"
        | "--dc"
        | "--reuse-db"
        | "--create-db"
        | "--nomigrations"
        | "--no-migrations"
        | "--migrations"
        | "--liveserver"
        | "--fail-on-template-vars" => Some((&["django", "pytest-django"], "pytest-django")),
        // Native pytest-shard flags (parsed by clap/addopts; only arrive here from PYTEST_ADDOPTS)
        "--shard-id" | "--num-shards" => Some((&["shard", "pytest-shard"], "pytest-shard")),
        // Native pytest-split options; only PYTEST_ADDOPTS reaches this fallback check.
        "--splits"
        | "--group"
        | "--splitting-algorithm"
        | "--durations-path"
        | "--store-durations"
        | "--clean-durations" => Some((&["pytest-split"], "pytest-split")),
        "--asyncio-mode" | "--asyncio-debug" => {
            Some((&["asyncio", "pytest-asyncio"], "pytest-asyncio"))
        }
        "--anyio-mode" | "--anyio-backends" => Some((&["anyio"], "anyio")),
        "--snapshot-update" => Some((&["syrupy", "snapshot"], "syrupy / snapshot plugin")),
        "--inline-snapshot" => Some((&["inline-snapshot"], "inline-snapshot")),
        // Native pytest-recording / pytest-vcr flags (parsed by clap/addopts; only arrive here
        // from PYTEST_ADDOPTS)
        "--record-mode"
        | "--block-network"
        | "--allowed-hosts"
        | "--allow-private-ips"
        | "--disable-recording" => Some((&["recording", "pytest-recording"], "pytest-recording")),
        // Native pytest-socket flags (parsed by clap/addopts; only arrive here from PYTEST_ADDOPTS)
        "--disable-socket" | "--force-enable-socket" | "--allow-hosts" | "--allow-unix-socket" => {
            Some((&["socket", "pytest-socket"], "pytest-socket"))
        }
        // Native pytest-testmon flags (parsed by clap/addopts; only arrive here from
        // PYTEST_ADDOPTS). Its testmon.net storage (`--tmnet`) is not built in.
        "--testmon"
        | "--testmon-noselect"
        | "--testmon-nocollect"
        | "--testmon-forceselect"
        | "--no-testmon"
        | "--testmon-env"
        | "--testmon-singleprocess" => Some((&["testmon", "pytest-testmon"], "pytest-testmon")),
        "--tmnet" | "--tmnet-mirror" => Some((&["testmon", "pytest-testmon"], "testmon.net")),
        "--vcr-record" | "--vcr-record-mode" | "--disable-vcr" => {
            Some((&["vcr", "pytest-vcr"], "pytest-vcr"))
        }
        "--html" | "--self-contained-html" => Some((&["html", "pytest-html"], "pytest-html")),
        "--json-report" | "--json-report-file" => {
            Some((&["json-report", "pytest-json-report"], "pytest-json-report"))
        }
        "--rich-capture" => Some((&["rich", "pytest-rich"], "pytest-rich output capture")),
        "--alluredir" => Some((&["allure", "allure-pytest"], "allure-pytest")),
        _ => {
            if name.starts_with("--benchmark-") {
                Some((&["benchmark", "pytest-benchmark"], "pytest-benchmark"))
            } else if name.starts_with("--hypothesis-") {
                // Native Hypothesis flags parse in clap/addopts; only arrive here from
                // PYTEST_ADDOPTS (or unknown `--hypothesis-*` flags).
                Some((&["hypothesis", "hypothesispytest"], "hypothesis"))
            } else if name.starts_with("--typeguard-") {
                Some((&["typeguard"], "typeguard"))
            } else if name.starts_with("--jaxtyping-") {
                Some((&["jaxtyping"], "jaxtyping"))
            } else if name.starts_with("--faker-") {
                Some((&["faker"], "faker"))
            } else if name.starts_with("--snapshot-") {
                Some((&["syrupy"], "syrupy"))
            } else if name.starts_with("--doctest-") {
                Some((&["doctest"], "doctest mode"))
            } else {
                None
            }
        }
    }
}

/// Check config INI/TOML keys that unambiguously require a third-party pytest plugin.
///
/// Pytest 9 native `[tool.pytest]` keys such as `minversion`, `strict_xfail` (natively supported
/// via `config.xfail_strict`), `strict_markers`, `strict_config`, `strict`, and the nested
/// `"ini_options"` subtable are intentionally excluded: config-level strict options follow the
/// same policy as `addopts` `--strict-markers` / `--strict-config` / `--strict` (no forced
/// fallback on boilerplate project configs; explicit CLI `--strict-*` flags still trigger
/// fallback in `check_pre_discovery_fallback`).
fn check_unsupported_config_options(
    config: &KytoConfig,
    pctx: &PluginContext,
) -> Option<FallbackReason> {
    const PLUGIN_INI_KEYS: &[(&str, &[&str], &str)] = &[
        (
            "bdd_features_base_dir",
            &["bdd", "pytest-bdd"],
            "pytest-bdd",
        ),
        ("qt_api", &["qt", "pytest-qt"], "pytest-qt"),
        ("qt_no_exception_capture", &["qt", "pytest-qt"], "pytest-qt"),
        (
            "live_server_scope",
            &["flask", "pytest-flask"],
            "pytest-flask",
        ),
        (
            "vcr_record_mode",
            &["vcr", "recording", "pytest-vcr", "pytest-recording"],
            "pytest-vcr / pytest-recording",
        ),
    ];

    for (key, plugin_ids, label) in PLUGIN_INI_KEYS {
        if let Some(val) = config.ini_values.get(*key) {
            let empty_str = val.as_str().map(|s| s.trim().is_empty()).unwrap_or(false);
            let suppressed = plugin_ids.iter().any(|pid| pctx.is_suppressed(pid, pid));
            if !empty_str && !suppressed {
                return Some(FallbackReason::new(format!(
                    "config sets {label} option '{key}'"
                )));
            }
        }
    }

    None
}

/// Pre-discovery automatic fallback check (Layer A + Layer B + Layer D Tier 3).
/// Pure Rust, zero Python subprocesses, runs in < 0.5 ms.
pub fn check_pre_discovery_fallback(
    cli: &Cli,
    config: &KytoConfig,
    addopts_custom: &[String],
    pctx: &PluginContext,
    scan: &PluginScanResult,
) -> Option<FallbackReason> {
    // 1. Explicit `-p <plugin>` or `PYTEST_PLUGINS`
    for (raw_name, source) in &pctx.explicit_plugins {
        if pctx.is_suppressed(raw_name, raw_name) {
            continue;
        }
        if !is_builtin_supported_plugin(raw_name) {
            return Some(FallbackReason::new(format!(
                "explicit plugin {source} '{raw_name}' is not natively supported"
            )));
        }
    }

    // 2. `required_plugins` in pytest config
    for spec in &config.required_plugins {
        let pkg = strip_requirement_specifier(spec);
        if pkg.is_empty() || pctx.is_suppressed(pkg, pkg) {
            continue;
        }
        if !is_builtin_supported_plugin(pkg) {
            return Some(FallbackReason::new(format!(
                "config required_plugins requires unsupported plugin '{spec}'"
            )));
        }
    }

    // 3. Unambiguous third-party plugin INI/TOML config keys
    if let Some(reason) = check_unsupported_config_options(config, pctx) {
        return Some(reason);
    }

    // 4. Known unsupported pytest / plugin flags in CLI, addopts, or PYTEST_ADDOPTS
    for flag in &cli.extra_args {
        let name = flag.split('=').next().unwrap_or(flag);
        if matches!(name, "--strict-config" | "--strict") {
            return Some(FallbackReason::new(format!(
                "CLI option '{flag}' requires pytest strict validation"
            )));
        }
    }
    for flag in cli
        .extra_args
        .iter()
        .chain(addopts_custom.iter())
        .chain(pctx.extra_env_flags.iter())
    {
        if !flag.starts_with('-') {
            continue;
        }
        if let Some((plugin_ids, feature)) = match_unsupported_cli_flag(flag) {
            if plugin_ids.iter().any(|pid| pctx.is_suppressed(pid, pid)) {
                continue;
            }
            return Some(FallbackReason::new(format!(
                "CLI option '{flag}' requires {feature}"
            )));
        }
        if flag.starts_with("-o") && flag.len() > 2 {
            return Some(FallbackReason::new(format!(
                "CLI option '{flag}' requires pytest --override-ini"
            )));
        }
    }

    // 5. Installed `pytest11` entry points in Python environment:
    //    - Tier 3 (Eager / unknown / custom pluggy plugins): always trigger fallback.
    //    - Tier 2 (Dormant library-bundled plugins): trigger early if their CLI flags or INI options are active.
    if !pctx.autoload_disabled {
        for plugin in &scan.installed {
            if pctx.is_suppressed(&plugin.entry_point, &plugin.dist_name) {
                continue;
            }
            match classify_plugin(&plugin.entry_point, &plugin.dist_name) {
                PluginTier::Builtin => {}
                PluginTier::Eager => {
                    return Some(FallbackReason::new(format!(
                        "unsupported pytest plugin installed: '{}' (from {})",
                        plugin.entry_point, plugin.dist_name
                    )));
                }
                PluginTier::Dormant => {
                    if let Some(spec) = find_dormant_spec(&plugin.entry_point, &plugin.dist_name) {
                        for key in spec.ini_keys {
                            if let Some(val) = config.ini_values.get(*key) {
                                let is_empty =
                                    val.as_str().map(|s| s.trim().is_empty()).unwrap_or(false);
                                if !is_empty {
                                    return Some(FallbackReason::new(format!(
                                        "detected active pytest plugin '{}' (config option '{key}')",
                                        plugin.entry_point
                                    )));
                                }
                            }
                        }
                        for flag in cli
                            .extra_args
                            .iter()
                            .chain(addopts_custom.iter())
                            .chain(pctx.extra_env_flags.iter())
                        {
                            for prefix in spec.cli_prefixes {
                                if flag.starts_with(prefix) {
                                    return Some(FallbackReason::new(format!(
                                        "detected active pytest plugin '{}' (CLI option '{flag}')",
                                        plugin.entry_point
                                    )));
                                }
                            }
                        }
                    }
                }
            }
        }
    }

    None
}

/// Check initial `conftest.py` scan before rejecting unknown CLI flags when `pytest_addoption`
/// was not found (e.g., `conftest.py` declares `pytest_plugins` or unsupported hooks that add options).
pub fn check_initial_conftests_fallback(
    scan: &InitialConftestScan,
    pctx: &PluginContext,
) -> Option<FallbackReason> {
    if let Some(r) = check_pytest_plugins_list(&scan.pytest_plugins, pctx) {
        return Some(r);
    }
    if let Some((file_rel, hooks)) = scan.unsupported_hooks.first() {
        return Some(FallbackReason::new(format!(
            "{file_rel} defines unsupported hook(s): {}",
            hooks.join(", ")
        )));
    }
    None
}

fn check_pytest_plugins_list(
    entries: &[(String, Vec<String>, bool)],
    pctx: &PluginContext,
) -> Option<FallbackReason> {
    for (file_rel, static_plugins, is_dynamic) in entries {
        if *is_dynamic {
            return Some(FallbackReason::new(format!(
                "{file_rel} declares dynamic pytest_plugins"
            )));
        }
        let unsupported: Vec<&str> = static_plugins
            .iter()
            .filter(|p| !pctx.is_suppressed(p, p) && !is_builtin_supported_plugin(p))
            .map(|s| s.as_str())
            .collect();
        if !unsupported.is_empty() {
            return Some(FallbackReason::new(format!(
                "{file_rel} declares pytest_plugins ({})",
                unsupported.join(", ")
            )));
        }
    }
    None
}

/// Post-discovery fallback check (Layer C AST hooks/`pytest_plugins` + Layer D Tier-2 dormant plugins).
pub fn check_post_discovery_fallback(
    cli: &Cli,
    config: &KytoConfig,
    addopts_custom: &[String],
    signals: &DiscoveryFallbackSignals,
    pctx: &PluginContext,
    scan: &PluginScanResult,
) -> Option<FallbackReason> {
    // 1. `pytest_plugins` declared in any conftest.py or selected test module
    if let Some(r) = check_pytest_plugins_list(&signals.conftest_pytest_plugins, pctx) {
        return Some(r);
    }
    if let Some(r) = check_pytest_plugins_list(&signals.module_pytest_plugins, pctx) {
        return Some(r);
    }

    // 2. Unsupported hooks in any conftest.py (or `@hookimpl`/`@hookspec` anywhere)
    if let Some((file_rel, hooks)) = signals.unsupported_hooks.first() {
        return Some(FallbackReason::new(format!(
            "{file_rel} defines unsupported hook(s): {}",
            hooks.join(", ")
        )));
    }

    // 3. Built-in pytest plugin fixtures kyto does not implement (if not locally defined)
    for builtin_unsupported_fx in ["pytester", "testdir"] {
        if signals.requested_fixtures.contains(builtin_unsupported_fx)
            && !signals.defined_fixtures.contains(builtin_unsupported_fx)
        {
            return Some(FallbackReason::new(format!(
                "test requests unsupported pytest fixture '{builtin_unsupported_fx}'"
            )));
        }
    }

    // 4. Tier-2 dormant library-bundled plugins installed in the environment & activated by this suite
    if !pctx.autoload_disabled {
        for plugin in &scan.installed {
            if pctx.is_suppressed(&plugin.entry_point, &plugin.dist_name) {
                continue;
            }
            let Some(spec) = find_dormant_spec(&plugin.entry_point, &plugin.dist_name) else {
                continue;
            };
            if let Some(activation) =
                dormant_plugin_activation_reason(spec, cli, config, addopts_custom, pctx, signals)
            {
                return Some(FallbackReason::new(format!(
                    "detected active pytest plugin '{}' ({activation})",
                    plugin.entry_point
                )));
            }
        }
    }

    None
}

fn dormant_plugin_activation_reason(
    spec: &DormantPluginSpec,
    cli: &Cli,
    config: &KytoConfig,
    addopts_custom: &[String],
    pctx: &PluginContext,
    signals: &DiscoveryFallbackSignals,
) -> Option<String> {
    for key in spec.ini_keys {
        if let Some(val) = config.ini_values.get(*key) {
            let is_empty = val.as_str().map(|s| s.trim().is_empty()).unwrap_or(false);
            if !is_empty {
                return Some(format!("config option '{key}'"));
            }
        }
    }
    for flag in cli
        .extra_args
        .iter()
        .chain(addopts_custom.iter())
        .chain(pctx.extra_env_flags.iter())
    {
        for prefix in spec.cli_prefixes {
            if flag.starts_with(prefix) {
                return Some(format!("CLI option '{flag}'"));
            }
        }
    }
    for mk in spec.markers {
        if signals.markers.contains(*mk) {
            return Some(format!("marker '@pytest.mark.{mk}'"));
        }
    }
    for fx in spec.any_fixtures {
        if signals.requested_fixtures.contains(*fx) || signals.defined_fixtures.contains(*fx) {
            return Some(format!("fixture '{fx}'"));
        }
    }
    for fx in spec.external_fixtures {
        if signals.requested_fixtures.contains(*fx) && !signals.defined_fixtures.contains(*fx) {
            return Some(format!("fixture '{fx}'"));
        }
    }
    for imp in spec.imports {
        if signals.imports.contains(*imp) {
            return Some(format!("import '{imp}'"));
        }
    }
    None
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::fallback::InstalledPlugin;

    #[test]
    fn dormant_plugin_triggers_only_when_activated() {
        let cli = Cli::parse_from_with_extra_args(&["kyto".to_string()]).unwrap();
        let cfg = KytoConfig::default();
        let pctx = PluginContext::default();
        let scan = PluginScanResult {
            installed: vec![InstalledPlugin {
                entry_point: "pytest_httpx".into(),
                value: "pytest_httpx".into(),
                dist_name: "pytest-httpx".into(),
            }],
            site_packages: Vec::new(),
            pytest_detected: true,
        };

        // Pre-discovery: dormant pytest-httpx without CLI/INI activation does NOT trigger
        assert!(check_pre_discovery_fallback(&cli, &cfg, &[], &pctx, &scan).is_none());

        // Post-discovery: unrelated tests do NOT trigger
        let mut signals = DiscoveryFallbackSignals::default();
        signals.markers.insert("slow".into());
        assert!(check_post_discovery_fallback(&cli, &cfg, &[], &signals, &pctx, &scan).is_none());

        // Post-discovery: `@pytest.mark.httpx_mock` DOES trigger
        signals.markers.insert("httpx_mock".into());
        let reason = check_post_discovery_fallback(&cli, &cfg, &[], &signals, &pctx, &scan)
            .expect("should trigger fallback when @pytest.mark.httpx_mock is used");
        assert!(reason.detail.contains("httpx"), "reason: {reason}");
    }

    #[test]
    fn pytest9_native_config_keys_do_not_trigger_false_fallback() {
        let cli = Cli::parse_from_with_extra_args(&["kyto".to_string()]).unwrap();
        let pctx = PluginContext::default();
        let scan = PluginScanResult::default();

        // Pytest 9 native `[tool.pytest]` keys (minversion, strict_xfail, strict_markers,
        // strict_config, strict, and defensive `"ini_options"`) must not trigger fallback.
        let mut cfg = KytoConfig::default();
        cfg.ini_values
            .insert("minversion".into(), serde_json::json!("9.0"));
        cfg.ini_values
            .insert("strict_xfail".into(), serde_json::json!(true));
        cfg.ini_values
            .insert("strict_markers".into(), serde_json::json!(true));
        cfg.ini_values
            .insert("strict_config".into(), serde_json::json!(true));
        cfg.ini_values
            .insert("strict".into(), serde_json::json!(true));
        cfg.ini_values
            .insert("ini_options".into(), serde_json::json!({}));
        assert!(
            check_pre_discovery_fallback(&cli, &cfg, &[], &pctx, &scan).is_none(),
            "pytest 9 native keys should not trigger pre-discovery fallback"
        );

        // False values for strict_markers / strict_config also must not trigger fallback.
        let mut cfg_false = KytoConfig::default();
        cfg_false
            .ini_values
            .insert("strict_markers".into(), serde_json::json!(false));
        cfg_false
            .ini_values
            .insert("strict_config".into(), serde_json::json!(false));
        assert!(check_pre_discovery_fallback(&cli, &cfg_false, &[], &pctx, &scan).is_none());

        // Consistent with config-level `addopts` `--strict-markers` / `--strict-config` (no fallback)
        // vs explicit CLI `--strict-markers` / `--strict-config` / `--strict` (triggers fallback).
        let addopts_strict = vec![
            "--strict-markers".to_string(),
            "--strict-config".to_string(),
            "--strict".to_string(),
        ];
        assert!(check_pre_discovery_fallback(&cli, &cfg, &addopts_strict, &pctx, &scan).is_none());

        // `--strict-markers` is native now; the other strict flags still fall back.
        let cli_markers =
            Cli::parse_from_with_extra_args(&["kyto".into(), "--strict-markers".into()]).unwrap();
        assert!(cli_markers.strict_markers);
        assert!(check_pre_discovery_fallback(&cli_markers, &cfg, &[], &pctx, &scan).is_none());

        for flag in ["--strict-config", "--strict"] {
            let cli_strict =
                Cli::parse_from_with_extra_args(&["kyto".to_string(), flag.to_string()]).unwrap();
            let reason = check_pre_discovery_fallback(&cli_strict, &cfg, &[], &pctx, &scan)
                .expect("explicit CLI strict flag should trigger fallback");
            assert!(
                reason.detail.contains(flag),
                "expected fallback reason to mention {flag}, got: {reason}"
            );
        }

        // Native async plugin options (pytest-asyncio / anyio) no longer trigger fallback.
        let mut cfg_async = KytoConfig::default();
        cfg_async
            .ini_values
            .insert("minversion".into(), serde_json::json!("9.0"));
        cfg_async
            .ini_values
            .insert("asyncio_mode".into(), serde_json::json!("auto"));
        cfg_async.ini_values.insert(
            "asyncio_default_fixture_loop_scope".into(),
            serde_json::json!("module"),
        );
        cfg_async.ini_values.insert(
            "asyncio_default_test_loop_scope".into(),
            serde_json::json!("module"),
        );
        cfg_async
            .ini_values
            .insert("anyio_mode".into(), serde_json::json!("auto"));
        assert!(
            check_pre_discovery_fallback(&cli, &cfg_async, &[], &pctx, &scan).is_none(),
            "native asyncio/anyio config keys should not trigger fallback"
        );

        // Native pytest-django config keys no longer trigger fallback.
        let mut cfg_django = KytoConfig::default();
        cfg_django.ini_values.insert(
            "DJANGO_SETTINGS_MODULE".into(),
            serde_json::json!("myproj.settings"),
        );
        cfg_django
            .ini_values
            .insert("django_find_project".into(), serde_json::json!(false));
        assert!(
            check_pre_discovery_fallback(&cli, &cfg_django, &[], &pctx, &scan).is_none(),
            "native pytest-django config keys should not trigger fallback"
        );

        // Unsupported third-party plugin options in pytest 9 native config still trigger fallback.
        let mut cfg_qt = KytoConfig::default();
        cfg_qt
            .ini_values
            .insert("minversion".into(), serde_json::json!("9.0"));
        cfg_qt
            .ini_values
            .insert("strict_xfail".into(), serde_json::json!(true));
        cfg_qt
            .ini_values
            .insert("qt_api".into(), serde_json::json!("pyqt6"));
        let reason = check_pre_discovery_fallback(&cli, &cfg_qt, &[], &pctx, &scan)
            .expect("qt_api should still trigger fallback");
        assert!(reason.detail.contains("qt_api"), "reason: {reason}");
    }

    #[test]
    fn platformdirs_dormant_plugin_triggers_only_on_fixture() {
        assert_eq!(
            classify_plugin("platformdirs", "platformdirs"),
            PluginTier::Dormant
        );

        let cli = Cli::parse_from_with_extra_args(&["kyto".to_string()]).unwrap();
        let cfg = KytoConfig::default();
        let pctx = PluginContext::default();
        let scan = PluginScanResult {
            installed: vec![InstalledPlugin {
                entry_point: "platformdirs".into(),
                value: "platformdirs.pytest_plugin".into(),
                dist_name: "platformdirs".into(),
            }],
            site_packages: Vec::new(),
            pytest_detected: true,
        };

        // Pre-discovery: installed platformdirs alone must NOT trigger fallback.
        assert!(check_pre_discovery_fallback(&cli, &cfg, &[], &pctx, &scan).is_none());

        // Post-discovery: importing the regular platformdirs library must NOT trigger fallback.
        let mut signals = DiscoveryFallbackSignals::default();
        signals.imports.insert("platformdirs".into());
        assert!(check_post_discovery_fallback(&cli, &cfg, &[], &signals, &pctx, &scan).is_none());

        // Post-discovery: requesting the `platformdirs_isolated` fixture DOES trigger fallback.
        signals
            .requested_fixtures
            .insert("platformdirs_isolated".into());
        let reason = check_post_discovery_fallback(&cli, &cfg, &[], &signals, &pctx, &scan)
            .expect("should trigger fallback when platformdirs_isolated fixture is requested");
        assert!(reason.detail.contains("platformdirs"), "reason: {reason}");

        // Locally defined `platformdirs_isolated` fixture overrides the plugin fixture -> no fallback.
        signals
            .defined_fixtures
            .insert("platformdirs_isolated".into());
        assert!(check_post_discovery_fallback(&cli, &cfg, &[], &signals, &pctx, &scan).is_none());
    }

    #[test]
    fn pytest_celery_and_docker_tools_stay_dormant_until_used() {
        assert_eq!(classify_plugin("celery", "pytest-celery"), PluginTier::Dormant);
        assert_eq!(
            classify_plugin("docker_tools", "pytest-docker-tools"),
            PluginTier::Dormant
        );

        let cli = Cli::parse_from_with_extra_args(&["kyto".to_string()]).unwrap();
        let cfg = KytoConfig::default();
        let pctx = PluginContext::default();
        let scan = PluginScanResult {
            installed: vec![
                InstalledPlugin {
                    entry_point: "celery".into(),
                    value: "pytest_celery.plugin".into(),
                    dist_name: "pytest-celery".into(),
                },
                InstalledPlugin {
                    entry_point: "docker_tools".into(),
                    value: "pytest_docker_tools.plugin".into(),
                    dist_name: "pytest-docker-tools".into(),
                },
            ],
            site_packages: Vec::new(),
            pytest_detected: true,
        };

        // Installed but unused (tms/api): no fallback, even when the app imports celery.
        assert!(check_pre_discovery_fallback(&cli, &cfg, &[], &pctx, &scan).is_none());
        let mut signals = DiscoveryFallbackSignals::default();
        signals.imports.insert("celery".into());
        assert!(check_post_discovery_fallback(&cli, &cfg, &[], &signals, &pctx, &scan).is_none());

        for (fixture, plugin) in [
            ("celery_worker", "celery"),
            ("default_redis_broker", "celery"),
            ("docker_client", "docker"),
        ] {
            let mut signals = DiscoveryFallbackSignals::default();
            signals.requested_fixtures.insert(fixture.into());
            let reason = check_post_discovery_fallback(&cli, &cfg, &[], &signals, &pctx, &scan)
                .unwrap_or_else(|| panic!("{fixture} should trigger fallback"));
            assert!(reason.detail.contains(plugin), "{fixture}: {reason}");
        }

        let mut signals = DiscoveryFallbackSignals::default();
        signals.imports.insert("pytest_docker_tools".into());
        assert!(check_post_discovery_fallback(&cli, &cfg, &[], &signals, &pctx, &scan).is_some());
    }

    #[test]
    fn pytest_testmon_is_native_while_tmnet_falls_back() {
        assert_eq!(
            classify_plugin("testmon", "pytest-testmon"),
            PluginTier::Builtin
        );

        let cfg = KytoConfig::default();
        let pctx = PluginContext::default();
        let scan = PluginScanResult {
            installed: vec![InstalledPlugin {
                entry_point: "testmon".into(),
                value: "testmon.pytest_testmon".into(),
                dist_name: "pytest-testmon".into(),
            }],
            site_packages: Vec::new(),
            pytest_detected: true,
        };

        // Installed pytest-testmon, with or without `--testmon`: kyto runs natively.
        for args in [&["kyto"][..], &["kyto", "--testmon", "--testmon-env=ci"]] {
            let argv: Vec<String> = args.iter().map(|s| s.to_string()).collect();
            let cli = Cli::parse_from_with_extra_args(&argv).unwrap();
            assert!(check_pre_discovery_fallback(&cli, &cfg, &[], &pctx, &scan).is_none());
            let signals = DiscoveryFallbackSignals::default();
            assert!(
                check_post_discovery_fallback(&cli, &cfg, &[], &signals, &pctx, &scan).is_none()
            );
        }

        // testmon.net storage is not built in.
        let cli_tmnet =
            Cli::parse_from_with_extra_args(&["kyto".to_string(), "--tmnet".to_string()]).unwrap();
        let reason = check_pre_discovery_fallback(&cli_tmnet, &cfg, &[], &pctx, &scan)
            .expect("--tmnet should fall back");
        assert!(reason.detail.contains("testmon.net"), "reason: {reason}");
    }

    #[test]
    fn xdist_dist_and_maxprocesses_are_native_while_tx_falls_back() {
        let cfg = KytoConfig::default();
        let pctx = PluginContext::default();
        let scan = PluginScanResult::default();

        for mode in [
            "load",
            "loadscope",
            "loadfile",
            "loadgroup",
            "worksteal",
            "each",
            "no",
        ] {
            let cli = Cli::parse_from_with_extra_args(&[
                "kyto".into(),
                "-n".into(),
                "2".into(),
                format!("--dist={mode}"),
                "--maxprocesses=4".into(),
            ])
            .unwrap();
            assert!(
                check_pre_discovery_fallback(&cli, &cfg, &[], &pctx, &scan).is_none(),
                "--dist={mode} should run natively without fallback"
            );
        }

        for unsupported in ["--tx=popen", "--rsyncdir=pkg", "--looponfail"] {
            let cli =
                Cli::parse_from_with_extra_args(&["kyto".into(), unsupported.into()]).unwrap();
            let reason = check_pre_discovery_fallback(&cli, &cfg, &[], &pctx, &scan)
                .expect("unsupported xdist flag should trigger fallback");
            assert!(reason.detail.contains(unsupported), "reason: {reason}");
        }
    }

    #[test]
    fn doctest_flags_and_namespace_are_native_while_cython_falls_back() {
        let cfg = KytoConfig::default();
        let pctx = PluginContext::default();
        let scan = PluginScanResult::default();

        let cli = Cli::parse_from_with_extra_args(&[
            "kyto".into(),
            "--doctest-modules".into(),
            "--doctest-glob=*.rst".into(),
            "--doctest-report=ndiff".into(),
            "--doctest-ignore-import-errors".into(),
            "--doctest-continue-on-failure".into(),
        ])
        .unwrap();
        assert!(check_pre_discovery_fallback(&cli, &cfg, &[], &pctx, &scan).is_none());

        let mut signals = DiscoveryFallbackSignals::default();
        signals
            .requested_fixtures
            .insert("doctest_namespace".into());
        assert!(check_post_discovery_fallback(&cli, &cfg, &[], &signals, &pctx, &scan).is_none());

        for unsupported in ["--doctest-cython", "--doctest-plus"] {
            let cli_bad =
                Cli::parse_from_with_extra_args(&["kyto".into(), unsupported.into()]).unwrap();
            let reason = check_pre_discovery_fallback(&cli_bad, &cfg, &[], &pctx, &scan)
                .expect("third-party doctest flag should trigger fallback");
            assert!(reason.detail.contains(unsupported), "reason: {reason}");
        }
    }

    #[test]
    fn override_ini_is_native_on_cli_while_pytest_addopts_still_falls_back() {
        let mut cfg = KytoConfig::default();
        let pctx = PluginContext::default();
        let scan = PluginScanResult::default();

        let cli = Cli::parse_from_with_extra_args(&[
            "kyto".into(),
            "-o".into(),
            "junit_family=legacy".into(),
            "--override-ini=xfail_strict=true".into(),
            "-ojunit_suite_name=ci".into(),
        ])
        .unwrap();
        cfg.apply_overrides(&cli.override_ini).unwrap();
        assert!(check_pre_discovery_fallback(&cli, &cfg, &[], &pctx, &scan).is_none());

        // Overriding a third-party plugin key via `-o` still triggers fallback.
        let mut cfg_qt = KytoConfig::default();
        cfg_qt.apply_overrides(&["qt_api=pyqt6".into()]).unwrap();
        let reason = check_pre_discovery_fallback(&cli, &cfg_qt, &[], &pctx, &scan)
            .expect("-o qt_api=pyqt6 should trigger fallback");
        assert!(reason.detail.contains("qt_api"), "reason: {reason}");

        // Clearing that key via `-o qt_api=` disables the fallback.
        cfg_qt.apply_overrides(&["qt_api=".into()]).unwrap();
        assert!(check_pre_discovery_fallback(&cli, &cfg_qt, &[], &pctx, &scan).is_none());

        // `PYTEST_ADDOPTS="-o ..."` still falls back because kyto does not apply PYTEST_ADDOPTS.
        let mut env_pctx = PluginContext::default();
        env_pctx.extra_env_flags.push("-o".into());
        let plain_cli = Cli::parse_from_with_extra_args(&["kyto".into()]).unwrap();
        let env_reason = check_pre_discovery_fallback(&plain_cli, &cfg, &[], &env_pctx, &scan)
            .expect("PYTEST_ADDOPTS -o should still trigger fallback");
        assert!(
            env_reason.detail.contains("override-ini"),
            "reason: {env_reason}"
        );
    }
}
