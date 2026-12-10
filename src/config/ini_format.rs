//! INI config parsing: `pytest.ini`, `tox.ini`, `setup.cfg`, and `.coveragerc`.

use std::collections::HashMap;

use super::KytoConfig;
use super::env::parse_env_line;
use super::words::{split_shell_words, split_ws_or_lines};
use crate::cli::FallbackMode;

impl KytoConfig {
    pub(super) fn apply_ini(&mut self, content: &str) {
        let sections = parse_simple_ini(content);
        if let Some(map) = sections
            .get("pytest")
            .or_else(|| sections.get("tool:pytest"))
            .or_else(|| sections.get("kyto"))
        {
            for (k, v) in map {
                self.ini_values
                    .insert(k.clone(), serde_json::Value::String(v.clone()));
            }

            if let Some(v) = map.get("testpaths") {
                let items = split_ws_or_lines(v);
                if !items.is_empty() {
                    self.testpaths = items;
                }
            }
            if let Some(v) = map.get("python_files") {
                let items = split_ws_or_lines(v);
                if !items.is_empty() {
                    self.python_files = items;
                }
            }
            if let Some(v) = map.get("python_classes") {
                let items = split_ws_or_lines(v);
                if !items.is_empty() {
                    self.python_classes = items;
                }
            }
            if let Some(v) = map.get("python_functions") {
                let items = split_ws_or_lines(v);
                if !items.is_empty() {
                    self.python_functions = items;
                }
            }
            if let Some(v) = map.get("norecursedirs") {
                let items = split_ws_or_lines(v);
                if !items.is_empty() {
                    self.norecursedirs = items;
                }
            }
            if let Some(v) = map.get("pythonpath") {
                self.pythonpath = split_ws_or_lines(v);
            }
            if let Some(v) = map.get("markers") {
                self.markers = v
                    .lines()
                    .map(|l| l.trim().to_string())
                    .filter(|l| !l.is_empty())
                    .collect();
            }
            if let Some(v) = map.get("xfail_strict") {
                self.xfail_strict = parse_ini_bool(v);
            }
            if let Some(v) = map.get("strict_xfail") {
                self.xfail_strict = parse_ini_bool(v);
            }
            if map
                .get("strict")
                .map(|v| parse_ini_bool(v))
                .unwrap_or(false)
                && !self.ini_values.contains_key("xfail_strict")
                && !self.ini_values.contains_key("strict_xfail")
            {
                self.xfail_strict = true;
            }
            if let Some(v) = map.get("timeout") {
                if let Ok(t) = v.trim().parse::<f64>() {
                    if t.is_finite() && t >= 0.0 {
                        self.timeout = Some(t);
                    }
                }
            }
            if let Some(v) = map.get("addopts") {
                self.addopts = split_shell_words(v);
            }
            if let Some(v) = map.get("filterwarnings") {
                self.filterwarnings = v
                    .lines()
                    .map(|l| l.trim().to_string())
                    .filter(|l| !l.is_empty())
                    .collect();
            }
            if let Some(v) = map.get("import_mode") {
                let s = v.trim();
                if !s.is_empty() {
                    self.import_mode = Some(s.to_string());
                }
            }
            if let Some(v) = map.get("log_cli") {
                self.log_cli = matches!(
                    v.trim().to_ascii_lowercase().as_str(),
                    "true" | "1" | "yes" | "on"
                );
            }
            if let Some(v) = map.get("log_cli_level") {
                let s = v.trim();
                if !s.is_empty() {
                    self.log_cli_level = Some(s.to_string());
                }
            }
            if let Some(v) = map.get("log_cli_format") {
                if !v.is_empty() {
                    self.log_cli_format = Some(v.clone());
                }
            }
            if let Some(v) = map.get("log_cli_date_format") {
                if !v.is_empty() {
                    self.log_cli_date_format = Some(v.clone());
                }
            }
            if let Some(v) = map.get("log_level") {
                let s = v.trim();
                if !s.is_empty() {
                    self.log_level = Some(s.to_string());
                }
            }
            if let Some(v) = map.get("log_format") {
                if !v.is_empty() {
                    self.log_format = Some(v.clone());
                }
            }
            if let Some(v) = map.get("log_date_format") {
                if !v.is_empty() {
                    self.log_date_format = Some(v.clone());
                }
            }
            if let Some(v) = map.get("required_plugins") {
                self.required_plugins = split_ws_or_lines(v);
            }
            if let Some(v) = map.get("fallback") {
                if let Some(m) = FallbackMode::parse_str(v) {
                    self.fallback = Some(m);
                }
            }
            if let Some(v) = map.get("fallback_ignore_plugins") {
                self.fallback_ignore_plugins = split_ws_or_lines(v);
            }
            if let Some(v) = map.get("asyncio_mode") {
                let s = v.trim();
                if !s.is_empty() {
                    self.asyncio_mode = Some(s.to_string());
                }
            }
            if let Some(v) = map.get("asyncio_debug") {
                self.asyncio_debug = parse_ini_bool(v);
            }
            if let Some(v) = map.get("asyncio_default_fixture_loop_scope") {
                let s = v.trim();
                if !s.is_empty() {
                    self.asyncio_default_fixture_loop_scope = Some(s.to_string());
                }
            }
            if let Some(v) = map.get("asyncio_default_test_loop_scope") {
                let s = v.trim();
                if !s.is_empty() {
                    self.asyncio_default_test_loop_scope = Some(s.to_string());
                }
            }
            if let Some(v) = map.get("anyio_mode") {
                let s = v.trim();
                if !s.is_empty() {
                    self.anyio_mode = Some(s.to_string());
                }
            }
            if let Some(v) = map.get("doctest_optionflags") {
                self.doctest_optionflags = split_ws_or_lines(v);
            }
            if let Some(v) = map.get("doctest_encoding") {
                let s = v.trim();
                if !s.is_empty() {
                    self.doctest_encoding = s.to_string();
                }
            }
            if let Some(v) = map.get("env") {
                for line in v.lines() {
                    if let Some(rule) = parse_env_line(line) {
                        self.env.push(rule);
                    }
                }
            }
        }
        self.apply_ini_coverage_sections(&sections);
    }

    pub(super) fn apply_ini_coverage(&mut self, content: &str) {
        let sections = parse_simple_ini(content);
        self.apply_ini_coverage_sections(&sections);
    }

    fn apply_ini_coverage_sections(&mut self, sections: &HashMap<String, HashMap<String, String>>) {
        if let Some(run) = sections.get("run").or_else(|| sections.get("coverage:run")) {
            if let Some(v) = run.get("source") {
                self.coverage.source = split_csv_or_lines(v);
            }
            if let Some(v) = run.get("omit") {
                self.coverage.omit = split_csv_or_lines(v);
            }
            if let Some(v) = run.get("include") {
                self.coverage.include = split_csv_or_lines(v);
            }
            if let Some(v) = run.get("branch") {
                self.coverage.branch =
                    matches!(v.trim().to_ascii_lowercase().as_str(), "true" | "1" | "yes");
            }
        }
        if let Some(rep) = sections
            .get("report")
            .or_else(|| sections.get("coverage:report"))
        {
            if let Some(v) = rep.get("fail_under") {
                if let Ok(f) = v.trim().parse::<f64>() {
                    self.coverage.fail_under = Some(f);
                }
            }
            if let Some(v) = rep.get("show_missing") {
                self.coverage.show_missing =
                    matches!(v.trim().to_ascii_lowercase().as_str(), "true" | "1" | "yes");
            }
            if let Some(v) = rep.get("skip_covered") {
                self.coverage.skip_covered =
                    matches!(v.trim().to_ascii_lowercase().as_str(), "true" | "1" | "yes");
            }
            if let Some(v) = rep.get("exclude_lines").or_else(|| rep.get("exclude_also")) {
                self.coverage.exclude_lines.extend(
                    v.lines()
                        .map(|l| l.trim().to_string())
                        .filter(|l| !l.is_empty()),
                );
            }
        }
    }
}

fn parse_ini_bool(v: &str) -> bool {
    matches!(
        v.trim().to_ascii_lowercase().as_str(),
        "true" | "1" | "yes" | "on"
    )
}

fn split_csv_or_lines(s: &str) -> Vec<String> {
    s.lines()
        .flat_map(|line| line.split(','))
        .map(|part| part.trim().to_string())
        .filter(|part| !part.is_empty())
        .collect()
}

fn parse_simple_ini(content: &str) -> HashMap<String, HashMap<String, String>> {
    let mut sections: HashMap<String, HashMap<String, String>> = HashMap::new();
    let mut current_section = String::new();
    let mut current_key: Option<String> = None;

    for raw_line in content.lines() {
        let trimmed = raw_line.trim();
        if trimmed.is_empty() || trimmed.starts_with('#') || trimmed.starts_with(';') {
            continue;
        }
        if trimmed.starts_with('[') && trimmed.ends_with(']') {
            current_section = trimmed[1..trimmed.len() - 1].trim().to_string();
            sections.entry(current_section.clone()).or_default();
            current_key = None;
            continue;
        }
        // Multiline continuation (indented line)
        if (raw_line.starts_with(' ') || raw_line.starts_with('\t')) && current_key.is_some() {
            if let (Some(sec), Some(k)) = (sections.get_mut(&current_section), &current_key) {
                if let Some(val) = sec.get_mut(k) {
                    if !val.is_empty() {
                        val.push('\n');
                    }
                    val.push_str(trimmed);
                }
            }
            continue;
        }
        if let Some((k, v)) = trimmed.split_once('=').or_else(|| trimmed.split_once(':')) {
            let key = k.trim().to_string();
            let val = v.trim().to_string();
            sections
                .entry(current_section.clone())
                .or_default()
                .insert(key.clone(), val);
            current_key = Some(key);
        }
    }

    sections
}
