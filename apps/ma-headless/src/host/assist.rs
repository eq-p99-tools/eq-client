//! An assist answer names a target but carries no request identity. Keep
//! one outstanding request and drain a late answer before allowing another.
use super::{Host, Outcome, Stamp};
use eq_client_core::{ClientCommand, WorldEvent, WorldUpdate, targeting, targets::TargetCommand};
use eq_client_script::control::{
    play,
    social::{Observed, Social},
};
use std::time::{Duration, Instant};

pub(super) struct Pending {
    source: Social,
    seen: Observed,
    connection: u64,
    until: Instant,
    withdrawn: bool,
}

impl Host {
    /// Called after the request has passed the host's published-revision guard.
    pub(super) fn start_assist(&mut self, action: &Social, stamp: Stamp) -> Outcome {
        if self.assist.is_some() {
            return Err("assist_pending");
        }
        if !matches!(action, Social::Assist { .. }) || self.pending.is_some() {
            return Err("command_unavailable");
        }
        self.enqueue(action.command(&self.world, stamp)?)?;
        self.assist = Some(Pending {
            source: action.clone(),
            seen: Observed::capture(&self.world),
            connection: self.connection,
            until: stamp.created + Duration::from_secs(7),
            withdrawn: false,
        });
        Ok(())
    }

    pub(super) fn expire_assist(&mut self, now: Instant) {
        let Some(request) = &self.assist else { return };
        if !request.withdrawn
            && (now >= request.until
                || now >= self.until
                || self.connection != request.connection
                || self.pending.is_some()
                || self.camping.is_some()
                || self.moving()
                || request.source.check(&self.world, &request.seen).is_err())
            && let Some(request) = &mut self.assist
        {
            request.withdrawn = true;
        }
    }

    /// Consume the admitted answer once, even if no longer safe to act on it.
    pub(super) fn assist_update(&mut self, update: &WorldUpdate, now: Instant) {
        if matches!(update, WorldUpdate::Game(WorldEvent::Entered { .. })) {
            self.assist = None;
            return;
        }
        if !matches!(update, WorldUpdate::Game(WorldEvent::Assisted(_))) {
            return;
        }
        self.expire_assist(now);
        let answer = self.world.take_assisted();
        let Some(request) = self.assist.take() else {
            return;
        };
        let Some(id) = answer else { return };
        let Some(scope) = self.scope() else { return };
        if request.withdrawn
            || id == 0
            || self.world.target().selected == Some(id)
            || targeting::unavailable(&self.world, true, id).is_some()
            || self.world.spawn(id).is_some_and(|actor| {
                actor.state.invisible || self.world.hides_by_body(&actor.state)
            })
            || play::empty_cursor(&self.world).is_err()
        {
            return;
        }
        let stamp = Stamp {
            session_id: scope.admission_id,
            created: now,
        };
        let select = TargetCommand::Select {
            request_id: self.world.next_target_request(),
            spawn_id: Some(id),
            expected_pet: None,
        };
        if self
            .enqueue(ClientCommand::Target(stamp.on(select)))
            .is_ok()
        {
            self.world.select_target(Some(id));
        }
    }
}
