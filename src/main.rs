use clap::Parser;
use std::process::ExitCode;

use amerim::cli::Cli;

fn main() -> ExitCode {
    let cli = Cli::parse();
    match amerim::run(cli) {
        Ok(code) => ExitCode::from(code as u8),
        Err(err) => {
            eprintln!("amerim: error: {err:#}");
            ExitCode::from(amerim::exit_code::INTERRUPTED_OR_ERROR as u8)
        }
    }
}
