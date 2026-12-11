//! Coverage data model: report specs (`--cov-report`), per-file results, and the run summary.

use anyhow::Result;
use std::collections::BTreeMap;
use std::path::PathBuf;

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum CovReportSpec {
    Term {
        show_missing: bool,
        skip_covered: bool,
    },
    Xml(PathBuf),
    Json(PathBuf),
    Lcov(PathBuf),
    Html(PathBuf),
    None,
}

impl CovReportSpec {
    pub fn parse(raw: &str) -> Result<Self> {
        let trimmed = raw.trim();
        if trimmed.eq_ignore_ascii_case("none") || trimmed.is_empty() {
            return Ok(CovReportSpec::None);
        }
        if let Some((kind, arg)) = trimmed.split_once(':') {
            match kind.to_ascii_lowercase().as_str() {
                "term" => Ok(CovReportSpec::Term {
                    show_missing: false,
                    skip_covered: arg.contains("skip-covered"),
                }),
                "term-missing" => Ok(CovReportSpec::Term {
                    show_missing: true,
                    skip_covered: arg.contains("skip-covered"),
                }),
                "xml" => Ok(CovReportSpec::Xml(PathBuf::from(arg))),
                "json" => Ok(CovReportSpec::Json(PathBuf::from(arg))),
                "lcov" => Ok(CovReportSpec::Lcov(PathBuf::from(arg))),
                "html" => Ok(CovReportSpec::Html(PathBuf::from(arg))),
                other => anyhow::bail!("unsupported --cov-report format: '{other}'"),
            }
        } else {
            match trimmed.to_ascii_lowercase().as_str() {
                "term" => Ok(CovReportSpec::Term {
                    show_missing: false,
                    skip_covered: false,
                }),
                "term-missing" => Ok(CovReportSpec::Term {
                    show_missing: true,
                    skip_covered: false,
                }),
                "xml" => Ok(CovReportSpec::Xml(PathBuf::from("coverage.xml"))),
                "json" => Ok(CovReportSpec::Json(PathBuf::from("coverage.json"))),
                "lcov" => Ok(CovReportSpec::Lcov(PathBuf::from("coverage.lcov"))),
                "html" => Ok(CovReportSpec::Html(PathBuf::from("htmlcov"))),
                other => anyhow::bail!("unsupported --cov-report format: '{other}'"),
            }
        }
    }
}

#[derive(Debug, Clone)]
pub struct FileCoverage {
    pub abs_path: PathBuf,
    pub rel_path: String,
    pub total_stmts: usize,
    pub executed_lines: Vec<usize>,
    pub missing_lines: Vec<usize>,
    /// `--cov-context=test`: the contexts that ran each executed statement (by first line).
    pub contexts: BTreeMap<usize, Vec<String>>,
}

impl FileCoverage {
    pub fn missed(&self) -> usize {
        self.missing_lines.len()
    }

    pub fn covered(&self) -> usize {
        self.total_stmts.saturating_sub(self.missing_lines.len())
    }

    pub fn percent(&self) -> f64 {
        if self.total_stmts == 0 {
            100.0
        } else {
            (self.covered() as f64 / self.total_stmts as f64) * 100.0
        }
    }
}

#[derive(Debug, Clone)]
pub struct CoverageSummary {
    pub files: Vec<FileCoverage>,
    pub total_stmts: usize,
    pub total_missed: usize,
    pub total_percent: f64,
    pub shards_merged: usize,
    /// True when per-test contexts were recorded (`--cov-context=test`).
    pub show_contexts: bool,
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_cov_report_specs() {
        assert_eq!(
            CovReportSpec::parse("term").unwrap(),
            CovReportSpec::Term {
                show_missing: false,
                skip_covered: false
            }
        );
        assert_eq!(
            CovReportSpec::parse("term-missing:skip-covered").unwrap(),
            CovReportSpec::Term {
                show_missing: true,
                skip_covered: true
            }
        );
        assert_eq!(
            CovReportSpec::parse("xml:out/cov.xml").unwrap(),
            CovReportSpec::Xml(PathBuf::from("out/cov.xml"))
        );
        assert_eq!(
            CovReportSpec::parse("json").unwrap(),
            CovReportSpec::Json(PathBuf::from("coverage.json"))
        );
        assert_eq!(
            CovReportSpec::parse("lcov").unwrap(),
            CovReportSpec::Lcov(PathBuf::from("coverage.lcov"))
        );
        assert_eq!(
            CovReportSpec::parse("html:report_html").unwrap(),
            CovReportSpec::Html(PathBuf::from("report_html"))
        );
    }
}
