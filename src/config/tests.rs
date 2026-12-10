//! Unit tests for config loading and parsing.

use super::discovery::pyproject_has_pytest_or_kyto_config;
use super::*;
use crate::cli::FallbackMode;

#[test]
fn parses_pyproject_pytest_options_and_env_and_coverage() {
    let mut cfg = KytoConfig::default();
    cfg.apply_toml(
        r#"
[tool.pytest.ini_options]
testpaths = ["tests", "integration"]
python_files = ["check_*.py"]
xfail_strict = true
addopts = "-q --tb=line"
custom_ini_key = "hello_world"
markers = [
    "slow: marks tests as slow",
]
env = [
    "APP_MODE=test",
    "D:DEFAULT_HOST=localhost",
    "R:RAW_TMPL={HOME}",
]

[tool.pytest_env]
DB_URL = { value = "sqlite:///:memory:", skip_if_set = true }
REMOVE_ME = { unset = true }

[tool.coverage.run]
source = ["mypkg"]
omit = ["*/migrations/*"]
branch = true

[tool.coverage.report]
fail_under = 85.5
show_missing = true
"#,
        Path::new("pyproject.toml"),
    )
    .unwrap();

    assert_eq!(cfg.testpaths, vec!["tests", "integration"]);
    assert_eq!(cfg.python_files, vec!["check_*.py"]);
    assert!(cfg.xfail_strict);
    assert_eq!(cfg.addopts, vec!["-q", "--tb=line"]);
    assert_eq!(cfg.markers.len(), 1);
    assert_eq!(
        cfg.ini_values
            .get("custom_ini_key")
            .and_then(|v| v.as_str()),
        Some("hello_world")
    );

    assert_eq!(cfg.env.len(), 5);
    assert_eq!(cfg.env[0].key, "APP_MODE");
    assert_eq!(cfg.env[0].value, "test");
    assert!(!cfg.env[0].skip_if_set);
    assert!(cfg.env[0].transform);

    assert_eq!(cfg.env[1].key, "DEFAULT_HOST");
    assert!(cfg.env[1].skip_if_set);

    assert_eq!(cfg.env[2].key, "RAW_TMPL");
    assert!(!cfg.env[2].transform);

    assert!(cfg.env.iter().any(|r| r.key == "DB_URL" && r.skip_if_set));
    assert!(cfg.env.iter().any(|r| r.key == "REMOVE_ME" && r.unset));

    assert_eq!(cfg.coverage.source, vec!["mypkg"]);
    assert_eq!(cfg.coverage.omit, vec!["*/migrations/*"]);
    assert!(cfg.coverage.branch);
    assert_eq!(cfg.coverage.fail_under, Some(85.5));
    assert!(cfg.coverage.show_missing);
}

#[test]
fn parses_pytest_ini_with_env() {
    let mut cfg = KytoConfig::default();
    cfg.apply_ini(
        r#"
[pytest]
testpaths = unit_tests
python_functions = test_* spec_*
markers =
    slow: slow test
    db: database test
env =
    FOO=bar
    D:R:BAZ={UNTOUCHED}
"#,
    );
    assert_eq!(cfg.testpaths, vec!["unit_tests"]);
    assert_eq!(cfg.python_functions, vec!["test_*", "spec_*"]);
    assert_eq!(cfg.markers.len(), 2);
    assert_eq!(cfg.env.len(), 2);
    assert_eq!(cfg.env[0].key, "FOO");
    assert_eq!(cfg.env[0].value, "bar");
    assert_eq!(cfg.env[1].key, "BAZ");
    assert!(cfg.env[1].skip_if_set);
    assert!(!cfg.env[1].transform);
}

#[test]
fn parses_filterwarnings_import_mode_and_logging_options() {
    let mut cfg_toml = KytoConfig::default();
    cfg_toml
        .apply_toml(
            r#"
[tool.pytest.ini_options]
filterwarnings = [
    "error",
    "ignore:legacy.*:DeprecationWarning",
]
import_mode = "importlib"
log_cli = true
log_cli_level = "INFO"
log_cli_format = "%(levelname)s %(message)s"
log_level = "DEBUG"
"#,
            Path::new("pyproject.toml"),
        )
        .unwrap();
    assert_eq!(
        cfg_toml.filterwarnings,
        vec!["error", "ignore:legacy.*:DeprecationWarning"]
    );
    assert_eq!(cfg_toml.import_mode.as_deref(), Some("importlib"));
    assert!(cfg_toml.log_cli);
    assert_eq!(cfg_toml.log_cli_level.as_deref(), Some("INFO"));
    assert_eq!(
        cfg_toml.log_cli_format.as_deref(),
        Some("%(levelname)s %(message)s")
    );
    assert_eq!(cfg_toml.log_level.as_deref(), Some("DEBUG"));

    let mut cfg_ini = KytoConfig::default();
    cfg_ini.apply_ini(
        r#"
[pytest]
filterwarnings =
    error
    ignore:custom.*:UserWarning:mymod
log_cli = true
log_cli_level = WARNING
"#,
    );
    assert_eq!(
        cfg_ini.filterwarnings,
        vec!["error", "ignore:custom.*:UserWarning:mymod"]
    );
    assert!(cfg_ini.log_cli);
    assert_eq!(cfg_ini.log_cli_level.as_deref(), Some("WARNING"));
}

#[test]
fn parses_fallback_and_required_plugins_config() {
    let mut cfg = KytoConfig::default();
    cfg.apply_toml(
        r#"
[tool.pytest.ini_options]
required_plugins = ["pytest-django>=4.5", "pytest-mock"]

[tool.kyto]
fallback = "never"
fallback_ignore_plugins = ["sugar", "pytest-metadata"]
"#,
        Path::new("pyproject.toml"),
    )
    .unwrap();
    assert_eq!(
        cfg.required_plugins,
        vec!["pytest-django>=4.5", "pytest-mock"]
    );
    assert_eq!(cfg.fallback, Some(FallbackMode::Never));
    assert_eq!(
        cfg.fallback_ignore_plugins,
        vec!["sugar", "pytest-metadata"]
    );

    let mut kyto_toml_cfg = KytoConfig::default();
    kyto_toml_cfg
        .apply_toml(
            r#"
fallback = false
fallback_ignore_plugins = ["acme"]
"#,
            Path::new("kyto.toml"),
        )
        .unwrap();
    assert_eq!(kyto_toml_cfg.fallback, Some(FallbackMode::Never));
    assert_eq!(kyto_toml_cfg.fallback_ignore_plugins, vec!["acme"]);
}

#[test]
fn loads_pyproject_native_tool_pytest_table_fastapi_format() {
    let tmp = tempfile::TempDir::new().unwrap();
    let pyproject = tmp.path().join("pyproject.toml");
    fs::write(
        &pyproject,
        r#"
[project]
name = "fastapi-like"

[tool.pytest]
minversion = "9.0"
addopts = [
  "--strict-config",
  "--strict-markers",
  "--ignore=docs_src",
]
strict_xfail = true
filterwarnings = [
    "error",
]
timeout = "20"
"#,
    )
    .unwrap();

    let cfg = KytoConfig::load(None, None, &[tmp.path().to_path_buf()]).unwrap();
    assert_eq!(
        cfg.config_source.as_deref().map(canonicalize_lossy),
        Some(canonicalize_lossy(&pyproject))
    );
    assert_eq!(
        cfg.addopts,
        vec!["--strict-config", "--strict-markers", "--ignore=docs_src"]
    );
    assert!(cfg.xfail_strict);
    assert_eq!(cfg.filterwarnings, vec!["error"]);
    assert_eq!(cfg.timeout, Some(20.0));
    assert_eq!(
        cfg.ini_values.get("minversion").and_then(|v| v.as_str()),
        Some("9.0")
    );
    assert_eq!(
        cfg.ini_values.get("strict_xfail").and_then(|v| v.as_bool()),
        Some(true)
    );
    assert!(!cfg.ini_values.contains_key("ini_options"));

    // Float string timeout and INI strict_xfail alias
    let mut cfg_float_str = KytoConfig::default();
    cfg_float_str
        .apply_toml(
            r#"
[tool.pytest]
timeout = "20.5"
"#,
            Path::new("pyproject.toml"),
        )
        .unwrap();
    assert_eq!(cfg_float_str.timeout, Some(20.5));

    let mut cfg_ini = KytoConfig::default();
    cfg_ini.apply_ini("[pytest]\nstrict_xfail = true\ntimeout = 15.5\n");
    assert!(cfg_ini.xfail_strict);
    assert_eq!(cfg_ini.timeout, Some(15.5));
}

#[test]
fn pyproject_ini_options_does_not_leak_ini_options_and_discovery_avoids_false_positives() {
    let tmp = tempfile::TempDir::new().unwrap();
    let pyproject = tmp.path().join("pyproject.toml");
    fs::write(
        &pyproject,
        r#"
[tool.pytest.ini_options]
testpaths = ["tests"]
xfail_strict = true
timeout = 10
"#,
    )
    .unwrap();

    let cfg = KytoConfig::load(None, None, &[tmp.path().to_path_buf()]).unwrap();
    assert_eq!(
        cfg.config_source.as_deref().map(canonicalize_lossy),
        Some(canonicalize_lossy(&pyproject))
    );
    assert_eq!(cfg.testpaths, vec!["tests"]);
    assert!(cfg.xfail_strict);
    assert_eq!(cfg.timeout, Some(10.0));
    assert!(!cfg.ini_values.contains_key("ini_options"));

    // When both [tool.pytest.ini_options] and native [tool.pytest] exist, native overrides
    // ini_options, [tool.kyto] overrides both, and "ini_options" never enters ini_values.
    let mut both_cfg = KytoConfig::default();
    both_cfg
        .apply_toml(
            r#"
[tool.pytest.ini_options]
testpaths = ["legacy_tests"]
timeout = 10
xfail_strict = false

[tool.pytest]
timeout = "25"
strict_xfail = true

[tool.kyto]
fallback = "never"
"#,
            Path::new("pyproject.toml"),
        )
        .unwrap();
    assert_eq!(both_cfg.testpaths, vec!["legacy_tests"]);
    assert_eq!(both_cfg.timeout, Some(25.0));
    assert!(both_cfg.xfail_strict);
    assert_eq!(both_cfg.fallback, Some(FallbackMode::Never));
    assert!(!both_cfg.ini_values.contains_key("ini_options"));

    // Empty [tool.pytest] and comments must not cause false-positive config selection.
    assert!(!pyproject_has_pytest_or_kyto_config(
        "[project]\nname = \"demo\"\n\n[tool.pytest]\n"
    ));
    assert!(!pyproject_has_pytest_or_kyto_config(
        "[project]\nname = \"demo\"\n# [tool.pytest]\ndescription = \"uses [tool.pytest]\"\n"
    ));
    assert!(pyproject_has_pytest_or_kyto_config(
        "[tool.pytest.ini_options]\n"
    ));
    assert!(pyproject_has_pytest_or_kyto_config(
        "[tool.pytest]\nminversion = \"9.0\"\n"
    ));

    let tmp_empty = tempfile::TempDir::new().unwrap();
    let empty_pyproject = tmp_empty.path().join("pyproject.toml");
    fs::write(
        &empty_pyproject,
        "[project]\nname = \"demo\"\n\n[tool.pytest]\n",
    )
    .unwrap();
    let cfg_empty = KytoConfig::load(None, None, &[tmp_empty.path().to_path_buf()]).unwrap();
    assert_ne!(
        cfg_empty.config_source.as_deref().map(canonicalize_lossy),
        Some(canonicalize_lossy(&empty_pyproject))
    );

    let tmp_comment = tempfile::TempDir::new().unwrap();
    let comment_pyproject = tmp_comment.path().join("pyproject.toml");
    fs::write(
        &comment_pyproject,
        "[project]\nname = \"demo\"\n# [tool.pytest]\ndescription = \"uses [tool.pytest]\"\n",
    )
    .unwrap();
    let cfg_comment = KytoConfig::load(None, None, &[tmp_comment.path().to_path_buf()]).unwrap();
    assert_ne!(
        cfg_comment.config_source.as_deref().map(canonicalize_lossy),
        Some(canonicalize_lossy(&comment_pyproject))
    );

    // Empty [tool.pytest.ini_options] remains recognized (matches pytest / existing tests).
    let tmp_empty_ini = tempfile::TempDir::new().unwrap();
    let empty_ini_pyproject = tmp_empty_ini.path().join("pyproject.toml");
    fs::write(&empty_ini_pyproject, "[tool.pytest.ini_options]\n").unwrap();
    let cfg_empty_ini =
        KytoConfig::load(None, None, &[tmp_empty_ini.path().to_path_buf()]).unwrap();
    assert_eq!(
        cfg_empty_ini
            .config_source
            .as_deref()
            .map(canonicalize_lossy),
        Some(canonicalize_lossy(&empty_ini_pyproject))
    );
    assert!(!cfg_empty_ini.ini_values.contains_key("ini_options"));
}

#[test]
fn loads_standalone_pytest_toml_and_dot_pytest_toml() {
    let tmp = tempfile::TempDir::new().unwrap();
    let pytest_toml = tmp.path().join("pytest.toml");
    fs::write(
        &pytest_toml,
        r#"
[pytest]
minversion = "9.0"
addopts = ["-q", "--tb=short"]
strict_xfail = true
filterwarnings = ["error"]
timeout = "30.5"
"#,
    )
    .unwrap();
    // Also place a pyproject.toml in the same dir to verify pytest.toml takes precedence.
    fs::write(
        tmp.path().join("pyproject.toml"),
        "[tool.pytest]\ntimeout = \"5\"\n",
    )
    .unwrap();

    let cfg = KytoConfig::load(None, None, &[tmp.path().to_path_buf()]).unwrap();
    assert_eq!(
        cfg.config_source.as_deref().map(canonicalize_lossy),
        Some(canonicalize_lossy(&pytest_toml))
    );
    assert_eq!(cfg.addopts, vec!["-q", "--tb=short"]);
    assert!(cfg.xfail_strict);
    assert_eq!(cfg.filterwarnings, vec!["error"]);
    assert_eq!(cfg.timeout, Some(30.5));
    assert_eq!(
        cfg.ini_values.get("minversion").and_then(|v| v.as_str()),
        Some("9.0")
    );
    assert!(!cfg.ini_values.contains_key("pytest"));
    assert!(!cfg.ini_values.contains_key("ini_options"));

    // Verify `.pytest.toml` discovery as well.
    let tmp_dot = tempfile::TempDir::new().unwrap();
    let dot_pytest_toml = tmp_dot.path().join(".pytest.toml");
    fs::write(
        &dot_pytest_toml,
        "[pytest]\nstrict_xfail = true\ntimeout = \"12\"\n",
    )
    .unwrap();
    let cfg_dot = KytoConfig::load(None, None, &[tmp_dot.path().to_path_buf()]).unwrap();
    assert_eq!(
        cfg_dot.config_source.as_deref().map(canonicalize_lossy),
        Some(canonicalize_lossy(&dot_pytest_toml))
    );
    assert!(cfg_dot.xfail_strict);
    assert_eq!(cfg_dot.timeout, Some(12.0));
}

#[test]
fn parses_async_options_in_toml_and_ini() {
    let mut cfg_toml = KytoConfig::default();
    cfg_toml
        .apply_toml(
            r#"
[tool.pytest.ini_options]
asyncio_mode = "auto"
asyncio_debug = true
asyncio_default_fixture_loop_scope = "module"
asyncio_default_test_loop_scope = "session"
anyio_mode = "strict"
"#,
            Path::new("pyproject.toml"),
        )
        .unwrap();
    assert_eq!(cfg_toml.asyncio_mode.as_deref(), Some("auto"));
    assert!(cfg_toml.asyncio_debug);
    assert_eq!(
        cfg_toml.asyncio_default_fixture_loop_scope.as_deref(),
        Some("module")
    );
    assert_eq!(
        cfg_toml.asyncio_default_test_loop_scope.as_deref(),
        Some("session")
    );
    assert_eq!(cfg_toml.anyio_mode.as_deref(), Some("strict"));

    let mut cfg_ini = KytoConfig::default();
    cfg_ini.apply_ini(
        r#"
[pytest]
asyncio_mode = strict
asyncio_debug = true
asyncio_default_fixture_loop_scope = fixture-scope
asyncio_default_test_loop_scope = class
anyio_mode = auto
"#,
    );
    assert_eq!(cfg_ini.asyncio_mode.as_deref(), Some("strict"));
    assert!(cfg_ini.asyncio_debug);
    assert_eq!(
        cfg_ini.asyncio_default_fixture_loop_scope.as_deref(),
        Some("fixture-scope")
    );
    assert_eq!(
        cfg_ini.asyncio_default_test_loop_scope.as_deref(),
        Some("class")
    );
    assert_eq!(cfg_ini.anyio_mode.as_deref(), Some("auto"));
}

#[test]
fn parses_doctest_options_in_toml_and_ini() {
    let def = KytoConfig::default();
    assert_eq!(def.doctest_optionflags, vec!["ELLIPSIS"]);
    assert_eq!(def.doctest_encoding, "utf-8");

    let mut cfg_toml = KytoConfig::default();
    cfg_toml
        .apply_toml(
            r#"
[tool.pytest.ini_options]
doctest_optionflags = ["NORMALIZE_WHITESPACE", "NUMBER", "ALLOW_UNICODE"]
doctest_encoding = "latin-1"
"#,
            Path::new("pyproject.toml"),
        )
        .unwrap();
    assert_eq!(
        cfg_toml.doctest_optionflags,
        vec!["NORMALIZE_WHITESPACE", "NUMBER", "ALLOW_UNICODE"]
    );
    assert_eq!(cfg_toml.doctest_encoding, "latin-1");

    let mut cfg_ini = KytoConfig::default();
    cfg_ini.apply_ini(
        r#"
[pytest]
doctest_optionflags = ELLIPSIS IGNORE_EXCEPTION_DETAIL
doctest_encoding = utf-16
"#,
    );
    assert_eq!(
        cfg_ini.doctest_optionflags,
        vec!["ELLIPSIS", "IGNORE_EXCEPTION_DETAIL"]
    );
    assert_eq!(cfg_ini.doctest_encoding, "utf-16");
}

#[test]
fn apply_overrides_updates_typed_fields_junit_options_and_ini_values() {
    let mut cfg = KytoConfig::default();
    cfg.apply_toml(
        r#"
[tool.pytest.ini_options]
addopts = "-q --tb=line"
testpaths = ["tests"]
filterwarnings = ["error"]
xfail_strict = false
timeout = 30
junit_family = "xunit2"
junit_suite_name = "from_toml"
junit_logging = "no"
junit_log_passing_tests = true
junit_duration_report = "total"
env = ["OLD=1"]
"#,
        Path::new("pyproject.toml"),
    )
    .unwrap();
    assert_eq!(cfg.junit_family.as_deref(), Some("xunit2"));
    assert_eq!(cfg.junit_suite_name.as_deref(), Some("from_toml"));
    assert_eq!(cfg.junit_logging.as_deref(), Some("no"));
    assert!(cfg.junit_log_passing_tests);
    assert_eq!(cfg.junit_duration_report.as_deref(), Some("total"));

    // Last override wins; empty values clear list/optional fields.
    cfg.apply_overrides(&[
        "addopts=".to_string(),
        "testpaths=".to_string(),
        "filterwarnings=default".to_string(),
        "xfail_strict=true".to_string(),
        "timeout=".to_string(),
        "junit_family=xunit2".to_string(),
        "junit_family=legacy".to_string(),
        "junit_suite_name=ci".to_string(),
        "junit_logging=all".to_string(),
        "junit_log_passing_tests=false".to_string(),
        "junit_duration_report=call".to_string(),
        "env=NEW_KEY=a=b".to_string(),
        "custom_key=override_val".to_string(),
    ])
    .unwrap();

    assert!(cfg.addopts.is_empty());
    assert!(cfg.testpaths.is_empty());
    assert_eq!(cfg.filterwarnings, vec!["default"]);
    assert!(cfg.xfail_strict);
    assert_eq!(cfg.timeout, None);
    assert_eq!(cfg.junit_family.as_deref(), Some("legacy"));
    assert_eq!(cfg.junit_suite_name.as_deref(), Some("ci"));
    assert_eq!(cfg.junit_logging.as_deref(), Some("all"));
    assert!(!cfg.junit_log_passing_tests);
    assert_eq!(cfg.junit_duration_report.as_deref(), Some("call"));
    assert_eq!(cfg.env.len(), 1);
    assert_eq!(cfg.env[0].key, "NEW_KEY");
    assert_eq!(cfg.env[0].value, "a=b");
    assert_eq!(
        cfg.ini_values.get("custom_key").and_then(|v| v.as_str()),
        Some("override_val")
    );

    // Malformed override without `=` returns a pytest-compatible usage error.
    let err = cfg
        .apply_overrides(&["no_equals_here".to_string()])
        .unwrap_err();
    assert!(
        err.contains("-o/--override-ini expects option=value style"),
        "{err}"
    );
}
