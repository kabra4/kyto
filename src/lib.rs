pub mod cache;
pub mod cli;
pub mod config;
pub mod coverage;
pub mod discover;
pub mod doctor;
pub mod expr;
pub mod fallback;
pub mod ipc;
pub mod protocol;
pub mod reporter;
pub mod rewrite;
pub mod split;
pub mod testmon;
pub mod verify;
pub mod worker;

mod run;

pub use run::{install_interrupt_handler, run};

pub mod exit_code {
    pub const OK: i32 = 0;
    pub const TESTS_FAILED: i32 = 1;
    pub const INTERRUPTED_OR_ERROR: i32 = 2;
    pub const INTERNAL_ERROR: i32 = 3;
    pub const USAGE_ERROR: i32 = 4;
    pub const NO_TESTS_COLLECTED: i32 = 5;
}
