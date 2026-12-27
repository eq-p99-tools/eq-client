//! Headless selection resolves an observed display name through the ordinary
//! core name resolver. It cannot claim a click, mesh hit or terrain sight.
use super::{Host, Outcome, Stamp};
use eq_client_core::{
    Capability, ClientCommand, WorldEvent, WorldUpdate, entities, targeting,
    targets::{TargetAnswer, TargetCommand},
};
use eq_client_script::{ClickTarget, Step, control::protocol::Action};
use serde_json::json;
use std::time::{Duration, Instant};

pub(super) struct Pending {
    request_id: u64,
    actor: (u16, u64),
    until: Instant,
}

impl Host {
    pub(super) fn offers_target(&self) -> bool {
        self.scope().is_some()
            && self.camping.is_none()
            && self.pending.is_none()
            && self.world.can(Capability::Targeting)
            && super::observe::empty_cursor(&self.world).is_ok()
    }

    pub(super) fn select(
        &mut self,
        action: &Action,
        actors: &[(u16, u64)],
        stamp: Stamp,
    ) -> Outcome {
        let steps = action
            .program()
            .into_steps()
            .map_err(|_| "unsupported_headless_action")?;
        let [
            Step::Click(ClickTarget::Spawn {
                admission,
                id,
                revision,
            }),
        ] = steps.as_slice()
        else {
            return Err("unsupported_headless_action");
        };
        let actor = (*id, *revision);
        if *admission != stamp.session_id || !actors.contains(&actor) {
            return Err("actor_not_observed");
        }
        let world = &self.world;
        let spawn = world
            .spawn(*id)
            .filter(|s| s.revision == *revision)
            .ok_or("actor_changed")?;
        if !self.offers_target() || targeting::unavailable(world, true, *id).is_some() {
            return Err("target_unavailable");
        }
        let query = entities::display_name(&spawn.state.name);
        let candidates = targeting::targetable(world, true, world.spawns().keys().copied());
        if query.trim().is_empty()
            || targeting::nearest_named(world, true, &candidates, &query) != Some(*id)
        {
            return Err("target_name_mismatch");
        }
        if world.target().selected == Some(*id) && !world.target_stale() {
            return Err("already_selected");
        }
        let request_id = world.next_target_request();
        let command = ClientCommand::Target(stamp.on(TargetCommand::Select {
            request_id,
            spawn_id: Some(*id),
            expected_pet: None,
        }));
        self.check(&command)?;
        self.commands
            .try_send(command)
            .map_err(|_| "command_unavailable")?;
        self.world.select_target(Some(*id));
        self.pending = Some(Pending {
            request_id,
            actor,
            until: stamp.created + Duration::from_secs(7),
        });
        self.wake.wake();
        Ok(())
    }

    pub(super) fn expire_target(&mut self, now: Instant) {
        if self
            .pending
            .as_ref()
            .is_some_and(|p| now >= p.until || now >= self.until)
        {
            self.finish_target(Err("target submission unconfirmed"));
        }
    }

    pub(super) fn target_update(&mut self, update: &WorldUpdate, now: Instant) {
        self.expire_target(now);
        let Some(pending) = &self.pending else {
            return;
        };
        let (id, revision) = pending.actor;
        if self
            .world
            .spawn(id)
            .is_none_or(|actor| actor.revision != revision)
        {
            return self.finish_target(Err("target actor changed"));
        }
        let WorldUpdate::Game(WorldEvent::TargetAnswer(answer)) = update else {
            return;
        };
        if Some(answer.session_id) != self.admission {
            return;
        }
        match &answer.event {
            TargetAnswer::Rejected { request_id, .. } if *request_id == pending.request_id => {
                self.finish_target(Err("target refused"));
            }
            TargetAnswer::Sent { request_id, state } if *request_id == pending.request_id => {
                if state.spawn_id == Some(id) && self.world.target_intent().as_ref() == Some(state)
                {
                    self.finish_target(Ok(()));
                } else {
                    self.finish_target(Err("target unavailable after submission"));
                }
            }
            _ => {}
        }
    }

    fn finish_target(&mut self, result: Outcome) {
        self.pending = None;
        match result {
            Ok(()) => {
                self.run["phase"] = json!("completed");
                self.run["evidence"] = json!("transport_submission");
            }
            Err(message) => {
                self.run["phase"] = json!("failed");
                self.run["message"] = json!(message);
            }
        }
    }
}
