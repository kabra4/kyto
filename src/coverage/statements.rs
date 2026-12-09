//! Executable statement analysis: finds coverable lines in Python source via the Ruff AST.

use ruff_python_ast::{ExceptHandler, Expr, ModModule, Stmt};
use ruff_python_parser::parse_module;
use ruff_text_size::Ranged;
use std::collections::BTreeMap;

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
            let def_line =
                find_keyword_line(lm, start_line, end_line, "def ").unwrap_or(start_line);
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
            let cls_line =
                find_keyword_line(lm, start_line, end_line, "class ").unwrap_or(start_line);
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
        if trimmed.starts_with(kw) || (kw == "def " && trimmed.starts_with("async def ")) {
            return Some(ln);
        }
    }
    None
}

#[cfg(test)]
mod tests {
    use super::*;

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
}
