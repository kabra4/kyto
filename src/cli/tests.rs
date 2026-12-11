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
    let argv: Vec<String> = ["kyto", "doctor", "doctor"]
        .iter()
        .map(|s| s.to_string())
        .collect();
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

#[test]
fn parses_and_validates_xdist_scheduling_flags() {
    let parse = |args: &[&str]| {
        let argv: Vec<String> = std::iter::once("kyto")
            .chain(args.iter().copied())
            .map(String::from)
            .collect();
        Cli::parse_from_with_extra_args(&argv).unwrap()
    };

    // Default sequential (no -n)
    let p_seq = parse(&[]).resolve_xdist_plan(false).unwrap();
    assert!(!p_seq.distributed);
    assert_eq!(p_seq.workers, 1);
    assert_eq!(p_seq.dist_mode, DistMode::No);

    // -n 0 disables distribution even when --dist is set
    let p_zero = parse(&["-n", "0", "--dist=loadscope"])
        .resolve_xdist_plan(false)
        .unwrap();
    assert!(!p_zero.distributed);
    assert_eq!(p_zero.workers, 1);
    assert_eq!(p_zero.dist_mode, DistMode::No);
    assert_eq!(p_zero.numprocesses_opt, Some(0));

    // -n 1 runs distributed with 1 worker (gw0)
    let p_one = parse(&["-n", "1"]).resolve_xdist_plan(false).unwrap();
    assert!(p_one.distributed);
    assert!(!p_one.is_auto);
    assert_eq!(p_one.workers, 1);
    assert_eq!(p_one.dist_mode, DistMode::Load);

    // -n auto / -n logical mark is_auto = true (eligible for adaptive small-suite capping)
    let p_auto = parse(&["-n", "auto"]).resolve_xdist_plan(false).unwrap();
    assert!(p_auto.distributed);
    assert!(p_auto.is_auto);
    assert!(p_auto.workers >= 1);
    let p_logical = parse(&["-n", "logical"]).resolve_xdist_plan(false).unwrap();
    assert!(p_logical.distributed);
    assert!(p_logical.is_auto);

    // -n 8 --maxprocesses=3 --dist=loadgroup caps to 3
    let p_cap = parse(&["-n", "8", "--maxprocesses=3", "--dist=loadgroup"])
        .resolve_xdist_plan(false)
        .unwrap();
    assert!(p_cap.distributed);
    assert!(!p_cap.is_auto);
    assert_eq!(p_cap.workers, 3);
    assert_eq!(p_cap.dist_mode, DistMode::LoadGroup);
    assert_eq!(p_cap.numprocesses_opt, Some(3));
    assert_eq!(p_cap.maxprocesses_opt, Some(3));

    // --dist=no overrides -n 4
    let p_no = parse(&["-n", "4", "--dist", "no"])
        .resolve_xdist_plan(false)
        .unwrap();
    assert!(!p_no.distributed);
    assert_eq!(p_no.workers, 1);
    assert_eq!(p_no.dist_mode, DistMode::No);

    // -p no:xdist disables distribution
    let p_dis = parse(&["-n", "4", "--dist=loadscope"])
        .resolve_xdist_plan(true)
        .unwrap();
    assert!(!p_dis.distributed);
    assert_eq!(p_dis.workers, 1);
    assert_eq!(p_dis.dist_mode, DistMode::No);

    // Invalid values return descriptive errors
    assert!(
        parse(&["-n", "4", "--dist=bogus"])
            .resolve_xdist_plan(false)
            .is_err()
    );
    assert!(parse(&["-n", "bogus"]).resolve_xdist_plan(false).is_err());
    assert!(
        parse(&["-n", "4", "--maxprocesses=0"])
            .resolve_xdist_plan(false)
            .is_err()
    );
}

#[test]
fn parses_and_validates_doctest_flags() {
    let parse = |args: &[&str]| {
        let argv: Vec<String> = std::iter::once("kyto")
            .chain(args.iter().copied())
            .map(String::from)
            .collect();
        Cli::parse_from_with_extra_args(&argv).unwrap()
    };

    let cli = parse(&[
        "--doctest-modules",
        "--doctest-glob=*.rst",
        "--doctest-glob",
        "docs/*.md",
        "--doctest-report=NDIFF",
        "--doctest-ignore-import-errors",
        "--doctest-continue-on-failure",
    ]);
    assert!(cli.doctest_modules);
    assert_eq!(cli.doctest_glob, vec!["*.rst", "docs/*.md"]);
    assert!(cli.doctest_ignore_import_errors);
    assert!(cli.doctest_continue_on_failure);
    assert_eq!(cli.resolve_doctest_report().unwrap(), DoctestReport::Ndiff);
    assert!(cli.extra_args.is_empty());

    assert_eq!(
        parse(&[]).resolve_doctest_report().unwrap(),
        DoctestReport::Udiff
    );
    assert_eq!(
        parse(&["--doctest-report=only_first_failure"])
            .resolve_doctest_report()
            .unwrap(),
        DoctestReport::OnlyFirstFailure
    );
    assert!(
        parse(&["--doctest-report=bogus"])
            .resolve_doctest_report()
            .is_err()
    );
}

#[test]
fn parses_fail_slow_durations_like_the_plugin() {
    // Expected values come from `pytest_fail_slow.parse_duration` 0.6.0.
    let cases: &[(&str, f64)] = &[
        ("1", 1.0),
        ("2.5", 2.5),
        ("1h", 3600.0),
        ("2 hours", 7200.0),
        ("1.5m", 90.0),
        ("3mins", 180.0),
        ("10 minutes", 600.0),
        ("4s", 4.0),
        ("5secs", 5.0),
        ("6 seconds", 6.0),
        ("250ms", 0.25),
        ("7msec", 0.007),
        ("8 milliseconds", 0.008),
        ("9milli", 0.009000000000000001),
        ("100us", 9.999999999999999e-05),
        ("100\u{3bc}s", 9.999999999999999e-05),
        ("100\u{b5}s", 9.999999999999999e-05),
        ("3 micro", 3e-06),
        ("12microseconds", 1.2e-05),
        ("1E3MS", 1.0),
        (" 5 s ", 5.0),
        (".5s", 0.5),
        ("5.s", 5.0),
    ];
    for (raw, want) in cases {
        assert_eq!(parse_fail_slow_duration(raw), Ok(*want), "{raw:?}");
    }
    for raw in ["abc", "1x", "s", "ms5", "1 2s", "1mss"] {
        assert!(parse_fail_slow_duration(raw).is_err(), "{raw:?}");
    }
    let parse = |args: &[&str]| {
        let argv: Vec<String> = std::iter::once("kyto")
            .chain(args.iter().copied())
            .map(String::from)
            .collect();
        Cli::parse_from_with_extra_args(&argv)
    };
    assert_eq!(
        parse(&["--fail-slow", "100ms"]).unwrap().fail_slow,
        Some(0.1)
    );
    assert_eq!(
        parse(&["--fail-slow-setup=2"]).unwrap().fail_slow_setup,
        Some(2.0)
    );
    assert!(parse(&["--fail-slow", "soon"]).is_err());
}

#[test]
fn parses_vcr_flags_and_rejects_unknown_record_modes() {
    let parse = |args: &[&str]| {
        let argv: Vec<String> = std::iter::once("kyto")
            .chain(args.iter().copied())
            .map(String::from)
            .collect();
        Cli::parse_from_with_extra_args(&argv)
    };
    let cli = parse(&[
        "--record-mode",
        "new_episodes",
        "--block-network",
        "--vcr-record=all",
    ])
    .unwrap();
    assert_eq!(cli.record_mode.as_deref(), Some("new_episodes"));
    assert_eq!(
        cli.recording_flags(),
        vec!["--record-mode", "--block-network"]
    );
    assert_eq!(cli.pytest_vcr_flags(), vec!["--vcr-record"]);
    assert!(cli.extra_args.is_empty());
    assert!(parse(&["--record-mode", "sometimes"]).is_err());
    // "rewrite" is pytest-recording only.
    assert!(parse(&["--vcr-record", "rewrite"]).is_err());
}

#[test]
fn parses_pytest_socket_flags() {
    let argv: Vec<String> = [
        "kyto",
        "--disable-socket",
        "--allow-hosts=127.0.0.1,localhost",
        "--allow-unix-socket",
    ]
    .iter()
    .map(|s| s.to_string())
    .collect();
    let mut cli = Cli::parse_from_with_extra_args(&argv).unwrap();
    assert!(cli.extra_args.is_empty());
    assert_eq!(
        cli.socket_flags(),
        vec!["--disable-socket", "--allow-hosts", "--allow-unix-socket"]
    );
    cli.socket_active = true;
    let opts = cli.socket_options();
    assert!(opts.active && opts.disable_socket && opts.allow_unix_socket);
    assert!(!opts.force_enable_socket);
    assert_eq!(opts.allow_hosts.as_deref(), Some("127.0.0.1,localhost"));
}

#[test]
fn parses_override_ini_and_junit_flags_fast_and_slow_paths() {
    let parse = |args: &[&str]| {
        let argv: Vec<String> = std::iter::once("kyto")
            .chain(args.iter().copied())
            .map(String::from)
            .collect();
        Cli::parse_from_with_extra_args(&argv).unwrap()
    };

    let cli = parse(&[
        "-o",
        "junit_family=legacy",
        "-oxfail_strict=true",
        "--override-ini",
        "addopts=-v -x",
        "--override-ini=env=FOO=1",
        "--junit-xml=out.xml",
        "--junit-prefix",
        "ci",
    ]);
    assert_eq!(
        cli.override_ini,
        vec![
            "junit_family=legacy",
            "xfail_strict=true",
            "addopts=-v -x",
            "env=FOO=1",
        ]
    );
    assert_eq!(cli.junitxml, Some(PathBuf::from("out.xml")));
    assert_eq!(cli.junit_prefix.as_deref(), Some("ci"));
    assert!(cli.extra_args.is_empty());

    // Slow path alongside an unknown custom conftest flag.
    let cli_slow = parse(&[
        "-o",
        "junit_family=legacy",
        "-ocustom=val",
        "--override-ini=junit_suite_name=ci",
        "--my-custom-flag=42",
        "--junitprefix=pkg",
    ]);
    assert_eq!(
        cli_slow.override_ini,
        vec!["junit_family=legacy", "custom=val", "junit_suite_name=ci"]
    );
    assert_eq!(cli_slow.junit_prefix.as_deref(), Some("pkg"));
    assert_eq!(cli_slow.extra_args, vec!["--my-custom-flag=42"]);
}
