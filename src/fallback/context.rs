//! Plugin enable/disable/ignore context from CLI, config, and environment.

use std::collections::HashSet;

use super::normalize_plugin_name;
use crate::cli::Cli;
use crate::config::{KytoConfig, split_shell_words};

/// Plugin enable/disable/ignore context derived from CLI `-p`, `addopts`, `PYTEST_PLUGINS`,
/// `PYTEST_ADDOPTS`, `PYTEST_DISABLE_PLUGIN_AUTOLOAD`, and `[tool.kyto].fallback_ignore_plugins`.
#[derive(Debug, Clone, Default)]
pub struct PluginContext {
    pub disabled_plugins: HashSet<String>,
    pub explicit_plugins: Vec<(String, &'static str)>,
    pub ignored_plugins: HashSet<String>,
    pub autoload_disabled: bool,
    pub extra_env_flags: Vec<String>,
}

impl PluginContext {
    pub fn from_cli_config_and_env(cli: &Cli, config: &KytoConfig) -> Self {
        let mut ctx = Self {
            autoload_disabled: std::env::var("PYTEST_DISABLE_PLUGIN_AUTOLOAD")
                .map(|v| !v.is_empty())
                .unwrap_or(false),
            ..Default::default()
        };

        for p in &config.fallback_ignore_plugins {
            let norm = normalize_plugin_name(p);
            if !norm.is_empty() {
                ctx.ignored_plugins.insert(norm);
            }
        }

        // Collect `-p` flags from CLI + `addopts` (already merged into `cli.plugins`).
        for spec in &cli.plugins {
            ctx.add_p_flag(spec, "-p");
        }

        // Inspect `PYTEST_PLUGINS` env var (comma-separated plugin modules).
        if let Ok(raw) = std::env::var("PYTEST_PLUGINS") {
            for part in raw.split(',') {
                let name = part.trim();
                if !name.is_empty() {
                    ctx.explicit_plugins
                        .push((name.to_string(), "PYTEST_PLUGINS"));
                }
            }
        }

        // Inspect `PYTEST_ADDOPTS` env var for `-p` and known unsupported flags.
        if let Ok(raw) = std::env::var("PYTEST_ADDOPTS") {
            let toks = split_shell_words(&raw);
            let mut i = 0;
            while i < toks.len() {
                let tok = toks[i].as_str();
                if tok == "-p" && i + 1 < toks.len() {
                    ctx.add_p_flag(&toks[i + 1], "PYTEST_ADDOPTS -p");
                    i += 2;
                    continue;
                }
                if let Some(rest) = tok.strip_prefix("-p") {
                    if !rest.is_empty() {
                        ctx.add_p_flag(rest, "PYTEST_ADDOPTS -p");
                        i += 1;
                        continue;
                    }
                }
                if tok.starts_with('-') {
                    ctx.extra_env_flags.push(tok.to_string());
                }
                i += 1;
            }
        }

        ctx
    }

    fn add_p_flag(&mut self, raw: &str, source: &'static str) {
        let trimmed = raw.trim();
        if trimmed.is_empty() {
            return;
        }
        if let Some(disabled) = trimmed.strip_prefix("no:") {
            let norm = normalize_plugin_name(disabled);
            if !norm.is_empty() {
                self.disabled_plugins.insert(norm);
            }
        } else {
            self.explicit_plugins.push((trimmed.to_string(), source));
        }
    }

    /// Returns true if the given plugin (by entry point or dist name) is disabled via `-p no:...`
    /// or ignored via `fallback_ignore_plugins`.
    pub fn is_suppressed(&self, ep_name: &str, dist_name: &str) -> bool {
        let candidates = plugin_name_variants(ep_name, dist_name);
        candidates
            .iter()
            .any(|c| self.disabled_plugins.contains(c) || self.ignored_plugins.contains(c))
    }

    pub fn is_disabled(&self, name: &str) -> bool {
        let candidates = plugin_name_variants(name, name);
        candidates.iter().any(|c| self.disabled_plugins.contains(c))
    }

    pub fn is_explicitly_enabled(&self, name: &str) -> bool {
        let candidates = plugin_name_variants(name, name);
        self.explicit_plugins.iter().any(|(raw, _)| {
            let norm = normalize_plugin_name(raw);
            candidates.iter().any(|c| c == &norm)
        })
    }

    pub fn suppressed_list(&self) -> Vec<String> {
        let mut all: Vec<String> = self
            .disabled_plugins
            .iter()
            .chain(self.ignored_plugins.iter())
            .cloned()
            .collect();
        all.sort();
        all.dedup();
        all
    }
}

fn plugin_name_variants(ep_name: &str, dist_name: &str) -> Vec<String> {
    let mut out = Vec::with_capacity(4);
    for raw in [ep_name, dist_name] {
        let norm = normalize_plugin_name(raw);
        if norm.is_empty() {
            continue;
        }
        if !out.contains(&norm) {
            out.push(norm.clone());
        }
        if let Some(stripped) = norm.strip_prefix("pytest-") {
            let s = stripped.to_string();
            if !s.is_empty() && !out.contains(&s) {
                out.push(s);
            }
        } else {
            let prefixed = format!("pytest-{norm}");
            if !out.contains(&prefixed) {
                out.push(prefixed);
            }
        }
    }
    out
}
