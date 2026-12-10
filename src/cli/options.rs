//! Value enums for CLI options (`--tb`, `--color`, `--capture`, `--import-mode`, ...).

use clap::ValueEnum;

#[derive(Debug, Clone, Copy, PartialEq, Eq, ValueEnum)]
pub enum TbStyle {
    Short,
    Long,
    Line,
    No,
}

impl TbStyle {
    pub fn as_str(&self) -> &'static str {
        match self {
            TbStyle::Short => "short",
            TbStyle::Long => "long",
            TbStyle::Line => "line",
            TbStyle::No => "no",
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, ValueEnum)]
pub enum ColorWhen {
    Auto,
    Yes,
    No,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, ValueEnum)]
pub enum CaptureMode {
    Sys,
    No,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, ValueEnum)]
pub enum ImportMode {
    Prepend,
    Append,
    Importlib,
}

impl ImportMode {
    pub fn as_str(&self) -> &'static str {
        match self {
            ImportMode::Prepend => "prepend",
            ImportMode::Append => "append",
            ImportMode::Importlib => "importlib",
        }
    }

    pub fn parse_str(s: &str) -> Option<Self> {
        match s.trim().to_ascii_lowercase().as_str() {
            "prepend" => Some(ImportMode::Prepend),
            "append" => Some(ImportMode::Append),
            "importlib" => Some(ImportMode::Importlib),
            _ => None,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, ValueEnum)]
pub enum ShowCapture {
    No,
    Stdout,
    Stderr,
    Log,
    All,
}

impl ShowCapture {
    pub fn parse_str(s: &str) -> Option<Self> {
        match s.trim().to_ascii_lowercase().as_str() {
            "no" => Some(ShowCapture::No),
            "stdout" => Some(ShowCapture::Stdout),
            "stderr" => Some(ShowCapture::Stderr),
            "log" => Some(ShowCapture::Log),
            "all" => Some(ShowCapture::All),
            _ => None,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, ValueEnum)]
pub enum FallbackMode {
    Auto,
    Always,
    Never,
}

impl FallbackMode {
    pub fn as_str(&self) -> &'static str {
        match self {
            FallbackMode::Auto => "auto",
            FallbackMode::Always => "always",
            FallbackMode::Never => "never",
        }
    }

    pub fn parse_str(s: &str) -> Option<Self> {
        match s.trim().to_ascii_lowercase().as_str() {
            "auto" | "true" | "1" | "yes" | "on" => Some(FallbackMode::Auto),
            "always" | "force" => Some(FallbackMode::Always),
            "never" | "off" | "false" | "0" | "no" => Some(FallbackMode::Never),
            _ => None,
        }
    }
}

/// pytest-xdist distribution strategy (`--dist`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, ValueEnum)]
pub enum DistMode {
    Load,
    LoadScope,
    LoadFile,
    LoadGroup,
    WorkSteal,
    Each,
    No,
}

impl DistMode {
    pub const VALID_NAMES: &'static [&'static str] = &[
        "load",
        "loadscope",
        "loadfile",
        "loadgroup",
        "worksteal",
        "each",
        "no",
    ];

    pub fn as_str(&self) -> &'static str {
        match self {
            DistMode::Load => "load",
            DistMode::LoadScope => "loadscope",
            DistMode::LoadFile => "loadfile",
            DistMode::LoadGroup => "loadgroup",
            DistMode::WorkSteal => "worksteal",
            DistMode::Each => "each",
            DistMode::No => "no",
        }
    }

    pub fn parse_str(s: &str) -> Option<Self> {
        match s.trim().to_ascii_lowercase().as_str() {
            "load" => Some(DistMode::Load),
            "loadscope" => Some(DistMode::LoadScope),
            "loadfile" => Some(DistMode::LoadFile),
            "loadgroup" => Some(DistMode::LoadGroup),
            "worksteal" => Some(DistMode::WorkSteal),
            "each" => Some(DistMode::Each),
            "no" => Some(DistMode::No),
            _ => None,
        }
    }
}

/// Output diff format for doctest failures (`--doctest-report`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum DoctestReport {
    None,
    Cdiff,
    Ndiff,
    #[default]
    Udiff,
    OnlyFirstFailure,
}

impl DoctestReport {
    pub const VALID_NAMES: &'static [&'static str] =
        &["none", "cdiff", "ndiff", "udiff", "only_first_failure"];

    pub fn as_str(&self) -> &'static str {
        match self {
            DoctestReport::None => "none",
            DoctestReport::Cdiff => "cdiff",
            DoctestReport::Ndiff => "ndiff",
            DoctestReport::Udiff => "udiff",
            DoctestReport::OnlyFirstFailure => "only_first_failure",
        }
    }

    pub fn parse_str(s: &str) -> Option<Self> {
        match s.trim().to_ascii_lowercase().as_str() {
            "none" => Some(DoctestReport::None),
            "cdiff" => Some(DoctestReport::Cdiff),
            "ndiff" => Some(DoctestReport::Ndiff),
            "udiff" => Some(DoctestReport::Udiff),
            "only_first_failure" => Some(DoctestReport::OnlyFirstFailure),
            _ => None,
        }
    }
}

/// `pytest-fail-slow` duration (`--fail-slow`, `--fail-slow-setup`) in seconds: a number with an
/// optional unit suffix (`h`, `min`, `s`, `ms`, `us`, ...); a bare number means seconds.
pub fn parse_fail_slow_duration(raw: &str) -> Result<f64, String> {
    let invalid = || format!("invalid parse_duration value: {raw:?}");
    let (number, mul) = split_duration_unit(raw).unwrap_or((raw, 1.0));
    number
        .trim()
        .parse::<f64>()
        .map(|v| v * mul)
        .map_err(|_| invalid())
}

/// Leftmost unit suffix preceded by a digit, whitespace or `.`, as the plugin's regex finds it.
fn split_duration_unit(raw: &str) -> Option<(&str, f64)> {
    let body = raw.trim_end();
    let mut prev: Option<char> = None;
    for (i, c) in body.char_indices() {
        if prev.is_some_and(|p| p.is_ascii_digit() || p.is_whitespace() || p == '.')
            && let Some(mul) = duration_unit_seconds(&body[i..])
        {
            return Some((&raw[..i], mul));
        }
        prev = Some(c);
    }
    None
}

fn duration_unit_seconds(unit: &str) -> Option<f64> {
    let unit = unit.to_lowercase().replace('\u{b5}', "\u{3bc}");
    let mul = match unit.as_str() {
        "h" | "hour" | "hours" => 3600.0,
        "m" | "min" | "mins" | "minute" | "minutes" => 60.0,
        "s" | "sec" | "secs" | "second" | "seconds" => 1.0,
        "milli" => 0.001,
        "micro" => 0.000001,
        _ => {
            let (prefix, rest) = if let Some(r) = unit.strip_prefix("milli") {
                ("m", r)
            } else if let Some(r) = unit.strip_prefix("micro") {
                ("u", r)
            } else if let Some(r) = unit.strip_prefix('\u{3bc}') {
                ("u", r)
            } else {
                unit.split_at(unit.chars().next()?.len_utf8())
            };
            if !matches!(rest, "s" | "sec" | "secs" | "second" | "seconds") {
                return None;
            }
            match prefix {
                "m" => 0.001,
                "u" => 0.000001,
                _ => return None,
            }
        }
    };
    Some(mul)
}
