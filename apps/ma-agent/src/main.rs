//! Serve bounded actions to a local MCP host over standard input and output.

mod control;
mod exchange;
mod mcp;
mod observation;
mod play;

use clap::Parser;
use std::{io, path::PathBuf, process::ExitCode, time::Instant};

#[derive(Parser)]
#[command(version, about)]
struct Options {
    /// Existing private directory created by MA Client with --script-control.
    #[arg(long)]
    control: PathBuf,
    /// Watch a local test character instead of serving MCP: scout, companion or homebody.
    #[arg(long)]
    personality: Option<ma_agent::policy::Profile>,
    /// Reproduce the same choices given the same observations and timing.
    #[arg(long, requires = "personality")]
    seed: Option<u64>,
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
    if let Some(profile) = options.personality {
        eprintln!("Watching {profile:?}. A key, click or scroll in MA takes control back.");
        return match play::run(&mut control, profile, options.seed.unwrap_or(1), &mut tick) {
            Ok(()) => ExitCode::SUCCESS,
            Err(reason) if reason == "player_takeover" || reason == "stopped" => {
                eprintln!("Control returned. Start the watcher again to hand it back.");
                ExitCode::SUCCESS
            }
            Err(reason) => {
                eprintln!("Watcher stopped ({reason}). Inspect the client before restarting.");
                ExitCode::FAILURE
            }
        };
    }
    let serve = mcp::serve(io::stdin().lock(), io::stdout().lock(), |name, args| {
        control.call(name, args, &mut tick)
    });
    if serve.is_ok() {
        ExitCode::SUCCESS
    } else {
        ExitCode::FAILURE
    }
}
