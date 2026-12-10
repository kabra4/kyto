//! Config loading: finds the pytest/kyto config file and applies its options to `KytoConfig`.

mod discovery;
mod dotenv;
mod env;
mod ini_format;
mod options;
mod toml_format;
mod words;

#[cfg(test)]
mod tests;

use anyhow::{Context, Result};
use std::fs;
use std::path::{Path, PathBuf};

use discovery::{common_target_dir, find_root_and_config};

pub use discovery::{absolutize, canonicalize_lossy};
pub use env::{EnvRule, parse_env_line};
pub use options::{CoverageFileConfig, KytoConfig};
pub use words::split_shell_words;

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
}
