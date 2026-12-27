//! One explicitly requested dry, static movement action at a time.
mod approach;
mod frame;
use super::{
    Host, Outcome,
    zone::{Ground, Zone},
};
use approach::Approach;
use eq_client_core::{
    Capability, ClientCommand, PostureState, SpeedInputState, SpeedInputs, WorldPosition,
    movement::{MotionCommand, keys::Act},
    qol::Settings,
    stamp::Stamp,
    world::{Changes, ClientWorld, Reply},
};
use eq_client_movement::{Controls, Placements, melee::InputTrace, speed};
use eq_client_script::parse::MoveCommand;
use frame::Queue;
use serde_json::{Value, json};
use std::{
    collections::BTreeSet,
    time::{Duration, Instant},
};

#[derive(Default)]
pub(super) struct Motion {
    placements: Placements,
    controls: Controls,
    settings: Settings,
    told_wait: Option<u64>,
    trace: InputTrace,
    next: u64,
    posted: Option<(u64, SpeedInputs)>,
    run: Option<Run>,
    stopped: bool,
}

/// Revalidate the actual basis that the controller saw, including a later
/// replacement report with numerically identical speed inputs.
#[derive(Clone, Copy)]
pub(super) struct Permit {
    basis: Basis,
    selection: Option<u64>,
}

#[derive(Clone, Copy, PartialEq)]
struct Basis {
    report_id: u64,
    placement: u64,
    position: WorldPosition,
}

enum Progress {
    Aligned,
    InRange,
    Missed(&'static str),
    Pending,
    Completed,
    Stopped,
    Blocked,
}

#[derive(Clone, Copy)]
enum Input {
    Key(Act),
    Face(f32),
    Approach(Approach),
}

// Match the graphical FaceHeading step's deadline and half-unit tolerance.
const FACE_LIMIT: Duration = Duration::from_secs(5);

fn aligned(at: f32, goal: f32) -> bool {
    eq_client_core::movement::frame::arc(at, goal).abs() <= 0.5
}

struct Run {
    // The shared turn controller identifies a guidance source by pointer.
    owner: std::sync::Arc<()>,
    input: Input,
    start: WorldPosition,
    release: Instant,
    previous: Instant,
    pending: BTreeSet<Instant>,
    progressed: bool,
    stopping: bool,
    failed: Option<&'static str>,
}

impl Run {
    fn reply(&mut self, created: Instant, accepted: Option<WorldPosition>, now: Instant) {
        if !self.pending.remove(&created) {
            return;
        }
        let Some(position) = accepted else {
            self.failed = Some("worker refused movement");
            return;
        };
        match self.input {
            // Check range from the reconciled player and current actor, never
            // from a turn or an intermediate movement receipt alone.
            Input::Approach(_) => {}
            Input::Face(goal) => {
                // An intermediate turn is not arrival. Check the last reply
                // as well as the current player heading before completion.
                self.progressed =
                    (self.progressed || now < self.release) && aligned(position.heading, goal);
                if self.progressed {
                    self.release = self.release.min(now);
                }
            }
            Input::Key(Act::TurnLeft | Act::TurnRight) => {
                self.progressed |= position.heading.to_bits() != self.start.heading.to_bits();
            }
            Input::Key(_) => {
                self.progressed |=
                    (position.x - self.start.x).hypot(position.y - self.start.y) > 0.;
            }
        }
    }
}

fn exact(world: &ClientWorld) -> Option<(u64, SpeedInputs)> {
    if !world.in_world()
        || !world.can(Capability::Moving)
        || world.is_dead()
        || world.is_unconscious()
        || world.is_stunned()
        || world.casting().holds_actions()
        || world.posture(world.player()?.spawn_id) != Some(PostureState::Standing)
        || world.buffs().spells().next().is_some()
        || super::observe::empty_cursor(world).is_err()
    {
        return None;
    }
    let terms = speed::calculate(world, |_| None).ok()?;
    terms
        .exact
        .then_some((world.speed_input_revision()?, terms.inputs))
}

impl Motion {
    pub(super) fn receive(&mut self, world: &ClientWorld, changes: &Changes, now: Instant) {
        self.placements.observe(world, changes);
        if changes.motion
            && let Some(grant) = world.motion()
        {
            self.controls.grant(grant, world.generation().root());
        }
        let Some(run) = self.run.as_mut() else { return };
        run.refresh_approach(world, now);
        if let Some(moved) = changes.moved.as_ref() {
            self.controls
                .answered(world.session_id(), moved, None, world.carriers());
            run.reply(
                moved.created,
                moved.refused.is_none().then_some(moved.position),
                now,
            );
        }
        for reply in &changes.replies {
            if let Reply::MotionRefused { created, reason } = reply {
                self.controls.refuse_move(world, *created, reason);
                run.reply(*created, None, now);
            }
        }
        if changes.placed.is_some()
            || changes.same_zone_relocation
            || changes.underworld_return.is_some()
        {
            run.failed = Some("placement changed");
        }
    }

    fn authorized<'a>(&self, world: &ClientWorld, zone: &'a Zone) -> Option<Ground<'a>> {
        let (revision, inputs) = self.posted?;
        let accepted = world.accepted_speed_inputs()?;
        if self.stopped
            || !accepted.granted
            || Some(accepted.session_id) != world.session_id()
            || (accepted.revision, accepted.report_id, accepted.inputs)
                != (revision, self.next, inputs)
            || self.posted != exact(world)
            || !world
                .motion()?
                .units_per_second
                .is_some_and(|v| v.is_finite() && v > 0.)
        {
            return None;
        }
        zone.ground(world)
    }

    fn prepare(&mut self, world: &ClientWorld, zone: &Zone, queue: Queue<'_>, now: Instant) {
        let Some((revision, inputs)) = exact(world).filter(|_| zone.ground(world).is_some()) else {
            self.posted = None;
            return;
        };
        if self.stopped || self.posted == Some((revision, inputs)) {
            return;
        }
        let Some(session_id) = world.session_id() else {
            return;
        };
        let report_id = self.next.wrapping_add(1);
        let command = ClientCommand::Motion(
            Stamp {
                session_id,
                created: now,
            }
            .on(MotionCommand::SpeedInputs {
                revision,
                report_id,
                state: SpeedInputState::Ready(inputs),
            }),
        );
        let ready = eq_client_core::outbox::Ready {
            spell_data: false,
            cursor_drop_pending: false,
        };
        if eq_client_core::outbox::check(world, &command, ready).is_ok()
            && queue.commands.try_send(command).is_ok()
        {
            self.next = report_id;
            self.posted = Some((revision, inputs));
            queue.wake.wake();
        }
    }

    fn tick(
        &mut self,
        world: &ClientWorld,
        zone: &Zone,
        queue: Queue<'_>,
        now: Instant,
    ) -> Result<Progress, &'static str> {
        let Some(mut run) = self.run.take() else {
            self.prepare(world, zone, queue, now);
            return Ok(Progress::Pending);
        };
        if let Some(reason) = run.failed {
            return Err(reason);
        }
        let floor = self
            .authorized(world, zone)
            .ok_or("movement prerequisites changed")?;
        if now >= run.release + Duration::from_secs(2) {
            return Err("movement unconfirmed");
        }
        if let Input::Face(goal) = run.input
            && !run.stopping
        {
            let at = world.player().ok_or("player unavailable")?.position.heading;
            if aligned(run.start.heading, goal) {
                return Ok(if aligned(at, goal) {
                    Progress::Aligned
                } else {
                    Progress::Blocked
                });
            }
            if now >= run.release && !(run.progressed && aligned(at, goal)) {
                return Err("heading not confirmed");
            }
        }
        run.refresh_approach(world, now);
        self.frame(world, &floor, queue, now, &mut run)?;
        if now >= run.release + Duration::from_millis(250)
            && run.pending.is_empty()
            && !self.controls.moving()
            && !self.controls.waiting()
        {
            return Ok(if run.stopping {
                Progress::Stopped
            } else if let Input::Approach(goal) = run.input {
                goal.result()
            } else if run.progressed {
                Progress::Completed
            } else {
                Progress::Blocked
            });
        }
        self.run = Some(run);
        Ok(Progress::Pending)
    }
}

impl Host {
    pub(crate) fn enable_movement(&mut self) {
        self.motion = Some(Box::new(Motion {
            settings: Settings::default().without_dangerous(),
            ..Motion::default()
        }));
    }

    pub(super) fn moving(&self) -> bool {
        self.motion.as_ref().is_some_and(|m| m.run.is_some())
    }

    pub(super) fn movement_permit(&self) -> Option<Permit> {
        if self.camping.is_some() || self.pending.is_some() || self.moving() {
            return None;
        }
        let m = self.motion.as_ref()?;
        m.authorized(&self.world, &self.zone)?;
        Some(Permit {
            basis: Basis {
                report_id: m.next,
                placement: m.placements.revision(),
                position: self.world.player()?.position,
            },
            selection: self.world.target_intent().map(|state| state.revision),
        })
    }

    pub(super) fn movement_status(&self, ready: bool) -> Value {
        let state = match self.motion.as_ref() {
            None => "disabled",
            Some(m) if m.stopped => "interrupted",
            Some(m) if m.run.is_some() => "running",
            Some(_) if ready => "ready",
            Some(_) => "unavailable",
        };
        json!({"state":state})
    }
    pub(super) fn start_move(
        &mut self,
        observed: Permit,
        direction: MoveCommand,
        duration: Duration,
        now: Instant,
    ) -> Outcome {
        let act = match direction {
            MoveCommand::Forward => Act::Forward,
            MoveCommand::Back => Act::Back,
            MoveCommand::StrafeLeft => Act::StrafeLeft,
            MoveCommand::StrafeRight => Act::StrafeRight,
            MoveCommand::TurnLeft => Act::TurnLeft,
            MoveCommand::TurnRight => Act::TurnRight,
            _ => return Err("unsupported_headless_action"),
        };
        self.start_input(observed, Input::Key(act), duration, now)
    }

    pub(super) fn start_face(&mut self, observed: Permit, goal: f32, now: Instant) -> Outcome {
        self.start_input(observed, Input::Face(goal), FACE_LIMIT, now)
    }

    fn start_input(
        &mut self,
        observed: Permit,
        input: Input,
        duration: Duration,
        now: Instant,
    ) -> Outcome {
        if self.movement_permit().map(|permit| permit.basis) != Some(observed.basis)
            || now + duration + Duration::from_secs(2) >= self.until
        {
            return Err("movement_unavailable");
        }
        let start = self.world.player().ok_or("movement_unavailable")?.position;
        self.motion.as_mut().ok_or("movement_unavailable")?.run = Some(Run {
            owner: std::sync::Arc::new(()),
            input,
            start,
            release: now + duration,
            previous: now,
            pending: BTreeSet::new(),
            progressed: false,
            stopping: false,
            failed: None,
        });
        Ok(())
    }

    pub(super) fn stop_movement(&mut self, run_id: u64, now: Instant) -> Outcome {
        if self.run["id"].as_u64() != Some(run_id) {
            return Err("run_changed");
        }
        let run = self
            .motion
            .as_mut()
            .and_then(|m| m.run.as_mut())
            .ok_or("not_running")?;
        run.stopping = true;
        run.release = run.release.min(now);
        Ok(())
    }

    pub(super) fn advance_motion(&mut self, now: Instant) {
        let Some(motion) = self.motion.as_mut() else {
            return;
        };
        if self.camping.is_some()
            || self.pending.is_some()
            || self.admission.is_none()
            || motion.stopped
        {
            return;
        }
        let queue = Queue {
            commands: &self.commands,
            wake: &self.wake,
        };
        let result = if now >= self.until {
            if motion.run.is_none() {
                return;
            }
            Err("movement interrupted")
        } else {
            motion.tick(&self.world, &self.zone, queue, now)
        };
        match result {
            Ok(Progress::InRange) => {
                self.run["phase"] = json!("completed");
                self.run["evidence"] = json!("observed_range");
            }
            Ok(Progress::Missed(reason)) => {
                self.run["phase"] = json!("failed");
                self.run["message"] = json!(reason);
            }
            Ok(Progress::Aligned) => {
                self.run["phase"] = json!("completed");
                self.run["evidence"] = json!("observed_heading");
            }
            Ok(Progress::Completed) => {
                self.run["phase"] = json!("completed");
                self.run["evidence"] = json!("local_worker_motion");
            }
            Ok(Progress::Pending) => {}
            Ok(Progress::Stopped) => self.run["phase"] = json!("stopped"),
            Ok(Progress::Blocked) => {
                self.run["phase"] = json!("failed");
                self.run["message"] = json!("no confirmed motion");
            }
            Err(reason) => {
                motion.stopped = true;
                motion.run = None;
                self.run["phase"] = json!("failed");
                self.run["message"] = json!(reason);
            }
        }
    }
}

#[cfg(test)]
impl Host {
    pub(crate) fn test_clock(&mut self, now: Instant) {
        self.motion.as_mut().unwrap().controls.test.now = Some(now);
    }
}
