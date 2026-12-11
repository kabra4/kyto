//! File report writers: Cobertura XML, JSON, LCOV, and HTML.

use anyhow::{Context, Result};
use std::collections::BTreeSet;
use std::fs;
use std::path::Path;

use super::CoverageSummary;
use super::terminal::format_missing_ranges;

pub(super) fn write_cobertura_xml(path: &Path, summary: &CoverageSummary) -> Result<()> {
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
        "<coverage version=\"kyto\" lines-valid=\"{}\" lines-covered=\"{}\" line-rate=\"{:.4}\" branch-rate=\"0\" complexity=\"0\">\n",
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

pub(super) fn write_json_report(path: &Path, summary: &CoverageSummary) -> Result<()> {
    if let Some(parent) = path.parent() {
        if !parent.as_os_str().is_empty() {
            fs::create_dir_all(parent)?;
        }
    }
    let mut files_map = serde_json::Map::new();
    for fc in &summary.files {
        let mut entry = serde_json::json!({
            "executed_lines": fc.executed_lines,
            "missing_lines": fc.missing_lines,
            "summary": {
                "covered_lines": fc.covered(),
                "num_statements": fc.total_stmts,
                "percent_covered": fc.percent(),
                "missing_lines": fc.missed(),
            }
        });
        if summary.show_contexts {
            // coverage.py's `show_contexts` shape: `{"<line>": [context, ...]}`.
            let contexts: serde_json::Map<String, serde_json::Value> = fc
                .contexts
                .iter()
                .map(|(ln, names)| (ln.to_string(), serde_json::json!(names)))
                .collect();
            entry["contexts"] = serde_json::Value::Object(contexts);
        }
        files_map.insert(fc.rel_path.clone(), entry);
    }

    let doc = serde_json::json!({
        "meta": {
            "format": 3,
            "version": env!("CARGO_PKG_VERSION"),
            "generator": "kyto",
            "shards_merged": summary.shards_merged,
            "show_contexts": summary.show_contexts,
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

pub(super) fn write_lcov_report(path: &Path, summary: &CoverageSummary) -> Result<()> {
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

pub(super) fn write_html_report(dir: &Path, summary: &CoverageSummary) -> Result<()> {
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
            let ctx_html = match fc.contexts.get(&ln) {
                Some(names) if summary.show_contexts => {
                    let list: Vec<String> = names
                        .iter()
                        .map(|n| {
                            if n.is_empty() {
                                "(empty)".to_string()
                            } else {
                                xml_escape(n)
                            }
                        })
                        .collect();
                    format!(
                        "<details><summary>{}</summary>{}</details>",
                        names.len(),
                        list.join("<br>")
                    )
                }
                _ => String::new(),
            };
            code_html.push_str(&format!(
                "<tr class=\"{cls}\"><td class=\"ln\">{ln}</td><td class=\"src\"><pre>{}</pre></td><td class=\"ctx\">{ctx_html}</td></tr>\n",
                xml_escape(line)
            ));
        }
        let file_html = format!(
            "<!doctype html><html><head><meta charset=\"utf-8\"><title>{}</title>\
            <style>body{{font-family:system-ui,sans-serif;margin:24px}}table{{border-collapse:collapse;width:100%}}\
            .ln{{color:#888;text-align:right;padding:0 12px 0 4px;user-select:none;width:48px}}\
            .src pre{{margin:0;font-family:ui-monospace,monospace;font-size:13px}}\
            tr.hit{{background:#e6ffed}}tr.miss{{background:#ffeef0}}\
            .ctx{{font-size:12px;color:#555;white-space:nowrap}}</style></head>\
            <body><p><a href=\"index.html\">&larr; Back</a></p><h2>{} ({:.1}%)</h2>\
            <table>{code_html}</table></body></html>",
            xml_escape(&fc.rel_path),
            xml_escape(&fc.rel_path),
            fc.percent()
        );
        fs::write(dir.join(&page_name), file_html)?;
    }

    let index_html = format!(
        "<!doctype html><html><head><meta charset=\"utf-8\"><title>kyto coverage report</title>\
        <style>body{{font-family:system-ui,sans-serif;margin:24px}}table{{border-collapse:collapse;width:100%}}\
        th,td{{border-bottom:1px solid #ddd;padding:8px 12px;text-align:left}}tfoot td{{font-weight:bold}}</style></head>\
        <body><h1>kyto Coverage Report</h1><p>Total coverage: <strong>{:.1}%</strong> ({} statements, {} missed)</p>\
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
