//! Unit tests for CLI parsing and target specs.

use super::*;
use std::path::PathBuf;

#[test]
fn parses_nodeid_target() {
    let t = TargetSpec::parse("tests/test_math.py::TestAdd::test_one[1-2]");
    assert_eq!(t.path, PathBuf::from("tests/test_math.py"));
    assert_eq!(t.node_suffix.as_deref(), Some("TestAdd::test_one[1-2]"));

    let t2 = TargetSpec::parse("tests/");
    assert_eq!(t2.path, PathBuf::from("tests/"));
    assert_eq!(t2.node_suffix, None);
}

#[test]
fn parses_cov_and_randomly_and_unknown_custom_flags() {
    let argv: Vec<String> = [
        "kyto",
        "-v",
        "--cov=mypkg",
        "--cov-report=term-missing",
        "--cov-fail-under=80",
        "--randomly-seed=1234",
        "--runslow",
        "--env",
        "staging",
        "tests/",
    ]
    .iter()
    .map(|s| s.to_string())
    .collect();

    let cli = Cli::parse_from_with_extra_args(&argv).unwrap();
    assert_eq!(cli.verbose, 1);
    assert_eq!(cli.cov, vec!["mypkg"]);
    assert_eq!(cli.cov_report, vec!["term-missing"]);
    assert_eq!(cli.cov_fail_under, Some(80.0));
    assert_eq!(cli.randomly_seed.as_deref(), Some("1234"));
    assert!(cli.randomly_enabled());
    assert!(cli.coverage_enabled());
    assert_eq!(cli.extra_args, vec!["--runslow", "--env"]);
    assert_eq!(
        cli.pending_custom_tokens,
        vec!["--runslow", "--env", "staging", "tests/"]
    );
}

#[test]
fn doctor_subcommand_sets_flag_and_keeps_args() {
    let argv: Vec<String> = ["kyto", "doctor", "-p", "no:django", "--runslow", "tests/"]
        .iter()
        .map(|s| s.to_string())
        .collect();
    let cli = Cli::parse_from_with_extra_args(&argv).unwrap();
    assert!(cli.doctor);
    assert_eq!(cli.plugins, vec!["no:django"]);
    assert_eq!(cli.extra_args, vec!["--runslow"]);
    assert!(!cli.raw_args.contains(&"doctor".to_string()));

    // `doctor` only counts as a command in first position; `./doctor` is a path.
    let argv: Vec<String> = ["kyto", "./doctor"].iter().map(|s| s.to_string()).collect();
    let cli = Cli::parse_from_with_extra_args(&argv).unwrap();
    assert!(!cli.doctor);
    assert_eq!(cli.targets, vec!["./doctor"]);

    // `kyto doctor doctor` checks the `doctor` dir.
    let argv: Vec<String> = ["kyto", "doctor", "doctor"].iter().map(|s| s.to_string()).collect();
    let cli = Cli::parse_from_with_extra_args(&argv).unwrap();
    assert!(cli.doctor);
    assert_eq!(cli.targets, vec!["doctor"]);
}

#[test]
fn bare_cov_defaults_to_dot() {
    let argv: Vec<String> = ["kyto", "tests/", "--cov"]
        .iter()
        .map(|s| s.to_string())
        .collect();
    let cli = Cli::parse_from_with_extra_args(&argv).unwrap();
    assert_eq!(cli.cov, vec!["."]);
    assert_eq!(cli.targets, vec!["tests/"]);
}

#[test]
fn parses_semantic_parity_flags() {
    let argv: Vec<String> = [
        "kyto",
        "--import-mode=importlib",
        "-W",
        "error",
        "-Wignore::DeprecationWarning",
        "-ra",
        "--show-capture=log",
        "--pdb",
        "--pdbcls=pdb:Pdb",
        "--log-cli-level=INFO",
        "--disable-warnings",
        "tests/",
    ]
    .iter()
    .map(|s| s.to_string())
    .collect();
    let cli = Cli::parse_from_with_extra_args(&argv).unwrap();
    assert_eq!(cli.import_mode, Some(ImportMode::Importlib));
    assert_eq!(
        cli.pythonwarnings,
        vec!["error", "ignore::DeprecationWarning"]
    );
    assert_eq!(cli.report_chars.as_deref(), Some("a"));
    assert_eq!(cli.effective_show_capture(), ShowCapture::Log);
    assert!(cli.pdb);
    assert_eq!(cli.pdbcls.as_deref(), Some("pdb:Pdb"));
    assert_eq!(cli.effective_workers(), 1);
    assert_eq!(cli.log_cli_level.as_deref(), Some("INFO"));
    assert!(cli.disable_warnings);
}

#[test]
fn parses_async_plugin_flags() {
    let argv: Vec<String> = [
        "kyto",
        "--asyncio-mode=strict",
        "--asyncio-debug",
        "--anyio-mode=auto",
        "tests/",
    ]
    .iter()
    .map(|s| s.to_string())
    .collect();
    let cli = Cli::parse_from_with_extra_args(&argv).unwrap();
    assert_eq!(cli.asyncio_mode.as_deref(), Some("strict"));
    assert!(cli.asyncio_debug);
    assert_eq!(cli.anyio_mode.as_deref(), Some("auto"));
    assert!(cli.extra_args.is_empty());
}

#[test]
fn parses_fallback_and_plugin_flags() {
    let argv: Vec<String> = [
        "kyto",
        "-p",
        "no:django",
        "-pmy_plugin",
        "--fallback=never",
        "tests/",
    ]
    .iter()
    .map(|s| s.to_string())
    .collect();
    let cli = Cli::parse_from_with_extra_args(&argv).unwrap();
    assert_eq!(cli.plugins, vec!["no:django", "my_plugin"]);
    assert_eq!(cli.fallback, Some(FallbackMode::Never));
    assert_eq!(
        cli.effective_fallback_mode(Some(FallbackMode::Always)),
        FallbackMode::Never
    );

    let argv2: Vec<String> = ["kyto", "--no-fallback", "tests/"]
        .iter()
        .map(|s| s.to_string())
        .collect();
    let cli2 = Cli::parse_from_with_extra_args(&argv2).unwrap();
    assert!(cli2.no_fallback);
    assert_eq!(
        cli2.effective_fallback_mode(Some(FallbackMode::Always)),
        FallbackMode::Never
    );
}
