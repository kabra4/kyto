use anyhow::Result;
use owo_colors::OwoColorize;
use std::collections::HashSet;
use std::fmt;
use std::fs;
use std::io::{self, IsTerminal};
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};

use crate::cli::{Cli, ColorWhen};
use crate::config::{KytoConfig, absolutize, canonicalize_lossy, split_shell_words};
use crate::discover::{DiscoveryFallbackSignals, InitialConftestScan};
use crate::exit_code;
use crate::worker::{ResolvedPython, find_in_path};

/// Environment variable set on delegated `pytest` child processes to guard against
/// accidental infinite recursion if `pytest` is symlinked/aliased to `kyto`.
pub const IN_FALLBACK_ENV: &str = "KYTO_IN_FALLBACK";

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FallbackReason {
    pub detail: String,
}

impl FallbackReason {
    pub fn new(detail: impl Into<String>) -> Self {
        Self {
            detail: detail.into(),
        }
    }
}

impl fmt::Display for FallbackReason {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{}", self.detail)
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct InstalledPlugin {
    pub entry_point: String,
    pub value: String,
    pub dist_name: String,
}

#[derive(Debug, Clone, Default)]
pub struct PluginScanResult {
    pub installed: Vec<InstalledPlugin>,
    pub site_packages: Vec<PathBuf>,
    pub pytest_detected: bool,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PluginTier {
    /// Natively supported by kyto (pytest core + built-in plugins).
    Builtin,
    /// Well-known library-bundled plugin that is dormant unless explicitly used by tests/config/CLI.
    Dormant,
    /// Eager or unknown/custom third-party `pluggy` plugin -> requires pytest fallback.
    Eager,
}

#[derive(Debug, Clone, Copy)]
pub struct DormantPluginSpec {
    pub canonical: &'static str,
    pub names: &'static [&'static str],
    pub markers: &'static [&'static str],
    /// Trigger if requested by tests/fixtures AND NOT defined locally in the project.
    pub external_fixtures: &'static [&'static str],
    /// Trigger if requested OR overridden locally (e.g. `anyio_backend` in conftest.py).
    pub any_fixtures: &'static [&'static str],
    pub imports: &'static [&'static str],
    pub cli_prefixes: &'static [&'static str],
    pub ini_keys: &'static [&'static str],
    pub trigger_on_async: bool,
}

/// Normalize a pytest plugin / distribution name per PEP 503 (`_` and `.` -> `-`, lowercase).
pub fn normalize_plugin_name(raw: &str) -> String {
    raw.trim()
        .to_ascii_lowercase()
        .chars()
        .map(|c| if c == '_' || c == '.' { '-' } else { c })
        .collect()
}

/// Strip PEP 508 version constraints and extras from a `required_plugins` spec
/// (e.g. `"pytest-django[extra]>=4.5"` -> `"pytest-django"`).
pub fn strip_requirement_specifier(spec: &str) -> &str {
    let s = spec.trim();
    match s.find(|c: char| matches!(c, '=' | '<' | '>' | '!' | '~' | '[' | ';' | ' ' | '\t')) {
        Some(idx) => s[..idx].trim(),
        None => s,
    }
}

/// Built-in plugins whose semantics kyto natively implements.
pub fn is_builtin_supported_plugin(name: &str) -> bool {
    let norm = normalize_plugin_name(name);
    matches!(
        norm.as_str(),
        // Third-party plugins with native built-in support in kyto
        "pytest"
            | "pytest-xdist"
            | "xdist"
            | "xdist-looponfail"
            | "pytest-cov"
            | "cov"
            | "pytest-mock"
            | "mock"
            | "pytest-timeout"
            | "timeout"
            | "pytest-rerunfailures"
            | "rerunfailures"
            | "pytest-randomly"
            | "randomly"
            | "pytest-env"
            | "env"
            | "pytest-subtests"
            | "subtests"
            // Core pytest plugins natively supported by kyto
            | "cacheprovider"
            | "capture"
            | "logging"
            | "junitxml"
            | "warnings"
            | "pythonpath"
            | "monkeypatch"
            | "tmpdir"
            | "fixtures"
            | "mark"
            | "unittest"
            | "skipping"
            | "debugging"
            | "assertion"
            | "terminal"
            | "faulthandler"
            | "nose"
            | "runner"
            | "python"
            | "main"
            | "helpconfig"
            | "reports"
            | "recwarn"
            | "subtests-plugin"
    )
}

/// Well-known library-bundled `pytest11` plugins that are frequently installed as transitive
/// dependencies (e.g., `anyio` via `httpx`/`fastapi`/`jupyter`) and remain dormant unless
/// the test suite or configuration actually activates them.
pub const DORMANT_PLUGINS: &[DormantPluginSpec] = &[
    DormantPluginSpec {
        canonical: "anyio",
        names: &["anyio"],
        markers: &["anyio"],
        external_fixtures: &[
            "free_tcp_port",
            "free_udp_port",
            "free_tcp_port_factory",
            "free_udp_port_factory",
            "anyio_backend_name",
            "anyio_backend_options",
        ],
        any_fixtures: &["anyio_backend"],
        imports: &[],
        cli_prefixes: &["--anyio-"],
        ini_keys: &["anyio_mode"],
        trigger_on_async: false,
    },
    DormantPluginSpec {
        canonical: "pytest-asyncio",
        names: &["asyncio", "pytest-asyncio"],
        markers: &["asyncio"],
        external_fixtures: &[
            "event_loop",
            "unused_tcp_port",
            "unused_udp_port",
            "unused_tcp_port_factory",
            "unused_udp_port_factory",
        ],
        any_fixtures: &["event_loop_policy"],
        imports: &["pytest_asyncio"],
        cli_prefixes: &["--asyncio-mode"],
        ini_keys: &[
            "asyncio_mode",
            "asyncio_default_fixture_loop_scope",
            "asyncio_default_test_loop_scope",
        ],
        trigger_on_async: true,
    },
    DormantPluginSpec {
        canonical: "faker",
        names: &["faker"],
        markers: &[],
        external_fixtures: &["faker", "_session_faker"],
        any_fixtures: &["faker_locale", "faker_seed"],
        imports: &[],
        cli_prefixes: &["--faker-"],
        ini_keys: &[],
        trigger_on_async: false,
    },
    DormantPluginSpec {
        canonical: "hypothesis",
        names: &["hypothesis", "hypothesispytest"],
        markers: &["hypothesis"],
        external_fixtures: &[],
        any_fixtures: &[],
        imports: &["hypothesis"],
        cli_prefixes: &["--hypothesis-"],
        ini_keys: &[],
        trigger_on_async: false,
    },
    DormantPluginSpec {
        canonical: "typeguard",
        names: &["typeguard"],
        markers: &[],
        external_fixtures: &[],
        any_fixtures: &[],
        imports: &[],
        cli_prefixes: &["--typeguard-"],
        ini_keys: &[],
        trigger_on_async: false,
    },
    DormantPluginSpec {
        canonical: "jaxtyping",
        names: &["jaxtyping"],
        markers: &[],
        external_fixtures: &[],
        any_fixtures: &[],
        imports: &[],
        cli_prefixes: &["--jaxtyping-"],
        ini_keys: &[],
        trigger_on_async: false,
    },
    DormantPluginSpec {
        canonical: "respx",
        names: &["respx"],
        markers: &["respx"],
        external_fixtures: &["respx_mock"],
        any_fixtures: &[],
        imports: &[],
        cli_prefixes: &[],
        ini_keys: &[],
        trigger_on_async: false,
    },
    DormantPluginSpec {
        canonical: "responses",
        names: &["responses"],
        markers: &["withoutresponses"],
        external_fixtures: &["responses"],
        any_fixtures: &[],
        imports: &[],
        cli_prefixes: &[],
        ini_keys: &[],
        trigger_on_async: false,
    },
    DormantPluginSpec {
        canonical: "time-machine",
        names: &["time-machine"],
        markers: &[],
        external_fixtures: &["time_machine"],
        any_fixtures: &[],
        imports: &[],
        cli_prefixes: &[],
        ini_keys: &[],
        trigger_on_async: false,
    },
    DormantPluginSpec {
        canonical: "pytest-freezegun",
        names: &["freezegun", "pytest-freezegun"],
        markers: &["freeze_time"],
        external_fixtures: &["freezer"],
        any_fixtures: &[],
        imports: &[],
        cli_prefixes: &[],
        ini_keys: &[],
        trigger_on_async: false,
    },
    DormantPluginSpec {
        canonical: "pytest-httpx",
        names: &["pytest-httpx"],
        markers: &["httpx_mock"],
        external_fixtures: &[
            "httpx_mock",
            "non_mocked_hosts",
            "assert_all_responses_were_requested",
            "assert_all_requests_were_expected",
        ],
        any_fixtures: &[],
        imports: &[],
        cli_prefixes: &[],
        ini_keys: &[],
        trigger_on_async: false,
    },
    DormantPluginSpec {
        canonical: "pytest-httpserver",
        names: &["pytest-httpserver", "httpserver"],
        markers: &[],
        external_fixtures: &[
            "httpserver",
            "make_httpserver",
            "httpserver_listen_address",
            "httpserver_ssl_context",
            "httpserver_ca",
        ],
        any_fixtures: &[],
        imports: &[],
        cli_prefixes: &[],
        ini_keys: &[],
        trigger_on_async: false,
    },
    DormantPluginSpec {
        canonical: "syrupy",
        names: &["syrupy"],
        markers: &[],
        external_fixtures: &["snapshot"],
        any_fixtures: &[],
        imports: &["syrupy"],
        cli_prefixes: &["--snapshot-"],
        ini_keys: &[],
        trigger_on_async: false,
    },
    DormantPluginSpec {
        canonical: "inline-snapshot",
        names: &["inline-snapshot"],
        markers: &[],
        external_fixtures: &[],
        any_fixtures: &[],
        imports: &["inline_snapshot"],
        cli_prefixes: &["--inline-snapshot"],
        ini_keys: &[],
        trigger_on_async: false,
    },
    DormantPluginSpec {
        canonical: "pytest-benchmark",
        names: &["benchmark", "pytest-benchmark"],
        markers: &["benchmark"],
        external_fixtures: &["benchmark", "benchmark_weave"],
        any_fixtures: &[],
        imports: &[],
        cli_prefixes: &["--benchmark-"],
        ini_keys: &[],
        trigger_on_async: false,
    },
    DormantPluginSpec {
        canonical: "pytest-playwright",
        names: &["playwright", "pytest-playwright"],
        markers: &["skip_browser", "only_browser", "browser_context_args"],
        external_fixtures: &[
            "page",
            "browser",
            "browser_context",
            "browser_type",
            "browser_name",
            "playwright",
            "new_context",
        ],
        any_fixtures: &["browser_context_args", "browser_type_launch_args"],
        imports: &["playwright"],
        cli_prefixes: &[
            "--browser",
            "--headed",
            "--slowmo",
            "--tracing",
            "--screenshot",
            "--video",
        ],
        ini_keys: &[],
        trigger_on_async: false,
    },
    DormantPluginSpec {
        canonical: "platformdirs",
        names: &["platformdirs"],
        markers: &[],
        external_fixtures: &["platformdirs_isolated"],
        any_fixtures: &[],
        imports: &[],
        cli_prefixes: &[],
        ini_keys: &[],
        trigger_on_async: false,
    },
];

pub fn find_dormant_spec(ep_name: &str, dist_name: &str) -> Option<&'static DormantPluginSpec> {
    let ep = normalize_plugin_name(ep_name);
    let dist = normalize_plugin_name(dist_name);
    DORMANT_PLUGINS
        .iter()
        .find(|spec| spec.names.iter().any(|n| *n == ep || *n == dist))
}

pub fn classify_plugin(ep_name: &str, dist_name: &str) -> PluginTier {
    if is_builtin_supported_plugin(ep_name) || is_builtin_supported_plugin(dist_name) {
        return PluginTier::Builtin;
    }
    if find_dormant_spec(ep_name, dist_name).is_some() {
        return PluginTier::Dormant;
    }
    PluginTier::Eager
}

/// Plugin enable/disable/ignore context derived from CLI `-p`, `addopts`, `PYTEST_PLUGINS`,
/// `PYTEST_ADDOPTS`, `PYTEST_DISABLE_PLUGIN_AUTOLOAD`, and `[tool.kyto].fallback_ignore_plugins`.
#[derive(Debug, Clone, Default)]
pub struct PluginContext {
    pub disabled_plugins: HashSet<String>,
    pub explicit_plugins: Vec<(String, &'static str)>,
    pub ignored_plugins: HashSet<String>,
    pub autoload_disabled: bool,
    pub extra_env_flags: Vec<String>,
}

impl PluginContext {
    pub fn from_cli_config_and_env(cli: &Cli, config: &KytoConfig) -> Self {
        let mut ctx = Self {
            autoload_disabled: std::env::var("PYTEST_DISABLE_PLUGIN_AUTOLOAD")
                .map(|v| !v.is_empty())
                .unwrap_or(false),
            ..Default::default()
        };

        for p in &config.fallback_ignore_plugins {
            let norm = normalize_plugin_name(p);
            if !norm.is_empty() {
                ctx.ignored_plugins.insert(norm);
            }
        }

        // Collect `-p` flags from CLI + `addopts` (already merged into `cli.plugins`).
        for spec in &cli.plugins {
            ctx.add_p_flag(spec, "-p");
        }

        // Inspect `PYTEST_PLUGINS` env var (comma-separated plugin modules).
        if let Ok(raw) = std::env::var("PYTEST_PLUGINS") {
            for part in raw.split(',') {
                let name = part.trim();
                if !name.is_empty() {
                    ctx.explicit_plugins
                        .push((name.to_string(), "PYTEST_PLUGINS"));
                }
            }
        }

        // Inspect `PYTEST_ADDOPTS` env var for `-p` and known unsupported flags.
        if let Ok(raw) = std::env::var("PYTEST_ADDOPTS") {
            let toks = split_shell_words(&raw);
            let mut i = 0;
            while i < toks.len() {
                let tok = toks[i].as_str();
                if tok == "-p" && i + 1 < toks.len() {
                    ctx.add_p_flag(&toks[i + 1], "PYTEST_ADDOPTS -p");
                    i += 2;
                    continue;
                }
                if let Some(rest) = tok.strip_prefix("-p") {
                    if !rest.is_empty() {
                        ctx.add_p_flag(rest, "PYTEST_ADDOPTS -p");
                        i += 1;
                        continue;
                    }
                }
                if tok.starts_with('-') {
                    ctx.extra_env_flags.push(tok.to_string());
                }
                i += 1;
            }
        }

        ctx
    }

    fn add_p_flag(&mut self, raw: &str, source: &'static str) {
        let trimmed = raw.trim();
        if trimmed.is_empty() {
            return;
        }
        if let Some(disabled) = trimmed.strip_prefix("no:") {
            let norm = normalize_plugin_name(disabled);
            if !norm.is_empty() {
                self.disabled_plugins.insert(norm);
            }
        } else {
            self.explicit_plugins.push((trimmed.to_string(), source));
        }
    }

    /// Returns true if the given plugin (by entry point or dist name) is disabled via `-p no:...`
    /// or ignored via `fallback_ignore_plugins`.
    pub fn is_suppressed(&self, ep_name: &str, dist_name: &str) -> bool {
        let candidates = plugin_name_variants(ep_name, dist_name);
        candidates
            .iter()
            .any(|c| self.disabled_plugins.contains(c) || self.ignored_plugins.contains(c))
    }

    pub fn is_disabled(&self, name: &str) -> bool {
        let candidates = plugin_name_variants(name, name);
        candidates.iter().any(|c| self.disabled_plugins.contains(c))
    }

    pub fn suppressed_list(&self) -> Vec<String> {
        let mut all: Vec<String> = self
            .disabled_plugins
            .iter()
            .chain(self.ignored_plugins.iter())
            .cloned()
            .collect();
        all.sort();
        all.dedup();
        all
    }
}

fn plugin_name_variants(ep_name: &str, dist_name: &str) -> Vec<String> {
    let mut out = Vec::with_capacity(4);
    for raw in [ep_name, dist_name] {
        let norm = normalize_plugin_name(raw);
        if norm.is_empty() {
            continue;
        }
        if !out.contains(&norm) {
            out.push(norm.clone());
        }
        if let Some(stripped) = norm.strip_prefix("pytest-") {
            let s = stripped.to_string();
            if !s.is_empty() && !out.contains(&s) {
                out.push(s);
            }
        } else {
            let prefixed = format!("pytest-{norm}");
            if !out.contains(&prefixed) {
                out.push(prefixed);
            }
        }
    }
    out
}

/// Fast pure-Rust scan of `python_exe`'s `site-packages`, `.pth` / `.egg-link` dirs,
/// `PYTHONPATH`, and `config.pythonpath` to discover installed `pytest11` entry points
/// without spawning a Python subprocess.
pub fn scan_installed_pytest_plugins(
    python_exe: &Path,
    rootdir: &Path,
    extra_pythonpath: &[String],
    autoload_disabled: bool,
) -> PluginScanResult {
    let site_packages = discover_site_packages(python_exe, rootdir, extra_pythonpath);
    let mut result = PluginScanResult {
        installed: Vec::new(),
        site_packages: site_packages.clone(),
        pytest_detected: false,
    };

    let mut seen_eps: HashSet<(String, String)> = HashSet::new();

    for dir in &site_packages {
        let Ok(entries) = fs::read_dir(dir) else {
            continue;
        };
        for ent in entries.flatten() {
            let fname_os = ent.file_name();
            let fname = fname_os.to_string_lossy();
            let path = ent.path();

            if fname == "pytest" && path.is_dir() {
                result.pytest_detected = true;
                continue;
            }
            if (fname.starts_with("pytest-") || fname.starts_with("pytest_"))
                && fname.ends_with(".dist-info")
            {
                result.pytest_detected = true;
            }

            if autoload_disabled {
                continue;
            }

            let (ep_file, dist_name) = if fname.ends_with(".dist-info") {
                (
                    path.join("entry_points.txt"),
                    dist_name_from_metadata_dir(&fname, ".dist-info"),
                )
            } else if fname.ends_with(".egg-info") {
                (
                    path.join("entry_points.txt"),
                    dist_name_from_metadata_dir(&fname, ".egg-info"),
                )
            } else if fname.ends_with(".egg") && path.is_dir() {
                (
                    path.join("EGG-INFO").join("entry_points.txt"),
                    dist_name_from_metadata_dir(&fname, ".egg"),
                )
            } else {
                continue;
            };

            if !ep_file.is_file() {
                continue;
            }
            let Ok(content) = fs::read_to_string(&ep_file) else {
                continue;
            };
            if !content.contains("pytest11") {
                continue;
            }
            for (ep_name, value) in parse_pytest11_entry_points(&content) {
                let key = (normalize_plugin_name(&ep_name), value.clone());
                if seen_eps.insert(key) {
                    result.installed.push(InstalledPlugin {
                        entry_point: ep_name,
                        value,
                        dist_name: dist_name.clone(),
                    });
                }
            }
        }
    }

    result
}

fn dist_name_from_metadata_dir(dir_name: &str, suffix: &str) -> String {
    let base = dir_name.strip_suffix(suffix).unwrap_or(dir_name);
    let prefix = base.split('-').next().unwrap_or(base);
    normalize_plugin_name(prefix)
}

/// Parse `[pytest11]` entries from a PEP 427/625 `entry_points.txt` file.
pub fn parse_pytest11_entry_points(content: &str) -> Vec<(String, String)> {
    let mut out = Vec::new();
    let mut in_pytest11 = false;

    for raw_line in content.lines() {
        let line = raw_line.trim();
        if line.is_empty() || line.starts_with('#') || line.starts_with(';') {
            continue;
        }
        if line.starts_with('[') && line.ends_with(']') {
            let section = line[1..line.len() - 1].trim();
            in_pytest11 = section == "pytest11";
            continue;
        }
        if !in_pytest11 {
            continue;
        }
        if let Some((k, v)) = line.split_once('=') {
            let name = k.trim();
            let val = v.trim();
            if !name.is_empty() && !val.is_empty() {
                out.push((name.to_string(), val.to_string()));
            }
        }
    }

    out
}

fn discover_site_packages(
    python_exe: &Path,
    rootdir: &Path,
    extra_pythonpath: &[String],
) -> Vec<PathBuf> {
    let mut dirs: Vec<PathBuf> = Vec::new();
    let mut seen: HashSet<PathBuf> = HashSet::new();

    let mut add_dir = |p: PathBuf| {
        if p.is_dir() {
            let canon = canonicalize_lossy(&p);
            if seen.insert(canon.clone()) {
                dirs.push(canon);
            }
        }
    };

    // 1. Explicit PYTHONPATH env var and config.pythonpath
    if let Some(pp) = std::env::var_os("PYTHONPATH") {
        for p in std::env::split_paths(&pp) {
            if !p.as_os_str().is_empty() {
                add_dir(p);
            }
        }
    }
    for pp in extra_pythonpath {
        add_dir(absolutize(rootdir, Path::new(pp)));
    }

    // 2. Check if python_exe belongs to a virtual environment (has `pyvenv.cfg`).
    let venv_root = python_exe
        .parent()
        .and_then(|p| p.parent())
        .filter(|root| root.join("pyvenv.cfg").is_file());

    if let Some(vroot) = venv_root {
        let cfg = parse_pyvenv_cfg(&vroot.join("pyvenv.cfg"));
        add_venv_site_packages(vroot, cfg.version_xy.as_deref(), &mut add_dir);

        if cfg.include_system_site_packages {
            if let Some(ref home) = cfg.home {
                let fake_exe = home.join(if cfg!(windows) {
                    "python.exe"
                } else {
                    "python3"
                });
                add_non_venv_site_packages(&fake_exe, cfg.version_xy.as_deref(), &mut add_dir);
            }
            if let Some(ref xy) = cfg.version_xy {
                add_user_site_packages(xy, &mut add_dir);
            }
        }
    } else {
        let canon_exe = canonicalize_lossy(python_exe);
        let version_xy = extract_python_xy(python_exe).or_else(|| extract_python_xy(&canon_exe));
        add_non_venv_site_packages(python_exe, version_xy.as_deref(), &mut add_dir);
        if canon_exe != python_exe {
            add_non_venv_site_packages(&canon_exe, version_xy.as_deref(), &mut add_dir);
        }
        if let Some(ref xy) = version_xy {
            add_user_site_packages(xy, &mut add_dir);
        }
    }

    // 3. Expand `.pth` and `.egg-link` files (1 level) inside discovered site-packages dirs
    //    so editable installs are also visible.
    drop(add_dir);
    let initial_snapshot = dirs.clone();
    let mut extra_targets: Vec<PathBuf> = Vec::new();
    for sp_dir in &initial_snapshot {
        let Ok(entries) = fs::read_dir(sp_dir) else {
            continue;
        };
        for ent in entries.flatten() {
            let fname_os = ent.file_name();
            let fname = fname_os.to_string_lossy();
            let path = ent.path();
            if fname.ends_with(".pth") && path.is_file() {
                if let Ok(content) = fs::read_to_string(&path) {
                    for line in content.lines() {
                        let trimmed = line.trim();
                        if trimmed.is_empty()
                            || trimmed.starts_with('#')
                            || trimmed.starts_with("import ")
                            || trimmed.starts_with("import\t")
                        {
                            continue;
                        }
                        extra_targets.push(absolutize(sp_dir, Path::new(trimmed)));
                    }
                }
            } else if fname.ends_with(".egg-link") && path.is_file() {
                if let Ok(content) = fs::read_to_string(&path) {
                    if let Some(first_line) = content.lines().map(|l| l.trim()).find(|l| !l.is_empty())
                    {
                        extra_targets.push(absolutize(sp_dir, Path::new(first_line)));
                    }
                }
            }
        }
    }
    for target in extra_targets {
        if target.is_dir() {
            let canon = canonicalize_lossy(&target);
            if seen.insert(canon.clone()) {
                dirs.push(canon);
            }
        }
    }

    dirs
}

#[derive(Default)]
struct PyvenvCfg {
    include_system_site_packages: bool,
    home: Option<PathBuf>,
    version_xy: Option<String>,
}

fn parse_pyvenv_cfg(path: &Path) -> PyvenvCfg {
    let mut cfg = PyvenvCfg::default();
    let Ok(content) = fs::read_to_string(path) else {
        return cfg;
    };
    for line in content.lines() {
        let Some((k, v)) = line.split_once('=') else {
            continue;
        };
        let key = k.trim().to_ascii_lowercase();
        let val = v.trim();
        match key.as_str() {
            "include-system-site-packages" => {
                cfg.include_system_site_packages = val.eq_ignore_ascii_case("true");
            }
            "home" if !val.is_empty() => {
                cfg.home = Some(PathBuf::from(val));
            }
            "version" | "version_info" => {
                if cfg.version_xy.is_none() {
                    let parts: Vec<&str> = val.split('.').collect();
                    if parts.len() >= 2
                        && parts[0].chars().all(|c| c.is_ascii_digit())
                        && parts[1].chars().all(|c| c.is_ascii_digit())
                    {
                        cfg.version_xy = Some(format!("{}.{}", parts[0], parts[1]));
                    }
                }
            }
            _ => {}
        }
    }
    cfg
}

fn add_venv_site_packages(vroot: &Path, version_xy: Option<&str>, add_dir: &mut impl FnMut(PathBuf)) {
    // Windows layout
    add_dir(vroot.join("Lib").join("site-packages"));

    // Unix layouts: lib/pythonX.Y/site-packages, lib64/pythonX.Y/site-packages
    for lib_name in ["lib", "lib64"] {
        let lib_dir = vroot.join(lib_name);
        if let Some(xy) = version_xy {
            add_dir(lib_dir.join(format!("python{xy}")).join("site-packages"));
        }
        if let Ok(entries) = fs::read_dir(&lib_dir) {
            for ent in entries.flatten() {
                let name = ent.file_name();
                let name_str = name.to_string_lossy();
                if name_str.starts_with("python") {
                    add_dir(ent.path().join("site-packages"));
                }
            }
        }
    }
}

fn add_non_venv_site_packages(
    python_exe: &Path,
    version_xy: Option<&str>,
    add_dir: &mut impl FnMut(PathBuf),
) {
    let mut candidate_prefixes: Vec<PathBuf> = Vec::new();
    if let Some(exe_dir) = python_exe.parent() {
        candidate_prefixes.push(exe_dir.to_path_buf());
        let mut cur = exe_dir.parent();
        for _ in 0..6 {
            let Some(p) = cur else { break };
            // Never inspect filesystem root `/` directly (wait: `/usr` is fine!)
            if p.parent().is_none() {
                break;
            }
            candidate_prefixes.push(p.to_path_buf());
            cur = p.parent();
        }
    }

    for prefix in &candidate_prefixes {
        // Windows `<prefix>/Lib/site-packages`
        add_dir(prefix.join("Lib").join("site-packages"));

        if let Some(xy) = version_xy {
            for lib_name in ["lib", "lib64"] {
                let lib_dir = prefix.join(lib_name);
                add_dir(lib_dir.join(format!("python{xy}")).join("site-packages"));
                add_dir(lib_dir.join(format!("python{xy}")).join("dist-packages"));
            }
            // Debian/Ubuntu system Python
            if prefix == Path::new("/usr") {
                add_dir(PathBuf::from("/usr/lib/python3/dist-packages"));
                add_dir(PathBuf::from(format!("/usr/local/lib/python{xy}/dist-packages")));
            }
        } else {
            // Only fall back to scanning `<prefix>/lib/python3.*` directly on the immediate prefix
            // (not distant ancestors like `/opt/homebrew` which may hold multiple Python versions).
            if python_exe.parent().and_then(|d| d.parent()) == Some(prefix.as_path()) {
                for lib_name in ["lib", "lib64"] {
                    let lib_dir = prefix.join(lib_name);
                    if let Ok(entries) = fs::read_dir(&lib_dir) {
                        let py_dirs: Vec<PathBuf> = entries
                            .flatten()
                            .filter(|e| e.file_name().to_string_lossy().starts_with("python3."))
                            .map(|e| e.path())
                            .collect();
                        if py_dirs.len() == 1 {
                            add_dir(py_dirs[0].join("site-packages"));
                            add_dir(py_dirs[0].join("dist-packages"));
                        }
                    }
                }
            }
        }
    }
}

fn add_user_site_packages(version_xy: &str, add_dir: &mut impl FnMut(PathBuf)) {
    if std::env::var("PYTHONNOUSERSITE")
        .map(|v| !v.is_empty())
        .unwrap_or(false)
    {
        return;
    }

    if cfg!(windows) {
        let compact = version_xy.replace('.', "");
        if let Some(base) = std::env::var_os("PYTHONUSERBASE") {
            add_dir(
                PathBuf::from(base)
                    .join(format!("Python{compact}"))
                    .join("site-packages"),
            );
        } else if let Some(appdata) = std::env::var_os("APPDATA") {
            add_dir(
                PathBuf::from(appdata)
                    .join("Python")
                    .join(format!("Python{compact}"))
                    .join("site-packages"),
            );
        }
    } else if cfg!(target_os = "macos") {
        if let Some(base) = std::env::var_os("PYTHONUSERBASE") {
            add_dir(
                PathBuf::from(base)
                    .join("lib")
                    .join("python")
                    .join("site-packages"),
            );
        } else if let Some(home) = std::env::var_os("HOME") {
            add_dir(
                PathBuf::from(home)
                    .join("Library")
                    .join("Python")
                    .join(version_xy)
                    .join("lib")
                    .join("python")
                    .join("site-packages"),
            );
        }
    } else if let Some(base) = std::env::var_os("PYTHONUSERBASE") {
        add_dir(
            PathBuf::from(base)
                .join("lib")
                .join(format!("python{version_xy}"))
                .join("site-packages"),
        );
    } else if let Some(home) = std::env::var_os("HOME") {
        add_dir(
            PathBuf::from(home)
                .join(".local")
                .join("lib")
                .join(format!("python{version_xy}"))
                .join("site-packages"),
        );
    }
}

/// Extract Python `MAJOR.MINOR` (e.g. `"3.14"`) from an executable path when present
/// (e.g., `python3.14`, `Versions/3.14`, `python@3.14`, `Python313`).
pub fn extract_python_xy(path: &Path) -> Option<String> {
    // 1. Check filename first (`python3.14`, `python3.13t`, `python3.12.exe`)
    if let Some(fname) = path.file_name().and_then(|s| s.to_str()) {
        let lower = fname.to_ascii_lowercase();
        let stem = lower.strip_suffix(".exe").unwrap_or(&lower);
        if let Some(rest) = stem.strip_prefix("python") {
            if let Some(xy) = parse_leading_xy(rest) {
                return Some(xy);
            }
        }
    }

    // 2. Check path components (`Versions/3.14`, `python@3.14`, `Python313`, `python3.13`)
    let comps: Vec<String> = path
        .components()
        .map(|c| c.as_os_str().to_string_lossy().to_string())
        .collect();
    for (idx, comp) in comps.iter().enumerate() {
        if comp == "Versions" {
            if let Some(next) = comps.get(idx + 1) {
                if let Some(xy) = parse_leading_xy(next) {
                    return Some(xy);
                }
            }
        }
        if let Some(rest) = comp.strip_prefix("python@") {
            if let Some(xy) = parse_leading_xy(rest) {
                return Some(xy);
            }
        }
        let lower = comp.to_ascii_lowercase();
        if let Some(rest) = lower.strip_prefix("python") {
            if let Some(xy) = parse_leading_xy(rest) {
                return Some(xy);
            }
            // Windows `Python313` -> `"3.13"`
            if rest.len() >= 2 && rest.starts_with('3') && rest.chars().all(|c| c.is_ascii_digit())
            {
                return Some(format!("3.{}", &rest[1..]));
            }
        }
    }

    None
}

fn parse_leading_xy(s: &str) -> Option<String> {
    let mut parts = s.split('.');
    let major = parts.next()?;
    let minor_raw = parts.next()?;
    let minor: String = minor_raw
        .chars()
        .take_while(|c| c.is_ascii_digit())
        .collect();
    if major == "3" && !minor.is_empty() && major.chars().all(|c| c.is_ascii_digit()) {
        Some(format!("{major}.{minor}"))
    } else {
        None
    }
}

/// Check known unsupported pytest / third-party plugin CLI flags.
/// Returns `Some((plugin_ids, label))`.
/// Does NOT trigger on arbitrary unknown flags (which may belong to `pytest_addoption` or be typos).
fn match_unsupported_cli_flag(flag: &str) -> Option<(&'static [&'static str], &'static str)> {
    let name = flag.split('=').next().unwrap_or(flag);
    match name {
        // Unsupported pytest core features
        "--doctest-modules"
        | "--doctest-glob"
        | "--doctest-continue-on-failure"
        | "--doctest-ignore-import-errors"
        | "--doctest-report"
        | "--doctest-cython" => Some((&["doctest"], "doctest mode")),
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
        // Unsupported xdist / forked flags
        "--dist" | "--tx" | "--rsyncdir" | "--looponfail" => {
            Some((&[], "unsupported pytest-xdist option"))
        }
        "--forked" | "--boxed" => Some((&["forked", "pytest-forked"], "pytest-forked")),
        // Well-known third-party plugin flags
        "--ds"
        | "--dc"
        | "--reuse-db"
        | "--create-db"
        | "--nomigrations"
        | "--no-migrations"
        | "--migrations"
        | "--liveserver"
        | "--fail-on-template-vars" => Some((&["django", "pytest-django"], "pytest-django")),
        "--asyncio-mode" => Some((&["asyncio", "pytest-asyncio"], "pytest-asyncio")),
        "--anyio-backends" => Some((&["anyio"], "anyio")),
        "--snapshot-update" => Some((&["syrupy", "snapshot"], "syrupy / snapshot plugin")),
        "--inline-snapshot" => Some((&["inline-snapshot"], "inline-snapshot")),
        "--vcr-record" | "--record-mode" | "--block-network" | "--disable-recording" => {
            Some((&["vcr", "recording", "pytest-recording"], "pytest-recording / pytest-vcr"))
        }
        "--html" | "--self-contained-html" => Some((&["html", "pytest-html"], "pytest-html")),
        "--json-report" | "--json-report-file" => {
            Some((&["json-report", "pytest-json-report"], "pytest-json-report"))
        }
        "--alluredir" => Some((&["allure", "allure-pytest"], "allure-pytest")),
        _ => {
            if name.starts_with("--benchmark-") {
                Some((&["benchmark", "pytest-benchmark"], "pytest-benchmark"))
            } else if name.starts_with("--hypothesis-") {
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
        ("DJANGO_SETTINGS_MODULE", &["django", "pytest-django"], "pytest-django"),
        ("django_find_project", &["django", "pytest-django"], "pytest-django"),
        ("django_debug_mode", &["django", "pytest-django"], "pytest-django"),
        ("django_db_setup", &["django", "pytest-django"], "pytest-django"),
        ("asyncio_mode", &["asyncio", "pytest-asyncio"], "pytest-asyncio"),
        ("asyncio_default_fixture_loop_scope", &["asyncio", "pytest-asyncio"], "pytest-asyncio"),
        ("asyncio_default_test_loop_scope", &["asyncio", "pytest-asyncio"], "pytest-asyncio"),
        ("bdd_features_base_dir", &["bdd", "pytest-bdd"], "pytest-bdd"),
        ("qt_api", &["qt", "pytest-qt"], "pytest-qt"),
        ("qt_no_exception_capture", &["qt", "pytest-qt"], "pytest-qt"),
        ("live_server_scope", &["django", "flask", "pytest-django", "pytest-flask"], "pytest-django / pytest-flask"),
        ("vcr_record_mode", &["vcr", "recording", "pytest-vcr", "pytest-recording"], "pytest-vcr / pytest-recording"),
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

    if let Some(val) = config.ini_values.get("anyio_mode") {
        if val
            .as_str()
            .map(|s| s.trim().eq_ignore_ascii_case("auto"))
            .unwrap_or(false)
            && !pctx.is_suppressed("anyio", "anyio")
        {
            return Some(FallbackReason::new("config sets anyio_mode = \"auto\""));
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
        if matches!(name, "--strict-markers" | "--strict-config" | "--strict") {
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
    for builtin_unsupported_fx in ["pytester", "testdir", "doctest_namespace"] {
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
    if spec.trigger_on_async && signals.has_async {
        return Some("async test or fixture".to_string());
    }
    None
}

/// Filter `cli.raw_args` into arguments safe to forward verbatim to `pytest`.
/// Strips kyto-only flags (`--python`, `--no-cache`, `--static-collect`, `--randomly`,
/// `--fallback`, `--no-fallback`) and translates `--no-rewrite` to `--assert=plain`.
pub fn build_pytest_args(raw_args: &[String]) -> Vec<String> {
    let mut out = Vec::with_capacity(raw_args.len());
    let mut i = 0usize;
    let mut after_dashdash = false;

    while i < raw_args.len() {
        let tok = &raw_args[i];
        if after_dashdash {
            out.push(tok.clone());
            i += 1;
            continue;
        }
        if tok == "--" {
            after_dashdash = true;
            out.push(tok.clone());
            i += 1;
            continue;
        }
        match tok.as_str() {
            "--python" | "--fallback" => {
                // Skip flag + its value token
                i += 2;
                continue;
            }
            "--no-cache" | "--static-collect" | "--randomly" | "--no-fallback"
            | "--show-rewrite" => {
                i += 1;
                continue;
            }
            "--no-rewrite" => {
                out.push("--assert=plain".to_string());
                i += 1;
                continue;
            }
            _ => {
                if tok.starts_with("--python=") || tok.starts_with("--fallback=") {
                    i += 1;
                    continue;
                }
                out.push(tok.clone());
                i += 1;
            }
        }
    }

    out
}

/// RAII guard to keep `SIGINT` passthrough enabled while waiting on the delegated `pytest` child.
struct PassthroughGuard {
    flag: Arc<AtomicBool>,
    prev: bool,
}

impl PassthroughGuard {
    fn new(flag: &Arc<AtomicBool>) -> Self {
        let prev = flag.swap(true, Ordering::SeqCst);
        Self {
            flag: Arc::clone(flag),
            prev,
        }
    }
}

impl Drop for PassthroughGuard {
    fn drop(&mut self) {
        self.flag.store(self.prev, Ordering::SeqCst);
    }
}

pub enum PytestInvocation {
    PythonModule(PathBuf),
    Executable(PathBuf),
}

fn python_has_pytest(python_exe: &Path) -> bool {
    Command::new(python_exe)
        .args(["-c", "import pytest"])
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .status()
        .map(|s| s.success())
        .unwrap_or(false)
}

fn same_executable(a: &Path, b: &Path) -> bool {
    match (fs::canonicalize(a), fs::canonicalize(b)) {
        (Ok(ca), Ok(cb)) => ca == cb,
        _ => a == b,
    }
}

pub fn resolve_pytest_invocation(
    resolved_py: Option<&ResolvedPython>,
    pytest_detected_in_env: bool,
) -> std::result::Result<PytestInvocation, String> {
    if let Some(py) = resolved_py {
        if pytest_detected_in_env || python_has_pytest(&py.path) {
            return Ok(PytestInvocation::PythonModule(py.path.clone()));
        }
        // If user explicitly chose a Python or a project venv was active, never silently
        // jump to an unrelated global `pytest` from PATH.
        if py.is_explicit_or_venv() {
            return Err(format!(
                "'pytest' is not installed in {} (install pytest in that environment or re-run with --no-fallback)",
                py.path.display()
            ));
        }
    }

    // For generic system PATH python without pytest (e.g. Homebrew python3 != pytest python),
    // try locating the `pytest` executable on PATH.
    let pytest_name = if cfg!(windows) {
        Path::new("pytest.exe")
    } else {
        Path::new("pytest")
    };
    if let Some(pytest_bin) = find_in_path(pytest_name) {
        if let Ok(self_exe) = std::env::current_exe() {
            if same_executable(&pytest_bin, &self_exe) {
                return Err(
                    "resolved 'pytest' executable points to kyto itself; refusing recursive fallback"
                        .to_string(),
                );
            }
        }
        return Ok(PytestInvocation::Executable(pytest_bin));
    }

    Err(
        "could not find 'pytest' in the target Python environment or PATH (install pytest or re-run with --no-fallback)"
            .to_string(),
    )
}

/// Print a concise diagnostic to stderr and delegate execution cleanly to `pytest`,
/// preserving stdio/TTY, Ctrl+C handling, working directory, and exact exit code.
pub fn delegate_to_pytest(
    cli: &Cli,
    resolved_py: Option<&ResolvedPython>,
    pytest_detected_in_env: bool,
    reason: &FallbackReason,
    in_passthrough: &Arc<AtomicBool>,
) -> Result<i32> {
    if std::env::var(IN_FALLBACK_ENV)
        .map(|v| !v.is_empty())
        .unwrap_or(false)
    {
        eprintln!(
            "kyto: error: recursive fallback detected ({IN_FALLBACK_ENV} is already set); refusing to loop"
        );
        return Ok(exit_code::INTERRUPTED_OR_ERROR);
    }

    let use_color = match cli.color {
        ColorWhen::Yes => true,
        ColorWhen::No => false,
        ColorWhen::Auto => std::env::var_os("NO_COLOR").is_none() && io::stderr().is_terminal(),
    };

    if cli.quiet < 2 {
        let msg = format!("kyto: falling back to pytest ({reason})");
        if use_color {
            eprintln!("{}", msg.yellow());
        } else {
            eprintln!("{msg}");
        }
    }

    let invocation = match resolve_pytest_invocation(resolved_py, pytest_detected_in_env) {
        Ok(inv) => inv,
        Err(err_msg) => {
            eprintln!("kyto: error: {err_msg}");
            return Ok(exit_code::INTERRUPTED_OR_ERROR);
        }
    };

    let forwarded_args = build_pytest_args(&cli.raw_args);
    let mut cmd = match invocation {
        PytestInvocation::PythonModule(ref py_path) => {
            let mut c = Command::new(py_path);
            c.arg("-m").arg("pytest");
            c
        }
        PytestInvocation::Executable(ref pytest_path) => Command::new(pytest_path),
    };

    cmd.args(&forwarded_args)
        .env(IN_FALLBACK_ENV, "1")
        .stdin(Stdio::inherit())
        .stdout(Stdio::inherit())
        .stderr(Stdio::inherit());

    let _guard = PassthroughGuard::new(in_passthrough);
    let mut child = match cmd.spawn() {
        Ok(c) => c,
        Err(err) => {
            eprintln!("kyto: error: failed to launch pytest: {err}");
            return Ok(exit_code::INTERRUPTED_OR_ERROR);
        }
    };

    let status = child.wait()?;
    if let Some(code) = status.code() {
        return Ok(code);
    }

    #[cfg(unix)]
    {
        use std::os::unix::process::ExitStatusExt;
        if let Some(sig) = status.signal() {
            return Ok(128 + sig);
        }
    }

    Ok(exit_code::INTERRUPTED_OR_ERROR)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_pytest11_entry_points_accurately() {
        let txt = r#"
[console_scripts]
mycli = mypkg.cli:main

[pytest11]
# comment line
django = pytest_django.plugin
my_custom = mypkg.pytest_plugin:Plugin

[other_group]
foo = bar:baz
"#;
        let eps = parse_pytest11_entry_points(txt);
        assert_eq!(
            eps,
            vec![
                ("django".to_string(), "pytest_django.plugin".to_string()),
                (
                    "my_custom".to_string(),
                    "mypkg.pytest_plugin:Plugin".to_string()
                ),
            ]
        );
    }

    #[test]
    fn classifies_builtin_dormant_and_eager_plugins() {
        assert_eq!(
            classify_plugin("pytest_mock", "pytest-mock"),
            PluginTier::Builtin
        );
        assert_eq!(classify_plugin("xdist", "pytest-xdist"), PluginTier::Builtin);
        assert_eq!(
            classify_plugin("pytest_cov", "pytest-cov"),
            PluginTier::Builtin
        );
        assert_eq!(classify_plugin("anyio", "anyio"), PluginTier::Dormant);
        assert_eq!(
            classify_plugin("asyncio", "pytest-asyncio"),
            PluginTier::Dormant
        );
        assert_eq!(classify_plugin("faker", "Faker"), PluginTier::Dormant);
        assert_eq!(
            classify_plugin("django", "pytest-django"),
            PluginTier::Eager
        );
        assert_eq!(
            classify_plugin("acme_internal", "acme-pytest-plugin"),
            PluginTier::Eager
        );
    }

    #[test]
    fn strips_kyto_only_flags_and_preserves_pytest_args() {
        let raw: Vec<String> = [
            "-v",
            "--python",
            "/tmp/venv/bin/python",
            "--python=/other/py",
            "--no-cache",
            "--static-collect",
            "--randomly",
            "--no-fallback",
            "--fallback=always",
            "--fallback",
            "auto",
            "--no-rewrite",
            "-k",
            "test_foo",
            "--ds=myproj.settings",
            "--",
            "--no-cache",
            "tests/test_a.py",
        ]
        .iter()
        .map(|s| s.to_string())
        .collect();

        let forwarded = build_pytest_args(&raw);
        assert_eq!(
            forwarded,
            vec![
                "-v",
                "--assert=plain",
                "-k",
                "test_foo",
                "--ds=myproj.settings",
                "--",
                "--no-cache",
                "tests/test_a.py",
            ]
        );
    }

    #[test]
    fn extracts_python_xy_versions_across_platforms() {
        assert_eq!(
            extract_python_xy(Path::new("/opt/homebrew/opt/python@3.14/bin/python3.14")),
            Some("3.14".to_string())
        );
        assert_eq!(
            extract_python_xy(Path::new(
                "/opt/homebrew/Cellar/python@3.15/3.15.2/Frameworks/Python.framework/Versions/3.15/bin/python3.15"
            )),
            Some("3.15".to_string())
        );
        assert_eq!(
            extract_python_xy(Path::new("/usr/local/Python313/python.exe")),
            Some("3.13".to_string())
        );
        assert_eq!(extract_python_xy(Path::new("/usr/bin/python3")), None);
    }

    #[test]
    fn strips_pep508_specifiers_from_required_plugins() {
        assert_eq!(strip_requirement_specifier("pytest-django>=4.5,<5"), "pytest-django");
        assert_eq!(strip_requirement_specifier("pytest_mock[dev]==3.14"), "pytest_mock");
        assert_eq!(strip_requirement_specifier("  anyio  "), "anyio");
    }

    #[test]
    fn scans_synthetic_venv_dist_info_and_pth_editable_plugins() {
        let tmp = tempfile::TempDir::new().unwrap();
        let venv = tmp.path().join(".venv");
        let bin_dir = if cfg!(windows) {
            venv.join("Scripts")
        } else {
            venv.join("bin")
        };
        let sp = if cfg!(windows) {
            venv.join("Lib").join("site-packages")
        } else {
            venv.join("lib").join("python3.13").join("site-packages")
        };
        let editable_src = tmp.path().join("editable_pkg");
        fs::create_dir_all(&bin_dir).unwrap();
        fs::create_dir_all(&sp).unwrap();
        fs::create_dir_all(&editable_src).unwrap();

        let py_exe = bin_dir.join(if cfg!(windows) {
            "python.exe"
        } else {
            "python"
        });
        fs::write(&py_exe, "").unwrap();
        fs::write(
            venv.join("pyvenv.cfg"),
            "include-system-site-packages = false\nversion = 3.13.1\n",
        )
        .unwrap();

        // Installed pytest package + pytest-django dist-info
        fs::create_dir_all(sp.join("pytest")).unwrap();
        let dj_info = sp.join("pytest_django-4.9.0.dist-info");
        fs::create_dir_all(&dj_info).unwrap();
        fs::write(
            dj_info.join("entry_points.txt"),
            "[pytest11]\ndjango = pytest_django.plugin\n",
        )
        .unwrap();

        // Editable plugin via `.pth` pointing to `editable_pkg/*.egg-info`
        fs::write(
            sp.join("editable.pth"),
            format!("# editable\n{}\n", editable_src.display()),
        )
        .unwrap();
        let ed_info = editable_src.join("acme_plugin.egg-info");
        fs::create_dir_all(&ed_info).unwrap();
        fs::write(
            ed_info.join("entry_points.txt"),
            "[pytest11]\nacme = acme_plugin.hooks\n",
        )
        .unwrap();

        let scan = scan_installed_pytest_plugins(&py_exe, tmp.path(), &[], false);
        assert!(scan.pytest_detected);
        assert!(
            scan.installed
                .iter()
                .any(|p| p.entry_point == "django" && p.dist_name == "pytest-django"),
            "installed: {:?}",
            scan.installed
        );
        assert!(
            scan.installed
                .iter()
                .any(|p| p.entry_point == "acme" && p.dist_name == "acme-plugin"),
            "installed: {:?}",
            scan.installed
        );

        // Autoload disabled skips pytest11 discovery but still detects pytest
        let scan_disabled = scan_installed_pytest_plugins(&py_exe, tmp.path(), &[], true);
        assert!(scan_disabled.pytest_detected);
        assert!(scan_disabled.installed.is_empty());
    }

    #[test]
    fn dormant_plugin_triggers_only_when_activated() {
        let cli = Cli::parse_from_with_extra_args(&["kyto".to_string()]).unwrap();
        let cfg = KytoConfig::default();
        let pctx = PluginContext::default();
        let scan = PluginScanResult {
            installed: vec![InstalledPlugin {
                entry_point: "anyio".into(),
                value: "anyio.pytest_plugin".into(),
                dist_name: "anyio".into(),
            }],
            site_packages: Vec::new(),
            pytest_detected: true,
        };

        // Pre-discovery: dormant anyio without CLI/INI activation does NOT trigger
        assert!(check_pre_discovery_fallback(&cli, &cfg, &[], &pctx, &scan).is_none());

        // Post-discovery: unrelated tests do NOT trigger
        let mut signals = DiscoveryFallbackSignals::default();
        signals.markers.insert("slow".into());
        assert!(check_post_discovery_fallback(&cli, &cfg, &[], &signals, &pctx, &scan).is_none());

        // Post-discovery: `@pytest.mark.anyio` DOES trigger
        signals.markers.insert("anyio".into());
        let reason = check_post_discovery_fallback(&cli, &cfg, &[], &signals, &pctx, &scan)
            .expect("should trigger fallback when @pytest.mark.anyio is used");
        assert!(reason.detail.contains("anyio"), "reason: {reason}");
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

        for flag in ["--strict-markers", "--strict-config", "--strict"] {
            let cli_strict =
                Cli::parse_from_with_extra_args(&["kyto".to_string(), flag.to_string()]).unwrap();
            let reason = check_pre_discovery_fallback(&cli_strict, &cfg, &[], &pctx, &scan)
                .expect("explicit CLI strict flag should trigger fallback");
            assert!(
                reason.detail.contains(flag),
                "expected fallback reason to mention {flag}, got: {reason}"
            );
        }

        // Third-party plugin options in pytest 9 native config still trigger fallback.
        let mut cfg_asyncio = KytoConfig::default();
        cfg_asyncio
            .ini_values
            .insert("minversion".into(), serde_json::json!("9.0"));
        cfg_asyncio
            .ini_values
            .insert("strict_xfail".into(), serde_json::json!(true));
        cfg_asyncio
            .ini_values
            .insert("asyncio_mode".into(), serde_json::json!("auto"));
        let reason = check_pre_discovery_fallback(&cli, &cfg_asyncio, &[], &pctx, &scan)
            .expect("asyncio_mode should still trigger fallback");
        assert!(reason.detail.contains("asyncio_mode"), "reason: {reason}");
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
        signals.requested_fixtures.insert("platformdirs_isolated".into());
        let reason = check_post_discovery_fallback(&cli, &cfg, &[], &signals, &pctx, &scan)
            .expect("should trigger fallback when platformdirs_isolated fixture is requested");
        assert!(reason.detail.contains("platformdirs"), "reason: {reason}");

        // Locally defined `platformdirs_isolated` fixture overrides the plugin fixture -> no fallback.
        signals.defined_fixtures.insert("platformdirs_isolated".into());
        assert!(check_post_discovery_fallback(&cli, &cfg, &[], &signals, &pctx, &scan).is_none());
    }
}
