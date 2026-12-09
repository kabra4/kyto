use anyhow::{Context, Result};
use globset::{Glob, GlobSet, GlobSetBuilder};
use std::collections::HashMap;
use std::fs;
use std::path::{Path, PathBuf};

#[derive(Debug, Clone)]
pub struct AmerimConfig {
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
}

impl Default for AmerimConfig {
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
                ".amerim_cache".into(),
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
        }
    }
}

impl AmerimConfig {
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
            return Ok(cfg);
        }

        // Determine starting directory to search upward for config & rootdir.
        let search_start = if let Some(r) = explicit_root {
            absolutize(&cwd, r)
        } else if let Some(first) = target_paths.first() {
            let p = absolutize(&cwd, first);
            if p.is_file() {
                p.parent().unwrap_or(&cwd).to_path_buf()
            } else if p.exists() {
                p
            } else {
                cwd.clone()
            }
        } else {
            cwd.clone()
        };

        let (found_root, found_cfg) = find_root_and_config(&search_start, &cwd);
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

        Ok(cfg)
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

        // First apply [tool.pytest.ini_options], then [tool.amerim] (if present) as override.
        if let Some(tbl) = doc
            .get("tool")
            .and_then(|t| t.get("pytest"))
            .and_then(|p| p.get("ini_options"))
            .and_then(|o| o.as_table())
        {
            self.apply_toml_table(tbl);
        }
        if let Some(tbl) = doc
            .get("tool")
            .and_then(|t| t.get("amerim"))
            .and_then(|o| o.as_table())
        {
            self.apply_toml_table(tbl);
        }
        Ok(())
    }

    fn apply_toml_table(&mut self, tbl: &toml::map::Map<String, toml::Value>) {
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
        if let Some(b) = tbl.get("xfail_strict").and_then(|v| v.as_bool()) {
            self.xfail_strict = b;
        }
        if let Some(t) = tbl
            .get("timeout")
            .and_then(|v| v.as_float().or_else(|| v.as_integer().map(|i| i as f64)))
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
    }

    fn apply_ini(&mut self, content: &str) {
        let sections = parse_simple_ini(content);
        let section = sections
            .get("pytest")
            .or_else(|| sections.get("tool:pytest"))
            .or_else(|| sections.get("amerim"));
        let Some(map) = section else {
            return;
        };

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
            self.xfail_strict = matches!(v.trim().to_ascii_lowercase().as_str(), "true" | "1" | "yes");
        }
        if let Some(v) = map.get("timeout") {
            if let Ok(t) = v.trim().parse::<f64>() {
                self.timeout = Some(t);
            }
        }
        if let Some(v) = map.get("addopts") {
            self.addopts = split_shell_words(v);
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

fn build_globset(patterns: &[String]) -> Result<GlobSet> {
    let mut b = GlobSetBuilder::new();
    for pat in patterns {
        b.add(Glob::new(pat).with_context(|| format!("invalid glob pattern: {pat}"))?);
    }
    Ok(b.build()?)
}

fn find_root_and_config(start: &Path, fallback: &Path) -> (PathBuf, Option<PathBuf>) {
    let mut cur = Some(start);
    let mut git_root: Option<PathBuf> = None;

    while let Some(dir) = cur {
        let pytest_ini = dir.join("pytest.ini");
        if pytest_ini.is_file() {
            return (dir.to_path_buf(), Some(pytest_ini));
        }

        let amerim_toml = dir.join("amerim.toml");
        if amerim_toml.is_file() {
            return (dir.to_path_buf(), Some(amerim_toml));
        }

        let pyproject = dir.join("pyproject.toml");
        if pyproject.is_file() {
            if let Ok(text) = fs::read_to_string(&pyproject) {
                if text.contains("[tool.pytest.ini_options]") || text.contains("[tool.amerim]") {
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

        if git_root.is_none() && (dir.join(".git").exists() || dir.join("pyproject.toml").is_file()) {
            git_root = Some(dir.to_path_buf());
        }

        cur = dir.parent();
    }

    (git_root.unwrap_or_else(|| fallback.to_path_buf()), None)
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
                    val.push('\n');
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
    fn parses_pyproject_pytest_options() {
        let mut cfg = AmerimConfig::default();
        cfg.apply_toml(
            r#"
[tool.pytest.ini_options]
testpaths = ["tests", "integration"]
python_files = ["check_*.py"]
xfail_strict = true
addopts = "-q --tb=line"
markers = [
    "slow: marks tests as slow",
]
"#,
            Path::new("pyproject.toml"),
        )
        .unwrap();

        assert_eq!(cfg.testpaths, vec!["tests", "integration"]);
        assert_eq!(cfg.python_files, vec!["check_*.py"]);
        assert!(cfg.xfail_strict);
        assert_eq!(cfg.addopts, vec!["-q", "--tb=line"]);
        assert_eq!(cfg.markers.len(), 1);
    }

    #[test]
    fn parses_pytest_ini() {
        let mut cfg = AmerimConfig::default();
        cfg.apply_ini(
            r#"
[pytest]
testpaths = unit_tests
python_functions = test_* spec_*
markers =
    slow: slow test
    db: database test
"#,
        );
        assert_eq!(cfg.testpaths, vec!["unit_tests"]);
        assert_eq!(cfg.python_functions, vec!["test_*", "spec_*"]);
        assert_eq!(cfg.markers.len(), 2);
    }
}
