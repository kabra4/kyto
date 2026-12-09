//! Argv parsing that keeps unknown flags for `pytest_addoption` and handles `kyto doctor`.

use clap::{CommandFactory, Parser};
use std::collections::{HashMap, HashSet};

use super::args::Cli;

/// Information about a known flag derived directly from `Cli::command()`.
#[derive(Debug, Clone, Copy)]
struct FlagSpec {
    takes_value: bool,
    optional_value: bool,
}

fn known_flag_specs() -> (HashMap<String, FlagSpec>, HashMap<char, FlagSpec>) {
    let cmd = Cli::command();
    let mut longs: HashMap<String, FlagSpec> = HashMap::new();
    let mut shorts: HashMap<char, FlagSpec> = HashMap::new();

    for arg in cmd.get_arguments() {
        let takes_value = arg.get_action().takes_values();
        let optional_value = takes_value
            && arg
                .get_num_args()
                .map(|r| r.min_values() == 0)
                .unwrap_or(false);
        let spec = FlagSpec {
            takes_value,
            optional_value,
        };
        if let Some(l) = arg.get_long() {
            longs.insert(l.to_string(), spec);
        }
        if let Some(aliases) = arg.get_all_aliases() {
            for a in aliases {
                longs.insert(a.to_string(), spec);
            }
        }
        if let Some(s) = arg.get_short() {
            shorts.insert(s, spec);
        }
        if let Some(saliases) = arg.get_all_short_aliases() {
            for s in saliases {
                shorts.insert(s, spec);
            }
        }
    }
    (longs, shorts)
}

/// Heuristic check for whether a CLI token looks like a filesystem path or nodeid target.
pub fn looks_like_target_path(tok: &str) -> bool {
    if tok.starts_with('-') {
        return false;
    }
    let path_part = tok.split_once("::").map(|(p, _)| p).unwrap_or(tok);
    if path_part.is_empty() {
        return false;
    }
    std::path::Path::new(path_part).exists()
}

impl Cli {
    /// Parse CLI arguments from `std::env::args()`, cleanly preserving unknown flags so
    /// `conftest.py`'s `pytest_addoption(parser)` can claim them.
    pub fn parse_with_extra_args() -> Result<Self, clap::Error> {
        let args: Vec<String> = std::env::args().collect();
        Self::parse_from_with_extra_args(&args)
    }

    pub fn parse_from_with_extra_args(raw_argv: &[String]) -> Result<Self, clap::Error> {
        // `kyto doctor [ARGS]`: same arguments as a test run. A test dir named `doctor`
        // must be passed as `./doctor`.
        if raw_argv.get(1).map(String::as_str) == Some("doctor") {
            let mut argv = raw_argv.to_vec();
            argv.remove(1);
            // Parse the rest without re-checking, so `kyto doctor doctor` targets `doctor/`.
            let mut cli = Self::parse_args(&argv)?;
            cli.doctor = true;
            return Ok(cli);
        }
        Self::parse_args(raw_argv)
    }

    fn parse_args(raw_argv: &[String]) -> Result<Self, clap::Error> {
        let raw_tail: Vec<String> = raw_argv.iter().skip(1).cloned().collect();

        // Help and version always go directly to clap.
        let mut before_dashdash = true;
        for tok in &raw_tail {
            if tok == "--" {
                before_dashdash = false;
                continue;
            }
            if before_dashdash && matches!(tok.as_str(), "-h" | "--help" | "-V" | "--version") {
                return Self::try_parse_from(raw_argv);
            }
        }

        // Fast path: if clap parses cleanly with no unknown flags, we're done!
        if let Ok(mut cli) = Self::try_parse_from(raw_argv) {
            cli.raw_args = raw_tail;
            return Ok(cli);
        }

        // Slow path: split known kyto flags from unknown flags + positionals so
        // `pytest_addoption` in conftest.py can parse custom flags accurately.
        let (known_longs, known_shorts) = known_flag_specs();
        let mut known_argv: Vec<String> = vec![raw_argv
            .first()
            .cloned()
            .unwrap_or_else(|| "kyto".to_string())];
        let mut pending_tokens: Vec<String> = Vec::new();
        let mut unknown_flags: Vec<String> = Vec::new();
        let mut candidate_targets: Vec<String> = Vec::new();
        let mut forced_targets: Vec<String> = Vec::new();

        let mut i = 1usize;
        let mut seen_dashdash = false;
        while i < raw_argv.len() {
            let tok = &raw_argv[i];
            if seen_dashdash {
                forced_targets.push(tok.clone());
                i += 1;
                continue;
            }
            if tok == "--" {
                seen_dashdash = true;
                i += 1;
                continue;
            }
            if let Some(rest) = tok.strip_prefix("--") {
                let (name, has_eq) = match rest.split_once('=') {
                    Some((n, _)) => (n, true),
                    None => (rest, false),
                };
                if let Some(spec) = known_longs.get(name) {
                    known_argv.push(tok.clone());
                    if !has_eq && spec.takes_value {
                        if !spec.optional_value {
                            if i + 1 < raw_argv.len() {
                                i += 1;
                                known_argv.push(raw_argv[i].clone());
                            }
                        } else if i + 1 < raw_argv.len() && !raw_argv[i + 1].starts_with('-') {
                            i += 1;
                            known_argv.push(raw_argv[i].clone());
                        }
                    }
                } else {
                    unknown_flags.push(tok.clone());
                    pending_tokens.push(tok.clone());
                }
                i += 1;
                continue;
            }
            if tok.starts_with('-') && tok.len() > 1 {
                let chars: Vec<char> = tok[1..].chars().collect();
                let first = chars[0];
                if let Some(spec) = known_shorts.get(&first) {
                    if spec.takes_value {
                        known_argv.push(tok.clone());
                        if chars.len() == 1 && !spec.optional_value && i + 1 < raw_argv.len() {
                            i += 1;
                            known_argv.push(raw_argv[i].clone());
                        }
                        i += 1;
                        continue;
                    }
                    // All chars must be known non-value short flags (e.g. `-vq`, `-vv`, `-xs`)
                    let all_known_bool = chars.iter().all(|c| {
                        known_shorts
                            .get(c)
                            .map(|s| !s.takes_value)
                            .unwrap_or(false)
                    });
                    if all_known_bool {
                        known_argv.push(tok.clone());
                        i += 1;
                        continue;
                    }
                }
                unknown_flags.push(tok.clone());
                pending_tokens.push(tok.clone());
                i += 1;
                continue;
            }

            // Positional token (could be either a target path or a value for a preceding unknown flag)
            if looks_like_target_path(tok) {
                candidate_targets.push(tok.clone());
            }
            pending_tokens.push(tok.clone());
            i += 1;
        }

        // If no unknown flags were actually present, re-run clap on raw_argv to surface the real error
        // (for instance, invalid enum value or missing required value on a known flag!).
        if unknown_flags.is_empty() {
            return Self::try_parse_from(raw_argv);
        }

        // Parse the known flags first so clap validates them (e.g. invalid --tb=bogus still errors).
        if !forced_targets.is_empty() {
            known_argv.push("--".to_string());
            known_argv.extend(forced_targets.iter().cloned());
        }
        let mut cli = Self::try_parse_from(&known_argv)?;

        // Seed candidate targets so config/conftest discovery can find rootdir & conftests before
        // `pytest_addoption` does exact argparse disambiguation of `pending_custom_tokens`.
        let mut seen_t: HashSet<String> = cli.targets.iter().cloned().collect();
        for t in candidate_targets {
            if seen_t.insert(t.clone()) {
                cli.targets.push(t);
            }
        }
        cli.extra_args = unknown_flags;
        cli.pending_custom_tokens = pending_tokens;
        cli.forced_targets = forced_targets;
        cli.raw_args = raw_tail;
        Ok(cli)
    }
}
