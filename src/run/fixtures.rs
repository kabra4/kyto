//! `--fixtures`: list the fixtures available to the collected test modules.

use anyhow::Result;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};

use crate::cache::CacheStore;
use crate::cli::{Cli, DoctestReport, XdistPlan};
use crate::config::KytoConfig;
use crate::fallback::{FallbackReason, delegate_to_pytest};
use crate::protocol::DjangoOptions;
use crate::reporter::{ReportFlags, TerminalReporter};
use crate::worker::{
    ResolvedPython, WorkerFallbackRequired, WorkerInitError, build_worker_runtime_config,
    list_fixtures,
};
use crate::{discover, exit_code, worker};

#[allow(clippy::too_many_arguments)]
pub(super) fn run_show_fixtures(
    cli: &Cli,
    config: &KytoConfig,
    resolved_py: Option<&ResolvedPython>,
    pytest_detected: bool,
    fallback_auto: bool,
    suppressed_plugins: &[String],
    anyio_active_in_suite: bool,
    asyncio_disabled: bool,
    anyio_disabled: bool,
    asyncio_explicitly_enabled: bool,
    anyio_explicitly_enabled: bool,
    xdist_plan: XdistPlan,
    xdist_disabled: bool,
    doctest_report: DoctestReport,
    doctest_disabled: bool,
    django: &DjangoOptions,
    discovery: &discover::DiscoverySummary,
    cache: &CacheStore,
    interrupted: &Arc<AtomicBool>,
    in_pdb: &Arc<AtomicBool>,
) -> Result<i32> {
    let mut errors: Vec<(String, String)> = Vec::new();
    let mut modules = Vec::new();
    for m in &discovery.modules {
        match &m.parse_error {
            Some(err) => errors.push((m.rel_path.clone(), err.clone())),
            None => modules.push(m.clone()),
        }
    }

    let python_exe = match resolved_py {
        Some(r) => r.path.clone(),
        None => worker::resolve_python_executable(cli.python.as_deref(), &config.rootdir)?,
    };
    let runtime_cfg = build_worker_runtime_config(
        cli,
        config,
        python_exe,
        discovery.all_conftests.clone(),
        None,
        None,
        None,
        Vec::new(),
        None,
        true,
        fallback_auto,
        suppressed_plugins.to_vec(),
        anyio_active_in_suite,
        asyncio_disabled,
        anyio_disabled,
        asyncio_explicitly_enabled,
        anyio_explicitly_enabled,
        xdist_plan,
        xdist_disabled,
        doctest_report,
        doctest_disabled,
        django.clone(),
    )?;
    let listing = match list_fixtures(&runtime_cfg, &modules, cache, interrupted) {
        Ok(l) => l,
        Err(err) => {
            if let Some(fb) = err.downcast_ref::<WorkerFallbackRequired>() {
                return delegate_to_pytest(
                    cli,
                    resolved_py,
                    pytest_detected,
                    &FallbackReason::new(fb.reason.clone()),
                    in_pdb,
                );
            }
            if let Some(init_err) = err.downcast_ref::<WorkerInitError>() {
                eprintln!("kyto: error: {}", init_err.message);
                return Ok(if init_err.usage_error {
                    exit_code::USAGE_ERROR
                } else {
                    exit_code::INTERRUPTED_OR_ERROR
                });
            }
            return Err(err);
        }
    };
    if interrupted.load(Ordering::SeqCst) {
        return Ok(exit_code::INTERRUPTED_OR_ERROR);
    }
    errors.extend(listing.errors);

    let reporter = TerminalReporter::new(
        cli.color,
        cli.verbose,
        cli.quiet,
        false,
        cli.effective_show_capture(),
        ReportFlags::from_chars(None, true),
    );
    reporter.print_fixtures(&listing.fixtures);
    for (file, err) in &errors {
        eprintln!("ERROR collecting {file}:\n{err}");
    }
    Ok(if errors.is_empty() {
        exit_code::OK
    } else {
        exit_code::INTERRUPTED_OR_ERROR
    })
}
