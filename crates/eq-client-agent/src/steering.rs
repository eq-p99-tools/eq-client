//! A per-character bridge from a policy lease to the ordinary movement controller.
use crate::{AgentController, LocomotionIntent};
use eq_client_core::{
    FULL_TURN,
    movement::{
        keys::{Act, ActSet},
        navmesh::NavMesh,
    },
    outbox::Sender,
};
use eq_client_movement::{
    InputReads, StepOutput, StepState, TURN_RATE,
    driver::{Driver, Frame, Guidance, GuidanceFailure},
};
use std::{
    sync::Arc,
    time::{Duration, Instant},
};

/// Only one admission and one owner may continue a planned route.
#[derive(Default)]
pub struct AgentMovement {
    driver: Driver,
    owner: Option<Arc<()>>,
    start: Option<Instant>,
}

#[derive(Default)]
struct Steering {
    forward: f32,
    strafe: f32,
    heading: Option<f32>,
    direct: bool,
}

fn axis(value: f32) -> f32 {
    if value.is_finite() {
        value.clamp(-1., 1.)
    } else {
        0.
    }
}

impl Steering {
    fn direct(forward: f32, strafe: f32, turn: f32, at: f32, delta: Duration) -> Self {
        let turn = axis(turn);
        let span = delta.min(Duration::from_millis(100)).as_secs_f32();
        Self {
            forward: axis(forward),
            strafe: axis(strafe),
            heading: (turn != 0.).then(|| (at - turn * TURN_RATE * span).rem_euclid(FULL_TURN)),
            direct: true,
        }
    }
    fn guided(guide: Guidance, at: f32) -> Self {
        let aligned = guide
            .heading
            .is_none_or(|goal| eq_client_core::movement::frame::arc(at, goal).abs() <= 32.);
        Self {
            forward: f32::from(guide.advance && aligned),
            heading: guide.heading,
            ..Self::default()
        }
    }
    fn acts(&self) -> ActSet {
        let mut acts = ActSet::NONE;
        for (axis, positive, negative) in [
            (self.forward, Act::Forward, Act::Back),
            (self.strafe, Act::StrafeRight, Act::StrafeLeft),
        ] {
            if axis > 0. {
                acts.insert(positive);
            } else if axis < 0. {
                acts.insert(negative);
            }
        }
        acts
    }
}

impl AgentMovement {
    /// Why the last steering request was refused, if explicitly diagnosed.
    pub fn failure(&self) -> Option<GuidanceFailure> {
        self.driver.failure()
    }

    /// A failed route is distinct from a search still in progress.
    pub fn blocked(&self) -> bool {
        self.driver.blocked()
    }

    /// Cancel all planned waypoints and the turn source for this actor.
    pub fn clear(&mut self) {
        self.driver.clear();
        self.owner = None;
        self.start = None;
    }

    fn resolve(
        &mut self,
        intent: &LocomotionIntent,
        reads: &InputReads<'_>,
        state: &StepState<'_>,
        mesh: Option<Arc<NavMesh>>,
        now: Instant,
    ) -> Option<Steering> {
        let world = reads.online.world();
        let player = world.player()?;
        let at = state.controls.steering_heading(player.position);
        let frame = Frame {
            world,
            client: reads.client,
            body: reads.spawned?.0,
            collision: reads.collision?,
            mesh,
            airborne: state.controls.vertical.airborne.as_ref(),
            now: now.saturating_duration_since(*self.start.get_or_insert(now)),
        };
        let goal = match *intent {
            LocomotionIntent::Idle => return None,
            LocomotionIntent::Steer {
                forward,
                strafe,
                turn,
            } => {
                self.driver.clear();
                return Some(Steering::direct(forward, strafe, turn, at, reads.delta?));
            }
            LocomotionIntent::FaceHeading(goal) => {
                self.driver.clear();
                return Some(Steering {
                    heading: Some(goal),
                    ..Steering::default()
                });
            }
            LocomotionIntent::StickTarget {
                spawn_id,
                revision,
                desired_range,
                behind,
            } => self
                .driver
                .frame(frame)
                .stick(spawn_id, revision, desired_range, behind),
            LocomotionIntent::NavigateTo {
                x,
                y,
                z,
                stop_radius,
            } => self.driver.frame(frame).navigate(x, y, z, stop_radius),
        };
        Some(goal.map_or_else(Steering::default, |guide| Steering::guided(guide, at)))
    }

    /// Apply input only for an armed controller. Human frames keep all native
    /// controls and still contribute their executed motion to the interval.
    pub fn step(
        &mut self,
        agent: &mut AgentController,
        reads: &mut InputReads<'_>,
        state: &mut StepState<'_>,
        sender: &dyn Sender,
        mesh: Option<Arc<NavMesh>>,
        now: Instant,
    ) -> StepOutput {
        // Idle and a missing decision both mean no policy movement. Neither
        // may inherit the player's autorun latch or a queued or active /follow.
        let armed = agent.armed();
        if armed {
            state.controls.choices.end_autorun();
            state.controls.following = None;
            *state.follow_asked = None;
        }
        if armed && !reads.keys.script_active && !reads.question && reads.online.world().in_world()
        {
            let steering = self.resolve(agent.motion(now), reads, state, mesh, now);
            if let Some(steer) = steering {
                let owner = self.owner.get_or_insert_with(|| Arc::new(()));
                reads.keys.script_active = true;
                reads.keys.script_steers = true;
                reads.keys.scripted = steer.acts();
                reads.keys.scripted_facing = steer.heading;
                reads.keys.scripted_guidance = steer.heading.map(|h| (h, owner.clone()));
                reads.keys.script_stride.snaps = steer.direct && steer.heading.is_some();
                state.controls.set_steering(steer.forward, steer.strafe);
            } else {
                self.clear();
            }
        } else {
            self.clear();
        }
        let output = eq_client_movement::step(reads, state, sender);
        if let Some(capture) = agent.capture() {
            let v = &output.applied;
            let _ = capture.movement(v.span, v.forward, v.strafe, v.heading_delta);
        }
        output
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn analog_signs_and_wrap_are_in_eq_units() {
        let s = Steering::direct(-2., 0.25, 0.5, 1., Duration::from_millis(50));
        assert_eq!(s.heading, Some(507.));
        assert!((s.forward + 1.).abs() < f32::EPSILON);
        assert!(s.acts().contains(Act::Back) && s.acts().contains(Act::StrafeRight));
        let s = Steering::direct(0., -0.2, -1., 510., Duration::from_millis(50));
        assert_eq!(s.heading, Some(10.));
        assert!(s.acts().contains(Act::StrafeLeft));
    }

    #[test]
    fn turn_before_advancing_and_hold_at_destination() {
        let guide = Guidance {
            heading: Some(5.),
            advance: true,
            remaining: 10.,
        };
        assert!(!Steering::guided(guide, 180.).acts().contains(Act::Forward));
        assert!(Steering::guided(guide, 510.).acts().contains(Act::Forward));
        assert!(
            !Steering::guided(
                Guidance {
                    advance: false,
                    ..guide
                },
                5.
            )
            .acts()
            .contains(Act::Forward)
        );
    }
}
