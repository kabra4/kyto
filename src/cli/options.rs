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
    pub const VALID_NAMES: &'static [&'static str] = &[
        "none",
        "cdiff",
        "ndiff",
        "udiff",
        "only_first_failure",
    ];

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
