use anyhow::{Context, Result};
use globset::{Glob, GlobSet, GlobSetBuilder};
use ignore::WalkBuilder;
use owo_colors::OwoColorize;
use rayon::prelude::*;
use ruff_python_ast::{ExceptHandler, Expr, ModModule, Stmt};
use ruff_python_parser::parse_module;
use ruff_text_size::Ranged;
use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::fs;
use std::path::{Path, PathBuf};

use crate::config::{AmerimConfig, absolutize, canonicalize_lossy};
use crate::discover::make_rel_path;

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
    pub shard_dir: PathBuf,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
struct CoverageShardFile {
    #[serde(default)]
    files: HashMap<String, Vec<usize>>,
}

#[derive(Debug, Clone)]
pub struct FileCoverage {
    pub abs_path: PathBuf,
    pub rel_path: String,
    pub total_stmts: usize,
    pub executed_lines: Vec<usize>,
    pub missing_lines: Vec<usize>,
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
}

impl CoverageSession {
    pub fn from_cli_and_config(
        cli: &crate::cli::Cli,
        config: &AmerimConfig,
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
    pub fn finalize_and_report(&self, use_color: bool, quiet: u8) -> Result<(CoverageSummary, bool)> {
        let (merged_hits, shards_merged) = merge_coverage_shards(&self.shard_dir)?;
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

                let mut executed_lines = Vec::new();
                let mut missing_lines = Vec::new();
                for span in &spans {
                    let is_hit = hits
                        .map(|set| {
                            set.range(span.start_line..=span.end_line)
                                .next()
                                .is_some()
                        })
                        .unwrap_or(false);
                    if is_hit {
                        executed_lines.push(span.start_line);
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
        };

        for spec in &self.reports {
            match spec {
                CovReportSpec::Term {
                    show_missing,
                    skip_covered,
                } => {
                    if quiet == 0 || *show_missing {
                        print_terminal_coverage(
                            &summary,
                            *show_missing,
                            *skip_covered,
                            use_color,
                        );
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

pub fn resolve_cov_source_roots(specs: &[String], config: &AmerimConfig) -> Vec<PathBuf> {
    let cwd = std::env::current_dir().unwrap_or_else(|_| config.rootdir.clone());
    let mut roots: Vec<PathBuf> = Vec::new();
    let mut seen: BTreeSet<PathBuf> = BTreeSet::new();

    let mut search_bases: Vec<PathBuf> = vec![config.rootdir.clone()];
    for pp in &config.pythonpath {
        search_bases.push(absolutize(&config.rootdir, Path::new(pp)));
    }
    let src_dir = config.rootdir.join("src");
    if src_dir.is_dir() {
        search_bases.push(src_dir);
    }
    if cwd != config.rootdir {
        search_bases.push(cwd.clone());
    }

    for raw in specs {
        let mut resolved: Option<PathBuf> = None;

        // 1. Direct path relative to rootdir or cwd
        let direct_root = absolutize(&config.rootdir, Path::new(raw));
        if direct_root.exists() {
            resolved = Some(canonicalize_lossy(&direct_root));
        } else {
            let direct_cwd = absolutize(&cwd, Path::new(raw));
            if direct_cwd.exists() {
                resolved = Some(canonicalize_lossy(&direct_cwd));
            }
        }

        // 2. Dotted module/package lookup in rootdir, pythonpath, src/
        if resolved.is_none() {
            let rel_mod = raw.replace('.', "/");
            for base in &search_bases {
                let cand_dir = base.join(&rel_mod);
                if cand_dir.is_dir() {
                    resolved = Some(canonicalize_lossy(&cand_dir));
                    break;
                }
                let cand_py = base.join(format!("{rel_mod}.py"));
                if cand_py.is_file() {
                    resolved = Some(canonicalize_lossy(&cand_py));
                    break;
                }
            }
        }

        // 3. Fallback: keep rootdir-relative path even if nonexistent so we don't silently drop spec
        let final_path = resolved.unwrap_or_else(|| canonicalize_lossy(&direct_root));
        if seen.insert(final_path.clone()) {
            roots.push(final_path);
        }
    }

    if roots.is_empty() {
        roots.push(canonicalize_lossy(&config.rootdir));
    }
    roots
}

fn build_optional_globset(patterns: &[String]) -> Result<Option<GlobSet>> {
    if patterns.is_empty() {
        return Ok(None);
    }
    let mut b = GlobSetBuilder::new();
    for pat in patterns {
        b.add(Glob::new(pat).with_context(|| format!("invalid coverage glob: {pat}"))?);
    }
    Ok(Some(b.build()?))
}

fn collect_target_py_files(
    rootdir: &Path,
    source_roots: &[PathBuf],
    omit_patterns: &[String],
    include_patterns: &[String],
    norecursedirs: &[String],
) -> Result<Vec<PathBuf>> {
    let mut omit_builder = GlobSetBuilder::new();
    for pat in omit_patterns {
        if let Ok(g) = Glob::new(pat) {
            omit_builder.add(g);
        }
    }
    let omit_globs = omit_builder.build()?;
    let include_globs = build_optional_globset(include_patterns)?;

    let mut norecurse_builder = GlobSetBuilder::new();
    for pat in norecursedirs {
        if let Ok(g) = Glob::new(pat) {
            norecurse_builder.add(g);
        }
    }
    for extra in ["site-packages", "dist-packages", "htmlcov"] {
        let _ = Glob::new(extra).map(|g| norecurse_builder.add(g));
    }
    let norecurse = norecurse_builder.build()?;

    let mut files: BTreeSet<PathBuf> = BTreeSet::new();
    for root in source_roots {
        if root.is_file() {
            if root.extension().and_then(|e| e.to_str()) == Some("py") {
                files.insert(canonicalize_lossy(root));
            }
            continue;
        }
        if !root.is_dir() {
            continue;
        }
        let nr = norecurse.clone();
        let walker = WalkBuilder::new(root)
            .standard_filters(false)
            .hidden(false)
            .filter_entry(move |entry| {
                if entry.depth() == 0 {
                    return true;
                }
                if entry.file_type().map(|ft| ft.is_dir()).unwrap_or(false) {
                    let name = entry.file_name().to_string_lossy();
                    if nr.is_match(name.as_ref()) {
                        return false;
                    }
                }
                true
            })
            .build();

        for entry in walker.flatten() {
            if !entry.file_type().map(|ft| ft.is_file()).unwrap_or(false) {
                continue;
            }
            let p = entry.path();
            if p.extension().and_then(|e| e.to_str()) != Some("py") {
                continue;
            }
            let canon = canonicalize_lossy(p);
            let rel = make_rel_path(rootdir, &canon);
            let abs_str = canon.to_string_lossy();
            if omit_globs.is_match(&rel) || omit_globs.is_match(abs_str.as_ref()) {
                continue;
            }
            if let Some(ref inc) = include_globs {
                if !inc.is_match(&rel) && !inc.is_match(abs_str.as_ref()) {
                    continue;
                }
            }
            files.insert(canon);
        }
    }

    Ok(files.into_iter().collect())
}

fn merge_coverage_shards(shard_dir: &Path) -> Result<(HashMap<PathBuf, BTreeSet<usize>>, usize)> {
    let mut merged: HashMap<PathBuf, BTreeSet<usize>> = HashMap::new();
    let mut count = 0usize;

    let Ok(entries) = fs::read_dir(shard_dir) else {
        return Ok((merged, 0));
    };

    for entry in entries.flatten() {
        let p = entry.path();
        if p.extension().and_then(|e| e.to_str()) != Some("json") {
            continue;
        }
        let Ok(bytes) = fs::read(&p) else { continue };
        let Ok(shard) = serde_json::from_slice::<CoverageShardFile>(&bytes) else {
            continue;
        };
        count += 1;
        for (file_str, lines) in shard.files {
            let canon = canonicalize_lossy(Path::new(&file_str));
            let set = merged.entry(canon).or_default();
            for ln in lines {
                set.insert(ln);
            }
        }
    }

    Ok((merged, count))
}

// ---------------------------------------------------------------------------
// Ruff AST Executable Statement Line Analyzer
// ---------------------------------------------------------------------------

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct StatementSpan {
    pub start_line: usize,
    pub end_line: usize,
}

struct LineMap<'a> {
    line_starts: Vec<usize>,
    lines: Vec<&'a str>,
}

impl<'a> LineMap<'a> {
    fn new(source: &'a str) -> Self {
        let mut line_starts = vec![0];
        for (i, b) in source.bytes().enumerate() {
            if b == b'\n' {
                line_starts.push(i + 1);
            }
        }
        let lines: Vec<&'a str> = source.lines().collect();
        Self { line_starts, lines }
    }

    fn line_of(&self, offset: usize) -> usize {
        match self.line_starts.binary_search(&offset) {
            Ok(idx) => idx + 1,
            Err(idx) => idx.max(1),
        }
    }

    fn text(&self, line_1based: usize) -> &str {
        if line_1based == 0 || line_1based > self.lines.len() {
            ""
        } else {
            self.lines[line_1based - 1]
        }
    }

    fn line_is_excluded(&self, line_1based: usize, patterns: &[String]) -> bool {
        let txt = self.text(line_1based);
        if txt.is_empty() {
            return false;
        }
        for pat in patterns {
            if matches_exclude_pattern(txt, pat) {
                return true;
            }
        }
        false
    }
}

fn matches_exclude_pattern(line: &str, pat: &str) -> bool {
    let p = pat.trim();
    if p.is_empty() {
        return false;
    }
    if line.contains(p) {
        return true;
    }
    // Handle common coverage.py regex patterns without requiring a regex crate
    let stripped = p.trim_start_matches('^').trim_end_matches('$').trim();
    if !stripped.is_empty() && line.contains(stripped) {
        return true;
    }
    if p.contains("__main__") && line.contains("__name__") && line.contains("__main__") {
        return true;
    }
    if p.contains("TYPE_CHECKING") && line.contains("TYPE_CHECKING") {
        return true;
    }
    if p.contains("pragma:") && p.contains("no cover") {
        let lower = line.to_ascii_lowercase();
        if lower.contains("pragma:") && (lower.contains("no cover") || lower.contains("nocover")) {
            return true;
        }
    }
    false
}

/// Extract canonical executable statement spans from Python source using Ruff's parser.
pub fn extract_executable_statements(source: &str, exclude_lines: &[String]) -> Vec<StatementSpan> {
    let Ok(parsed) = parse_module(source) else {
        return Vec::new();
    };
    let module: ModModule = parsed.into_syntax();
    let lm = LineMap::new(source);
    let mut raw_spans: Vec<StatementSpan> = Vec::new();

    collect_body_statements(&module.body, &lm, exclude_lines, true, &mut raw_spans);

    // Deduplicate statements sharing the same start_line (e.g. `a = 1; b = 2`), keeping widest span.
    let mut by_start: BTreeMap<usize, usize> = BTreeMap::new();
    for sp in raw_spans {
        by_start
            .entry(sp.start_line)
            .and_modify(|e| *e = (*e).max(sp.end_line))
            .or_insert(sp.end_line);
    }

    by_start
        .into_iter()
        .map(|(start_line, end_line)| StatementSpan {
            start_line,
            end_line,
        })
        .collect()
}

fn is_docstring_stmt(stmt: &Stmt) -> bool {
    matches!(
        stmt,
        Stmt::Expr(expr_stmt) if matches!(expr_stmt.value.as_ref(), Expr::StringLiteral(_))
    )
}

fn is_ellipsis_only_body(body: &[Stmt]) -> bool {
    match body {
        [Stmt::Expr(e)] => matches!(e.value.as_ref(), Expr::EllipsisLiteral(_)),
        [first, Stmt::Expr(e)] if is_docstring_stmt(first) => {
            matches!(e.value.as_ref(), Expr::EllipsisLiteral(_))
        }
        _ => false,
    }
}

fn is_type_checking_guard(test: &Expr) -> bool {
    match test {
        Expr::Name(n) => n.id.as_str() == "TYPE_CHECKING",
        Expr::Attribute(a) => a.attr.as_str() == "TYPE_CHECKING",
        _ => false,
    }
}

fn collect_body_statements(
    body: &[Stmt],
    lm: &LineMap<'_>,
    exclude_lines: &[String],
    allow_leading_docstring: bool,
    out: &mut Vec<StatementSpan>,
) {
    for (idx, stmt) in body.iter().enumerate() {
        if idx == 0 && allow_leading_docstring && is_docstring_stmt(stmt) {
            continue;
        }
        collect_stmt(stmt, lm, exclude_lines, out);
    }
}

fn collect_stmt(
    stmt: &Stmt,
    lm: &LineMap<'_>,
    exclude_lines: &[String],
    out: &mut Vec<StatementSpan>,
) {
    let start_line = lm.line_of(stmt.range().start().to_usize());
    let end_line = lm.line_of(stmt.range().end().to_usize().saturating_sub(1));

    if lm.line_is_excluded(start_line, exclude_lines) {
        return;
    }

    match stmt {
        Stmt::FunctionDef(f) => {
            // Check if the `def` keyword line itself has `# pragma: no cover`
            let def_line = find_keyword_line(lm, start_line, end_line, "def ")
                .unwrap_or(start_line);
            if lm.line_is_excluded(def_line, exclude_lines) {
                return;
            }
            // Decorator lines + `def` line map to the definition statement
            out.push(StatementSpan {
                start_line: def_line,
                end_line: def_line.max(start_line),
            });
            // Also include any separate decorator start line so hitting decorator covers def
            if start_line < def_line {
                out.last_mut().unwrap().start_line = start_line;
                out.last_mut().unwrap().end_line = def_line;
            }
            // Skip `@overload` or stub `...` bodies
            let is_overload = f.decorator_list.iter().any(|d| match &d.expression {
                Expr::Name(n) => n.id.as_str() == "overload",
                Expr::Attribute(a) => a.attr.as_str() == "overload",
                _ => false,
            });
            if is_overload || is_ellipsis_only_body(&f.body) {
                return;
            }
            collect_body_statements(&f.body, lm, exclude_lines, true, out);
        }
        Stmt::ClassDef(c) => {
            let cls_line = find_keyword_line(lm, start_line, end_line, "class ")
                .unwrap_or(start_line);
            if lm.line_is_excluded(cls_line, exclude_lines) {
                return;
            }
            out.push(StatementSpan {
                start_line,
                end_line: cls_line,
            });
            if is_ellipsis_only_body(&c.body) {
                return;
            }
            collect_body_statements(&c.body, lm, exclude_lines, true, out);
        }
        Stmt::If(if_stmt) => {
            if is_type_checking_guard(&if_stmt.test) {
                // Skip `if TYPE_CHECKING:` branch completely; visit elif/else if present
                for clause in &if_stmt.elif_else_clauses {
                    let c_start = lm.line_of(clause.range().start().to_usize());
                    if lm.line_is_excluded(c_start, exclude_lines) {
                        continue;
                    }
                    if let Some(ref test) = clause.test {
                        let t_end = lm.line_of(test.range().end().to_usize().saturating_sub(1));
                        out.push(StatementSpan {
                            start_line: c_start,
                            end_line: t_end.max(c_start),
                        });
                    }
                    collect_body_statements(&clause.body, lm, exclude_lines, false, out);
                }
                return;
            }

            let test_end = lm.line_of(if_stmt.test.range().end().to_usize().saturating_sub(1));
            out.push(StatementSpan {
                start_line,
                end_line: test_end.max(start_line),
            });
            collect_body_statements(&if_stmt.body, lm, exclude_lines, false, out);

            for clause in &if_stmt.elif_else_clauses {
                let c_start = lm.line_of(clause.range().start().to_usize());
                if lm.line_is_excluded(c_start, exclude_lines) {
                    continue;
                }
                if let Some(ref test) = clause.test {
                    let t_end = lm.line_of(test.range().end().to_usize().saturating_sub(1));
                    out.push(StatementSpan {
                        start_line: c_start,
                        end_line: t_end.max(c_start),
                    });
                }
                collect_body_statements(&clause.body, lm, exclude_lines, false, out);
            }
        }
        Stmt::For(for_stmt) => {
            let iter_end = lm.line_of(for_stmt.iter.range().end().to_usize().saturating_sub(1));
            out.push(StatementSpan {
                start_line,
                end_line: iter_end.max(start_line),
            });
            collect_body_statements(&for_stmt.body, lm, exclude_lines, false, out);
            if !for_stmt.orelse.is_empty() {
                let else_line = lm
                    .line_of(for_stmt.orelse[0].range().start().to_usize())
                    .saturating_sub(1);
                if !lm.line_is_excluded(else_line, exclude_lines) {
                    collect_body_statements(&for_stmt.orelse, lm, exclude_lines, false, out);
                }
            }
        }
        Stmt::While(w_stmt) => {
            let test_end = lm.line_of(w_stmt.test.range().end().to_usize().saturating_sub(1));
            out.push(StatementSpan {
                start_line,
                end_line: test_end.max(start_line),
            });
            collect_body_statements(&w_stmt.body, lm, exclude_lines, false, out);
            if !w_stmt.orelse.is_empty() {
                collect_body_statements(&w_stmt.orelse, lm, exclude_lines, false, out);
            }
        }
        Stmt::With(with_stmt) => {
            let items_end = with_stmt
                .items
                .last()
                .map(|it| lm.line_of(it.range().end().to_usize().saturating_sub(1)))
                .unwrap_or(start_line);
            out.push(StatementSpan {
                start_line,
                end_line: items_end.max(start_line),
            });
            collect_body_statements(&with_stmt.body, lm, exclude_lines, false, out);
        }
        Stmt::Try(try_stmt) => {
            // `try:` itself does not emit a LINE event in Python 3.12+
            collect_body_statements(&try_stmt.body, lm, exclude_lines, false, out);
            for handler in &try_stmt.handlers {
                let ExceptHandler::ExceptHandler(h) = handler;
                let h_start = lm.line_of(h.range().start().to_usize());
                if lm.line_is_excluded(h_start, exclude_lines) {
                    continue;
                }
                let h_end = h
                    .type_
                    .as_ref()
                    .map(|t| lm.line_of(t.range().end().to_usize().saturating_sub(1)))
                    .unwrap_or(h_start);
                out.push(StatementSpan {
                    start_line: h_start,
                    end_line: h_end.max(h_start),
                });
                collect_body_statements(&h.body, lm, exclude_lines, false, out);
            }
            if !try_stmt.orelse.is_empty() {
                collect_body_statements(&try_stmt.orelse, lm, exclude_lines, false, out);
            }
            if !try_stmt.finalbody.is_empty() {
                collect_body_statements(&try_stmt.finalbody, lm, exclude_lines, false, out);
            }
        }
        Stmt::Match(m_stmt) => {
            let subj_end = lm.line_of(m_stmt.subject.range().end().to_usize().saturating_sub(1));
            out.push(StatementSpan {
                start_line,
                end_line: subj_end.max(start_line),
            });
            for case in &m_stmt.cases {
                let c_start = lm.line_of(case.range().start().to_usize());
                if lm.line_is_excluded(c_start, exclude_lines) {
                    continue;
                }
                let p_end = lm.line_of(case.pattern.range().end().to_usize().saturating_sub(1));
                out.push(StatementSpan {
                    start_line: c_start,
                    end_line: p_end.max(c_start),
                });
                collect_body_statements(&case.body, lm, exclude_lines, false, out);
            }
        }
        Stmt::ImportFrom(imp) if imp.module.as_deref() == Some("__future__") => {
            // `from __future__ import ...` is compile-time only (never executes at runtime)
        }
        _ => {
            out.push(StatementSpan {
                start_line,
                end_line: end_line.max(start_line),
            });
        }
    }
}

fn find_keyword_line(lm: &LineMap<'_>, start: usize, end: usize, kw: &str) -> Option<usize> {
    for ln in start..=end {
        let trimmed = lm.text(ln).trim_start();
        if trimmed.starts_with(kw)
            || (kw == "def " && trimmed.starts_with("async def "))
        {
            return Some(ln);
        }
    }
    None
}

// ---------------------------------------------------------------------------
// Formatting & Report Writers (term, xml, json, lcov, html)
// ---------------------------------------------------------------------------

pub fn format_missing_ranges(lines: &[usize]) -> String {
    if lines.is_empty() {
        return String::new();
    }
    let mut parts: Vec<String> = Vec::new();
    let mut run_start = lines[0];
    let mut prev = lines[0];

    for &ln in &lines[1..] {
        if ln == prev + 1 {
            prev = ln;
        } else {
            if run_start == prev {
                parts.push(run_start.to_string());
            } else {
                parts.push(format!("{run_start}-{prev}"));
            }
            run_start = ln;
            prev = ln;
        }
    }
    if run_start == prev {
        parts.push(run_start.to_string());
    } else {
        parts.push(format!("{run_start}-{prev}"));
    }
    parts.join(", ")
}

fn print_terminal_coverage(
    summary: &CoverageSummary,
    show_missing: bool,
    skip_covered: bool,
    use_color: bool,
) {
    println!();
    let title = if summary.shards_merged > 1 {
        format!("coverage ({} worker shards merged)", summary.shards_merged)
    } else {
        "coverage".to_string()
    };
    let banner = format!("---------- {title} ----------");
    if use_color {
        println!("{}", banner.bold());
    } else {
        println!("{banner}");
    }

    let name_width = summary
        .files
        .iter()
        .map(|f| f.rel_path.len())
        .max()
        .unwrap_or(10)
        .max(10);

    if show_missing {
        println!(
            "{:<width$}  {:>6}  {:>6}  {:>6}  {}",
            "Name",
            "Stmts",
            "Miss",
            "Cover",
            "Missing",
            width = name_width
        );
    } else {
        println!(
            "{:<width$}  {:>6}  {:>6}  {:>6}",
            "Name",
            "Stmts",
            "Miss",
            "Cover",
            width = name_width
        );
    }
    let sep_len = name_width + 24 + if show_missing { 12 } else { 0 };
    println!("{}", "-".repeat(sep_len));

    let mut skipped_count = 0usize;
    for fc in &summary.files {
        if skip_covered && fc.missed() == 0 && fc.total_stmts > 0 {
            skipped_count += 1;
            continue;
        }
        let pct_str = format!("{:>5.0}%", fc.percent());
        if show_missing {
            let miss_str = format_missing_ranges(&fc.missing_lines);
            println!(
                "{:<width$}  {:>6}  {:>6}  {}  {}",
                fc.rel_path,
                fc.total_stmts,
                fc.missed(),
                pct_str,
                miss_str,
                width = name_width
            );
        } else {
            println!(
                "{:<width$}  {:>6}  {:>6}  {}",
                fc.rel_path,
                fc.total_stmts,
                fc.missed(),
                pct_str,
                width = name_width
            );
        }
    }

    println!("{}", "-".repeat(sep_len));
    let total_pct_str = format!("{:>5.0}%", summary.total_percent);
    println!(
        "{:<width$}  {:>6}  {:>6}  {}",
        "TOTAL",
        summary.total_stmts,
        summary.total_missed,
        total_pct_str,
        width = name_width
    );
    if skipped_count > 0 {
        println!("{skipped_count} file(s) skipped due to complete coverage.");
    }
    println!();
}

fn write_cobertura_xml(path: &Path, summary: &CoverageSummary) -> Result<()> {
    if let Some(parent) = path.parent() {
        if !parent.as_os_str().is_empty() {
            fs::create_dir_all(parent)?;
        }
    }
    let lines_covered = summary.total_stmts.saturating_sub(summary.total_missed);
    let line_rate = if summary.total_stmts == 0 {
        1.0
    } else {
        lines_covered as f64 / summary.total_stmts as f64
    };

    let mut xml = String::new();
    xml.push_str("<?xml version=\"1.0\" encoding=\"utf-8\"?>\n");
    xml.push_str(&format!(
        "<coverage version=\"amerim\" lines-valid=\"{}\" lines-covered=\"{}\" line-rate=\"{:.4}\" branch-rate=\"0\" complexity=\"0\">\n",
        summary.total_stmts, lines_covered, line_rate
    ));
    xml.push_str("  <packages>\n");
    xml.push_str(&format!(
        "    <package name=\".\" line-rate=\"{:.4}\" branch-rate=\"0\" complexity=\"0\">\n",
        line_rate
    ));
    xml.push_str("      <classes>\n");

    for fc in &summary.files {
        let rate = if fc.total_stmts == 0 {
            1.0
        } else {
            fc.covered() as f64 / fc.total_stmts as f64
        };
        let cls_name = Path::new(&fc.rel_path)
            .file_name()
            .and_then(|s| s.to_str())
            .unwrap_or(&fc.rel_path);
        xml.push_str(&format!(
            "        <class name=\"{}\" filename=\"{}\" line-rate=\"{:.4}\" branch-rate=\"0\" complexity=\"0\">\n",
            xml_escape(cls_name),
            xml_escape(&fc.rel_path),
            rate
        ));
        xml.push_str("          <lines>\n");
        let mut all_lines: Vec<(usize, u8)> = Vec::with_capacity(fc.total_stmts);
        for &ln in &fc.executed_lines {
            all_lines.push((ln, 1));
        }
        for &ln in &fc.missing_lines {
            all_lines.push((ln, 0));
        }
        all_lines.sort_by_key(|(ln, _)| *ln);
        for (ln, hits) in all_lines {
            xml.push_str(&format!(
                "            <line number=\"{ln}\" hits=\"{hits}\" />\n"
            ));
        }
        xml.push_str("          </lines>\n");
        xml.push_str("        </class>\n");
    }

    xml.push_str("      </classes>\n");
    xml.push_str("    </package>\n");
    xml.push_str("  </packages>\n");
    xml.push_str("</coverage>\n");

    fs::write(path, xml)
        .with_context(|| format!("failed to write coverage XML to {}", path.display()))?;
    Ok(())
}

fn write_json_report(path: &Path, summary: &CoverageSummary) -> Result<()> {
    if let Some(parent) = path.parent() {
        if !parent.as_os_str().is_empty() {
            fs::create_dir_all(parent)?;
        }
    }
    let mut files_map = serde_json::Map::new();
    for fc in &summary.files {
        let entry = serde_json::json!({
            "executed_lines": fc.executed_lines,
            "missing_lines": fc.missing_lines,
            "summary": {
                "covered_lines": fc.covered(),
                "num_statements": fc.total_stmts,
                "percent_covered": fc.percent(),
                "missing_lines": fc.missed(),
            }
        });
        files_map.insert(fc.rel_path.clone(), entry);
    }

    let doc = serde_json::json!({
        "meta": {
            "format": 3,
            "version": env!("CARGO_PKG_VERSION"),
            "generator": "amerim",
            "shards_merged": summary.shards_merged,
        },
        "files": files_map,
        "totals": {
            "covered_lines": summary.total_stmts.saturating_sub(summary.total_missed),
            "num_statements": summary.total_stmts,
            "percent_covered": summary.total_percent,
            "missing_lines": summary.total_missed,
        }
    });

    fs::write(path, serde_json::to_string_pretty(&doc)?)
        .with_context(|| format!("failed to write coverage JSON to {}", path.display()))?;
    Ok(())
}

fn write_lcov_report(path: &Path, summary: &CoverageSummary) -> Result<()> {
    if let Some(parent) = path.parent() {
        if !parent.as_os_str().is_empty() {
            fs::create_dir_all(parent)?;
        }
    }
    let mut out = String::new();
    for fc in &summary.files {
        out.push_str("TN:\n");
        out.push_str(&format!("SF:{}\n", fc.rel_path));
        let mut all_lines: Vec<(usize, u8)> = Vec::with_capacity(fc.total_stmts);
        for &ln in &fc.executed_lines {
            all_lines.push((ln, 1));
        }
        for &ln in &fc.missing_lines {
            all_lines.push((ln, 0));
        }
        all_lines.sort_by_key(|(ln, _)| *ln);
        for (ln, hits) in all_lines {
            out.push_str(&format!("DA:{ln},{hits}\n"));
        }
        out.push_str(&format!("LF:{}\n", fc.total_stmts));
        out.push_str(&format!("LH:{}\n", fc.covered()));
        out.push_str("end_of_record\n");
    }
    fs::write(path, out)
        .with_context(|| format!("failed to write coverage LCOV to {}", path.display()))?;
    Ok(())
}

fn write_html_report(dir: &Path, summary: &CoverageSummary) -> Result<()> {
    fs::create_dir_all(dir)?;

    let mut rows = String::new();
    for (idx, fc) in summary.files.iter().enumerate() {
        let page_name = format!("file_{idx}.html");
        rows.push_str(&format!(
            "<tr><td><a href=\"{page_name}\">{}</a></td><td>{}</td><td>{}</td><td>{:.1}%</td><td>{}</td></tr>\n",
            xml_escape(&fc.rel_path),
            fc.total_stmts,
            fc.missed(),
            fc.percent(),
            xml_escape(&format_missing_ranges(&fc.missing_lines)),
        ));

        // Write per-file highlighted source page
        let src = fs::read_to_string(&fc.abs_path).unwrap_or_default();
        let exec_set: BTreeSet<usize> = fc.executed_lines.iter().copied().collect();
        let miss_set: BTreeSet<usize> = fc.missing_lines.iter().copied().collect();
        let mut code_html = String::new();
        for (ln_idx, line) in src.lines().enumerate() {
            let ln = ln_idx + 1;
            let cls = if exec_set.contains(&ln) {
                "hit"
            } else if miss_set.contains(&ln) {
                "miss"
            } else {
                "plain"
            };
            code_html.push_str(&format!(
                "<tr class=\"{cls}\"><td class=\"ln\">{ln}</td><td class=\"src\"><pre>{}</pre></td></tr>\n",
                xml_escape(line)
            ));
        }
        let file_html = format!(
            "<!doctype html><html><head><meta charset=\"utf-8\"><title>{}</title>\
            <style>body{{font-family:system-ui,sans-serif;margin:24px}}table{{border-collapse:collapse;width:100%}}\
            .ln{{color:#888;text-align:right;padding:0 12px 0 4px;user-select:none;width:48px}}\
            .src pre{{margin:0;font-family:ui-monospace,monospace;font-size:13px}}\
            tr.hit{{background:#e6ffed}}tr.miss{{background:#ffeef0}}</style></head>\
            <body><p><a href=\"index.html\">&larr; Back</a></p><h2>{} ({:.1}%)</h2>\
            <table>{code_html}</table></body></html>",
            xml_escape(&fc.rel_path),
            xml_escape(&fc.rel_path),
            fc.percent()
        );
        fs::write(dir.join(&page_name), file_html)?;
    }

    let index_html = format!(
        "<!doctype html><html><head><meta charset=\"utf-8\"><title>amerim coverage report</title>\
        <style>body{{font-family:system-ui,sans-serif;margin:24px}}table{{border-collapse:collapse;width:100%}}\
        th,td{{border-bottom:1px solid #ddd;padding:8px 12px;text-align:left}}tfoot td{{font-weight:bold}}</style></head>\
        <body><h1>amerim Coverage Report</h1><p>Total coverage: <strong>{:.1}%</strong> ({} statements, {} missed)</p>\
        <table><thead><tr><th>File</th><th>Stmts</th><th>Miss</th><th>Cover</th><th>Missing</th></tr></thead>\
        <tbody>{rows}</tbody>\
        <tfoot><tr><td>TOTAL</td><td>{}</td><td>{}</td><td>{:.1}%</td><td></td></tr></tfoot></table></body></html>",
        summary.total_percent,
        summary.total_stmts,
        summary.total_missed,
        summary.total_stmts,
        summary.total_missed,
        summary.total_percent,
    );
    fs::write(dir.join("index.html"), index_html)?;
    Ok(())
}

fn xml_escape(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    for ch in s.chars() {
        match ch {
            '&' => out.push_str("&amp;"),
            '<' => out.push_str("&lt;"),
            '>' => out.push_str("&gt;"),
            '"' => out.push_str("&quot;"),
            '\'' => out.push_str("&apos;"),
            c => out.push(c),
        }
    }
    out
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

    #[test]
    fn formats_missing_ranges_compactly() {
        assert_eq!(format_missing_ranges(&[]), "");
        assert_eq!(format_missing_ranges(&[5]), "5");
        assert_eq!(format_missing_ranges(&[2, 3, 4, 7, 10, 11]), "2-4, 7, 10-11");
    }

    #[test]
    fn extracts_statements_excluding_docstrings_type_checking_and_pragma() {
        let src = r#""""Module docstring."""
from __future__ import annotations
from typing import TYPE_CHECKING

if TYPE_CHECKING:
    import json

def calc(x: int) -> int:
    """Docstring."""
    if x > 0:
        return x + 1
    else:  # pragma: no cover
        return -1
"#;
        let spans = extract_executable_statements(src, &["pragma: no cover".to_string()]);
        let starts: Vec<usize> = spans.iter().map(|s| s.start_line).collect();
        // Line 3: from typing import TYPE_CHECKING
        // Line 8: def calc(...)
        // Line 10: if x > 0:
        // Line 11: return x + 1
        // Lines 1 (docstring), 2 (__future__), 5-6 (TYPE_CHECKING), 9 (docstring), 12-13 (pragma: no cover) excluded!
        assert_eq!(starts, vec![3, 8, 10, 11]);
    }

    #[test]
    fn merges_multiple_worker_shards() {
        let tmp = tempfile::TempDir::new().unwrap();
        let src_file = tmp.path().join("mod.py");
        fs::write(&src_file, "a = 1\nb = 2\nc = 3\n").unwrap();
        let canon = canonicalize_lossy(&src_file);

        let shard_dir = tmp.path().join("shards");
        fs::create_dir_all(&shard_dir).unwrap();
        fs::write(
            shard_dir.join("shard_0.json"),
            serde_json::to_string(&CoverageShardFile {
                files: HashMap::from([(canon.to_string_lossy().to_string(), vec![1, 2])]),
            })
            .unwrap(),
        )
        .unwrap();
        fs::write(
            shard_dir.join("shard_1.json"),
            serde_json::to_string(&CoverageShardFile {
                files: HashMap::from([(canon.to_string_lossy().to_string(), vec![2, 3])]),
            })
            .unwrap(),
        )
        .unwrap();

        let (merged, count) = merge_coverage_shards(&shard_dir).unwrap();
        assert_eq!(count, 2);
        let lines: Vec<usize> = merged.get(&canon).unwrap().iter().copied().collect();
        assert_eq!(lines, vec![1, 2, 3]);
    }
}
