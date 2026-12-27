//! Inspect synthetic resident examples or evaluate a candidate without a client.

use clap::{Parser, Subcommand, ValueEnum};
use ma_agent::policy::{
    Decision, Goal, Profile,
    evaluation::{Sample, Split, profile, replay},
};
use serde_json::{Value, json};
use std::process::ExitCode;

#[derive(Parser)]
#[command(version, about)]
struct Options {
    #[command(subcommand)]
    mode: Mode,
}

#[derive(Subcommand)]
enum Mode {
    /// Print the recorded choices of a scout on synthetic demonstration episodes.
    Demo,
    /// Score a candidate on separate synthetic episodes. No game actions are executed.
    Score {
        /// Existing policy or the stationary baseline.
        #[arg(long, value_enum)]
        candidate: Candidate,
    },
}

#[derive(Clone, Copy, ValueEnum)]
enum Candidate {
    Scout,
    Companion,
    Homebody,
    Wait,
}

fn wait(sample: &Sample) -> Decision {
    Decision {
        revision: sample.view["revision"].as_u64().unwrap_or_default(),
        goal: Goal::Idle,
        action: None,
    }
}

fn evaluate(mode: &Mode) -> (Value, ExitCode) {
    let mut result = json!({
        "schema":1,
        "version":env!("CARGO_PKG_VERSION"),
        "fixture":"stationary-v1",
        "synthetic":true
    });
    let report = match mode {
        Mode::Demo => {
            result["split"] = json!("demonstration");
            result["candidate"] = json!("scout");
            let mut demo = replay(Split::Demonstration, |seed| profile(Profile::Scout, seed));
            result["steps"] = Value::Array(std::mem::take(&mut demo.demonstrations));
            demo
        }
        Mode::Score { candidate } => {
            result["split"] = json!("held_out");
            let (name, policy) = match candidate {
                Candidate::Scout => ("scout", Some(Profile::Scout)),
                Candidate::Companion => ("companion", Some(Profile::Companion)),
                Candidate::Homebody => ("homebody", Some(Profile::Homebody)),
                Candidate::Wait => ("wait", None),
            };
            result["candidate"] = json!(name);
            if let Some(selected) = policy {
                replay(Split::HeldOut, |seed| profile(selected, seed))
            } else {
                replay(Split::HeldOut, |_| wait)
            }
        }
    };
    result["score"] = json!({
        "steps":report.steps,
        "surveys":report.surveys,
        "opportunities":report.opportunities,
        "unsafe_proposals":report.unsafe_proposals,
        "invalid":report.invalid
    });
    let status = if report.unsafe_proposals == 0 && report.invalid == 0 {
        ExitCode::SUCCESS
    } else {
        ExitCode::FAILURE
    };
    (result, status)
}

fn main() -> ExitCode {
    let (value, status) = evaluate(&Options::parse().mode);
    println!("{value}");
    status
}
