//! Plugin types and classification: builtin, dormant (with the dormant registry), or eager.

use std::path::PathBuf;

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
    /// Trigger if requested OR overridden locally (e.g. `faker_locale` in conftest.py).
    pub any_fixtures: &'static [&'static str],
    pub imports: &'static [&'static str],
    pub cli_prefixes: &'static [&'static str],
    pub ini_keys: &'static [&'static str],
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
            // `pytest-random-order` (entry point `random_order`)
            | "pytest-random-order"
            | "random-order"
            | "pytest-env"
            | "env"
            | "pytest-subtests"
            | "subtests"
            | "pytest-asyncio"
            | "asyncio"
            | "anyio"
            | "pytest-django"
            | "django"
            // Cosmetic terminal reporters: kyto keeps its own reporter (`pytest-sugar`,
            // `pytest-rich`) and emits GitHub Actions annotations natively.
            | "pytest-sugar"
            | "sugar"
            | "pytest-rich"
            | "rich"
            | "pytest-github-actions-annotate-failures"
            // `pytest-shard`: `--shard-id` / `--num-shards` split (entry point `pytest-shard`)
            | "pytest-shard"
            | "shard"
            | "pytest-split"
            | "pytest-split-plugin"
            // `pytest-fail-slow` (entry point `fail-slow`, module `pytest_fail_slow`)
            | "pytest-fail-slow"
            | "fail-slow"
            | "pytest-dotenv"
            | "dotenv"
            // `pytest-recording` (entry point `recording`) and `pytest-vcr` (entry point `vcr`)
            | "pytest-recording"
            | "recording"
            | "pytest-vcr"
            | "vcr"
            // HTTP / time mocking: `pytest-responses`, `requests-mock` (entry point
            // `requests_mock`), `respx`, `time-machine` (entry point `time_machine`),
            // `pytest-freezer` (`freezer`) and `pytest-freezegun` (`freezegun`)
            | "pytest-responses"
            | "requests-mock"
            | "respx"
            | "time-machine"
            | "pytest-freezer"
            | "freezer"
            | "pytest-freezegun"
            | "freezegun"
            // Network blocking: `pytest-socket` (entry point `socket`)
            | "pytest-socket"
            | "socket"
            // Affected-test selection: `pytest-testmon` (entry point `testmon`); `--tmnet`
            // still falls back
            | "pytest-testmon"
            | "testmon"
            // Hypothesis (distribution `hypothesis`, entry point `hypothesispytest`)
            | "hypothesis"
            | "hypothesispytest"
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
            | "doctest"
            | "subtests-plugin"
    )
}

/// Well-known library-bundled `pytest11` plugins that are frequently installed as transitive
/// dependencies (e.g., `platformdirs`, `faker`, `typeguard`) and remain dormant unless
/// the test suite or configuration actually activates them.
pub const DORMANT_PLUGINS: &[DormantPluginSpec] = &[
    DormantPluginSpec {
        canonical: "faker",
        names: &["faker"],
        markers: &[],
        external_fixtures: &["faker", "_session_faker"],
        any_fixtures: &["faker_locale", "faker_seed"],
        imports: &[],
        cli_prefixes: &["--faker-"],
        ini_keys: &[],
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
    },
    // pytest-celery (and celery.contrib.pytest): fixtures and the `celery` marker only.
    DormantPluginSpec {
        canonical: "pytest-celery",
        names: &["celery", "pytest-celery"],
        markers: &["celery"],
        external_fixtures: &[
            "celery_app",
            "celery_backend",
            "celery_backend_cluster",
            "celery_backend_cluster_config",
            "celery_base_worker_image",
            "celery_broker",
            "celery_broker_cluster",
            "celery_broker_cluster_config",
            "celery_class_tasks",
            "celery_config",
            "celery_enable_logging",
            "celery_includes",
            "celery_localstack_broker",
            "celery_parameters",
            "celery_rabbitmq_broker",
            "celery_redis_backend",
            "celery_redis_broker",
            "celery_session_app",
            "celery_session_worker",
            "celery_setup",
            "celery_setup_app",
            "celery_setup_cls",
            "celery_setup_config",
            "celery_setup_name",
            "celery_setup_worker",
            "celery_worker",
            "celery_worker_cluster",
            "celery_worker_cluster_config",
            "celery_worker_parameters",
            "celery_worker_pool",
            "default_localstack_broker",
            "default_localstack_broker_cls",
            "default_localstack_broker_env",
            "default_localstack_broker_image",
            "default_localstack_broker_ports",
            "default_pytest_celery_network",
            "default_rabbitmq_broker",
            "default_rabbitmq_broker_cls",
            "default_rabbitmq_broker_env",
            "default_rabbitmq_broker_image",
            "default_rabbitmq_broker_ports",
            "default_redis_backend",
            "default_redis_backend_cls",
            "default_redis_backend_command",
            "default_redis_backend_env",
            "default_redis_backend_image",
            "default_redis_backend_ports",
            "default_redis_broker",
            "default_redis_broker_cls",
            "default_redis_broker_command",
            "default_redis_broker_env",
            "default_redis_broker_image",
            "default_redis_broker_ports",
            "default_worker_app",
            "default_worker_app_module",
            "default_worker_celery_log_level",
            "default_worker_celery_version",
            "default_worker_celery_worker_name",
            "default_worker_celery_worker_queue",
            "default_worker_cls",
            "default_worker_command",
            "default_worker_container",
            "default_worker_container_cls",
            "default_worker_container_session_cls",
            "default_worker_env",
            "default_worker_initial_content",
            "default_worker_ports",
            "default_worker_pytest_celery_pkg",
            "default_worker_signals",
            "default_worker_tasks",
            "default_worker_utils_module",
            "default_worker_volume",
            "depends_on_current_app",
            "use_celery_app_trap",
        ],
        any_fixtures: &[],
        imports: &["pytest_celery", "celery.contrib.pytest"],
        cli_prefixes: &[],
        ini_keys: &[],
    },
    // pytest-docker-tools: `docker_client` plus factories imported from the package.
    DormantPluginSpec {
        canonical: "pytest-docker-tools",
        names: &["docker-tools", "pytest-docker-tools"],
        markers: &[],
        external_fixtures: &["docker_client"],
        any_fixtures: &[],
        imports: &["pytest_docker_tools"],
        cli_prefixes: &["--reuse-containers"],
        ini_keys: &[],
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

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn classifies_builtin_dormant_and_eager_plugins() {
        assert_eq!(
            classify_plugin("pytest_mock", "pytest-mock"),
            PluginTier::Builtin
        );
        assert_eq!(
            classify_plugin("xdist", "pytest-xdist"),
            PluginTier::Builtin
        );
        assert_eq!(
            classify_plugin("pytest_cov", "pytest-cov"),
            PluginTier::Builtin
        );
        assert_eq!(classify_plugin("anyio", "anyio"), PluginTier::Builtin);
        assert_eq!(
            classify_plugin("pytest-shard", "pytest-shard"),
            PluginTier::Builtin
        );
        assert_eq!(
            classify_plugin("asyncio", "pytest-asyncio"),
            PluginTier::Builtin
        );
        assert_eq!(classify_plugin("faker", "Faker"), PluginTier::Dormant);
        for (ep, dist) in [
            ("pytest-responses", "pytest_responses"),
            ("requests_mock", "requests-mock"),
            ("respx", "respx"),
            ("time_machine", "time-machine"),
            ("freezer", "pytest-freezer"),
            ("freezegun", "pytest-freezegun"),
            ("socket", "pytest-socket"),
        ] {
            assert_eq!(classify_plugin(ep, dist), PluginTier::Builtin, "{dist}");
        }
        assert_eq!(
            classify_plugin("hypothesispytest", "hypothesis"),
            PluginTier::Builtin
        );
        assert_eq!(
            classify_plugin("pytest_httpx", "pytest-httpx"),
            PluginTier::Dormant
        );
        assert_eq!(
            classify_plugin("testmon", "pytest-testmon"),
            PluginTier::Builtin
        );
        assert_eq!(
            classify_plugin("django", "pytest-django"),
            PluginTier::Builtin
        );
        assert_eq!(
            classify_plugin("acme_internal", "acme-pytest-plugin"),
            PluginTier::Eager
        );
    }

    #[test]
    fn strips_pep508_specifiers_from_required_plugins() {
        assert_eq!(
            strip_requirement_specifier("pytest-django>=4.5,<5"),
            "pytest-django"
        );
        assert_eq!(
            strip_requirement_specifier("pytest_mock[dev]==3.14"),
            "pytest_mock"
        );
        assert_eq!(strip_requirement_specifier("  anyio  "), "anyio");
    }
}
