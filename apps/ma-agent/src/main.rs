//! Serve bounded actions to a local MCP host over standard input and output.

mod control;
mod exchange;
mod mcp;
mod observation;

use clap::Parser;
use std::{io, path::PathBuf, process::ExitCode, time::Instant};

#[derive(Parser)]
#[command(version, about)]
struct Options {
    /// Existing private directory created by MA Client with --script-control.
    #[arg(long)]
    control: PathBuf,
}

fn main() -> ExitCode {
    let options = Options::parse();
    let Ok(mut control) = control::Control::attach(&options.control) else {
        eprintln!("Cannot attach. Check the private control directory and close other writers.");
        return ExitCode::FAILURE;
    };
    let start = Instant::now();
    let mut tick = control::Tick {
        now: &|| start.elapsed(),
        pause: &mut |delay| {
            std::thread::sleep(delay);
            true
        },
    };
    let serve = mcp::serve(io::stdin().lock(), io::stdout().lock(), |name, args| {
        control.call(name, args, &mut tick)
    });
    if serve.is_ok() {
        ExitCode::SUCCESS
    } else {
        ExitCode::FAILURE
    }
}
