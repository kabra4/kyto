//! Python worker pool: interpreter discovery, the embedded worker runtime, process spawning and
//! IPC, and collection/execution of test modules across warm worker processes.

mod collect;
mod config;
mod django_db;
mod errors;
mod fast_pg;
mod payload;
mod pool;
mod process;
mod python;
mod results;
mod schedule;
mod script;
mod session;

pub use collect::{
    collect_dynamic_modules, collect_session_modules, list_fixtures, parse_custom_options,
};
pub use config::{WorkerRuntimeConfig, build_worker_runtime_config};
pub use django_db::compute_django_schema_hash;
pub use errors::{WorkerFallbackRequired, WorkerInitError};
pub use fast_pg::{FastPgHandle, FastPgInfo, ensure_fast_pg_sidecar};
pub use pool::run_test_modules;
pub use python::{
    PythonSource, ResolvedPython, find_in_path, resolve_python, resolve_python_executable,
};
pub use results::{
    DynamicCollectionResult, FixtureListing, ParsedCustomOptions, RunOutcome,
    SessionCollectionResult,
};
pub use schedule::cap_auto_workers;
