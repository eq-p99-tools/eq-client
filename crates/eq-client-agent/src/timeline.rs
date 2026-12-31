//! One character's control and causal recording boundaries. Keep this on
//! the simulation thread. The host owns the batch socket and the file writer.
use crate::{
    ActionArbiter, ActionDispatch, ActionOutcome, AgentActionReply, AgentIntent, AgentObservation,
    AgentStepInput, CaptureInterval, CombatRequest, DecisionTracker, HeuristicMeleePolicy,
    LocomotionIntent, RejectionReason, TrajectoryFrame, TrajectorySource,
};
use std::time::Instant;

/// The previous interval closes before the new observation can receive any inputs.
#[must_use]
pub struct Beat {
    /// Identity of this observation, including when a built-in rule consumes the request.
    pub tick_id: u64,
    /// Elapsed clock carried by this observation.
    pub tick_ms: u64,
    /// Complete record to enqueue if recording is enabled.
    pub completed: Option<TrajectoryFrame>,
    /// Fresh policy input. None while recording manual play.
    pub request: Option<AgentStepInput>,
}

/// Per-character control state, independent of rendering and network cadence.
pub struct ControlTimeline {
    agent: u32,
    authority: DecisionTracker,
    gap: bool,
    interval: Option<CaptureInterval>,
    last_recorded: Option<(u64, u64)>,
    consider: crate::heuristic::AutoConsider,
    tick: u64,
    policy: TrajectorySource,
    turn_rate: f32,
    arbiter: ActionArbiter,
    outcomes: Vec<ActionOutcome>,
}

impl ControlTimeline {
    pub(crate) fn awaiting(&mut self, now: Instant, reply: &AgentActionReply) -> bool {
        self.interval.is_some() && self.authority.awaiting(now, reply)
    }

    pub(crate) fn interrupt(&mut self, sink: &mut impl ActionDispatch) {
        self.authority.interrupt();
        sink.drive(LocomotionIntent::Idle);
    }

    /// Start paused with a fresh identity for policy or manual recordings.
    /// Game admission numbers can repeat across processes. Store those in
    /// the observation only. Respawns retain this recording identity.
    ///
    /// # Errors
    /// Propagate a system random source failure instead of reusing an ID.
    pub fn start(
        agent: u32,
        policy: TrajectorySource,
        turn_rate: f32,
    ) -> Result<Option<Self>, getrandom::Error> {
        Ok(Self::new(agent, getrandom::u64()?, policy, turn_rate))
    }

    /// Construct paused. Supply the movement owner's actual heading rate.
    pub(crate) fn new(
        agent: u32,
        session: u64,
        policy: TrajectorySource,
        turn_rate: f32,
    ) -> Option<Self> {
        if !turn_rate.is_finite() || turn_rate <= 0.0 || policy == TrajectorySource::HumanTakeover {
            return None;
        }
        Some(Self {
            agent,
            authority: DecisionTracker::new(agent, session),
            gap: false,
            interval: None,
            last_recorded: None,
            consider: crate::heuristic::AutoConsider::default(),
            tick: 0,
            policy,
            turn_rate,
            arbiter: ActionArbiter::default(),
            outcomes: Vec::new(),
        })
    }

    /// Arm a configured policy once, or request explicit handback after manual input.
    pub fn arm(&mut self, frame_ms: u64) {
        if self.policy != TrajectorySource::Human {
            self.authority.arm();
            self.authority.handback(frame_ms);
        }
    }

    // Switch only between intervals. A recording-only launch cannot acquire
    // control, and an interval already open keeps its original attribution.
    pub(crate) fn begin_setup_defense(&mut self) -> Option<TrajectorySource> {
        if self.interval.is_some() || self.policy == TrajectorySource::Human {
            return None;
        }
        Some(std::mem::replace(
            &mut self.policy,
            TrajectorySource::Heuristic,
        ))
    }

    pub(crate) fn restore_policy(&mut self, policy: TrajectorySource) {
        self.policy = policy;
    }

    pub(crate) fn uses_heuristic(&self) -> bool {
        self.policy == TrajectorySource::Heuristic
    }

    /// Capture the preceding interval before applying input to this observation.
    /// The caller schedules this at 10 Hz and after a mid-interval takeover.
    pub fn beat(&mut self, now: Instant, mut obs: AgentObservation) -> Beat {
        self.gap = false;
        let tick_ms = obs.tick_ms;
        let completed = self.close();
        self.tick += 1;
        obs.action_outcomes.extend_from_slice(&self.outcomes);
        let request = self.authority.step(now, self.tick, obs.clone());
        let source = self.authority.source(self.policy.clone());
        if let Some(mut step) = request
            .clone()
            .or_else(|| self.authority.human_step(self.tick, obs))
        {
            self.outcomes.clear();
            // Busy writes replay the policy's reset flag, but the recorder
            // already crossed the boundary on the missed interval.
            let identity = (step.episode_id, step.control_epoch);
            step.episode_reset = self
                .last_recorded
                .is_none_or(|(episode, _)| episode != step.episode_id);
            step.recurrent_reset = step.episode_reset
                || (step.recurrent_reset
                    && self.last_recorded != Some(identity)
                    && !matches!(source, TrajectorySource::HumanTakeover));
            self.last_recorded = Some(identity);
            self.interval = CaptureInterval::begin(step, source, self.turn_rate);
        }
        Beat {
            tick_id: self.tick,
            tick_ms,
            completed,
            request,
        }
    }

    /// Restore reset flags and record fallback after a busy IPC send.
    pub fn send_failed(&mut self, step: &AgentStepInput) {
        self.authority.send_failed(step);
    }

    /// Revoke before handling any input on this frame. On the first takeover
    /// immediately sample a new observation and call beat before recording
    /// the human input. Further keys in the same interval need no new beat.
    #[must_use]
    pub fn manual_input(&mut self, frame_ms: u64, sink: &mut impl ActionDispatch) -> bool {
        let epoch = self.authority.control_epoch();
        self.authority.manual_input(frame_ms);
        let changed = epoch != self.authority.control_epoch();
        if changed {
            sink.drive(LocomotionIntent::Idle);
        }
        changed
    }

    /// Access the open interval to record actual simulation steps and human presses.
    pub fn capture(&mut self) -> Option<&mut CaptureInterval> {
        self.interval.as_mut()
    }

    /// Keep the same receipts across handback and policy connection changes.
    pub fn arbiter(&mut self) -> &mut ActionArbiter {
        &mut self.arbiter
    }

    /// Deliver each correlated receipt to both its arrival interval and the next observation.
    pub fn outcome(&mut self, outcome: ActionOutcome) {
        if let Some(frame) = &mut self.interval {
            frame.outcome(outcome.clone());
        }
        self.outcomes.push(outcome);
    }

    /// Resolve a matched reply synchronously. No delayed queue survives this call.
    ///
    /// # Errors
    /// A revoked admission or superseded tick refuses the entire decision.
    pub fn reply(
        &mut self,
        now: Instant,
        reply: AgentActionReply,
        live: &AgentObservation,
        sink: &mut impl ActionDispatch,
    ) -> Result<bool, RejectionReason> {
        let Some(frame) = self.interval.as_mut() else {
            return Ok(false);
        };
        if !self.authority.accept(now, reply) {
            return Ok(false);
        }
        let decision = self
            .authority
            .take_discrete(now)
            .ok_or(RejectionReason::ControlRevoked)?;
        let mut intent = AgentIntent {
            locomotion: self.authority.locomotion(now).clone(),
            combat: decision.combat,
            social: decision.social,
        };
        self.authority.applied(LocomotionIntent::Idle);
        // SDK abilities outside the v1 action vocabulary invalidate this
        // training sample. Only the explicit stop may execute. Route it
        // through the ordinary admission checks before rejecting the skill.
        let invalid = intent
            .combat
            .ability
            .is_some_and(|a| !crate::MELEE_ABILITIES.contains(&a));
        if invalid {
            let combat = intent.combat;
            intent = AgentIntent::default();
            intent.combat.auto_attack = combat.auto_attack.filter(|enabled| !enabled);
            intent.combat.ability = combat.ability;
        } else if matches!(self.policy, TrajectorySource::Model(_)) {
            self.consider
                .augment(frame.opening(), live, sink.assisted(), &mut intent);
        }
        let mut dispatch = Validated {
            authority: &mut self.authority,
            sink,
        };
        match self.arbiter.dispatch(
            decision.tick_id,
            frame.opening(),
            live,
            intent.clone(),
            &mut dispatch,
        ) {
            Ok(outcomes) if invalid => {
                self.authority.rejected(decision.tick_id);
                for outcome in outcomes {
                    self.outcome(outcome);
                }
                Err(RejectionReason::AbilityNotReady)
            }
            Ok(outcomes) => {
                // Capture only dispatched ticks, with normalized finite motion.
                // Discrete rejections are still recorded beside their outcomes.
                intent.locomotion = self.authority.locomotion(now).clone();
                let recorded = frame.policy(intent);
                debug_assert!(recorded);
                for outcome in outcomes {
                    self.outcome(outcome);
                }
                Ok(true)
            }
            Err(reason) => {
                self.authority.rejected(decision.tick_id);
                sink.drive(LocomotionIntent::Idle);
                Err(reason)
            }
        }
    }

    pub(crate) fn release_steering(&mut self) {
        self.authority.applied(LocomotionIntent::Idle);
    }

    pub(crate) fn guard_motion(&mut self, through: Instant) -> Option<Instant> {
        self.authority.guard_motion(through)
    }

    /// Read every simulation frame to enforce expiry independently of IPC activity.
    #[must_use]
    pub fn motion(&mut self, now: Instant) -> &LocomotionIntent {
        self.authority.locomotion(now)
    }

    /// Close once at the next beat, shutdown, or before changing episodes.
    #[must_use]
    pub fn close(&mut self) -> Option<TrajectoryFrame> {
        self.interval.take().map(CaptureInterval::finish)
    }

    /// Invalidate unsent input immediately, keeping gameplay receipts intact.
    pub fn disconnect(&mut self, sink: &mut impl ActionDispatch) {
        self.authority.disconnect();
        sink.drive(LocomotionIntent::Idle);
    }

    /// Call when IPC is ready again. Manual ownership survives reconnection.
    pub fn reconnect(&mut self) {
        self.authority.reconnect();
    }

    /// Producer identity, unrelated to the server's per-connection counter.
    #[must_use]
    pub fn session_id(&self) -> u64 {
        self.authority.session_id()
    }

    /// Reject follow-up work from an earlier controller after manual input.
    #[must_use]
    pub fn control_epoch(&self) -> u64 {
        self.authority.control_epoch()
    }

    /// Pass this to the outbox to revoke delayed assists during takeover.
    #[must_use]
    pub fn policy_epoch(&self) -> Option<u64> {
        self.authority.policy_epoch()
    }

    /// One interruption per continuous gap. Admission-local submissions
    /// and their evidence remain live across this recording boundary.
    pub(crate) fn gap(&mut self, sink: &mut impl ActionDispatch) -> Option<TrajectoryFrame> {
        if !self.gap {
            self.gap = true;
            self.authority.new_episode(self.session_id());
        }
        sink.drive(LocomotionIntent::Idle);
        self.close()
    }

    /// Record death without stepping the decision tracker. A terminal point
    /// cannot complete a handback and has no policy reply deadline to miss.
    pub(crate) fn terminal(&mut self, mut obs: AgentObservation) -> TrajectoryFrame {
        self.gap = false;
        self.tick += 1;
        let episode_id = self.authority.episode_id();
        let control_epoch = self.control_epoch();
        let episode_reset = self
            .last_recorded
            .is_none_or(|(prior, _)| prior != episode_id);
        self.last_recorded = Some((episode_id, control_epoch));
        obs.action_outcomes.append(&mut self.outcomes);
        TrajectoryFrame {
            schema_version: obs.schema_version,
            agent_id: self.agent,
            session_id: self.session_id(),
            control_epoch,
            episode_id,
            tick_id: self.tick,
            episode_reset,
            recurrent_reset: episode_reset,
            fallback_tick: false,
            source: self.authority.source(self.policy.clone()),
            obs,
            intent: AgentIntent::default(),
            extra_human_actions: Vec::new(),
            applied_steer: [0.; 3],
            action_outcomes: Vec::new(),
        }
    }

    pub(crate) fn terminal_input(&self, frame: &TrajectoryFrame) -> Option<AgentStepInput> {
        self.authority.terminal_input(frame)
    }

    /// Respawn or zone change within a recording. Start a new timeline
    /// with [`Self::start`] for a new connection.
    #[must_use]
    pub fn new_episode(&mut self, sink: &mut impl ActionDispatch) -> Option<TrajectoryFrame> {
        // Departure and the subsequent admission bracket a single gap.
        // There is no additional episode until an observation is recorded.
        if !self.gap {
            self.authority.new_episode(self.session_id());
        }
        self.gap = true;
        self.arbiter = ActionArbiter::default();
        self.outcomes.clear();
        sink.drive(LocomotionIntent::Idle);
        self.close()
    }
}

struct Validated<'a> {
    authority: &'a mut DecisionTracker,
    sink: &'a mut dyn ActionDispatch,
}
impl ActionDispatch for Validated<'_> {
    fn attack_state(&self) -> Option<bool> {
        self.sink.attack_state()
    }

    fn drive(&mut self, motion: LocomotionIntent) {
        self.authority.applied(motion.clone());
        self.sink.drive(motion);
    }
    fn submit(&mut self, request: CombatRequest) -> Result<u64, RejectionReason> {
        self.sink.submit(request)
    }
}

impl HeuristicMeleePolicy {
    /// Follow exactly the same dispatch path as an IPC decision.
    #[must_use]
    pub fn reply(&mut self, step: &AgentStepInput) -> AgentActionReply {
        AgentActionReply {
            agent_id: step.agent_id,
            session_id: step.session_id,
            control_epoch: step.control_epoch,
            tick_id: step.tick_id,
            policy_version: 0,
            intent: self.decide(step),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{
        ActionOutcomeStage, CombatOverflowAction, CommandEvidence, ConfirmationKind, PostureChoice,
    };
    use std::time::Duration;

    #[derive(Default)]
    struct Sink {
        sent: Vec<CombatRequest>,
        drive: LocomotionIntent,
    }
    impl ActionDispatch for Sink {
        fn drive(&mut self, motion: LocomotionIntent) {
            self.drive = motion;
        }
        fn submit(&mut self, command: CombatRequest) -> Result<u64, RejectionReason> {
            self.sent.push(command);
            Ok(self.sent.len() as u64)
        }
    }

    fn scene(tick_ms: u64) -> AgentObservation {
        let mut obs: AgentObservation =
            serde_json::from_str(include_str!("../fixtures/v1/observation_group.json")).unwrap();
        obs.tick_ms = tick_ms;
        obs.action_outcomes.clear();
        obs
    }

    #[test]
    fn unsupported_skill_cannot_suppress_an_explicit_stop() {
        let t = Instant::now();
        let mut control =
            ControlTimeline::new(1, 2, TrajectorySource::Model("local".into()), 240.0).unwrap();
        control.arm(0);
        let step = control.beat(t, scene(0)).request.unwrap();
        let mut reply = HeuristicMeleePolicy::default().reply(&step);
        reply.intent = AgentIntent::default();
        reply.intent.combat.auto_attack = Some(false);
        reply.intent.combat.ability = Some(crate::Ability::Forage);
        reply.intent.combat.target = Some(crate::TargetAction::Clear);
        let mut sink = Sink::default();
        assert_eq!(
            control.reply(t, reply, &step.obs, &mut sink),
            Err(RejectionReason::AbilityNotReady)
        );
        assert_eq!(sink.sent, [CombatRequest::AttackOff]);
        let frame = control.close().unwrap();
        assert!(frame.fallback_tick);
        assert_eq!(frame.intent, AgentIntent::default());
        assert_eq!(frame.action_outcomes.len(), 2);
        assert_eq!(frame.action_outcomes[0].head, crate::ActionHead::AutoAttack);
        assert_eq!(
            frame.action_outcomes[0].stage,
            ActionOutcomeStage::Sent { command_seq: 1 }
        );
        assert_eq!(frame.action_outcomes[1].head, crate::ActionHead::Ability);
        assert_eq!(
            frame.action_outcomes[1].stage,
            ActionOutcomeStage::Rejected(RejectionReason::AbilityNotReady)
        );
    }

    #[test]
    fn mid_beat_takeover_separates_human_labels_and_preserves_previous_commands() {
        let t = Instant::now();
        let mut control =
            ControlTimeline::new(1, 2, TrajectorySource::Model("local".into()), 240.0).unwrap();
        let mut sink = Sink::default();
        let mut policy = HeuristicMeleePolicy::default();
        control.arm(0);
        let step = control.beat(t, scene(0)).request.unwrap();
        let mut model = policy.reply(&step);
        model.intent = AgentIntent::default();
        model.intent.combat.auto_attack = Some(false);
        model.intent.locomotion = LocomotionIntent::Steer {
            forward: 1.0,
            strafe: 0.0,
            turn: 0.0,
        };
        assert!(control.reply(t, model, &step.obs, &mut sink).unwrap());
        assert_eq!(sink.sent, [CombatRequest::AttackOff]);
        assert_ne!(sink.drive, LocomotionIntent::Idle);
        let t1 = t + Duration::from_millis(100);
        let beat = control.beat(t1, scene(100));
        let first = beat.completed.unwrap();
        assert_eq!(first.obs.tick_ms, 0);
        assert_eq!(
            first.action_outcomes[0].stage,
            ActionOutcomeStage::Sent { command_seq: 1 }
        );
        let old = policy.reply(&beat.request.unwrap());
        assert!(control.manual_input(130, &mut sink));
        assert_eq!(sink.drive, LocomotionIntent::Idle);
        let t2 = t1 + Duration::from_millis(30);
        let human = control.beat(t2, scene(130));
        assert!(human.request.is_none());
        assert!(human.completed.unwrap().fallback_tick);
        assert!(!control.reply(t2, old, &scene(130), &mut sink).unwrap());
        assert!(
            control
                .capture()
                .unwrap()
                .press(CombatOverflowAction::Posture(PostureChoice::Stand), true)
        );
        let result = control
            .arbiter()
            .settle(step.obs.admission_id, 1, CommandEvidence::Attack(false))
            .unwrap();
        control.outcome(result);
        control.arm(130);
        let stale = control.beat(t2, scene(130));
        assert!(stale.request.is_none());
        let label = stale.completed.unwrap();
        assert_eq!(label.source, TrajectorySource::HumanTakeover);
        assert_eq!(label.intent.combat.posture, Some(PostureChoice::Stand));
        assert_eq!(label.action_outcomes[0].origin_tick_id, step.tick_id);
        assert_eq!(
            label.action_outcomes[0].stage,
            ActionOutcomeStage::Confirmed(ConfirmationKind::AttackChanged)
        );
        assert!(!label.fallback_tick);
        let resumed = control
            .beat(t2 + Duration::from_millis(100), scene(230))
            .request
            .unwrap();
        assert_eq!(resumed.episode_id, step.episode_id);
        assert!(resumed.recurrent_reset && !resumed.episode_reset);
        assert_eq!(resumed.control_epoch, step.control_epoch + 2);
        assert_eq!(sink.sent.len(), 1);
    }

    #[test]
    fn a_zone_change_keeps_the_producer_id_and_revokes_the_old_epoch() {
        let mut control = ControlTimeline::new(3, 1234, TrajectorySource::Human, 240.0).unwrap();
        let now = Instant::now();
        let _ = control.beat(now, scene(0));
        let first = control.new_episode(&mut Sink::default()).unwrap();
        let mut next = scene(100);
        next.admission_id += 1;
        let _ = control.beat(now + Duration::from_millis(100), next);
        let second = control.close().unwrap();
        assert_eq!(first.session_id, second.session_id);
        assert_eq!(second.session_id, 1234);
        assert_eq!(second.episode_id, first.episode_id + 1);
        assert_eq!(control.control_epoch(), first.control_epoch + 1);
        assert!(second.episode_reset && second.recurrent_reset);
    }

    #[test]
    fn losing_the_scene_then_entering_a_new_zone_has_one_boundary() {
        let mut control = ControlTimeline::new(3, 1234, TrajectorySource::Human, 240.0).unwrap();
        let now = Instant::now();
        let mut sink = Sink::default();
        let _ = control.beat(now, scene(0));
        let first = control.gap(&mut sink).unwrap();
        assert!(control.new_episode(&mut sink).is_none());
        assert!(control.gap(&mut sink).is_none());
        let mut next = scene(200);
        next.admission_id += 1;
        let _ = control.beat(now + Duration::from_millis(200), next);
        let second = control.close().unwrap();
        assert_eq!(second.episode_id, first.episode_id + 1);
        assert_eq!(second.control_epoch, first.control_epoch + 1);
        assert!(second.episode_reset && second.recurrent_reset);
    }

    #[test]
    fn recording_only_has_no_policy_or_repeated_reset() {
        let mut control = ControlTimeline::new(3, 4, TrajectorySource::Human, 240.0).unwrap();
        control.arm(0);
        let t = Instant::now();
        assert!(control.beat(t, scene(0)).request.is_none());
        let next = control.beat(t + Duration::from_millis(100), scene(100));
        assert!(next.request.is_none());
        let first = next.completed.unwrap();
        assert!(first.episode_reset && first.recurrent_reset);
        assert_eq!(first.source, TrajectorySource::Human);
        let second = control.close().unwrap();
        assert!(!second.episode_reset && !second.recurrent_reset && !second.fallback_tick);
    }

    #[test]
    fn busy_first_step_repeats_reset_on_the_wire_only() {
        let mut control = ControlTimeline::new(3, 4, TrajectorySource::Heuristic, 240.0).unwrap();
        let now = Instant::now();
        control.arm(0);
        let lost = control.beat(now, scene(0)).request.unwrap();
        control.send_failed(&lost);
        let retry = control.beat(now + Duration::from_millis(100), scene(100));
        let first = retry.completed.unwrap();
        assert!(first.episode_reset && first.recurrent_reset && first.fallback_tick);
        let step = retry.request.unwrap();
        assert!(step.episode_reset && step.recurrent_reset && step.prev_tick_fallback);
        let second = control.close().unwrap();
        assert!(!second.episode_reset && !second.recurrent_reset);
    }

    #[test]
    fn revoked_or_malformed_decisions_cannot_poison_the_next_training_sample() {
        let mut control = ControlTimeline::new(3, 4, TrajectorySource::Heuristic, 240.0).unwrap();
        let mut sink = Sink::default();
        let now = Instant::now();
        control.arm(0);
        let mut policy = HeuristicMeleePolicy::default();
        for ms in [0, 100, 200] {
            let at = now + Duration::from_millis(ms);
            let beat = control.beat(at, scene(ms));
            let step = beat.request.unwrap();
            if ms > 0 {
                let previous = beat.completed.unwrap();
                assert!(previous.fallback_tick && step.prev_tick_fallback);
                assert_eq!(previous.intent, AgentIntent::default());
            }
            let mut model = policy.reply(&step);
            model.intent = AgentIntent::default();
            model.intent.locomotion = LocomotionIntent::FaceHeading(f32::NAN);
            let mut live = step.obs.clone();
            if ms == 0 {
                live.admission_id += 1;
            }
            if ms == 100 {
                model.intent.combat.ability = Some(crate::Ability::Tracking);
            }
            let result = control.reply(at, model, &live, &mut sink);
            assert_eq!(result.is_err(), ms < 200);
            assert_eq!(sink.sent, [] as [CombatRequest; 0]);
        }
        let last = control.close().unwrap();
        assert!(!last.fallback_tick);
        assert_eq!(last.intent.locomotion, LocomotionIntent::Idle);
    }

    #[test]
    fn a_busy_handback_preserves_recurrent_reset_and_one_missed_interval() {
        let mut control = ControlTimeline::new(3, 4, TrajectorySource::Heuristic, 240.0).unwrap();
        let mut sink = Sink::default();
        let now = Instant::now();
        control.arm(0);
        let _ = control.beat(now, scene(0));
        assert!(control.manual_input(50, &mut sink));
        let _ = control.beat(now + Duration::from_millis(50), scene(50));
        control.arm(75);
        let lost = control
            .beat(now + Duration::from_millis(100), scene(100))
            .request
            .unwrap();
        control.send_failed(&lost);
        let retry = control.beat(now + Duration::from_millis(200), scene(200));
        assert!(retry.completed.unwrap().fallback_tick);
        let step = retry.request.unwrap();
        assert!(step.recurrent_reset && !step.episode_reset && step.prev_tick_fallback);
        assert_eq!(step.episode_id, lost.episode_id);
    }
}
