//! A bounded approach to a selected actor. Feed ordinary guidance to the
//! shared movement engine, then let go and drain any outstanding steps.
use super::{Host, Input, Outcome, Permit, Progress, Run};
use eq_client_core::{render_position, world::ClientWorld, world_heading};
use eq_client_script::control::play;
use std::time::{Duration, Instant};

#[derive(Clone, Copy)]
pub(super) struct Approach {
    actor: (u16, u64),
    selection: u64,
    range: f32,
    phase: Phase,
}

#[derive(Clone, Copy)]
enum Phase {
    Guiding(f32),
    Arrived,
    Failed(&'static str),
}

// Like the graphical script's guide_toward, use the actor origin and
// horizontal distance. Being in that range says nothing about a clear hit.
fn bearing(world: &ClientWorld, actor: (u16, u64)) -> Option<(f32, f32)> {
    if play::target(world) != Some(actor) || world.is_player(actor.0) {
        return None;
    }
    let [x, _, z] = render_position(world.player()?.position);
    let [tx, _, tz] = render_position(world.spawn(actor.0)?.state.position);
    let (dx, dz) = (tx - x, tz - z);
    let distance = dx.hypot(dz);
    distance
        .is_finite()
        .then(|| (distance, world_heading(dx.atan2(dz))))
}

impl Host {
    pub(in crate::host) fn can_approach(&self) -> bool {
        play::target(&self.world)
            .and_then(|actor| bearing(&self.world, actor))
            .is_some()
    }

    pub(in crate::host) fn start_approach(
        &mut self,
        permit: Permit,
        observed: Option<(u16, u64)>,
        requested: Option<(u16, u64)>,
        range: f32,
        duration: Duration,
        now: Instant,
    ) -> Outcome {
        let actor = requested
            .filter(|actor| Some(*actor) == observed)
            .ok_or("target_changed")?;
        let selection = permit.selection.ok_or("target_changed")?;
        if self.world.target_intent().map(|state| state.revision) != Some(selection) {
            return Err("target_changed");
        }
        let (distance, heading) = bearing(&self.world, actor).ok_or("target_changed")?;
        let phase = if distance <= range {
            Phase::Arrived
        } else {
            Phase::Guiding(heading)
        };
        let goal = Approach {
            actor,
            selection,
            range,
            phase,
        };
        self.start_input(permit, Input::Approach(goal), duration, now)
    }
}

impl Approach {
    pub(super) fn heading(self) -> Option<f32> {
        match self.phase {
            Phase::Guiding(heading) => Some(heading),
            _ => None,
        }
    }

    pub(super) fn result(self) -> Progress {
        match self.phase {
            Phase::Arrived => Progress::InRange,
            Phase::Failed(reason) => Progress::Missed(reason),
            Phase::Guiding(_) => Progress::Missed("approach timed out"),
        }
    }
}

impl Run {
    // Check individual updates as well as frames. A quick clear and reselect
    // between two input frames must not resume the old run.
    pub(super) fn refresh_approach(&mut self, world: &ClientWorld, now: Instant) {
        let Input::Approach(goal) = &mut self.input else {
            return;
        };
        if self.stopping || matches!(goal.phase, Phase::Failed(_)) {
            return;
        }
        let current = world
            .target_intent()
            .filter(|state| state.revision == goal.selection)
            .and_then(|_| bearing(world, goal.actor));
        goal.phase = match current {
            None => Phase::Failed("target_changed"),
            Some((distance, _)) if matches!(goal.phase, Phase::Arrived) => {
                if distance <= goal.range {
                    Phase::Arrived
                } else {
                    Phase::Failed("target left range")
                }
            }
            Some(_) if now > self.release => Phase::Failed("approach timed out"),
            Some((distance, _)) if distance <= goal.range => Phase::Arrived,
            Some(_) if now == self.release => Phase::Failed("approach timed out"),
            Some((_, heading)) => Phase::Guiding(heading),
        };
        if !matches!(goal.phase, Phase::Guiding(_)) {
            self.release = self.release.min(now);
        }
    }
}
