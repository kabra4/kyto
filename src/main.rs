use std::process::ExitCode;

use amerim::cli::Cli;

fn main() -> ExitCode {
    let cli = match Cli::parse_with_extra_args() {
        Ok(c) => c,
        Err(err) => {
            let _ = err.print();
            let code = match err.kind() {
                clap::error::ErrorKind::DisplayHelp | clap::error::ErrorKind::DisplayVersion => {
                    amerim::exit_code::OK
                }
                _ => amerim::exit_code::USAGE_ERROR,
            };
            return ExitCode::from(code as u8);
        }
    };
    match amerim::run(cli) {
        Ok(code) => ExitCode::from(code as u8),
        Err(err) => {
            eprintln!("amerim: error: {err:#}");
            ExitCode::from(amerim::exit_code::INTERRUPTED_OR_ERROR as u8)
        }
    }
}
