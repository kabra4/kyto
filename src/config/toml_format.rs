//! TOML config parsing: `pyproject.toml`, `pytest.toml`, `kyto.toml`, and `[tool.coverage]`.

use anyhow::{Context, Result};
use std::path::Path;

use super::EnvRule;
use super::KytoConfig;
use super::env::{parse_env_line, strip_env_prefixes};
use super::words::{split_shell_words, split_ws_or_lines};
use crate::cli::FallbackMode;

impl KytoConfig {
    pub(super) fn apply_toml(&mut self, content: &str, path: &Path) -> Result<()> {
        let doc: toml::Value = toml::from_str(content)
            .with_context(|| format!("failed to parse TOML config {}", path.display()))?;

        let fname = path.file_name().and_then(|s| s.to_str()).unwrap_or("");

        // Support top-level keys in standalone `kyto.toml` (as well as `[tool.kyto]`).
        if fname == "kyto.toml" {
            if let Some(root_tbl) = doc.as_table() {
                self.apply_toml_table(root_tbl);
            }
        }

        // Support `[pytest]` table in standalone `pytest.toml` / `.pytest.toml`
        // (and any non-`pyproject.toml` TOML config file passed explicitly via `-c`).
        if fname != "pyproject.toml" && fname != "kyto.toml" {
            if let Some(tbl) = doc.get("pytest").and_then(|p| p.as_table()) {
                self.apply_toml_table(tbl);
            }
        }

        // In `pyproject.toml` (or custom TOML files with `[tool.*]` tables):
        // 1. Apply legacy `[tool.pytest.ini_options]`.
        // 2. Apply pytest 9 native `[tool.pytest]` keys (excluding the `"ini_options"` subtable
        //    so it never leaks into `self.ini_values`, and so native `[tool.pytest]` takes
        //    precedence over `[tool.pytest.ini_options]` if both are present).
        // 3. Apply `[tool.pytest_env]`.
        // 4. Apply `[tool.kyto]` as override.
        if let Some(pytest_tbl) = doc
            .get("tool")
            .and_then(|t| t.get("pytest"))
            .and_then(|p| p.as_table())
        {
            if let Some(ini_opts) = pytest_tbl.get("ini_options").and_then(|o| o.as_table()) {
                self.apply_toml_table(ini_opts);
            }
            let mut native_opts = toml::map::Map::new();
            for (k, v) in pytest_tbl {
                if k.as_str() != "ini_options" {
                    native_opts.insert(k.clone(), v.clone());
                }
            }
            if !native_opts.is_empty() {
                self.apply_toml_table(&native_opts);
            }
        }
        if let Some(tbl) = doc
            .get("tool")
            .and_then(|t| t.get("pytest_env"))
            .and_then(|o| o.as_table())
        {
            self.apply_toml_pytest_env_table(tbl);
        }
        if let Some(tbl) = doc
            .get("tool")
            .and_then(|t| t.get("kyto"))
            .and_then(|o| o.as_table())
        {
            self.apply_toml_table(tbl);
        }
        self.apply_toml_coverage(&doc);
        Ok(())
    }

    fn apply_toml_table(&mut self, tbl: &toml::map::Map<String, toml::Value>) {
        // Store all raw values for `config.getini(...)` / `parser.addini(...)`
        for (k, v) in tbl {
            if let Ok(jv) = serde_json::to_value(v) {
                self.ini_values.insert(k.clone(), jv);
            }
        }

        if let Some(v) = toml_string_list(tbl.get("testpaths")) {
            self.testpaths = v;
        }
        if let Some(v) = toml_string_list(tbl.get("python_files")) {
            self.python_files = v;
        }
        if let Some(v) = toml_string_list(tbl.get("python_classes")) {
            self.python_classes = v;
        }
        if let Some(v) = toml_string_list(tbl.get("python_functions")) {
            self.python_functions = v;
        }
        if let Some(v) = toml_string_list(tbl.get("norecursedirs")) {
            self.norecursedirs = v;
        }
        if let Some(v) = toml_string_list(tbl.get("pythonpath")) {
            self.pythonpath = v;
        }
        if let Some(v) = toml_string_list(tbl.get("markers")) {
            self.markers = v;
        }
        if let Some(b) = toml_bool(tbl.get("xfail_strict")) {
            self.xfail_strict = b;
        }
        if let Some(b) = toml_bool(tbl.get("strict_xfail")) {
            self.xfail_strict = b;
        }
        if toml_bool(tbl.get("strict")) == Some(true)
            && !self.ini_values.contains_key("xfail_strict")
            && !self.ini_values.contains_key("strict_xfail")
        {
            self.xfail_strict = true;
        }
        if let Some(b) = toml_bool(tbl.get("randomly")) {
            self.randomly = b;
        }
        if let Some(v) = tbl.get("randomly_seed") {
            if let Some(s) = v.as_str() {
                self.randomly_seed = Some(s.to_string());
            } else if let Some(n) = v.as_integer() {
                self.randomly_seed = Some(n.to_string());
            }
        }
        if let Some(t) = tbl
            .get("timeout")
            .and_then(|v| {
                v.as_float()
                    .or_else(|| v.as_integer().map(|i| i as f64))
                    .or_else(|| v.as_str().and_then(|s| s.trim().parse::<f64>().ok()))
            })
            .filter(|t| t.is_finite() && *t >= 0.0)
        {
            self.timeout = Some(t);
        }
        if let Some(v) = tbl.get("addopts") {
            if let Some(s) = v.as_str() {
                self.addopts = split_shell_words(s);
            } else if let Some(arr) = v.as_array() {
                self.addopts = arr
                    .iter()
                    .filter_map(|x| x.as_str().map(|s| s.to_string()))
                    .collect();
            }
        }
        if let Some(v) = tbl.get("filterwarnings") {
            if let Some(arr) = v.as_array() {
                self.filterwarnings = arr
                    .iter()
                    .filter_map(|x| x.as_str().map(|s| s.trim().to_string()))
                    .filter(|s| !s.is_empty())
                    .collect();
            } else if let Some(s) = v.as_str() {
                self.filterwarnings = s
                    .lines()
                    .map(|l| l.trim().to_string())
                    .filter(|l| !l.is_empty())
                    .collect();
            }
        }
        if let Some(s) = tbl.get("import_mode").and_then(|v| v.as_str()) {
            self.import_mode = Some(s.trim().to_string());
        }
        if let Some(b) = toml_bool(tbl.get("log_cli")) {
            self.log_cli = b;
        }
        if let Some(v) = tbl.get("log_cli_level") {
            self.log_cli_level = Some(toml_scalar_to_string(v));
        }
        if let Some(s) = tbl.get("log_cli_format").and_then(|v| v.as_str()) {
            self.log_cli_format = Some(s.to_string());
        }
        if let Some(s) = tbl.get("log_cli_date_format").and_then(|v| v.as_str()) {
            self.log_cli_date_format = Some(s.to_string());
        }
        if let Some(v) = tbl.get("log_level") {
            self.log_level = Some(toml_scalar_to_string(v));
        }
        if let Some(s) = tbl.get("log_format").and_then(|v| v.as_str()) {
            self.log_format = Some(s.to_string());
        }
        if let Some(s) = tbl.get("log_date_format").and_then(|v| v.as_str()) {
            self.log_date_format = Some(s.to_string());
        }
        if let Some(v) = toml_string_list(tbl.get("required_plugins")) {
            self.required_plugins = v;
        }
        if let Some(v) = tbl.get("fallback") {
            if let Some(s) = v.as_str() {
                if let Some(m) = FallbackMode::parse_str(s) {
                    self.fallback = Some(m);
                }
            } else if let Some(b) = v.as_bool() {
                self.fallback = Some(if b {
                    FallbackMode::Auto
                } else {
                    FallbackMode::Never
                });
            }
        }
        if let Some(v) = toml_string_list(tbl.get("fallback_ignore_plugins")) {
            self.fallback_ignore_plugins = v;
        }
        if let Some(s) = tbl.get("asyncio_mode").and_then(|v| v.as_str()) {
            let s = s.trim();
            if !s.is_empty() {
                self.asyncio_mode = Some(s.to_string());
            }
        }
        if let Some(b) = toml_bool(tbl.get("asyncio_debug")) {
            self.asyncio_debug = b;
        }
        if let Some(s) = tbl
            .get("asyncio_default_fixture_loop_scope")
            .and_then(|v| v.as_str())
        {
            let s = s.trim();
            if !s.is_empty() {
                self.asyncio_default_fixture_loop_scope = Some(s.to_string());
            }
        }
        if let Some(s) = tbl
            .get("asyncio_default_test_loop_scope")
            .and_then(|v| v.as_str())
        {
            let s = s.trim();
            if !s.is_empty() {
                self.asyncio_default_test_loop_scope = Some(s.to_string());
            }
        }
        if let Some(s) = tbl.get("anyio_mode").and_then(|v| v.as_str()) {
            let s = s.trim();
            if !s.is_empty() {
                self.anyio_mode = Some(s.to_string());
            }
        }
        if let Some(v) = toml_string_list(tbl.get("doctest_optionflags")) {
            self.doctest_optionflags = v;
        }
        if let Some(s) = tbl.get("doctest_encoding").and_then(|v| v.as_str()) {
            let s = s.trim();
            if !s.is_empty() {
                self.doctest_encoding = s.to_string();
            }
        }
        if let Some(s) = tbl.get("junit_family").and_then(|v| v.as_str()) {
            let s = s.trim();
            if !s.is_empty() {
                self.junit_family = Some(s.to_string());
            }
        }
        if let Some(s) = tbl.get("junit_suite_name").and_then(|v| v.as_str()) {
            let s = s.trim();
            if !s.is_empty() {
                self.junit_suite_name = Some(s.to_string());
            }
        }
        if let Some(s) = tbl.get("junit_logging").and_then(|v| v.as_str()) {
            let s = s.trim();
            if !s.is_empty() {
                self.junit_logging = Some(s.to_string());
            }
        }
        if let Some(b) = toml_bool(tbl.get("junit_log_passing_tests")) {
            self.junit_log_passing_tests = b;
        }
        if let Some(s) = tbl.get("junit_duration_report").and_then(|v| v.as_str()) {
            let s = s.trim();
            if !s.is_empty() {
                self.junit_duration_report = Some(s.to_string());
            }
        }
        if let Some(b) = toml_bool(tbl.get("fast_db")) {
            self.fast_db = b;
        }
        if let Some(b) = toml_bool(tbl.get("fast_pg")) {
            self.fast_pg = b;
        }
        if let Some(v) = tbl.get("env") {
            if let Some(arr) = v.as_array() {
                for item in arr {
                    if let Some(line) = item.as_str() {
                        if let Some(rule) = parse_env_line(line) {
                            self.env.push(rule);
                        }
                    }
                }
            } else if let Some(s) = v.as_str() {
                for line in s.lines() {
                    if let Some(rule) = parse_env_line(line) {
                        self.env.push(rule);
                    }
                }
            } else if let Some(sub) = v.as_table() {
                self.apply_toml_pytest_env_table(sub);
            }
        }
    }

    fn apply_toml_pytest_env_table(&mut self, tbl: &toml::map::Map<String, toml::Value>) {
        for (raw_key, val) in tbl {
            let (key, prefix_skip, prefix_transform) = strip_env_prefixes(raw_key);
            if key.is_empty() {
                continue;
            }
            match val {
                toml::Value::Table(sub) => {
                    let unset = sub.get("unset").and_then(|v| v.as_bool()).unwrap_or(false);
                    let skip_if_set = sub
                        .get("skip_if_set")
                        .and_then(|v| v.as_bool())
                        .unwrap_or(prefix_skip);
                    let transform = sub
                        .get("transform")
                        .and_then(|v| v.as_bool())
                        .unwrap_or(prefix_transform);
                    let value = sub
                        .get("value")
                        .map(toml_scalar_to_string)
                        .unwrap_or_default();
                    self.env.push(EnvRule {
                        key,
                        value,
                        skip_if_set,
                        transform,
                        unset,
                    });
                }
                other => {
                    self.env.push(EnvRule {
                        key,
                        value: toml_scalar_to_string(other),
                        skip_if_set: prefix_skip,
                        transform: prefix_transform,
                        unset: false,
                    });
                }
            }
        }
    }

    pub(super) fn apply_toml_coverage(&mut self, doc: &toml::Value) {
        let Some(cov) = doc.get("tool").and_then(|t| t.get("coverage")) else {
            return;
        };
        if let Some(run) = cov.get("run").and_then(|r| r.as_table()) {
            if let Some(v) = toml_string_list(run.get("source")) {
                self.coverage.source = v;
            }
            if let Some(v) = toml_string_list(run.get("omit")) {
                self.coverage.omit = v;
            }
            if let Some(v) = toml_string_list(run.get("include")) {
                self.coverage.include = v;
            }
            if let Some(b) = run.get("branch").and_then(|v| v.as_bool()) {
                self.coverage.branch = b;
            }
        }
        if let Some(rep) = cov.get("report").and_then(|r| r.as_table()) {
            if let Some(f) = rep
                .get("fail_under")
                .and_then(|v| v.as_float().or_else(|| v.as_integer().map(|i| i as f64)))
            {
                self.coverage.fail_under = Some(f);
            }
            if let Some(b) = rep.get("show_missing").and_then(|v| v.as_bool()) {
                self.coverage.show_missing = b;
            }
            if let Some(b) = rep.get("skip_covered").and_then(|v| v.as_bool()) {
                self.coverage.skip_covered = b;
            }
            if let Some(v) = toml_string_list(rep.get("exclude_lines"))
                .or_else(|| toml_string_list(rep.get("exclude_also")))
            {
                self.coverage.exclude_lines.extend(v);
            }
        }
    }
}

fn toml_scalar_to_string(v: &toml::Value) -> String {
    match v {
        toml::Value::String(s) => s.clone(),
        toml::Value::Integer(n) => n.to_string(),
        toml::Value::Float(f) => f.to_string(),
        toml::Value::Boolean(b) => b.to_string(),
        other => other.to_string(),
    }
}

fn toml_bool(val: Option<&toml::Value>) -> Option<bool> {
    let v = val?;
    if let Some(b) = v.as_bool() {
        return Some(b);
    }
    if let Some(s) = v.as_str() {
        return match s.trim().to_ascii_lowercase().as_str() {
            "true" | "1" | "yes" | "on" => Some(true),
            "false" | "0" | "no" | "off" => Some(false),
            _ => None,
        };
    }
    None
}

fn toml_string_list(val: Option<&toml::Value>) -> Option<Vec<String>> {
    let v = val?;
    if let Some(arr) = v.as_array() {
        let items: Vec<String> = arr
            .iter()
            .filter_map(|x| x.as_str().map(|s| s.to_string()))
            .collect();
        return Some(items);
    }
    if let Some(s) = v.as_str() {
        return Some(split_ws_or_lines(s));
    }
    None
}
