//! The local collision half of Titanium's ordinary shoreline impulse.

use bevy::prelude::Vec3;
use eq_client_core::{
    MovementMode, axes,
    movement::{
        CollisionWorld, SHORELINE_COOLDOWN, SHORELINE_FRAME_MILLIS, SHORELINE_FRAMES,
        ShorelineFrame, ShorelineStroke, ShorelineTrace, ShorelineVelocity, SwimDepth,
    },
};
use std::{
    collections::VecDeque,
    time::{Duration, Instant},
};

#[derive(Clone, Copy)]
struct Arc {
    started: Instant,
    velocity: ShorelineVelocity,
    dry: bool,
}

#[derive(Clone, Copy)]
struct ObservedFrame {
    millis: u8,
    stroke: ShorelineStroke,
    forward_up: bool,
}

#[derive(Default)]
pub(super) struct Control {
    observed: Option<Instant>,
    sub_millis: Duration,
    frames: VecDeque<ObservedFrame>,
    previous_swim: bool,
    last_attempt: Option<Instant>,
    active: Option<Arc>,
    pending: Option<(MovementMode, Option<Arc>, Instant)>,
}

#[derive(Clone, Copy)]
pub(super) struct Body<'a> {
    pub world: &'a CollisionWorld,
    pub feet: Vec3,
    pub height: f32,
    pub feet_offset: f32,
    pub heading: f32,
    pub gravity: f32,
    pub grant: f32,
}

pub(super) struct Proposal {
    pub feet: Vec3,
    pub trace: ShorelineTrace,
    pub created: Instant,
    active: Option<Arc>,
}

impl Proposal {
    pub fn finish(&mut self) {
        self.trace.finish = true;
        self.active = None;
    }
}

enum End {
    Continue,
    Landed,
    Interrupted,
}

fn advance(
    body: Body<'_>,
    arc: &mut Arc,
    feet: &mut Vec3,
    observed: ObservedFrame,
) -> Option<(ShorelineFrame, End)> {
    let water = body.world.in_swimmable_water(*feet, body.height);
    if arc.dry && water {
        return None;
    }
    arc.dry |= !water;
    let frame = ShorelineFrame::new(observed.millis, water, false, observed.stroke)?;
    arc.velocity.advance(frame, body.grant, body.gravity);
    let ([x, y], vertical) = arc.velocity.travel(frame);
    let horizontal = axes::from_world(Vec3::new(x, y, 0.0));
    let step = body
        .world
        .shoreline_step(*feet, horizontal, vertical, body.height)?;
    *feet = step.feet;
    // A wall clips travel, but does not grant more momentum. Preserve the
    // decaying impulse while a separately clear rise clears the lip.
    let frame = ShorelineFrame::new(observed.millis, water, step.stop_vertical, observed.stroke)?;
    frame.stop(&mut arc.velocity);
    let end = if step.supported {
        End::Landed
    } else if arc.dry && body.world.in_swimmable_water(*feet, body.height)
        || step.stop_vertical && vertical > 0.0
    {
        End::Interrupted
    } else {
        End::Continue
    };
    Some((frame, end))
}

/// Require a swept landing at the most recently observed cadence before
/// starting. Only actual frame durations are used for submitted positions.
fn has_landing(body: Body<'_>, mut arc: Arc, observed: ObservedFrame) -> bool {
    let mut feet = body.feet;
    // Bound even a trace from a very fast renderer. A shorter preview
    // can conservatively leave the ordinary swim in place.
    let frames = (SHORELINE_COOLDOWN.as_millis() / u128::from(observed.millis)).min(256);
    for _ in 0..frames {
        match advance(body, &mut arc, &mut feet, observed) {
            Some((_, End::Continue)) => (),
            Some((_, End::Landed)) => return true,
            _ => return false,
        }
    }
    false
}

impl Control {
    pub fn active(&self) -> bool {
        self.active.is_some()
    }

    pub fn reset(&mut self) {
        self.observed = None;
        self.sub_millis = Duration::ZERO;
        self.frames.clear();
        self.active = None;
        self.previous_swim = false;
        self.pending = None;
    }

    pub fn observe(&mut self, now: Instant, direction: Vec3, forward_up: bool) {
        let Some(previous) = self.observed.replace(now) else {
            return;
        };
        let elapsed = now.saturating_duration_since(previous) + self.sub_millis;
        let millis = elapsed.as_millis();
        self.sub_millis = Duration::from_nanos(u64::from(elapsed.subsec_nanos() % 1_000_000));
        if self.frames.len() == SHORELINE_FRAMES {
            if self.active.is_some()
                || self
                    .pending
                    .as_ref()
                    .is_some_and(|(mode, _, _)| matches!(mode, MovementMode::Shoreline(_)))
            {
                // This arc cannot skip an unaccounted frame, even during an
                // in-flight result. A late result must not restore it.
                self.reset();
                self.observed = Some(now);
                return;
            }
            self.frames.pop_front();
        }
        self.frames.push_back(ObservedFrame {
            // A longer frame counts as the bound: the per-frame damping would
            // otherwise lift a slow frame's arc higher (inferred, 6.407).
            millis: u8::try_from(millis.min(u128::from(SHORELINE_FRAME_MILLIS)))
                .unwrap_or(SHORELINE_FRAME_MILLIS),
            stroke: ShorelineStroke::new(axes::to_world(direction).to_array()),
            forward_up,
        });
    }

    pub fn plan(&mut self, body: Body<'_>, sampled: Instant, limit: Duration) -> Option<Proposal> {
        // Use the same whole-millisecond grid as observe(). Quantizing
        // absolute frame times preserves fractional time across samples.
        let now = self.observed?.checked_sub(self.sub_millis)?;
        let available = now
            .saturating_duration_since(sampled)
            .min(limit)
            .as_millis();
        let mut feet = body.feet;
        let start = self.active.is_none();
        let launch = if start {
            // An ordinary Swim stamp may be later than its observed frame.
            // A fresh impulse only spends the current frame's overlap with
            // the accepted sample window. No carried physics predates it.
            let mut frame = *self.frames.back()?;
            frame.millis = u8::try_from(u128::from(frame.millis).min(available)).ok()?;
            Some(frame)
        } else {
            None
        };
        let mut arc = if let Some(active) = self.active {
            if now.saturating_duration_since(active.started) >= SHORELINE_COOLDOWN {
                self.reset();
                return None;
            }
            active
        } else {
            let heading = axes::from_world(axes::heading_direction(body.heading));
            if !self.previous_swim
                || self
                    .last_attempt
                    .is_some_and(|last| now.saturating_duration_since(last) < SHORELINE_COOLDOWN)
                || body.world.swim_depth(feet, body.height) != Some(SwimDepth::Surface)
            {
                return None;
            }
            let observed = launch?;
            if observed.millis == 0 || !observed.forward_up || !observed.stroke.upward() {
                return None;
            }
            self.last_attempt = Some(now);
            if !body.world.shoreline_ahead(feet, heading, body.feet_offset) {
                return None;
            }
            let arc = Arc {
                started: now,
                velocity: ShorelineVelocity::start(body.heading),
                dry: false,
            };
            if !has_landing(body, arc, observed) {
                return None;
            }
            arc
        };
        // Only a fresh launch can be shortened. Continuations consume whole
        // frames within this sample, including the per-frame damping.
        let frames =
            launch.iter().chain(
                self.frames
                    .iter()
                    .take(if start { 0 } else { self.frames.len() }),
            );
        let millis: u128 = frames.clone().map(|frame| u128::from(frame.millis)).sum();
        if millis > available {
            self.reset();
            return None;
        }
        if millis == 0 {
            return None;
        }
        let mut trace = ShorelineTrace {
            start,
            finish: false,
            frames: [ShorelineFrame::EMPTY; SHORELINE_FRAMES],
        };
        for (slot, &observed) in trace.frames.iter_mut().zip(frames) {
            let Some((frame, end)) = advance(body, &mut arc, &mut feet, observed) else {
                self.reset();
                return None;
            };
            *slot = frame;
            trace.finish = !matches!(end, End::Continue);
            if trace.finish {
                break;
            }
        }
        Some(Proposal {
            feet,
            trace,
            created: now,
            active: (!trace.finish).then_some(arc),
        })
    }

    pub fn sent(&mut self, mode: MovementMode, plan: Option<Proposal>, stamp: Instant) {
        self.frames.clear();
        self.observed.get_or_insert(stamp);
        self.pending = Some((mode, plan.and_then(|plan| plan.active), stamp));
    }

    pub fn resolved(&mut self, refused: bool) {
        if let Some((mode, active, stamp)) = self.pending.take() {
            if refused {
                // The worker never spent the rejected trace. Its consumed
                // observations cannot be skipped by resuming the old arc.
                self.reset();
                return;
            }
            self.previous_swim = mode == MovementMode::Swim;
            self.active = active;
            if matches!(mode, MovementMode::Shoreline(trace) if trace.start) {
                self.last_attempt = Some(stamp);
                if let Some(active) = self.active.as_mut() {
                    active.started = stamp;
                }
            }
        }
    }
}

#[cfg(test)]
mod tests;
