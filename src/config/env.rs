//! pytest-env rules: the `EnvRule` type and `KEY=value` line parsing.

use serde::{Deserialize, Serialize};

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

pub(super) fn strip_env_prefixes(raw: &str) -> (String, bool, bool) {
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
