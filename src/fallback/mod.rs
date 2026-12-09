//! Automatic fallback to `pytest`: plugin detection, fallback checks, and delegation.

use std::fmt;

mod checks;
mod context;
mod delegate;
mod plugins;
mod scan;

pub use checks::{
    check_initial_conftests_fallback, check_post_discovery_fallback, check_pre_discovery_fallback,
};
pub use context::PluginContext;
pub use delegate::{
    PytestInvocation, build_pytest_args, delegate_to_pytest, resolve_pytest_invocation,
};
pub use plugins::{
    DORMANT_PLUGINS, DormantPluginSpec, InstalledPlugin, PluginScanResult, PluginTier,
    classify_plugin, find_dormant_spec, is_builtin_supported_plugin, normalize_plugin_name,
    strip_requirement_specifier,
};
pub use scan::{extract_python_xy, parse_pytest11_entry_points, scan_installed_pytest_plugins};

/// Environment variable set on delegated `pytest` child processes to guard against
/// accidental infinite recursion if `pytest` is symlinked/aliased to `kyto`.
pub const IN_FALLBACK_ENV: &str = "KYTO_IN_FALLBACK";

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FallbackReason {
    pub detail: String,
}

impl FallbackReason {
    pub fn new(detail: impl Into<String>) -> Self {
        Self {
            detail: detail.into(),
        }
    }
}

impl fmt::Display for FallbackReason {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{}", self.detail)
    }
}
