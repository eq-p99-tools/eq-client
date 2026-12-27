//! Only ordinary dry step requests may leave a headless movement frame.
use super::{Act, Input, Motion, Run};
use crate::host::zone::Ground;
use eq_client_core::{
    ClientCommand, MovementMode, Posture, StepCommand,
    movement::{MotionCommand, MovementOptions, keys::ActSet},
    outbox::{self, Refusal, Sender},
    stamp::{Stamp, Stamped},
    world::ClientWorld,
};
use eq_client_movement::{InputReads, KeyFacts, Online, StepState};
use eq_network::client::Wake;
use std::{
    cell::Cell,
    sync::mpsc::{SyncSender, TrySendError},
    time::{Duration, Instant},
};

#[derive(Clone, Copy)]
pub(super) struct Queue<'a> {
    pub commands: &'a SyncSender<ClientCommand>,
    pub wake: &'a Wake,
}

struct Sink<'a> {
    queue: Queue<'a>,
    floor: &'a Ground<'a>,
    stamp: Stamp,
    sent: Cell<Option<Instant>>,
    refused: Cell<bool>,
    turn_only: bool,
}

impl Sender for Sink<'_> {
    fn peek(&self, world: &ClientWorld) -> Option<Stamp> {
        world.in_world().then_some(self.stamp_now(world).ok()?)
    }

    fn stamp_now(&self, world: &ClientWorld) -> Result<Stamp, Refusal> {
        (world.session_id() == Some(self.stamp.session_id))
            .then_some(self.stamp)
            .ok_or(Refusal::NotAdmitted)
    }

    fn deliver(&self, world: &ClientWorld, command: ClientCommand) -> Result<(), Refusal> {
        let sent = match &command {
            ClientCommand::Step(step) => Some(step.stamp.created),
            _ => None,
        };
        let result = self.check_command(world, &command).and_then(|()| {
            self.queue.commands.try_send(command).map_err(|e| match e {
                TrySendError::Full(_) => Refusal::Busy,
                TrySendError::Disconnected(_) => Refusal::Ended,
            })
        });
        if result.is_err() {
            self.refused.set(true);
        } else {
            self.queue.wake.wake();
            if sent.is_some() {
                self.sent.set(sent);
            }
        }
        result
    }

    fn refused(&self, _: Refusal) {
        self.refused.set(true);
    }
    fn posture_allowed(&self, _: &ClientWorld, _: Posture) -> bool {
        false
    }

    fn check_command(&self, world: &ClientWorld, command: &ClientCommand) -> Result<(), Refusal> {
        if command.session_id() != Some(self.stamp.session_id) {
            return Err(Refusal::Away);
        }
        match command {
            ClientCommand::Motion(Stamped {
                command: MotionCommand::ClimbReach { .. },
                ..
            }) => {}
            ClientCommand::Step(step)
                if self.sent.get().is_none() && self.allowed(&step.command) => {}
            _ => return Err(Refusal::Away),
        }
        outbox::check(
            world,
            command,
            outbox::Ready {
                spell_data: false,
                cursor_drop_pending: false,
            },
        )
    }
}

impl Sink<'_> {
    fn allowed(&self, command: &StepCommand) -> bool {
        let request = match command {
            StepCommand::Move(request) | StepCommand::Ground { request, .. } => request,
            StepCommand::Turn { .. } => return true,
            StepCommand::Swim { .. } => return false,
        };
        let from = self.floor.drawn.translation.to_array();
        let to = eq_client_core::render_position(request.position);
        // Some ordinary heading samples travel through the grounded step
        // path. A face command must never request horizontal travel.
        if self.turn_only && (from[0] - to[0]).hypot(from[2] - to[2]) > 0. {
            return false;
        }
        matches!(
            request.mode,
            MovementMode::Forward
                | MovementMode::Backward
                | MovementMode::Walk
                | MovementMode::Strafe(_)
        ) && request.support.is_none()
            && request.vertical_speed.is_none()
            && self.floor.regions.zone_line_entry(from, to).is_none()
            && self.floor.regions.segment_known(from, to)
    }
}

fn guidance(
    world: &ClientWorld,
    run: &Run,
    held: bool,
) -> Result<(ActSet, Option<f32>, Option<f32>), &'static str> {
    Ok(match (held, run.input) {
        (true, Input::Key(act)) => (ActSet::of(&[act]), None, None),
        (true, Input::Face(goal)) => (ActSet::NONE, Some(goal), Some(goal)),
        (true, Input::Approach(goal)) => {
            let heading = goal.heading().ok_or("target_changed")?;
            let at = world.player().ok_or("player unavailable")?.position.heading;
            let keys = if super::aligned(at, heading) {
                ActSet::of(&[Act::Forward])
            } else {
                ActSet::NONE
            };
            (keys, None, Some(heading))
        }
        (false, _) => (ActSet::NONE, None, None),
    })
}

impl Motion {
    pub(super) fn frame(
        &mut self,
        world: &ClientWorld,
        floor: &Ground<'_>,
        queue: Queue<'_>,
        now: Instant,
        run: &mut Run,
    ) -> Result<(), &'static str> {
        let held = now < run.release;
        let (scripted, scripted_facing, guidance) = guidance(world, run, held)?;
        let sink = Sink {
            queue,
            floor,
            stamp: Stamp {
                session_id: world.session_id().ok_or("admission lost")?,
                created: now,
            },
            sent: Cell::new(None),
            refused: Cell::new(false),
            turn_only: matches!(run.input, Input::Face(_)),
        };
        let delta = now.saturating_duration_since(run.previous);
        if delta > Duration::from_millis(250) {
            return Err("movement interrupted");
        }
        run.previous = now;
        let inputs = InputReads {
            keys: KeyFacts {
                board: eq_client_core::movement::keys::Keyboard::default(),
                scripted,
                pressed: ActSet::NONE,
                taken: ActSet::NONE,
                focused: true,
                script_walk: false,
                script_routing: false,
                script_active: true,
                script_steers: held,
                script_orbit_keys: ActSet::NONE,
                scripted_facing,
                scripted_guidance: guidance.map(|goal| (goal, run.owner.clone())),
                script_stride: eq_client_movement::RouteStride::default(),
                script_drop_policy: None,
            },
            delta: Some(delta),
            online: Online {
                world,
                regions: floor.regions,
                enabled: true,
                server_placement: self.placements.last(world),
                placement_revision: self.placements.revision(),
            },
            collision: Some(&floor.collision),
            qol: &self.settings,
            auto_duck: false,
            auto_stand: false,
            // This one admission starts with, and never changes, the SDK defaults.
            movement: Some(MovementOptions::default()),
            lifts: None,
            attack: None,
            question: false,
            spawned: Some((floor.body, floor.drawn)),
            // A virtual trailing view aligned with the received body. The
            // shared placement gate needs its basis even for character keys.
            viewing: Some(eq_client_movement::Viewing {
                yaw: eq_client_core::render_heading(
                    world.player().ok_or("player unavailable")?.position.heading,
                ) + std::f32::consts::PI,
                look: 0.,
                first_person: false,
                detached: false,
            }),
            client: floor.client,
            resources: None,
            look: None,
            aim: None,
            mounted: false,
            levitating: false,
            rooted: false,
        };
        eq_client_movement::step(
            &inputs,
            &mut StepState {
                controls: &mut self.controls,
                follow_asked: &mut None,
                told_wait: &mut self.told_wait,
                input_trace: &mut self.trace,
            },
            &sink,
        );
        if sink.refused.get() {
            return Err("movement command refused");
        }
        if let Some(created) = sink.sent.get() {
            run.pending.insert(created);
        }
        Ok(())
    }
}
