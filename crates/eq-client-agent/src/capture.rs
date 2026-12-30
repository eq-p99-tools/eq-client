//! In-memory capture of one interval. Start with the decision input at tick t,
//! add only actions and motion from that interval, then finish at tick t + 1.
//! The owner of the simulation clock splits any movement step crossing a boundary.

use crate::{
    ActionOutcome, AgentIntent, AgentStepInput, CombatOverflowAction, LocomotionIntent,
    SocialAction, TrajectoryFrame, TrajectorySource,
};
use std::time::Duration;

#[derive(Default)]
struct Retained {
    target: Option<usize>,
    auto_attack: Option<usize>,
    ability: Option<usize>,
    posture: Option<usize>,
}

/// A single open recording interval for one agent and control owner.
/// Consume it at the next boundary before starting the next observation.
#[must_use]
pub struct CaptureInterval {
    frame: TrajectoryFrame,
    retained: Retained,
    turn_rate: f32,
    seconds: f32,
    forward: f32,
    strafe: f32,
    heading_delta: f32,
}

impl CaptureInterval {
    /// Take ownership of the opening observation. Supply
    /// `eq_client_movement::TURN_RATE` in EQ heading units per second.
    /// A nonpositive or nonfinite rate cannot convert mouse input.
    pub fn begin(step: AgentStepInput, source: TrajectorySource, turn_rate: f32) -> Option<Self> {
        if !turn_rate.is_finite() || turn_rate <= 0.0 {
            return None;
        }
        let frame = TrajectoryFrame {
            schema_version: step.obs.schema_version,
            agent_id: step.agent_id,
            session_id: step.session_id,
            control_epoch: step.control_epoch,
            episode_id: step.episode_id,
            tick_id: step.tick_id,
            episode_reset: step.episode_reset,
            recurrent_reset: step.recurrent_reset,
            target_attribution: crate::TargetAttribution::Other,
            fallback_tick: matches!(
                source,
                TrajectorySource::Model(_) | TrajectorySource::Heuristic
            ),
            source,
            obs: step.obs,
            intent: AgentIntent::default(),
            extra_human_actions: Vec::new(),
            applied_steer: [0.0; 3],
            action_outcomes: Vec::new(),
        };
        Some(Self {
            frame,
            retained: Retained::default(),
            turn_rate,
            seconds: 0.0,
            forward: 0.0,
            strafe: 0.0,
            heading_delta: 0.0,
        })
    }

    pub(crate) fn manual(&self) -> bool {
        matches!(
            self.frame.source,
            TrajectorySource::Human | TrajectorySource::HumanTakeover
        )
    }

    pub(crate) fn mark_confirmed_assist(&mut self) {
        self.frame.target_attribution = crate::TargetAttribution::ConfirmedAssist;
    }

    /// Opening observation, retained unchanged for dispatch validation.
    pub fn opening(&self) -> &crate::AgentObservation {
        &self.frame.obs
    }

    /// Record a timely policy decision already matched to this input by the
    /// host. Returns false on a duplicate or during manual control. Without a
    /// decision the interval records fallback, even if movement coasted.
    #[must_use]
    pub fn policy(&mut self, intent: AgentIntent) -> bool {
        if !self.frame.fallback_tick {
            return false;
        }
        self.frame.intent = intent;
        self.frame.fallback_tick = false;
        true
    }

    /// Record a manual press in input order. Only the ability head uses the
    /// local acceptance verdict. Other heads keep the final request.
    /// Returns false during policy control or for actions outside the
    /// version one melee ability set, including overflow inputs.
    #[must_use]
    pub fn press(&mut self, action: CombatOverflowAction, accepted: bool) -> bool {
        if !self.manual()
            || matches!(&action, CombatOverflowAction::Ability(a) if !crate::MELEE_ABILITIES.contains(a))
        {
            return false;
        }
        let index = Some(self.frame.extra_human_actions.len());
        let combat = &mut self.frame.intent.combat;
        match action {
            CombatOverflowAction::Target(target) => {
                combat.target = Some(target);
                self.retained.target = index;
            }
            CombatOverflowAction::AutoAttack(on) => {
                combat.auto_attack = Some(on);
                self.retained.auto_attack = index;
            }
            CombatOverflowAction::Ability(ability) => {
                if accepted && combat.ability.is_none() {
                    combat.ability = Some(ability);
                    self.retained.ability = index;
                }
            }
            CombatOverflowAction::Posture(posture) => {
                combat.posture = Some(posture);
                self.retained.posture = index;
            }
        }
        self.frame.extra_human_actions.push(action);
        true
    }

    /// Append one manual social action, returning false during policy control.
    /// The recording header applies the configured privacy filter on encoding.
    #[must_use]
    pub fn social(&mut self, action: SocialAction) -> bool {
        if !self.manual() {
            return false;
        }
        self.frame.intent.social.push(action);
        true
    }

    /// Keep feedback received during this interval with its original tick ID.
    pub fn outcome(&mut self, outcome: ActionOutcome) {
        self.frame.action_outcomes.push(outcome);
    }

    /// Accumulate a completed simulation step, including time with no movement.
    /// Supply normalized forward and lateral inputs and the ending EQ heading
    /// minus the starting heading for this step. Returns false for invalid samples.
    #[must_use]
    pub fn movement(
        &mut self,
        elapsed: Duration,
        forward: f32,
        strafe: f32,
        heading_delta: f32,
    ) -> bool {
        if elapsed.is_zero()
            || ![forward, strafe, heading_delta]
                .iter()
                .all(|v| v.is_finite())
        {
            return false;
        }
        let dt = elapsed.as_secs_f32();
        self.seconds += dt;
        self.forward += forward.clamp(-1.0, 1.0) * dt;
        self.strafe += strafe.clamp(-1.0, 1.0) * dt;
        self.heading_delta += crate::rightward_heading_delta(heading_delta);
        true
    }

    /// Close the interval exactly once. Clamp the mouse turn over the entire
    /// interval so splitting a rendered frame cannot change the training label.
    pub fn finish(mut self) -> TrajectoryFrame {
        let p = &self.retained;
        let primary = [p.target, p.auto_attack, p.ability, p.posture];
        let mut index = 0;
        self.frame.extra_human_actions.retain(|_| {
            let extra = !primary.contains(&Some(index));
            index += 1;
            extra
        });
        if self.seconds > 0.0 {
            self.frame.applied_steer = [
                self.forward / self.seconds,
                self.strafe / self.seconds,
                (self.heading_delta / (self.turn_rate * self.seconds)).clamp(-1.0, 1.0),
            ];
        }
        let [forward, strafe, turn] = self.frame.applied_steer;
        if matches!(
            self.frame.intent.locomotion,
            LocomotionIntent::FaceHeading(_)
        ) || self.manual() && self.frame.applied_steer.iter().any(|v| *v != 0.0)
        {
            self.frame.intent.locomotion = LocomotionIntent::Steer {
                forward,
                strafe,
                turn,
            };
        }
        self.frame
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{
        Ability, ActionHead, ActionOutcomeStage, CombatIntent, PostureChoice, TargetAction,
        TickBatch,
    };
    use CombatOverflowAction as Press;

    fn step() -> AgentStepInput {
        let batch: TickBatch =
            serde_json::from_str(include_str!("../fixtures/v1/ipc_tick_batch.json")).unwrap();
        batch.steps.into_iter().next().unwrap()
    }

    fn begin(source: TrajectorySource) -> CaptureInterval {
        CaptureInterval::begin(step(), source, 240.0).unwrap()
    }

    fn close_to(actual: [f32; 3], expected: [f32; 3]) {
        for (got, want) in actual.into_iter().zip(expected) {
            assert!((got - want).abs() < 1.0e-6, "{got} vs {want}");
        }
    }

    #[test]
    fn takeover_keeps_first_accepted_ability_and_last_other_choices_in_original_order() {
        let mut interval = begin(TrajectorySource::HumanTakeover);
        assert!(!interval.policy(AgentIntent::default()));
        let select = TargetAction::Select {
            spawn_id: 3,
            revision: 2,
        };
        for (action, accepted) in [
            (Press::Target(select), true),
            (Press::AutoAttack(true), true),
            (Press::Ability(Ability::Bash), false),
            (Press::AutoAttack(false), true),
            (Press::Posture(PostureChoice::Stand), true),
            (Press::Target(TargetAction::Clear), true),
            (Press::Ability(Ability::Kick), true),
            (Press::Ability(Ability::Taunt), true),
            (Press::Posture(PostureChoice::Sit), false),
        ] {
            assert!(interval.press(action, accepted));
        }
        assert!(interval.social(SocialAction::GroupDecline { invitation_id: 7 }));
        let frame = interval.finish();
        assert_eq!(
            frame.intent.combat,
            CombatIntent {
                target: Some(TargetAction::Clear),
                auto_attack: Some(false),
                ability: Some(Ability::Kick),
                posture: Some(PostureChoice::Sit),
            }
        );
        assert_eq!(
            frame.extra_human_actions,
            [
                Press::Target(select),
                Press::AutoAttack(true),
                Press::Ability(Ability::Bash),
                Press::Posture(PostureChoice::Stand),
                Press::Ability(Ability::Taunt),
            ]
        );
        assert_eq!(
            frame.intent.social,
            [SocialAction::GroupDecline { invitation_id: 7 }]
        );
        assert!(!frame.fallback_tick);
    }

    #[test]
    fn a_non_melee_press_cannot_enter_primary_or_overflow_labels() {
        let mut capture = begin(TrajectorySource::Human);
        assert!(!capture.press(Press::Ability(Ability::Tracking), true));
        assert!(!capture.press(Press::Ability(Ability::Tracking), false));
        let frame = capture.finish();
        assert_eq!(frame.intent.combat.ability, None);
        assert_eq!(frame.extra_human_actions, [] as [Press; 0]);
    }

    #[test]
    fn an_unavailable_human_ability_is_only_an_extra_press() {
        let mut interval = begin(TrajectorySource::Human);
        let kick = Press::Ability(Ability::Kick);
        assert!(interval.press(kick.clone(), false));
        let frame = interval.finish();
        assert_eq!(frame.intent, AgentIntent::default());
        assert_eq!(frame.extra_human_actions, [kick]);
        close_to(frame.applied_steer, [0.0; 3]);
    }

    #[test]
    fn the_opening_snapshot_survives_delayed_feedback_and_a_new_tick() {
        let mut next = step();
        next.prev_tick_fallback = true;
        let opening = next.clone();
        let mut interval = CaptureInterval::begin(
            next.clone(),
            TrajectorySource::Model("fixture".into()),
            240.0,
        )
        .unwrap();
        next.tick_id += 1;
        next.obs.tick_ms += 100;
        next.obs.self_state.hp_pct = 4;
        let intent = AgentIntent {
            locomotion: LocomotionIntent::StickTarget {
                spawn_id: 3,
                revision: 4,
                desired_range: 2.0,
                behind: false,
            },
            ..AgentIntent::default()
        };
        assert!(interval.policy(intent.clone()));
        assert!(!interval.policy(AgentIntent::default()));
        assert!(!interval.social(SocialAction::GroupDisband));
        assert!(!interval.press(Press::AutoAttack(true), true));
        let delayed = ActionOutcome {
            origin_tick_id: opening.tick_id - 1,
            head: ActionHead::Target,
            stage: ActionOutcomeStage::TimedOut,
        };
        interval.outcome(delayed.clone());
        assert_eq!(interval.opening(), &opening.obs);
        let frame = interval.finish();
        assert_eq!(frame.obs, opening.obs);
        assert_eq!(frame.intent, intent);
        assert_eq!(frame.tick_id, opening.tick_id);
        assert_eq!(frame.action_outcomes, [delayed]);
        assert!(!frame.fallback_tick);
        let mut missed = CaptureInterval::begin(
            next.clone(),
            TrajectorySource::Model("fixture".into()),
            240.0,
        )
        .unwrap();
        assert!(missed.movement(Duration::from_millis(100), 1.0, 0.0, 0.0));
        let fallback = missed.finish();
        assert_eq!(fallback.obs, next.obs);
        assert!(fallback.fallback_tick);
        assert_eq!(fallback.intent, AgentIntent::default());
        close_to(fallback.applied_steer, [1.0, 0.0, 0.0]);
    }

    #[test]
    fn uneven_substeps_preserve_idle_time_and_use_the_full_intervals_signed_turn() {
        let mut interval = begin(TrajectorySource::Human);
        assert!(!interval.movement(Duration::ZERO, 1.0, 1.0, 24.0));
        assert!(!interval.movement(Duration::from_millis(10), f32::NAN, 0.0, 0.0));
        assert!(interval.movement(Duration::from_millis(25), 1.0, -1.0, 12.0));
        assert!(interval.movement(Duration::from_millis(75), 0.0, 0.0, 0.0));
        let frame = interval.finish();
        close_to(frame.applied_steer, [0.25, -0.25, -0.5]);
        let LocomotionIntent::Steer {
            forward,
            strafe,
            turn,
        } = frame.intent.locomotion
        else {
            panic!("expected human steering")
        };
        close_to([forward, strafe, turn], frame.applied_steer);
    }

    #[test]
    fn crossing_north_records_a_positive_right_turn_and_replays_in_the_same_direction() {
        let elapsed = Duration::from_millis(100);
        let span = 240.0 * elapsed.as_secs_f32();
        for (start, end, sign) in [(10.0, 500.0, 1.0), (500.0, 10.0, -1.0)] {
            let mut interval = begin(TrajectorySource::Human);
            assert!(interval.movement(elapsed, 0.0, 0.0, end - start));
            let frame = interval.finish();
            let LocomotionIntent::Steer { turn, .. } = frame.intent.locomotion else {
                panic!("missing manual turn")
            };
            assert!((turn - sign * 22.0 / span).abs() < 1.0e-6);
            let replay = (start - frame.applied_steer[2] * span).rem_euclid(512.0);
            assert!((replay - end).abs() < 1.0e-4);
        }
    }

    #[test]
    fn mouse_turns_are_bounded_and_the_heading_helper_becomes_applied_steering() {
        assert!(CaptureInterval::begin(step(), TrajectorySource::Human, 0.0).is_none());
        for (delta, expected) in [(120.0, -1.0), (-120.0, 1.0), (3.0, -0.25)] {
            let mut interval =
                CaptureInterval::begin(step(), TrajectorySource::Heuristic, 120.0).unwrap();
            assert!(interval.policy(AgentIntent {
                locomotion: LocomotionIntent::FaceHeading(90.0),
                ..AgentIntent::default()
            }));
            assert!(interval.movement(Duration::from_millis(100), 0.0, 0.0, delta));
            let frame = interval.finish();
            close_to(frame.applied_steer, [0.0, 0.0, expected]);
            let LocomotionIntent::Steer { turn, .. } = frame.intent.locomotion else {
                panic!("expected heading steering")
            };
            assert!((turn - expected).abs() < 1.0e-6);
        }
    }
}
