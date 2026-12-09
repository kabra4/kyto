use anyhow::{Context, Result};
use globset::{Glob, GlobSet, GlobSetBuilder};
use serde::{Deserialize, Serialize};
use std::collections::HashMap;
use std::fs;
use std::path::{Path, PathBuf};

use crate::cli::FallbackMode;

/// A single `pytest-env` rule parsed from `pyproject.toml`, `pytest.ini`, `tox.ini`, or `setup.cfg`.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct EnvRule {
    pub key: String,
    pub value: String,
    /// When true (`D:` prefix or `skip_if_set = true`), do not overwrite if already in `os.environ`.
    pub skip_if_set: bool,
    /// When true (default unless `R:` prefix or `transform = false`), interpolate `{VAR}` placeholders.
    pub transform: bool,
    /// When true (`unset = true`), remove the variable from `os.environ`.
    pub unset: bool,
}

#[derive(Debug, Clone, Default)]
pub struct CoverageFileConfig {
    pub source: Vec<String>,
    pub omit: Vec<String>,
    pub include: Vec<String>,
    pub branch: bool,
    pub fail_under: Option<f64>,
    pub show_missing: bool,
    pub skip_covered: bool,
    pub exclude_lines: Vec<String>,
}

#[derive(Debug, Clone)]
pub struct KytoConfig {
    pub rootdir: PathBuf,
    pub config_source: Option<PathBuf>,
    pub testpaths: Vec<String>,
    pub python_files: Vec<String>,
    pub python_classes: Vec<String>,
    pub python_functions: Vec<String>,
    pub norecursedirs: Vec<String>,
    pub pythonpath: Vec<String>,
    pub markers: Vec<String>,
    pub xfail_strict: bool,
    pub timeout: Option<f64>,
    pub addopts: Vec<String>,
    pub env: Vec<EnvRule>,
    pub randomly: bool,
    pub randomly_seed: Option<String>,
    pub filterwarnings: Vec<String>,
    pub import_mode: Option<String>,
    pub log_cli: bool,
    pub log_cli_level: Option<String>,
    pub log_cli_format: Option<String>,
    pub log_cli_date_format: Option<String>,
    pub log_level: Option<String>,
    pub log_format: Option<String>,
    pub log_date_format: Option<String>,
    pub required_plugins: Vec<String>,
    pub fallback: Option<FallbackMode>,
    pub fallback_ignore_plugins: Vec<String>,
    pub ini_values: HashMap<String, serde_json::Value>,
    pub coverage: CoverageFileConfig,
}

impl Default for KytoConfig {
    fn default() -> Self {
        Self {
            rootdir: std::env::current_dir().unwrap_or_else(|_| PathBuf::from(".")),
            config_source: None,
            testpaths: Vec::new(),
            python_files: vec!["test_*.py".into(), "*_test.py".into()],
            python_classes: vec!["Test*".into()],
            python_functions: vec!["test_*".into()],
            norecursedirs: vec![
                ".git".into(),
                ".hg".into(),
                ".svn".into(),
                ".venv".into(),
                "venv".into(),
                "env".into(),
                ".tox".into(),
                ".nox".into(),
                ".mypy_cache".into(),
                ".ruff_cache".into(),
                ".pytest_cache".into(),
                ".kyto_cache".into(),
                "__pycache__".into(),
                "node_modules".into(),
                "build".into(),
                "dist".into(),
                "target".into(),
                "*.egg".into(),
                "*.egg-info".into(),
            ],
            pythonpath: Vec::new(),
            markers: Vec::new(),
            xfail_strict: false,
            timeout: None,
            addopts: Vec::new(),
            env: Vec::new(),
            randomly: false,
            randomly_seed: None,
            filterwarnings: Vec::new(),
            import_mode: None,
            log_cli: false,
            log_cli_level: None,
            log_cli_format: None,
            log_cli_date_format: None,
            log_level: None,
            log_format: None,
            log_date_format: None,
            required_plugins: Vec::new(),
            fallback: None,
            fallback_ignore_plugins: Vec::new(),
            ini_values: HashMap::new(),
            coverage: CoverageFileConfig::default(),
        }
    }
}

impl KytoConfig {
    pub fn load(
        explicit_root: Option<&Path>,
        explicit_config: Option<&Path>,
        target_paths: &[PathBuf],
    ) -> Result<Self> {
        let cwd = std::env::current_dir().unwrap_or_else(|_| PathBuf::from("."));

        if let Some(cfg_path) = explicit_config {
            let abs = if cfg_path.is_absolute() {
                cfg_path.to_path_buf()
            } else {
                cwd.join(cfg_path)
            };
            let rootdir = explicit_root
                .map(|p| absolutize(&cwd, p))
                .or_else(|| abs.parent().map(|p| p.to_path_buf()))
                .unwrap_or_else(|| cwd.clone());
            let mut cfg = Self {
                rootdir: canonicalize_lossy(&rootdir),
                config_source: Some(abs.clone()),
                ..Default::default()
            };
            cfg.apply_file(&abs)?;
            cfg.load_coveragerc_fallback(None)?;
            return Ok(cfg);
        }

        // Determine starting directory to search upward for config & rootdir.
        // Match pytest's `determine_setup`: use the common ancestor of existing target paths,
        // and fall back to that directory (not cwd) when no config file is found.
        let search_start = if let Some(r) = explicit_root {
            absolutize(&cwd, r)
        } else {
            common_target_dir(&cwd, target_paths).unwrap_or_else(|| cwd.clone())
        };

        let (found_root, found_cfg) = find_root_and_config(&search_start, &search_start);
        let rootdir = explicit_root
            .map(|p| canonicalize_lossy(&absolutize(&cwd, p)))
            .unwrap_or_else(|| canonicalize_lossy(&found_root));

        let mut cfg = Self {
            rootdir,
            config_source: found_cfg.clone(),
            ..Default::default()
        };

        if let Some(ref cfg_path) = found_cfg {
            cfg.apply_file(cfg_path)?;
        }
        cfg.load_coveragerc_fallback(None)?;

        Ok(cfg)
    }

    /// Load coverage settings from an explicit `--cov-config` path or rootdir `.coveragerc` / `pyproject.toml`.
    pub fn load_coveragerc_fallback(&mut self, explicit_cov_config: Option<&Path>) -> Result<()> {
        if let Some(path) = explicit_cov_config {
            let abs = absolutize(&self.rootdir, path);
            let content = fs::read_to_string(&abs)
                .with_context(|| format!("failed to read coverage config {}", abs.display()))?;
            let fname = abs.file_name().and_then(|s| s.to_str()).unwrap_or("");
            if fname.ends_with(".toml") {
                let doc: toml::Value = toml::from_str(&content)
                    .with_context(|| format!("failed to parse TOML {}", abs.display()))?;
                self.apply_toml_coverage(&doc);
            } else {
                self.apply_ini_coverage(&content);
            }
            return Ok(());
        }

        let coveragerc = self.rootdir.join(".coveragerc");
        if coveragerc.is_file() {
            if let Ok(content) = fs::read_to_string(&coveragerc) {
                self.apply_ini_coverage(&content);
            }
        } else if self.config_source.is_none() {
            let pyproject = self.rootdir.join("pyproject.toml");
            if pyproject.is_file() {
                if let Ok(content) = fs::read_to_string(&pyproject) {
                    if let Ok(doc) = toml::from_str::<toml::Value>(&content) {
                        self.apply_toml_coverage(&doc);
                    }
                }
            }
        }
        Ok(())
    }

    fn apply_file(&mut self, path: &Path) -> Result<()> {
        let content = fs::read_to_string(path)
            .with_context(|| format!("failed to read config file {}", path.display()))?;
        let fname = path.file_name().and_then(|s| s.to_str()).unwrap_or("");
        if fname.ends_with(".toml") {
            self.apply_toml(&content, path)?;
        } else {
            self.apply_ini(&content);
        }
        Ok(())
    }

    fn apply_toml(&mut self, content: &str, path: &Path) -> Result<()> {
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

    fn apply_toml_coverage(&mut self, doc: &toml::Value) {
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

    fn apply_ini(&mut self, content: &str) {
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
            if map.get("strict").map(|v| parse_ini_bool(v)).unwrap_or(false)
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
                self.log_cli =
                    matches!(v.trim().to_ascii_lowercase().as_str(), "true" | "1" | "yes" | "on");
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

    fn apply_ini_coverage(&mut self, content: &str) {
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

    pub fn build_file_globset(&self) -> Result<GlobSet> {
        build_globset(&self.python_files)
    }

    pub fn build_class_globset(&self) -> Result<GlobSet> {
        build_globset(&self.python_classes)
    }

    pub fn build_function_globset(&self) -> Result<GlobSet> {
        build_globset(&self.python_functions)
    }

    pub fn build_norecurse_globset(&self) -> Result<GlobSet> {
        build_globset(&self.norecursedirs)
    }
}

fn strip_env_prefixes(raw: &str) -> (String, bool, bool) {
    let mut s = raw.trim();
    let mut skip_if_set = false;
    let mut transform = true;
    loop {
        if let Some(rest) = s.strip_prefix("D:").or_else(|| s.strip_prefix("d:")) {
            skip_if_set = true;
            s = rest;
        } else if let Some(rest) = s.strip_prefix("R:").or_else(|| s.strip_prefix("r:")) {
            transform = false;
            s = rest;
        } else {
            break;
        }
    }
    (s.trim().to_string(), skip_if_set, transform)
}

pub fn parse_env_line(line: &str) -> Option<EnvRule> {
    let trimmed = line.trim();
    if trimmed.is_empty() || trimmed.starts_with('#') {
        return None;
    }
    let (lhs, rhs) = trimmed.split_once('=')?;
    let (key, skip_if_set, transform) = strip_env_prefixes(lhs);
    if key.is_empty() {
        return None;
    }
    Some(EnvRule {
        key,
        value: rhs.trim().to_string(),
        skip_if_set,
        transform,
        unset: false,
    })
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

fn build_globset(patterns: &[String]) -> Result<GlobSet> {
    let mut b = GlobSetBuilder::new();
    for pat in patterns {
        b.add(Glob::new(pat).with_context(|| format!("invalid glob pattern: {pat}"))?);
    }
    Ok(b.build()?)
}

fn common_target_dir(cwd: &Path, target_paths: &[PathBuf]) -> Option<PathBuf> {
    let mut dirs: Vec<PathBuf> = Vec::new();
    for raw in target_paths {
        let p = absolutize(cwd, raw);
        if p.is_file() {
            if let Some(parent) = p.parent() {
                dirs.push(canonicalize_lossy(parent));
            }
        } else if p.exists() {
            dirs.push(canonicalize_lossy(&p));
        }
    }
    let first = dirs.first()?.clone();
    if dirs.len() == 1 {
        return Some(first);
    }
    let mut common = first;
    for d in &dirs[1..] {
        while !d.starts_with(&common) {
            if !common.pop() {
                return Some(cwd.to_path_buf());
            }
        }
    }
    Some(common)
}

fn find_root_and_config(start: &Path, fallback: &Path) -> (PathBuf, Option<PathBuf>) {
    let mut cur = Some(start);
    let mut git_root: Option<PathBuf> = None;

    while let Some(dir) = cur {
        for dedicated in [
            "pytest.ini",
            ".pytest.ini",
            "pytest.toml",
            ".pytest.toml",
            "kyto.toml",
        ] {
            let p = dir.join(dedicated);
            if p.is_file() {
                return (dir.to_path_buf(), Some(p));
            }
        }

        let pyproject = dir.join("pyproject.toml");
        if pyproject.is_file() {
            if let Ok(text) = fs::read_to_string(&pyproject) {
                if pyproject_has_pytest_or_kyto_config(&text) {
                    return (dir.to_path_buf(), Some(pyproject));
                }
            }
        }

        for ini_name in ["tox.ini", "setup.cfg"] {
            let p = dir.join(ini_name);
            if p.is_file() {
                if let Ok(text) = fs::read_to_string(&p) {
                    if text.contains("[pytest]") || text.contains("[tool:pytest]") {
                        return (dir.to_path_buf(), Some(p));
                    }
                }
            }
        }

        if git_root.is_none() && (dir.join(".git").exists() || dir.join("pyproject.toml").is_file())
        {
            git_root = Some(dir.to_path_buf());
        }

        cur = dir.parent();
    }

    (git_root.unwrap_or_else(|| fallback.to_path_buf()), None)
}

fn pyproject_has_pytest_or_kyto_config(text: &str) -> bool {
    if let Ok(doc) = toml::from_str::<toml::Value>(text) {
        let Some(tool) = doc.get("tool").and_then(|t| t.as_table()) else {
            return false;
        };
        if tool.get("kyto").and_then(|v| v.as_table()).is_some()
            || tool.get("pytest_env").and_then(|v| v.as_table()).is_some()
        {
            return true;
        }
        if let Some(pytest_tbl) = tool.get("pytest").and_then(|v| v.as_table()) {
            if pytest_tbl
                .get("ini_options")
                .and_then(|v| v.as_table())
                .is_some()
            {
                return true;
            }
            if pytest_tbl.keys().any(|k| k.as_str() != "ini_options") {
                return true;
            }
        }
        return false;
    }

    // Malformed TOML fallback: only match explicit uncommented table headers so
    // `apply_toml` can surface the TOML parse error to the user.
    text.lines().any(|line| {
        let trimmed = line.trim();
        matches!(
            trimmed,
            "[tool.pytest]" | "[tool.pytest.ini_options]" | "[tool.kyto]" | "[tool.pytest_env]"
        )
    })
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

fn parse_ini_bool(v: &str) -> bool {
    matches!(
        v.trim().to_ascii_lowercase().as_str(),
        "true" | "1" | "yes" | "on"
    )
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

fn split_ws_or_lines(s: &str) -> Vec<String> {
    s.split_whitespace().map(|w| w.to_string()).collect()
}

fn split_csv_or_lines(s: &str) -> Vec<String> {
    s.lines()
        .flat_map(|line| line.split(','))
        .map(|part| part.trim().to_string())
        .filter(|part| !part.is_empty())
        .collect()
}

pub fn split_shell_words(input: &str) -> Vec<String> {
    let mut words = Vec::new();
    let mut current = String::new();
    let mut in_single = false;
    let mut in_double = false;
    let mut escape = false;

    for ch in input.chars() {
        if escape {
            current.push(ch);
            escape = false;
            continue;
        }
        match ch {
            '\\' if !in_single => escape = true,
            '\'' if !in_double => in_single = !in_single,
            '"' if !in_single => in_double = !in_double,
            c if c.is_whitespace() && !in_single && !in_double => {
                if !current.is_empty() {
                    words.push(std::mem::take(&mut current));
                }
            }
            c => current.push(c),
        }
    }
    if !current.is_empty() {
        words.push(current);
    }
    words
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

pub fn absolutize(base: &Path, p: &Path) -> PathBuf {
    if p.is_absolute() {
        p.to_path_buf()
    } else {
        base.join(p)
    }
}

pub fn canonicalize_lossy(p: &Path) -> PathBuf {
    fs::canonicalize(p).unwrap_or_else(|_| p.to_path_buf())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_pyproject_pytest_options_and_env_and_coverage() {
        let mut cfg = KytoConfig::default();
        cfg.apply_toml(
            r#"
[tool.pytest.ini_options]
testpaths = ["tests", "integration"]
python_files = ["check_*.py"]
xfail_strict = true
addopts = "-q --tb=line"
custom_ini_key = "hello_world"
markers = [
    "slow: marks tests as slow",
]
env = [
    "APP_MODE=test",
    "D:DEFAULT_HOST=localhost",
    "R:RAW_TMPL={HOME}",
]

[tool.pytest_env]
DB_URL = { value = "sqlite:///:memory:", skip_if_set = true }
REMOVE_ME = { unset = true }

[tool.coverage.run]
source = ["mypkg"]
omit = ["*/migrations/*"]
branch = true

[tool.coverage.report]
fail_under = 85.5
show_missing = true
"#,
            Path::new("pyproject.toml"),
        )
        .unwrap();

        assert_eq!(cfg.testpaths, vec!["tests", "integration"]);
        assert_eq!(cfg.python_files, vec!["check_*.py"]);
        assert!(cfg.xfail_strict);
        assert_eq!(cfg.addopts, vec!["-q", "--tb=line"]);
        assert_eq!(cfg.markers.len(), 1);
        assert_eq!(
            cfg.ini_values
                .get("custom_ini_key")
                .and_then(|v| v.as_str()),
            Some("hello_world")
        );

        assert_eq!(cfg.env.len(), 5);
        assert_eq!(cfg.env[0].key, "APP_MODE");
        assert_eq!(cfg.env[0].value, "test");
        assert!(!cfg.env[0].skip_if_set);
        assert!(cfg.env[0].transform);

        assert_eq!(cfg.env[1].key, "DEFAULT_HOST");
        assert!(cfg.env[1].skip_if_set);

        assert_eq!(cfg.env[2].key, "RAW_TMPL");
        assert!(!cfg.env[2].transform);

        assert!(cfg.env.iter().any(|r| r.key == "DB_URL" && r.skip_if_set));
        assert!(cfg.env.iter().any(|r| r.key == "REMOVE_ME" && r.unset));

        assert_eq!(cfg.coverage.source, vec!["mypkg"]);
        assert_eq!(cfg.coverage.omit, vec!["*/migrations/*"]);
        assert!(cfg.coverage.branch);
        assert_eq!(cfg.coverage.fail_under, Some(85.5));
        assert!(cfg.coverage.show_missing);
    }

    #[test]
    fn parses_pytest_ini_with_env() {
        let mut cfg = KytoConfig::default();
        cfg.apply_ini(
            r#"
[pytest]
testpaths = unit_tests
python_functions = test_* spec_*
markers =
    slow: slow test
    db: database test
env =
    FOO=bar
    D:R:BAZ={UNTOUCHED}
"#,
        );
        assert_eq!(cfg.testpaths, vec!["unit_tests"]);
        assert_eq!(cfg.python_functions, vec!["test_*", "spec_*"]);
        assert_eq!(cfg.markers.len(), 2);
        assert_eq!(cfg.env.len(), 2);
        assert_eq!(cfg.env[0].key, "FOO");
        assert_eq!(cfg.env[0].value, "bar");
        assert_eq!(cfg.env[1].key, "BAZ");
        assert!(cfg.env[1].skip_if_set);
        assert!(!cfg.env[1].transform);
    }

    #[test]
    fn parses_filterwarnings_import_mode_and_logging_options() {
        let mut cfg_toml = KytoConfig::default();
        cfg_toml
            .apply_toml(
                r#"
[tool.pytest.ini_options]
filterwarnings = [
    "error",
    "ignore:legacy.*:DeprecationWarning",
]
import_mode = "importlib"
log_cli = true
log_cli_level = "INFO"
log_cli_format = "%(levelname)s %(message)s"
log_level = "DEBUG"
"#,
                Path::new("pyproject.toml"),
            )
            .unwrap();
        assert_eq!(
            cfg_toml.filterwarnings,
            vec!["error", "ignore:legacy.*:DeprecationWarning"]
        );
        assert_eq!(cfg_toml.import_mode.as_deref(), Some("importlib"));
        assert!(cfg_toml.log_cli);
        assert_eq!(cfg_toml.log_cli_level.as_deref(), Some("INFO"));
        assert_eq!(
            cfg_toml.log_cli_format.as_deref(),
            Some("%(levelname)s %(message)s")
        );
        assert_eq!(cfg_toml.log_level.as_deref(), Some("DEBUG"));

        let mut cfg_ini = KytoConfig::default();
        cfg_ini.apply_ini(
            r#"
[pytest]
filterwarnings =
    error
    ignore:custom.*:UserWarning:mymod
log_cli = true
log_cli_level = WARNING
"#,
        );
        assert_eq!(
            cfg_ini.filterwarnings,
            vec!["error", "ignore:custom.*:UserWarning:mymod"]
        );
        assert!(cfg_ini.log_cli);
        assert_eq!(cfg_ini.log_cli_level.as_deref(), Some("WARNING"));
    }

    #[test]
    fn parses_fallback_and_required_plugins_config() {
        let mut cfg = KytoConfig::default();
        cfg.apply_toml(
            r#"
[tool.pytest.ini_options]
required_plugins = ["pytest-django>=4.5", "pytest-mock"]

[tool.kyto]
fallback = "never"
fallback_ignore_plugins = ["sugar", "pytest-metadata"]
"#,
            Path::new("pyproject.toml"),
        )
        .unwrap();
        assert_eq!(
            cfg.required_plugins,
            vec!["pytest-django>=4.5", "pytest-mock"]
        );
        assert_eq!(cfg.fallback, Some(FallbackMode::Never));
        assert_eq!(
            cfg.fallback_ignore_plugins,
            vec!["sugar", "pytest-metadata"]
        );

        let mut kyto_toml_cfg = KytoConfig::default();
        kyto_toml_cfg
            .apply_toml(
                r#"
fallback = false
fallback_ignore_plugins = ["acme"]
"#,
                Path::new("kyto.toml"),
            )
            .unwrap();
        assert_eq!(kyto_toml_cfg.fallback, Some(FallbackMode::Never));
        assert_eq!(kyto_toml_cfg.fallback_ignore_plugins, vec!["acme"]);
    }

    #[test]
    fn loads_pyproject_native_tool_pytest_table_fastapi_format() {
        let tmp = tempfile::TempDir::new().unwrap();
        let pyproject = tmp.path().join("pyproject.toml");
        fs::write(
            &pyproject,
            r#"
[project]
name = "fastapi-like"

[tool.pytest]
minversion = "9.0"
addopts = [
  "--strict-config",
  "--strict-markers",
  "--ignore=docs_src",
]
strict_xfail = true
filterwarnings = [
    "error",
]
timeout = "20"
"#,
        )
        .unwrap();

        let cfg = KytoConfig::load(None, None, &[tmp.path().to_path_buf()]).unwrap();
        assert_eq!(
            cfg.config_source.as_deref().map(canonicalize_lossy),
            Some(canonicalize_lossy(&pyproject))
        );
        assert_eq!(
            cfg.addopts,
            vec!["--strict-config", "--strict-markers", "--ignore=docs_src"]
        );
        assert!(cfg.xfail_strict);
        assert_eq!(cfg.filterwarnings, vec!["error"]);
        assert_eq!(cfg.timeout, Some(20.0));
        assert_eq!(
            cfg.ini_values.get("minversion").and_then(|v| v.as_str()),
            Some("9.0")
        );
        assert_eq!(
            cfg.ini_values.get("strict_xfail").and_then(|v| v.as_bool()),
            Some(true)
        );
        assert!(!cfg.ini_values.contains_key("ini_options"));

        // Float string timeout and INI strict_xfail alias
        let mut cfg_float_str = KytoConfig::default();
        cfg_float_str
            .apply_toml(
                r#"
[tool.pytest]
timeout = "20.5"
"#,
                Path::new("pyproject.toml"),
            )
            .unwrap();
        assert_eq!(cfg_float_str.timeout, Some(20.5));

        let mut cfg_ini = KytoConfig::default();
        cfg_ini.apply_ini("[pytest]\nstrict_xfail = true\ntimeout = 15.5\n");
        assert!(cfg_ini.xfail_strict);
        assert_eq!(cfg_ini.timeout, Some(15.5));
    }

    #[test]
    fn pyproject_ini_options_does_not_leak_ini_options_and_discovery_avoids_false_positives() {
        let tmp = tempfile::TempDir::new().unwrap();
        let pyproject = tmp.path().join("pyproject.toml");
        fs::write(
            &pyproject,
            r#"
[tool.pytest.ini_options]
testpaths = ["tests"]
xfail_strict = true
timeout = 10
"#,
        )
        .unwrap();

        let cfg = KytoConfig::load(None, None, &[tmp.path().to_path_buf()]).unwrap();
        assert_eq!(
            cfg.config_source.as_deref().map(canonicalize_lossy),
            Some(canonicalize_lossy(&pyproject))
        );
        assert_eq!(cfg.testpaths, vec!["tests"]);
        assert!(cfg.xfail_strict);
        assert_eq!(cfg.timeout, Some(10.0));
        assert!(!cfg.ini_values.contains_key("ini_options"));

        // When both [tool.pytest.ini_options] and native [tool.pytest] exist, native overrides
        // ini_options, [tool.kyto] overrides both, and "ini_options" never enters ini_values.
        let mut both_cfg = KytoConfig::default();
        both_cfg
            .apply_toml(
                r#"
[tool.pytest.ini_options]
testpaths = ["legacy_tests"]
timeout = 10
xfail_strict = false

[tool.pytest]
timeout = "25"
strict_xfail = true

[tool.kyto]
fallback = "never"
"#,
                Path::new("pyproject.toml"),
            )
            .unwrap();
        assert_eq!(both_cfg.testpaths, vec!["legacy_tests"]);
        assert_eq!(both_cfg.timeout, Some(25.0));
        assert!(both_cfg.xfail_strict);
        assert_eq!(both_cfg.fallback, Some(FallbackMode::Never));
        assert!(!both_cfg.ini_values.contains_key("ini_options"));

        // Empty [tool.pytest] and comments must not cause false-positive config selection.
        assert!(!pyproject_has_pytest_or_kyto_config(
            "[project]\nname = \"demo\"\n\n[tool.pytest]\n"
        ));
        assert!(!pyproject_has_pytest_or_kyto_config(
            "[project]\nname = \"demo\"\n# [tool.pytest]\ndescription = \"uses [tool.pytest]\"\n"
        ));
        assert!(pyproject_has_pytest_or_kyto_config(
            "[tool.pytest.ini_options]\n"
        ));
        assert!(pyproject_has_pytest_or_kyto_config(
            "[tool.pytest]\nminversion = \"9.0\"\n"
        ));

        let tmp_empty = tempfile::TempDir::new().unwrap();
        let empty_pyproject = tmp_empty.path().join("pyproject.toml");
        fs::write(
            &empty_pyproject,
            "[project]\nname = \"demo\"\n\n[tool.pytest]\n",
        )
        .unwrap();
        let cfg_empty = KytoConfig::load(None, None, &[tmp_empty.path().to_path_buf()]).unwrap();
        assert_ne!(
            cfg_empty.config_source.as_deref().map(canonicalize_lossy),
            Some(canonicalize_lossy(&empty_pyproject))
        );

        let tmp_comment = tempfile::TempDir::new().unwrap();
        let comment_pyproject = tmp_comment.path().join("pyproject.toml");
        fs::write(
            &comment_pyproject,
            "[project]\nname = \"demo\"\n# [tool.pytest]\ndescription = \"uses [tool.pytest]\"\n",
        )
        .unwrap();
        let cfg_comment =
            KytoConfig::load(None, None, &[tmp_comment.path().to_path_buf()]).unwrap();
        assert_ne!(
            cfg_comment.config_source.as_deref().map(canonicalize_lossy),
            Some(canonicalize_lossy(&comment_pyproject))
        );

        // Empty [tool.pytest.ini_options] remains recognized (matches pytest / existing tests).
        let tmp_empty_ini = tempfile::TempDir::new().unwrap();
        let empty_ini_pyproject = tmp_empty_ini.path().join("pyproject.toml");
        fs::write(&empty_ini_pyproject, "[tool.pytest.ini_options]\n").unwrap();
        let cfg_empty_ini =
            KytoConfig::load(None, None, &[tmp_empty_ini.path().to_path_buf()]).unwrap();
        assert_eq!(
            cfg_empty_ini.config_source.as_deref().map(canonicalize_lossy),
            Some(canonicalize_lossy(&empty_ini_pyproject))
        );
        assert!(!cfg_empty_ini.ini_values.contains_key("ini_options"));
    }

    #[test]
    fn loads_standalone_pytest_toml_and_dot_pytest_toml() {
        let tmp = tempfile::TempDir::new().unwrap();
        let pytest_toml = tmp.path().join("pytest.toml");
        fs::write(
            &pytest_toml,
            r#"
[pytest]
minversion = "9.0"
addopts = ["-q", "--tb=short"]
strict_xfail = true
filterwarnings = ["error"]
timeout = "30.5"
"#,
        )
        .unwrap();
        // Also place a pyproject.toml in the same dir to verify pytest.toml takes precedence.
        fs::write(
            tmp.path().join("pyproject.toml"),
            "[tool.pytest]\ntimeout = \"5\"\n",
        )
        .unwrap();

        let cfg = KytoConfig::load(None, None, &[tmp.path().to_path_buf()]).unwrap();
        assert_eq!(
            cfg.config_source.as_deref().map(canonicalize_lossy),
            Some(canonicalize_lossy(&pytest_toml))
        );
        assert_eq!(cfg.addopts, vec!["-q", "--tb=short"]);
        assert!(cfg.xfail_strict);
        assert_eq!(cfg.filterwarnings, vec!["error"]);
        assert_eq!(cfg.timeout, Some(30.5));
        assert_eq!(
            cfg.ini_values.get("minversion").and_then(|v| v.as_str()),
            Some("9.0")
        );
        assert!(!cfg.ini_values.contains_key("pytest"));
        assert!(!cfg.ini_values.contains_key("ini_options"));

        // Verify `.pytest.toml` discovery as well.
        let tmp_dot = tempfile::TempDir::new().unwrap();
        let dot_pytest_toml = tmp_dot.path().join(".pytest.toml");
        fs::write(
            &dot_pytest_toml,
            "[pytest]\nstrict_xfail = true\ntimeout = \"12\"\n",
        )
        .unwrap();
        let cfg_dot = KytoConfig::load(None, None, &[tmp_dot.path().to_path_buf()]).unwrap();
        assert_eq!(
            cfg_dot.config_source.as_deref().map(canonicalize_lossy),
            Some(canonicalize_lossy(&dot_pytest_toml))
        );
        assert!(cfg_dot.xfail_strict);
        assert_eq!(cfg_dot.timeout, Some(12.0));
    }
}
