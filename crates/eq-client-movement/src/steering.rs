//! One frame's analog input and the steering resolved by the movement owners.
use crate::{
    Act, ActSet, Controls, Duration, GrantedControls, MotionInput, MovementMode, StrafeSide,
};
use eq_client_core::WorldPosition;

/// The normalized controls that drove a step, before collision and momentum.
/// Idle frames count for their full duration too.
#[derive(Clone, Copy, Debug, Default)]
pub struct AppliedSteering {
    /// Time covered by this input frame, independent of proposal cadence.
    pub span: Duration,
    /// Forward positive, backward negative, in [-1, 1].
    pub forward: f32,
    /// Right positive, left negative, in [-1, 1].
    pub strafe: f32,
    /// End heading minus start heading in EQ units. Wrap each step before summing.
    pub heading_delta: f32,
}

/// Signed strengths for the script's movement keys, consumed by one step.
#[derive(Clone, Copy)]
pub struct Steering {
    forward: f32,
    strafe: f32,
}

impl Controls {
    /// Scale the corresponding scripted keys for the next [`crate::step`] only.
    /// Positive signs mean forward and right. Missing keys stay up, conflicting
    /// signs and non-finite inputs release the scripted axis. Swimming uses the
    /// client's discrete strokes. Physical keys need no override.
    pub fn set_steering(&mut self, forward: f32, strafe: f32) {
        let unit = |x: f32| {
            if x.is_finite() {
                x.clamp(-1.0, 1.0)
            } else {
                0.0
            }
        };
        self.steering = Some(Steering {
            forward: unit(forward),
            strafe: unit(strafe),
        });
    }

    /// Current local facing for relative turns, including frames ahead of receipts.
    #[must_use]
    pub fn steering_heading(&self, accepted: WorldPosition) -> f32 {
        self.turn
            .mouse_heading
            .or_else(|| self.turn.key_facing.as_ref().map(|f| f.heading))
            .or(self.turn.facing)
            .or_else(|| self.ground.current.map(|frame| frame.facing))
            .or_else(|| self.water.floor_swim.heading())
            .unwrap_or_else(|| self.stands(accepted).heading)
    }
}

impl Steering {
    pub(super) fn active(self) -> bool {
        self.forward != 0. || self.strafe != 0.
    }

    pub(super) fn stroke(self) -> Self {
        let discrete = |v: f32| if v == 0.0 { 0.0 } else { v.signum() };
        Self {
            forward: discrete(self.forward),
            strafe: discrete(self.strafe),
        }
    }

    pub(super) fn keys(self, mut acts: ActSet) -> ActSet {
        for (act, amount) in [
            (Act::Forward, self.forward),
            (Act::Back, -self.forward),
            (Act::StrafeRight, self.strafe),
            (Act::StrafeLeft, -self.strafe),
        ] {
            if amount <= 0.0 {
                acts = acts.without(ActSet::of(&[act]));
            }
        }
        acts
    }

    // Leave the session's actual speed grants and timing budgets untouched.
    // In particular, each diagonal component has its own granted rate.
    pub(super) fn scaled(self, granted: &GrantedControls, acts: ActSet) -> GrantedControls {
        let mut rates = granted.clone();
        let forward = |rate| rate * self.forward.abs();
        let lateral = |rate| rate * self.strafe.abs();
        if acts.contains(Act::Forward) {
            rates.speed = rates.speed.map(forward);
            rates.walk_speed = rates.walk_speed.map(forward);
        }
        if acts.contains(Act::Back) {
            rates.backward_speed = rates.backward_speed.map(forward);
        }
        if acts.intersects(ActSet::of(&[Act::StrafeRight, Act::StrafeLeft])) {
            rates.strafe_speed = rates.strafe_speed.map(lateral);
            rates.strafe_walk_speed = rates.strafe_walk_speed.map(lateral);
            rates.diagonal_rates.run = rates.diagonal_rates.run.map(lateral);
            rates.diagonal_rates.walk = rates.diagonal_rates.walk.map(lateral);
        }
        rates
    }
}

impl AppliedSteering {
    pub(super) fn ground(
        &mut self,
        controls: &Controls,
        now: std::time::Instant,
        intent: MotionInput,
        acts: ActSet,
    ) {
        // A paused frame has a fresh timestamp too, but takes no input.
        if controls.sample.held.is_none()
            && controls.ground.current.is_some_and(|frame| frame.at == now)
        {
            self.record(intent, controls.steering, acts);
        }
    }

    pub(super) fn stroke(&mut self, mut intent: MotionInput) {
        intent.diagonal = None;
        self.record(intent, None, ActSet::NONE);
    }

    pub(super) fn record(&mut self, intent: MotionInput, analog: Option<Steering>, acts: ActSet) {
        if intent.direction.with_y(0.0) == glam::Vec3::ZERO || intent.speed <= 0.0 {
            return;
        }
        let axis = |act, amount: fn(Steering) -> f32| {
            analog
                .filter(|_| acts.contains(act))
                .map_or(1.0, |s| amount(s).abs())
        };
        self.forward = match intent.mode {
            MovementMode::Backward => -axis(Act::Back, |s| s.forward),
            MovementMode::Forward | MovementMode::Walk => axis(Act::Forward, |s| s.forward),
            _ => 0.0,
        };
        self.strafe = match intent.strafing.or(intent.diagonal.map(|d| d.request.side)) {
            Some(StrafeSide::Right) => axis(Act::StrafeRight, |s| s.strafe),
            Some(StrafeSide::Left) => -axis(Act::StrafeLeft, |s| s.strafe),
            None => 0.0,
        };
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::bench::{Bench, PLAYER};
    use eq_client_core::{PostureState, WorldEvent};
    use glam::Vec3;

    const STEP: Duration = Duration::from_millis(50);

    fn bench(heading: f32) -> Bench {
        let mut b = Bench::new(crate::fixtures::floor(), Vec3::Y * 3.0, heading);
        b.controls.granted.strafe_speed = Some(4.0);
        b.controls.granted.backward_speed = Some(2.0);
        b.controls.granted.diagonal_rates.run = Some(3.0);
        b
    }

    fn near(actual: f32, expected: f32) {
        assert!(
            (actual - expected).abs() < 0.001,
            "{actual} instead of {expected}"
        );
    }

    #[test]
    fn analog_input_scales_granted_components_and_only_lasts_one_frame() {
        let mut b = bench(0.0);
        b.script.acts = ActSet::of(&[Act::Forward, Act::StrafeRight]);
        b.controls.set_steering(0.5, 0.25);
        let intent = b
            .controls
            .intent(&b.keys, b.script.acts, true, (0.0, 0.0), None);
        let diagonal = intent.diagonal.unwrap();
        near(intent.speed, 3.0);
        near(diagonal.longitudinal, 3.0);
        near(diagonal.lateral, 0.75);
        near(diagonal.velocity.length(), 3.0_f32.hypot(0.75));
        b.frame(STEP);
        assert_eq!(b.applied.span, STEP);
        near(b.applied.forward, 0.5);
        near(b.applied.strafe, 0.25);
        b.script.acts = ActSet::NONE;
        b.hold(&[Act::Forward, Act::StrafeLeft]);
        b.frame(STEP);
        near(b.applied.forward, 1.0);
        near(b.applied.strafe, -1.0);
    }

    #[test]
    fn analog_keys_cannot_grant_a_diagonal_reverse_a_key_or_exceed_its_rate() {
        let mut b = bench(0.0);
        b.controls.granted.diagonal_rates.run = None;
        b.script.acts = ActSet::of(&[Act::Back, Act::StrafeLeft]);
        b.controls.set_steering(-0.5, -9.0);
        let intent = b
            .controls
            .intent(&b.keys, b.script.acts, true, (0.0, 0.0), None);
        assert!(intent.diagonal.is_none());
        near(intent.speed, 1.0);
        b.frame(STEP);
        near(b.applied.forward, -0.5);
        near(b.applied.strafe, 0.0);
        b.controls.set_steering(f32::NAN, -9.0);
        b.frame(STEP);
        near(b.applied.forward, 0.0);
        near(b.applied.strafe, -1.0);
        b.controls.set_steering(1.0, f32::INFINITY);
        b.frame(STEP);
        near(b.applied.forward, 0.0);
        near(b.applied.strafe, 0.0);
    }

    #[test]
    fn idle_seated_and_ungranted_frames_have_duration_without_input() {
        let mut b = bench(0.0);
        b.frame(STEP);
        assert_eq!(b.applied.span, STEP);
        near(b.applied.heading_delta, 0.0);
        b.news([WorldEvent::Posture {
            spawn_id: PLAYER,
            posture: PostureState::Sitting,
        }]);
        b.auto.stand = false;
        b.hold(&[Act::Forward, Act::TurnLeft]);
        b.frame(STEP);
        near(b.applied.forward, 0.0);
        near(b.applied.heading_delta, 0.0);
        b.controls.granted.speed = None;
        b.controls.set_steering(0.2, 0.0);
        b.frame(STEP);
        assert_eq!(b.applied.span, STEP);
        near(b.applied.forward, 0.0);
        assert!(b.controls.steering.is_none());
    }

    #[test]
    fn ordinary_proposals_respect_each_rate_and_report_the_signed_pair() {
        let mut b = bench(0.0);
        b.controls.test.suppress_ground = true;
        b.script.acts = ActSet::of(&[Act::Back, Act::StrafeLeft]);
        b.controls.set_steering(-0.25, -0.5);
        let movement = b.frames_to_move(STEP, 1).command;
        assert!(matches!(movement.mode, MovementMode::GroundedDiagonal(_)));
        near(movement.position.x, 0.15);
        near(movement.position.y, -0.05);
        near(b.applied.forward, -0.25);
        near(b.applied.strafe, -0.5);
    }

    #[test]
    fn release_and_late_refusal_replay_neither_time_nor_input() {
        let mut b = bench(0.0);
        let origin = b.origin();
        b.controls.test.suppress_ground = true;
        b.hold(&[Act::Forward]);
        let sample = b.frames_to_move(STEP, 1);
        near(b.applied.forward, 1.0);
        b.release();
        for millis in [17, 32] {
            let span = Duration::from_millis(millis);
            b.frame(span);
            assert_eq!(b.applied.span, span);
            near(b.applied.forward, 0.0);
        }
        b.refuse(&sample, "synthetic refusal");
        b.frame(STEP);
        assert_eq!(b.applied.span, STEP);
        near(b.applied.forward, 0.0);
        assert_eq!(b.origin(), origin);
    }

    #[test]
    fn a_partial_key_under_water_drives_a_whole_stroke() {
        let water = crate::CollisionWorld::new(crate::fixtures::plane(-20.0, true))
            .unwrap()
            .with_liquids(crate::fixtures::Water)
            .with_swim_origin(3.0);
        let mut b = Bench::new(water, Vec3::NEG_Y * 8.0, 0.0);
        b.controls.granted.swim = Some(crate::tests::WET_SWIMMER);
        b.script.acts = ActSet::of(&[Act::Forward]);
        b.controls.set_steering(0.3, 0.0);
        let request = b.frames_to_move(STEP, 1);
        assert_eq!(request.command.mode, MovementMode::Swim);
        near(b.applied.forward, 1.0);
    }

    #[test]
    fn blocked_frames_do_not_repeat_a_held_direction() {
        let mut b = bench(0.0);
        b.hold(&[Act::Forward]);
        b.frame(STEP);
        near(b.applied.forward, 1.0);
        b.controls.ground.blocked = true;
        b.frame(STEP);
        near(b.applied.forward, 0.0);
        assert_eq!(b.applied.span, STEP);
    }

    #[test]
    fn mouse_heading_is_recorded_once_while_a_snapshot_waits_for_a_receipt() {
        let mut b = bench(10.0);
        b.look.as_mut().unwrap().held = true;
        b.aim.as_mut().unwrap().heading = Some(500.0);
        b.frame(STEP);
        near(b.applied.heading_delta, 490.0);
        near(b.applied.forward, 0.0);
        b.frame(STEP);
        near(b.applied.heading_delta, 0.0);
        b.aim.as_mut().unwrap().heading = Some(494.0);
        b.frame(STEP);
        near(b.applied.heading_delta, -6.0);
    }

    #[test]
    fn swimming_maps_fractional_axes_to_one_native_stroke() {
        let mut b = bench(0.0);
        b.controls.set_steering(-0.25, 0.2);
        b.controls.steering = b.controls.steering.map(Steering::stroke);
        let keys = ActSet::of(&[Act::Back, Act::StrafeRight]);
        let intent = b.controls.intent(&b.keys, keys, true, (0.0, 0.0), None);
        b.applied.stroke(intent);
        near(intent.speed, 2.0);
        near(b.applied.forward, -1.0);
        near(b.applied.strafe, 0.0);
    }

    #[test]
    fn turning_reports_the_resolved_heading_each_frame_including_north() {
        let mut b = bench(2.0);
        b.script.guides = Some(508.0);
        b.script.stride.snaps = true;
        b.frame(STEP);
        near(b.applied.heading_delta, 506.0);
        b.script.guides = Some(502.0);
        b.frame(STEP);
        near(b.applied.heading_delta, -6.0);
        b.frame(STEP);
        near(b.applied.heading_delta, 0.0);

        let mut player = bench(128.0);
        player.hold(&[Act::TurnLeft]);
        let mut total = 0.0;
        for _ in 0..3 {
            player.frame(STEP);
            total += player.applied.heading_delta;
        }
        assert!(total > 0.0);
        near(
            total,
            player
                .controls
                .steering_heading(player.online.world.player().unwrap().position)
                - 128.0,
        );
    }
}
