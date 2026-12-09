//! Terminal coverage report and missing-line range formatting.

use owo_colors::OwoColorize;

use super::CoverageSummary;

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

pub(super) fn print_terminal_coverage(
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

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn formats_missing_ranges_compactly() {
        assert_eq!(format_missing_ranges(&[]), "");
        assert_eq!(format_missing_ranges(&[5]), "5");
        assert_eq!(
            format_missing_ranges(&[2, 3, 4, 7, 10, 11]),
            "2-4, 7, 10-11"
        );
    }
}
