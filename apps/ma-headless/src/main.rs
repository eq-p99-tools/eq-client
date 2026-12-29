//! Private windowless `EQEmu` sessions with one shared inference scheduler.
mod config;
mod group;
mod host;
mod observe;
mod run;
mod session;

use clap::Parser;
use std::{env, process::ExitCode};

type Outcome = Result<(), &'static str>;

fn main() -> ExitCode {
    let args = config::Args::parse();
    let result = args
        .clients(|key| env::var(key).ok())
        .map_err(str::to_owned)
        .and_then(|clients| run::run(&args, clients));
    match result {
        Ok(()) => ExitCode::SUCCESS,
        Err(why) => {
            eprintln!("{why}");
            ExitCode::FAILURE
        }
    }
}
