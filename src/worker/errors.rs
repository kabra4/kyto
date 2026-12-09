//! Errors a worker reports during startup: init failure and fallback-to-pytest request.

use std::fmt;

#[derive(Debug, Clone)]
pub struct WorkerInitError {
    pub message: String,
    pub usage_error: bool,
}

impl fmt::Display for WorkerInitError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{}", self.message)
    }
}

impl std::error::Error for WorkerInitError {}

#[derive(Debug, Clone)]
pub struct WorkerFallbackRequired {
    pub reason: String,
}

impl fmt::Display for WorkerFallbackRequired {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{}", self.reason)
    }
}

impl std::error::Error for WorkerFallbackRequired {}
