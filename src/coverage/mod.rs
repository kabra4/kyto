//! Code coverage: `CoverageSession` builds from CLI/config, then merges worker data and writes reports.

mod collect;
mod model;
mod report_files;
mod statements;
mod terminal;

use anyhow::{Context, Result};
use owo_colors::OwoColorize;
use rayon::prelude::*;
use std::collections::{BTreeMap, BTreeSet};
use std::fs;
use std::path::PathBuf;

use crate::config::{KytoConfig, absolutize};
use crate::discover::make_rel_path;
use collect::{collect_target_py_files, merge_context_shards, merge_coverage_shards};
use report_files::{write_cobertura_xml, write_html_report, write_json_report, write_lcov_report};
use terminal::print_terminal_coverage;

pub use collect::resolve_cov_source_roots;
pub use model::{CovReportSpec, CoverageSummary, FileCoverage};
pub use statements::{StatementSpan, extract_executable_statements};
pub use terminal::format_missing_ranges;

#[derive(Debug, Clone)]
pub struct CoverageSession {
    pub rootdir: PathBuf,
    pub source_roots: Vec<PathBuf>,
    pub omit_patterns: Vec<String>,
    pub include_patterns: Vec<String>,
    pub exclude_lines: Vec<String>,
    pub norecursedirs: Vec<String>,
    pub reports: Vec<CovReportSpec>,
    pub fail_under: Option<f64>,
    pub branch: bool,
    /// `--cov-context=test`: record which test phase ran each line.
    pub contexts: bool,
    pub shard_dir: PathBuf,
}

impl CoverageSession {
    pub fn from_cli_and_config(
        cli: &crate::cli::Cli,
        config: &KytoConfig,
        shard_dir: PathBuf,
    ) -> Result<Self> {
        let mut raw_sources: Vec<String> = cli.cov.clone();
        // If user passed bare `--cov` (which defaults to `.`) and config defines `[tool.coverage.run] source`,
        // prefer the configured source list (matching pytest-cov).
        if raw_sources.len() == 1 && raw_sources[0] == "." && !config.coverage.source.is_empty() {
            raw_sources = config.coverage.source.clone();
        }

        let source_roots = resolve_cov_source_roots(&raw_sources, config);

        let mut reports: Vec<CovReportSpec> = Vec::new();
        if cli.cov_report.is_empty() {
            reports.push(CovReportSpec::Term {
                show_missing: config.coverage.show_missing,
                skip_covered: config.coverage.skip_covered,
            });
        } else {
            for r in &cli.cov_report {
                reports.push(CovReportSpec::parse(r)?);
            }
        }

        let mut exclude_lines = vec![
            "pragma: no cover".to_string(),
            "pragma: nocover".to_string(),
        ];
        exclude_lines.extend(config.coverage.exclude_lines.iter().cloned());

        fs::create_dir_all(&shard_dir).with_context(|| {
            format!(
                "failed to create coverage shard directory {}",
                shard_dir.display()
            )
        })?;

        Ok(Self {
            rootdir: config.rootdir.clone(),
            source_roots,
            omit_patterns: config.coverage.omit.clone(),
            include_patterns: config.coverage.include.clone(),
            exclude_lines,
            norecursedirs: config.norecursedirs.clone(),
            reports,
            fail_under: cli.cov_fail_under.or(config.coverage.fail_under),
            branch: cli.cov_branch || config.coverage.branch,
            contexts: cli.cov_contexts(),
            shard_dir,
        })
    }

    pub fn source_root_strings(&self) -> Vec<String> {
        self.source_roots
            .iter()
            .map(|p| p.to_string_lossy().to_string())
            .collect()
    }

    /// Merge all worker coverage shards, analyze executable statements in parallel via Ruff AST + Rayon,
    /// emit all requested reports, check `--cov-fail-under`, and remove the temporary shard directory.
    /// Returns `(CoverageSummary, passed_fail_under)`.
    pub fn finalize_and_report(
        &self,
        use_color: bool,
        quiet: u8,
    ) -> Result<(CoverageSummary, bool)> {
        let (merged_hits, shards_merged) = merge_coverage_shards(&self.shard_dir)?;
        let merged_contexts = if self.contexts {
            merge_context_shards(&self.shard_dir)
        } else {
            Default::default()
        };
        let _ = fs::remove_dir_all(&self.shard_dir);

        let target_files = collect_target_py_files(
            &self.rootdir,
            &self.source_roots,
            &self.omit_patterns,
            &self.include_patterns,
            &self.norecursedirs,
        )?;

        let mut file_coverages: Vec<FileCoverage> = target_files
            .into_par_iter()
            .filter_map(|abs_path| {
                let source = fs::read_to_string(&abs_path).ok()?;
                let spans = extract_executable_statements(&source, &self.exclude_lines);
                let hits = merged_hits.get(&abs_path);
                let line_contexts = merged_contexts.get(&abs_path);

                let mut executed_lines = Vec::new();
                let mut missing_lines = Vec::new();
                let mut contexts = BTreeMap::new();
                for span in &spans {
                    let is_hit = hits
                        .map(|set| set.range(span.start_line..=span.end_line).next().is_some())
                        .unwrap_or(false);
                    if is_hit {
                        executed_lines.push(span.start_line);
                        if let Some(by_line) = line_contexts {
                            let names: BTreeSet<&String> = by_line
                                .range(span.start_line..=span.end_line)
                                .flat_map(|(_, names)| names)
                                .collect();
                            if !names.is_empty() {
                                contexts
                                    .insert(span.start_line, names.into_iter().cloned().collect());
                            }
                        }
                    } else {
                        missing_lines.push(span.start_line);
                    }
                }

                let rel_path = make_rel_path(&self.rootdir, &abs_path);
                Some(FileCoverage {
                    abs_path,
                    rel_path,
                    total_stmts: spans.len(),
                    executed_lines,
                    missing_lines,
                    contexts,
                })
            })
            .collect();

        file_coverages.sort_by(|a, b| a.rel_path.cmp(&b.rel_path));

        let total_stmts: usize = file_coverages.iter().map(|f| f.total_stmts).sum();
        let total_missed: usize = file_coverages.iter().map(|f| f.missed()).sum();
        let total_percent = if total_stmts == 0 {
            100.0
        } else {
            ((total_stmts - total_missed) as f64 / total_stmts as f64) * 100.0
        };

        let summary = CoverageSummary {
            files: file_coverages,
            total_stmts,
            total_missed,
            total_percent,
            shards_merged,
            show_contexts: self.contexts,
        };

        for spec in &self.reports {
            match spec {
                CovReportSpec::Term {
                    show_missing,
                    skip_covered,
                } => {
                    if quiet == 0 || *show_missing {
                        print_terminal_coverage(&summary, *show_missing, *skip_covered, use_color);
                    }
                }
                CovReportSpec::Xml(p) => {
                    let dst = absolutize(&self.rootdir, p);
                    write_cobertura_xml(&dst, &summary)?;
                    if quiet == 0 {
                        println!("Coverage XML written to file {}", p.display());
                    }
                }
                CovReportSpec::Json(p) => {
                    let dst = absolutize(&self.rootdir, p);
                    write_json_report(&dst, &summary)?;
                    if quiet == 0 {
                        println!("Coverage JSON written to file {}", p.display());
                    }
                }
                CovReportSpec::Lcov(p) => {
                    let dst = absolutize(&self.rootdir, p);
                    write_lcov_report(&dst, &summary)?;
                    if quiet == 0 {
                        println!("Coverage LCOV written to file {}", p.display());
                    }
                }
                CovReportSpec::Html(dir) => {
                    let dst = absolutize(&self.rootdir, dir);
                    write_html_report(&dst, &summary)?;
                    if quiet == 0 {
                        println!("Coverage HTML written to dir {}", dir.display());
                    }
                }
                CovReportSpec::None => {}
            }
        }

        let passed_threshold = if let Some(min_pct) = self.fail_under {
            if summary.total_percent + 1e-9 < min_pct {
                let msg = format!(
                    "FAIL Required test coverage of {:.2}% not reached. Total coverage: {:.2}%",
                    min_pct, summary.total_percent
                );
                if use_color {
                    println!("{}", msg.red().bold());
                } else {
                    println!("{msg}");
                }
                false
            } else {
                if quiet == 0 {
                    let msg = format!(
                        "Required test coverage of {:.2}% reached. Total coverage: {:.2}%",
                        min_pct, summary.total_percent
                    );
                    if use_color {
                        println!("{}", msg.green());
                    } else {
                        println!("{msg}");
                    }
                }
                true
            }
        } else {
            true
        };

        Ok((summary, passed_threshold))
    }
}
