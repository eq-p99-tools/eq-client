//! One watched character. A handback always starts with a fresh observation.
use crate::control::{Control, Tick};
use ma_agent::policy::{Goal, Outcome, Profile, Resident};
use serde_json::{Value, json};
use std::time::Duration;

/// Bound a watch to one admission. Never follow a relog into another character.
pub(super) struct Visit {
    connection: u64,
    world: Value,
    player_input: u64,
}

impl Visit {
    pub(super) fn read(view: &Value) -> Result<Self, &'static str> {
        let player_input = view["player_input_revision"]
            .as_u64()
            .ok_or("takeover_unavailable")?;
        if view["player_active"] != false {
            return Err("player_takeover");
        }
        Ok(Self {
            connection: view["connection_revision"]
                .as_u64()
                .ok_or("world_changed")?,
            world: view["world"].clone(),
            player_input,
        })
    }

    pub(super) fn check(&self, view: &Value) -> Result<(), &'static str> {
        let current = Visit::read(view)?;
        if current.world != self.world || current.connection != self.connection {
            return Err("world_changed");
        }
        if current.player_input != self.player_input {
            return Err("player_takeover");
        }
        Ok(())
    }
}

pub(super) fn run(
    control: &mut Control,
    profile: Profile,
    seed: u64,
    tick: &mut Tick<'_>,
) -> Result<(), String> {
    let mut resident = Resident::new(profile, seed);
    let first = Visit::read(&control.call("observe", &json!({}), tick)?)?;
    let mut previous = None;
    loop {
        let view = control.next_view(tick)?;
        first.check(&view)?;
        let now = (tick.now)();
        let choice = resident.decide(&view, now, now, true);
        if previous != Some(choice.goal) {
            eprintln!("{}", choice.goal.label());
            previous = Some(choice.goal);
        }
        if let Some(action) = choice.action {
            let (tool, arguments) = action.call();
            let receipt = control.call(tool, &arguments, tick)?;
            let result = finish(control, &receipt, tick)?;
            if !resident.settle(choice.revision, result, (tick.now)()) {
                return Err("decision_changed".into());
            }
            match result {
                Outcome::PlayerTakeover => return Err("player_takeover".into()),
                Outcome::Stopped => return Err("stopped".into()),
                Outcome::Refused => eprintln!("Action refused. Waiting before another decision."),
                Outcome::Completed => {}
                Outcome::Unconfirmed => return Err("unconfirmed".into()),
            }
        } else if choice.goal == Goal::Paused {
            return Err("player_takeover".into());
        }
        if !(tick.pause)(Duration::from_millis(150)) {
            return Ok(());
        }
    }
}

pub(super) fn finish(
    control: &mut Control,
    receipt: &Value,
    tick: &mut Tick<'_>,
) -> Result<Outcome, String> {
    let id = receipt["run_id"].as_u64().ok_or("invalid_receipt")?;
    let start = (tick.now)();
    loop {
        let op = control.call("operation", &json!({"wait_ms":250}), tick)?;
        if op["run_id"] != id {
            return Err("run_changed".into());
        }
        if op["terminal"] == true {
            return match op["phase"].as_str() {
                Some("failed") if op["player_takeover"] == true => Ok(Outcome::PlayerTakeover),
                Some("failed") => Ok(Outcome::Refused),
                Some("stopped") => Ok(Outcome::Stopped),
                Some("completed") => Ok(Outcome::Completed),
                _ => Err("invalid_phase".into()),
            };
        }
        if (tick.now)().saturating_sub(start) >= Duration::from_secs(8) {
            let _ = control.call("stop", &json!({"run_id":id}), tick);
            return Ok(Outcome::Unconfirmed);
        }
    }
}
