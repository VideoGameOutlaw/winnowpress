//! Command-line front end.
#![forbid(unsafe_code)]

mod args;
mod bench;
mod commands;

use std::process::ExitCode;

fn main() -> ExitCode {
    let argv: Vec<String> = std::env::args().skip(1).collect();
    match commands::run(&argv) {
        Ok(()) => ExitCode::SUCCESS,
        Err(e) => {
            eprintln!("winnowpress: {e}");
            ExitCode::FAILURE
        }
    }
}
