//! Process-wide `Ctrl+C` handler and the interrupt / in-debugger flags it drives.

use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, OnceLock};

static INTERRUPT_FLAG: OnceLock<Arc<AtomicBool>> = OnceLock::new();
static IN_PDB_FLAG: OnceLock<Arc<AtomicBool>> = OnceLock::new();

/// Install a process-wide `Ctrl+C` (`SIGINT`) handler once.
/// First interrupt requests graceful worker shutdown + partial summary (exit code 2);
/// second interrupt terminates immediately with code 130.
/// While inside an interactive debugger (`--pdb` / `breakpoint()`), SIGINT is passed
/// through to the Python debugger instead of aborting the test runner.
pub fn install_interrupt_handler() -> (Arc<AtomicBool>, Arc<AtomicBool>) {
    let in_pdb = IN_PDB_FLAG
        .get_or_init(|| Arc::new(AtomicBool::new(false)))
        .clone();
    in_pdb.store(false, Ordering::SeqCst);

    let in_pdb_for_handler = Arc::clone(&in_pdb);
    let flag = INTERRUPT_FLAG
        .get_or_init(|| {
            let f = Arc::new(AtomicBool::new(false));
            let handler_flag = Arc::clone(&f);
            let _ = ctrlc::set_handler(move || {
                if in_pdb_for_handler.load(Ordering::SeqCst) {
                    return;
                }
                let already = handler_flag.swap(true, Ordering::SeqCst);
                if already {
                    std::process::exit(130);
                }
            });
            f
        })
        .clone();
    flag.store(false, Ordering::SeqCst);
    (flag, in_pdb)
}
