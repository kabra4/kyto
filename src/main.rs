use std::process::ExitCode;

use kyto::cli::Cli;

/// Clap's derived parser for kyto's large `Cli` needs more than the 1 MB main-thread stack
/// Windows gives unoptimized builds (`kyto --version` overflowed), so all work runs on a
/// thread with room to spare.
const MAIN_STACK_SIZE: usize = 16 * 1024 * 1024;

/// Rust's exit code for a panic on the main thread.
const PANIC_EXIT_CODE: u8 = 101;

fn main() -> ExitCode {
    std::thread::Builder::new()
        .name("kyto-main".into())
        .stack_size(MAIN_STACK_SIZE)
        .spawn(run_main)
        .expect("failed to start the kyto main thread")
        .join()
        .unwrap_or(ExitCode::from(PANIC_EXIT_CODE))
}

fn run_main() -> ExitCode {
    let cli = match Cli::parse_with_extra_args() {
        Ok(c) => c,
        Err(err) => {
            let _ = err.print();
            let code = match err.kind() {
                clap::error::ErrorKind::DisplayHelp | clap::error::ErrorKind::DisplayVersion => {
                    kyto::exit_code::OK
                }
                _ => kyto::exit_code::USAGE_ERROR,
            };
            return ExitCode::from(code as u8);
        }
    };
    match kyto::run(cli) {
        Ok(code) => ExitCode::from(code as u8),
        Err(err) => {
            eprintln!("kyto: error: {err:#}");
            ExitCode::from(kyto::exit_code::INTERRUPTED_OR_ERROR as u8)
        }
    }
}
