//! Native pytest-split options and duration-file persistence. Selection runs on final Python items.
use anyhow::{Context, Result, bail};
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;
use std::fs;
use std::path::PathBuf;

use crate::cli::Cli;
use crate::protocol::TestResultRecord;

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct SplitOptions {
    pub active: bool,
    pub splits: Option<usize>,
    pub group: Option<usize>,
    pub splitting_algorithm: String,
    pub durations_path: PathBuf,
    pub store_durations: bool,
    pub clean_durations: bool,
    pub durations: BTreeMap<String, f64>,
}

impl SplitOptions {
    pub fn from_cli(cli: &Cli, disabled: bool) -> Result<Self, String> {
        let flags = [
            (cli.splits.is_some(), "--splits"),
            (cli.split_group.is_some(), "--group"),
            (cli.splitting_algorithm.is_some(), "--splitting-algorithm"),
            (cli.durations_path.is_some(), "--durations-path"),
            (cli.store_durations, "--store-durations"),
            (cli.clean_durations, "--clean-durations"),
        ];
        if disabled && let Some((_, flag)) = flags.iter().find(|(set, _)| *set) {
            return Err(format!(
                "unrecognized argument {flag} (pytest-split is disabled)"
            ));
        }
        let parse = |flag: &str, raw: &Option<String>| -> Result<Option<i64>, String> {
            raw.as_ref()
                .map(|s| {
                    s.parse()
                        .map_err(|_| format!("argument {flag}: invalid int value: {s:?}"))
                })
                .transpose()
        };
        let splits = parse("--splits", &cli.splits)?;
        let group = parse("--group", &cli.split_group)?;
        match (splits, group) {
            (Some(_), None) => return Err("argument `--group` is required".into()),
            (None, Some(_)) => return Err("argument `--splits` is required".into()),
            (Some(n), _) if n < 1 => return Err("argument `--splits` must be >= 1".into()),
            (Some(n), Some(g)) if g < 1 || g > n => {
                return Err(format!("argument `--group` must be >= 1 and <= {n}"));
            }
            _ => {}
        }
        let algorithm = cli
            .splitting_algorithm
            .as_deref()
            .unwrap_or("duration_based_chunks");
        if !["duration_based_chunks", "least_duration"].contains(&algorithm) {
            return Err(format!(
                "argument --splitting-algorithm: invalid choice: {algorithm:?}"
            ));
        }
        let cwd = std::env::current_dir().map_err(|e| e.to_string())?;
        let path = cli
            .durations_path
            .clone()
            .unwrap_or_else(|| cwd.join(".test_durations"));
        Ok(Self {
            active: flags.iter().any(|(set, _)| *set),
            splits: splits.map(|v| v as usize),
            group: group.map(|v| v as usize),
            splitting_algorithm: algorithm.into(),
            durations_path: path,
            store_durations: cli.store_durations,
            clean_durations: cli.clean_durations,
            durations: BTreeMap::new(),
        })
    }

    pub fn load_durations(&mut self) -> Result<()> {
        if self.splits.is_none() && !self.store_durations {
            return Ok(());
        }
        let bytes = match fs::read(&self.durations_path) {
            Ok(bytes) => bytes,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(()),
            Err(e) => {
                return Err(e)
                    .with_context(|| format!("reading {}", self.durations_path.display()));
            }
        };
        let parse = || -> Result<BTreeMap<String, f64>> {
            let value: serde_json::Value = serde_json::from_slice(&bytes)?;
            let durations: BTreeMap<String, f64> = if value.is_array() {
                serde_json::from_value::<Vec<(String, f64)>>(value)?
                    .into_iter()
                    .collect()
            } else {
                serde_json::from_value(value)?
            };
            if durations.values().any(|v: &f64| !v.is_finite() || *v < 0.0) {
                bail!("durations must be finite, non-negative numbers");
            }
            Ok(durations)
        };
        self.durations = parse().with_context(|| {
            format!(
                "loading pytest-split durations from {}",
                self.durations_path.display()
            )
        })?;
        Ok(())
    }

    /// The controller writes once, merging results from all workers in seconds.
    pub fn store(&self, results: &[TestResultRecord]) -> Result<()> {
        if !self.store_durations {
            return Ok(());
        }
        let mut durations = if self.clean_durations {
            BTreeMap::new()
        } else {
            self.durations.clone()
        };
        for rec in results
            .iter()
            .filter(|r| !r.is_subtest && r.phase != "collect")
        {
            let seconds = [
                (rec.duration_ms, false),
                (rec.setup_duration_ms, true),
                (rec.teardown_duration_ms, true),
            ]
            .into_iter()
            .filter(|(ms, bounded)| ms.is_finite() && *ms >= 0.0 && (!bounded || *ms <= 600_000.0))
            .map(|(ms, _)| ms / 1000.0)
            .sum::<f64>();
            durations.insert(rec.nodeid.clone(), seconds);
        }
        let bytes = serde_json::to_vec_pretty(&durations)?;
        fs::write(&self.durations_path, bytes).with_context(|| {
            format!(
                "storing pytest-split durations in {}",
                self.durations_path.display()
            )
        })?;
        println!(
            "\n[pytest-split] Stored test durations in {}",
            self.durations_path.display()
        );
        Ok(())
    }
}
