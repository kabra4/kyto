//! INI config parsing: `pytest.ini`, `tox.ini`, `setup.cfg`, and `.coveragerc`.

use std::collections::HashMap;

use super::KytoConfig;
use super::env::parse_env_line;
use super::words::{split_shell_words, split_ws_or_lines};
use crate::cli::FallbackMode;

impl KytoConfig {
    /// Apply CLI `-o` / `--override-ini` entries (`option=value` style).
    /// Last value wins if a key is overridden multiple times.
    pub fn apply_overrides(&mut self, overrides: &[String]) -> std::result::Result<(), String> {
        let mut parsed: Vec<(&str, &str)> = Vec::with_capacity(overrides.len());
        for raw in overrides {
            let Some((k, v)) = raw.split_once('=') else {
                return Err(format!(
                    "-o/--override-ini expects option=value style (got: {raw:?})."
                ));
            };
            parsed.push((k, v));
        }
        for (k, v) in parsed {
            self.apply_ini_kv(k, v, true);
        }
        Ok(())
    }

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
            for (k, v) in map {
                if k != "strict" && k != "strict_xfail" {
                    self.apply_ini_kv(k, v, false);
                }
            }
            // Apply aliases after `xfail_strict` so precedence matches pytest.
            if let Some(v) = map.get("strict_xfail") {
                self.xfail_strict = parse_ini_bool(v);
            }
            if let Some(v) = map.get("strict") {
                if parse_ini_bool(v)
                    && !self.ini_values.contains_key("xfail_strict")
                    && !self.ini_values.contains_key("strict_xfail")
                {
                    self.xfail_strict = true;
                }
            }
        }
        self.apply_ini_coverage_sections(&sections);
    }

    fn apply_ini_kv(&mut self, key: &str, v: &str, is_override: bool) {
        if is_override {
            self.ini_values
                .insert(key.to_string(), serde_json::Value::String(v.to_string()));
        }
        match key {
            "testpaths" => {
                let items = split_ws_or_lines(v);
                if is_override || !items.is_empty() {
                    self.testpaths = items;
                }
            }
            "python_files" => {
                let items = split_ws_or_lines(v);
                if is_override || !items.is_empty() {
                    self.python_files = items;
                }
            }
            "python_classes" => {
                let items = split_ws_or_lines(v);
                if is_override || !items.is_empty() {
                    self.python_classes = items;
                }
            }
            "python_functions" => {
                let items = split_ws_or_lines(v);
                if is_override || !items.is_empty() {
                    self.python_functions = items;
                }
            }
            "norecursedirs" => {
                let items = split_ws_or_lines(v);
                if is_override || !items.is_empty() {
                    self.norecursedirs = items;
                }
            }
            "pythonpath" => {
                self.pythonpath = split_ws_or_lines(v);
            }
            "markers" => {
                self.markers = v
                    .lines()
                    .map(|l| l.trim().to_string())
                    .filter(|l| !l.is_empty())
                    .collect();
            }
            "xfail_strict" | "strict_xfail" => {
                self.xfail_strict = parse_ini_bool(v);
            }
            "strict" => {
                if !self.ini_values.contains_key("xfail_strict")
                    && !self.ini_values.contains_key("strict_xfail")
                {
                    self.xfail_strict = parse_ini_bool(v);
                }
            }
            "timeout" => {
                let trimmed = v.trim();
                if trimmed.is_empty() && is_override {
                    self.timeout = None;
                } else if let Ok(t) = trimmed.parse::<f64>() {
                    if t.is_finite() && t >= 0.0 {
                        self.timeout = Some(t);
                    }
                }
            }
            "addopts" => {
                self.addopts = split_shell_words(v);
            }
            "randomly" => {
                self.randomly = parse_ini_bool(v);
            }
            "randomly_seed" => {
                let s = v.trim();
                if s.is_empty() && is_override {
                    self.randomly_seed = None;
                } else if !s.is_empty() {
                    self.randomly_seed = Some(s.to_string());
                }
            }
            "filterwarnings" => {
                self.filterwarnings = v
                    .lines()
                    .map(|l| l.trim().to_string())
                    .filter(|l| !l.is_empty())
                    .collect();
            }
            "import_mode" => {
                let s = v.trim();
                if s.is_empty() && is_override {
                    self.import_mode = None;
                } else if !s.is_empty() {
                    self.import_mode = Some(s.to_string());
                }
            }
            "log_cli" => {
                self.log_cli = parse_ini_bool(v);
            }
            "log_cli_level" => {
                let s = v.trim();
                if s.is_empty() && is_override {
                    self.log_cli_level = None;
                } else if !s.is_empty() {
                    self.log_cli_level = Some(s.to_string());
                }
            }
            "log_cli_format" => {
                if v.is_empty() && is_override {
                    self.log_cli_format = None;
                } else if !v.is_empty() {
                    self.log_cli_format = Some(v.to_string());
                }
            }
            "log_cli_date_format" => {
                if v.is_empty() && is_override {
                    self.log_cli_date_format = None;
                } else if !v.is_empty() {
                    self.log_cli_date_format = Some(v.to_string());
                }
            }
            "log_level" => {
                let s = v.trim();
                if s.is_empty() && is_override {
                    self.log_level = None;
                } else if !s.is_empty() {
                    self.log_level = Some(s.to_string());
                }
            }
            "log_format" => {
                if v.is_empty() && is_override {
                    self.log_format = None;
                } else if !v.is_empty() {
                    self.log_format = Some(v.to_string());
                }
            }
            "log_date_format" => {
                if v.is_empty() && is_override {
                    self.log_date_format = None;
                } else if !v.is_empty() {
                    self.log_date_format = Some(v.to_string());
                }
            }
            "required_plugins" => {
                self.required_plugins = split_ws_or_lines(v);
            }
            "fallback" => {
                let s = v.trim();
                if s.is_empty() && is_override {
                    self.fallback = None;
                } else if let Some(m) = FallbackMode::parse_str(s) {
                    self.fallback = Some(m);
                } else if matches!(s.to_ascii_lowercase().as_str(), "true" | "1" | "yes" | "on") {
                    self.fallback = Some(FallbackMode::Auto);
                } else if matches!(
                    s.to_ascii_lowercase().as_str(),
                    "false" | "0" | "no" | "off"
                ) {
                    self.fallback = Some(FallbackMode::Never);
                }
            }
            "fallback_ignore_plugins" => {
                self.fallback_ignore_plugins = split_ws_or_lines(v);
            }
            "asyncio_mode" => {
                let s = v.trim();
                if s.is_empty() && is_override {
                    self.asyncio_mode = None;
                } else if !s.is_empty() {
                    self.asyncio_mode = Some(s.to_string());
                }
            }
            "asyncio_debug" => {
                self.asyncio_debug = parse_ini_bool(v);
            }
            "asyncio_default_fixture_loop_scope" => {
                let s = v.trim();
                if s.is_empty() && is_override {
                    self.asyncio_default_fixture_loop_scope = None;
                } else if !s.is_empty() {
                    self.asyncio_default_fixture_loop_scope = Some(s.to_string());
                }
            }
            "asyncio_default_test_loop_scope" => {
                let s = v.trim();
                if s.is_empty() && is_override {
                    self.asyncio_default_test_loop_scope = None;
                } else if !s.is_empty() {
                    self.asyncio_default_test_loop_scope = Some(s.to_string());
                }
            }
            "anyio_mode" => {
                let s = v.trim();
                if s.is_empty() && is_override {
                    self.anyio_mode = None;
                } else if !s.is_empty() {
                    self.anyio_mode = Some(s.to_string());
                }
            }
            "doctest_optionflags" => {
                self.doctest_optionflags = split_ws_or_lines(v);
            }
            "doctest_encoding" => {
                let s = v.trim();
                if !s.is_empty() {
                    self.doctest_encoding = s.to_string();
                }
            }
            "junit_family" => {
                let s = v.trim();
                if s.is_empty() && is_override {
                    self.junit_family = None;
                } else if !s.is_empty() {
                    self.junit_family = Some(s.to_string());
                }
            }
            "junit_suite_name" => {
                let s = v.trim();
                if s.is_empty() && is_override {
                    self.junit_suite_name = None;
                } else if !s.is_empty() {
                    self.junit_suite_name = Some(s.to_string());
                }
            }
            "junit_logging" => {
                let s = v.trim();
                if s.is_empty() && is_override {
                    self.junit_logging = None;
                } else if !s.is_empty() {
                    self.junit_logging = Some(s.to_string());
                }
            }
            "junit_log_passing_tests" => {
                self.junit_log_passing_tests = parse_ini_bool(v);
            }
            "junit_duration_report" => {
                let s = v.trim();
                if s.is_empty() && is_override {
                    self.junit_duration_report = None;
                } else if !s.is_empty() {
                    self.junit_duration_report = Some(s.to_string());
                }
            }
            "fast_db" => {
                self.fast_db = parse_ini_bool(v);
            }
            "fast_pg" => {
                self.fast_pg = parse_ini_bool(v);
            }
            "env" => {
                if is_override {
                    self.env.clear();
                }
                for line in v.lines() {
                    if let Some(rule) = parse_env_line(line) {
                        self.env.push(rule);
                    }
                }
            }
            _ => {}
        }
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
