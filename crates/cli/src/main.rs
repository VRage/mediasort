//! `mediasort` command line – the composition root. It only parses arguments and calls use cases.

mod commands;
mod config_cmd;
mod history_cmd;
mod parse;
mod rename_cmd;
mod serve_cmd;
mod shell_cmd;
mod watch_cmd;

use std::process::ExitCode;

use clap::Parser;

fn main() -> ExitCode {
    let cli = commands::Cli::parse();
    let mut out = std::io::stdout().lock();
    match commands::run(cli, &mut out) {
        Ok(()) => ExitCode::SUCCESS,
        Err(e) => {
            eprintln!("error: {e:#}");
            ExitCode::FAILURE
        }
    }
}
