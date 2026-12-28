//! Authority and timing for one policy stream per agent. All times come from the
//! host's monotonic clock. Process manual input before polling or dispatching.
//! This module never owns a socket, an EQ command already sent, or a recorder.

use crate::{
    AgentActionReply, AgentObservation, AgentStepInput, CombatIntent, LocomotionIntent,
    SocialAction, TrajectorySource,
};
use std::time::{Duration, Instant};

pub(crate) const DEADLINE: Duration = Duration::from_millis(80);
const MOVEMENT_TTL: Duration = Duration::from_millis(300);
const BATCH_TIMEOUT: Duration = Duration::from_secs(2);

/// One watchdog per inference connection, shared across its agents. A valid
/// batch for a peer keeps the connection alive but cannot refresh our movement.
#[derive(Debug)]
pub struct BatchWatchdog(Instant);

impl BatchWatchdog {
    /// Start a new watchdog at connection or reconnection.
    #[must_use]
    pub fn new(now: Instant) -> Self {
        Self(now)
    }

    /// On timeout the host calls [`DecisionTracker::disconnect`] on every
    /// affected agent, just as on socket close.
    #[must_use]
    pub fn expired(&self, now: Instant) -> bool {
        now.duration_since(self.0) >= BATCH_TIMEOUT
    }

    /// Only call for a validated, correlated batch. A late packet cannot
    /// revive an expired connection. False means disconnect immediately.
    #[must_use]
    pub fn received_valid_batch(&mut self, now: Instant) -> bool {
        if self.expired(now) || now < self.0 {
            return false;
        }
        self.0 = now;
        true
    }
}

/// Combat and social requests live for one decision only. Immediately validate
/// and submit these on the owning thread. Do not buffer them beyond that call.
#[derive(Debug)]
pub struct DiscreteDecision {
    /// Original decision for outcome correlation.
    pub tick_id: u64,
    /// Actor version for rollout accounting.
    pub policy_version: u64,
    /// Independent gameplay heads.
    pub combat: CombatIntent,
    /// Ordered social requests.
    pub social: Vec<SocialAction>,
}

#[derive(Debug, Clone, Copy)]
enum Owner {
    Paused,
    Policy,
    Human(u64),
    Handback(u64),
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Reset {
    Episode,
    Recurrent,
    None,
}

#[derive(Debug, Clone, Copy)]
struct Beat {
    tick: u64,
    sent: Instant,
    waiting: bool,
}

/// Single owner of one agent's unsent decisions. Start paused and arm
/// explicitly. Supply increasing tick IDs across the session, including
/// intervals recorded under manual control.
#[derive(Debug)]
pub struct DecisionTracker {
    agent_id: u32,
    session_id: u64,
    control_epoch: u64,
    episode_id: u64,
    owner: Owner,
    connected: bool,
    reset: Reset,
    latest: Option<Beat>,
    missed: Option<u64>,
    movement: Option<(Instant, LocomotionIntent)>,
    queued: Option<DiscreteDecision>,
}

impl DecisionTracker {
    /// First admission on an established connection.
    #[must_use]
    pub fn new(agent_id: u32, session_id: u64) -> Self {
        Self {
            agent_id,
            session_id,
            control_epoch: 1,
            episode_id: 1,
            owner: Owner::Paused,
            connected: true,
            reset: Reset::Episode,
            latest: None,
            missed: None,
            movement: None,
            queued: None,
        }
    }

    /// Explicit startup authorization. Cannot override manual takeover.
    pub fn arm(&mut self) {
        if matches!(self.owner, Owner::Paused) {
            self.owner = Owner::Policy;
            if self.reset == Reset::None {
                self.reset = Reset::Recurrent;
            }
        }
    }

    /// Current control generation for trajectory recording.
    #[must_use]
    pub fn control_epoch(&self) -> u64 {
        self.control_epoch
    }

    /// Generation permitted to dispatch right now. A reconnect or handback
    /// may leave outstanding receipts but must never replay their commands.
    #[must_use]
    pub fn policy_epoch(&self) -> Option<u64> {
        (self.connected && matches!(self.owner, Owner::Policy)).then_some(self.control_epoch)
    }

    pub(crate) fn rejected(&mut self, tick: u64) {
        if self.latest.is_some_and(|beat| beat.tick == tick) {
            self.missed = Some(tick);
            self.movement = None;
            self.queued = None;
        }
    }

    /// Producer identity shared across zones and distinct from world admission.
    #[must_use]
    pub fn session_id(&self) -> u64 {
        self.session_id
    }

    /// Current episode for trajectory recording.
    #[must_use]
    pub fn episode_id(&self) -> u64 {
        self.episode_id
    }

    /// Use the host's policy label only while the policy owns control.
    #[must_use]
    pub fn source(&self, policy: TrajectorySource) -> TrajectorySource {
        match self.owner {
            Owner::Paused => TrajectorySource::Human,
            Owner::Policy => policy,
            Owner::Human(_) | Owner::Handback(_) => TrajectorySource::HumanTakeover,
        }
    }

    fn revoke(&mut self) {
        self.control_epoch += 1;
        self.latest = None;
        self.queued = None;
        self.movement = None;
    }

    /// Call on each genuine manual input frame, in the observation clock's
    /// millisecond domain. Release agent-held keys immediately in the host.
    pub fn manual_input(&mut self, frame_ms: u64) {
        match self.owner {
            Owner::Paused => {}
            Owner::Policy => {
                self.revoke();
                self.owner = Owner::Human(frame_ms);
                tracing::debug!(target: "eq_agent_control", epoch = self.control_epoch, "Agent takeover");
            }
            Owner::Human(last) | Owner::Handback(last) => {
                self.owner = Owner::Human(last.max(frame_ms));
            }
        }
    }

    /// Only explicit handback can leave manual control. New input cancels
    /// this request, and neither a cached observation nor key release suffices.
    pub fn handback(&mut self, frame_ms: u64) {
        if let Owner::Human(last) = self.owner {
            self.owner = Owner::Handback(last.max(frame_ms));
        }
    }

    /// On socket close or batch timeout, stop immediately. Keep the EQ world
    /// and manual ownership intact. Repeated close notifications are harmless.
    pub fn disconnect(&mut self) {
        if self.connected {
            self.mark_missed();
            self.revoke();
            self.connected = false;
        }
    }

    /// Reopen only after transport reconnection. Never auto-arm or hand back.
    pub fn reconnect(&mut self) {
        if !self.connected {
            self.connected = true;
            self.new_episode(self.session_id);
        }
    }

    /// Respawn, zone change or EQ readmission. Supply the new session ID on
    /// readmission and the existing ID when remaining in the same session.
    pub fn new_episode(&mut self, session_id: u64) {
        self.revoke();
        self.session_id = session_id;
        self.episode_id += 1;
        self.reset = Reset::Episode;
        self.missed = None;
    }

    fn mark_missed(&mut self) {
        if let Some(beat) = &mut self.latest
            && beat.waiting
        {
            self.missed = Some(beat.tick);
            beat.waiting = false;
        }
    }

    /// Issue one policy request at its actual send time. The host schedules
    /// the 10 Hz beat and supplies a fresh observation from the active world.
    pub fn step(
        &mut self,
        now: Instant,
        tick_id: u64,
        obs: AgentObservation,
    ) -> Option<AgentStepInput> {
        if !self.connected
            || self
                .latest
                .is_some_and(|b| tick_id <= b.tick || now < b.sent)
        {
            return None;
        }
        match self.owner {
            Owner::Policy => {}
            Owner::Handback(after) if obs.tick_ms > after => {
                self.revoke();
                self.owner = Owner::Policy;
                tracing::debug!(target: "eq_agent_control", epoch = self.control_epoch, "Agent handback");
                if self.reset == Reset::None {
                    self.reset = Reset::Recurrent;
                }
            }
            _ => return None,
        }
        self.mark_missed();
        let prev_tick_fallback = self.latest.is_some_and(|b| self.missed == Some(b.tick));
        self.latest = Some(Beat {
            tick: tick_id,
            sent: now,
            waiting: true,
        });
        self.queued = None;
        let reset = std::mem::replace(&mut self.reset, Reset::None);
        Some(AgentStepInput {
            agent_id: self.agent_id,
            session_id: self.session_id,
            control_epoch: self.control_epoch,
            episode_id: self.episode_id,
            tick_id,
            episode_reset: reset == Reset::Episode,
            recurrent_reset: reset != Reset::None,
            prev_tick_fallback,
            obs,
        })
    }

    /// Report an unsent step immediately when the batch write was busy.
    /// It cannot receive a reply. Carry the reset to the next fresh input,
    /// never resubmit the missed observation or any actions for it.
    pub fn send_failed(&mut self, step: &AgentStepInput) {
        if step.agent_id != self.agent_id
            || step.session_id != self.session_id
            || step.control_epoch != self.control_epoch
            || !self
                .latest
                .is_some_and(|b| b.tick == step.tick_id && b.waiting)
        {
            return;
        }
        self.mark_missed();
        if step.episode_reset {
            self.reset = Reset::Episode;
        } else if step.recurrent_reset {
            self.reset = Reset::Recurrent;
        }
    }

    /// Start a human interval without creating an outstanding policy request.
    /// Also consumes the initial reset for recording-only sessions.
    pub(crate) fn human_step(
        &mut self,
        tick_id: u64,
        obs: AgentObservation,
    ) -> Option<AgentStepInput> {
        if matches!(self.owner, Owner::Policy) {
            return None;
        }
        let reset = std::mem::replace(&mut self.reset, Reset::None);
        Some(AgentStepInput {
            agent_id: self.agent_id,
            session_id: self.session_id,
            control_epoch: self.control_epoch,
            episode_id: self.episode_id,
            tick_id,
            episode_reset: reset == Reset::Episode,
            recurrent_reset: reset != Reset::None,
            prev_tick_fallback: false,
            obs,
        })
    }

    pub(crate) fn interrupt(&mut self) {
        self.mark_missed();
        self.movement = None;
        self.queued = None;
    }

    // Read the interrupted decision without advancing authority or creating
    // a new deadline. A pending reset means this owner has never reached
    // the service, e.g. a busy write on the first tick after handback.
    pub(crate) fn terminal_input(&self, frame: &crate::TrajectoryFrame) -> Option<AgentStepInput> {
        let previous = self.latest?;
        if self.policy_epoch()? != frame.control_epoch
            || self.agent_id != frame.agent_id
            || self.session_id != frame.session_id
            || self.episode_id != frame.episode_id
            || self.reset != Reset::None
            || previous.waiting
            || previous.tick.checked_add(1) != Some(frame.tick_id)
            || !matches!(frame.source, TrajectorySource::Model(_))
            || !frame.obs.events.contains(&crate::AgentEvent::SelfDied)
        {
            return None;
        }
        Some(AgentStepInput {
            agent_id: frame.agent_id,
            session_id: frame.session_id,
            control_epoch: frame.control_epoch,
            episode_id: frame.episode_id,
            tick_id: frame.tick_id,
            episode_reset: frame.episode_reset,
            recurrent_reset: frame.recurrent_reset,
            prev_tick_fallback: self.missed == Some(previous.tick),
            obs: frame.obs.clone(),
        })
    }

    pub(crate) fn awaiting(&mut self, now: Instant, reply: &AgentActionReply) -> bool {
        self.expire(now);
        self.latest.is_some_and(|beat| {
            beat.waiting
                && now >= beat.sent
                && reply.agent_id == self.agent_id
                && reply.session_id == self.session_id
                && reply.control_epoch == self.control_epoch
                && reply.tick_id == beat.tick
        })
    }

    /// Latch a correlated reply once. Call in arrival order at the receive
    /// boundary, after validating the envelope. The 80 ms boundary is inclusive.
    #[must_use]
    pub fn accept(&mut self, now: Instant, reply: AgentActionReply) -> bool {
        if !self.awaiting(now, &reply) {
            return false;
        }
        if let Some(beat) = &mut self.latest {
            beat.waiting = false;
        }
        self.movement = Some((now, reply.intent.locomotion));
        self.queued = Some(DiscreteDecision {
            tick_id: reply.tick_id,
            policy_version: reply.policy_version,
            combat: reply.intent.combat,
            social: reply.intent.social,
        });
        true
    }

    fn expire(&mut self, now: Instant) {
        if self
            .latest
            .is_some_and(|b| now.duration_since(b.sent) > DEADLINE)
        {
            self.mark_missed();
        }
        if self
            .movement
            .as_ref()
            .is_some_and(|(at, _)| now.duration_since(*at) >= MOVEMENT_TTL)
        {
            self.movement = None;
            self.queued = None;
        }
    }

    /// Hold only movement that remains valid throughout the proposed step.
    /// The horizon is a prediction, not a new reading of the decision clock.
    pub(crate) fn guard_motion(&mut self, through: Instant) -> Option<Instant> {
        self.policy_epoch()?;
        let (at, intent) = self.movement.as_ref()?;
        if *intent == LocomotionIntent::Idle {
            return None;
        }
        let deadline = *at + MOVEMENT_TTL;
        if through >= deadline {
            self.movement = None;
            return None;
        }
        Some(deadline)
    }

    /// Poll every simulation frame, independently of policy or socket activity.
    #[must_use]
    pub fn locomotion(&mut self, now: Instant) -> &LocomotionIntent {
        self.expire(now);
        self.movement
            .as_ref()
            .map_or(&LocomotionIntent::Idle, |(_, value)| value)
    }

    /// Take at most once, immediately before gameplay validation and dispatch.
    pub fn take_discrete(&mut self, now: Instant) -> Option<DiscreteDecision> {
        self.expire(now);
        self.queued.take()
    }

    /// Keep only what passed arbitration without extending the expiry clock.
    pub(crate) fn applied(&mut self, motion: LocomotionIntent) {
        if let Some((_, current)) = &mut self.movement {
            *current = motion;
        }
    }

    /// Last missed ID in this episode. Compare with the frame being flushed.
    /// The next step independently reports that miss in `prev_tick_fallback`.
    #[must_use]
    pub fn fallback_tick(&mut self, now: Instant) -> Option<u64> {
        self.expire(now);
        self.missed
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::AgentIntent;

    fn obs(ms: u64) -> AgentObservation {
        let mut value: AgentObservation =
            serde_json::from_str(include_str!("../fixtures/v1/observation_solo.json")).unwrap();
        value.tick_ms = ms;
        value
    }

    fn reply(step: &AgentStepInput) -> AgentActionReply {
        AgentActionReply {
            agent_id: step.agent_id,
            session_id: step.session_id,
            control_epoch: step.control_epoch,
            tick_id: step.tick_id,
            policy_version: 17,
            intent: AgentIntent {
                locomotion: LocomotionIntent::Steer {
                    forward: 1.0,
                    strafe: 0.0,
                    turn: 0.0,
                },
                combat: CombatIntent {
                    auto_attack: Some(true),
                    ..CombatIntent::default()
                },
                social: vec![SocialAction::GroupDisband],
            },
        }
    }

    fn clock() -> impl Fn(u64) -> Instant {
        let origin = Instant::now();
        move |ms| origin + Duration::from_millis(ms)
    }

    #[test]
    fn motion_guard_tracks_renewals_and_leaves_the_real_reply_clock_alone() {
        let at = clock();
        let mut d = DecisionTracker::new(1, 7);
        d.arm();
        let first = d.step(at(0), 1, obs(0)).unwrap();
        assert!(d.accept(at(13), reply(&first)));
        assert_eq!(d.guard_motion(at(312)), Some(at(313)));
        assert!(d.take_discrete(at(13)).is_some());
        let waiting = d.step(at(200), 2, obs(200)).unwrap();
        // At 270 ms the next simulation step would overrun the old lease.
        // A timely answer to the current decision can still restart steering.
        assert_eq!(d.guard_motion(at(313)), None);
        assert_eq!(d.locomotion(at(270)), &LocomotionIntent::Idle);
        assert!(d.take_discrete(at(270)).is_none());
        assert!(d.accept(at(280), reply(&waiting)));
        assert_eq!(d.guard_motion(at(313)), Some(at(580)));
        assert!(d.take_discrete(at(280)).is_some());
        d.manual_input(281);
        assert!(d.guard_motion(at(580)).is_none());
        assert!(d.policy_epoch().is_none());
        assert!(!d.accept(at(281), reply(&waiting)));
    }

    #[test]
    fn only_the_latest_matching_reply_can_commit_once() {
        let at = clock();
        let mut d = DecisionTracker::new(7, 81);
        assert!(d.step(at(0), 1, obs(0)).is_none());
        d.arm();
        let first = d.step(at(0), 1, obs(0)).unwrap();
        assert!(first.episode_reset && first.recurrent_reset && !first.prev_tick_fallback);
        let good = reply(&first);
        for (agent, session, epoch, tick) in
            [(8, 81, 1, 1), (7, 82, 1, 1), (7, 81, 0, 1), (7, 81, 1, 2)]
        {
            let mut bad = good.clone();
            (bad.agent_id, bad.session_id) = (agent, session);
            (bad.control_epoch, bad.tick_id) = (epoch, tick);
            assert!(!d.accept(at(50), bad));
        }
        assert!(d.accept(at(80), good.clone()));
        assert!(!d.accept(at(80), good.clone()));
        let once = d.take_discrete(at(80)).unwrap();
        assert_eq!((once.tick_id, once.policy_version), (1, 17));
        assert_eq!(once.combat.auto_attack, Some(true));
        assert_eq!(once.social, [SocialAction::GroupDisband]);
        assert!(d.take_discrete(at(80)).is_none());
        assert!(d.step(at(100), 1, obs(100)).is_none());
        let second = d.step(at(100), 2, obs(100)).unwrap();
        assert!(!second.prev_tick_fallback);
        assert!(!d.accept(at(110), good));
        assert!(!d.accept(at(181), reply(&second)));
        assert_eq!(d.fallback_tick(at(181)), Some(2));
        assert!(d.take_discrete(at(181)).is_none());
        let next = d.step(at(200), 3, obs(200)).unwrap();
        assert!(next.prev_tick_fallback);
        assert!(d.accept(at(201), reply(&next)));
        assert!(!d.step(at(300), 4, obs(300)).unwrap().prev_tick_fallback);
        assert!(d.take_discrete(at(300)).is_none());
    }

    #[test]
    fn busy_send_keeps_the_initial_and_handback_resets_until_delivered() {
        let at = clock();
        let mut d = DecisionTracker::new(1, 12);
        d.arm();
        let first = d.step(at(0), 1, obs(0)).unwrap();
        d.send_failed(&first);
        assert!(!d.accept(at(10), reply(&first)));
        assert_eq!(d.fallback_tick(at(10)), Some(1));
        let delivered = d.step(at(100), 2, obs(100)).unwrap();
        assert!(
            delivered.episode_reset && delivered.recurrent_reset && delivered.prev_tick_fallback
        );
        d.send_failed(&first); // Stale callback cannot revoke a newer beat.
        assert!(d.accept(at(105), reply(&delivered)));
        d.send_failed(&delivered);
        assert!(d.take_discrete(at(106)).is_some());
        let next = d.step(at(200), 3, obs(200)).unwrap();
        assert!(!next.episode_reset && !next.recurrent_reset && !next.prev_tick_fallback);

        d.manual_input(220);
        d.handback(225);
        for tick in 4..=5 {
            let ms = tick * 100;
            let missed = d.step(at(ms), tick, obs(ms)).unwrap();
            assert!(!missed.episode_reset && missed.recurrent_reset);
            d.send_failed(&missed);
            assert!(!d.accept(at(ms + 1), reply(&missed)));
        }
        let resumed = d.step(at(600), 6, obs(600)).unwrap();
        assert!(!resumed.episode_reset && resumed.recurrent_reset && resumed.prev_tick_fallback);
        assert_eq!(resumed.episode_id, first.episode_id);
        assert!(d.accept(at(630), reply(&resumed)));
        let later = d.step(at(700), 7, obs(700)).unwrap();
        assert!(!later.episode_reset && !later.recurrent_reset && !later.prev_tick_fallback);
    }

    #[test]
    fn peer_batches_and_missed_beats_cannot_extend_motion() {
        let at = clock();
        let mut link = BatchWatchdog::new(at(0));
        let mut d = DecisionTracker::new(1, 12);
        d.arm();
        let first = d.step(at(0), 1, obs(0)).unwrap();
        assert!(d.accept(at(30), reply(&first)));
        let second = d.step(at(100), 2, obs(100)).unwrap();
        assert!(link.received_valid_batch(at(320)));
        assert_eq!(d.fallback_tick(at(329)), Some(second.tick_id));
        assert_ne!(d.locomotion(at(329)), &LocomotionIntent::Idle);
        assert_eq!(d.locomotion(at(330)), &LocomotionIntent::Idle);
        assert!(!link.expired(at(2319)));
        assert!(link.expired(at(2320)));
        assert!(!link.received_valid_batch(at(2320)));
    }

    #[test]
    fn manual_ownership_requires_explicit_handback_and_new_observation() {
        let at = clock();
        let mut d = DecisionTracker::new(3, 4);
        d.arm();
        let first = d.step(at(0), 1, obs(0)).unwrap();
        assert!(d.accept(at(20), reply(&first)));
        d.manual_input(21);
        assert_eq!(d.locomotion(at(21)), &LocomotionIntent::Idle);
        assert!(d.take_discrete(at(21)).is_none());
        assert_eq!(
            d.source(TrajectorySource::Heuristic),
            TrajectorySource::HumanTakeover
        );
        d.handback(30);
        d.manual_input(31);
        d.arm();
        assert!(d.step(at(500), 6, obs(500)).is_none());
        d.handback(510);
        assert!(d.step(at(600), 7, obs(510)).is_none());
        let resumed = d.step(at(700), 8, obs(700)).unwrap();
        assert_eq!(resumed.control_epoch, first.control_epoch + 2);
        assert_eq!(resumed.episode_id, first.episode_id);
        assert!(resumed.recurrent_reset && !resumed.episode_reset);
        assert_eq!(
            d.source(TrajectorySource::Heuristic),
            TrajectorySource::Heuristic
        );
        d.manual_input(710);
        assert!(!d.accept(at(715), reply(&resumed)));
        assert_eq!(d.locomotion(at(715)), &LocomotionIntent::Idle);
    }

    #[test]
    fn socket_close_and_world_reset_each_revoke_old_authority() {
        let at = clock();
        let mut d = DecisionTracker::new(2, 7);
        d.arm();
        let first = d.step(at(0), 1, obs(0)).unwrap();
        assert!(d.accept(at(5), reply(&first)));
        d.disconnect();
        d.disconnect();
        assert_eq!(d.control_epoch(), first.control_epoch + 1);
        assert!(d.step(at(100), 2, obs(100)).is_none());
        assert!(d.take_discrete(at(100)).is_none());
        assert_eq!(d.locomotion(at(100)), &LocomotionIntent::Idle);
        d.reconnect();
        let fresh = d.step(at(200), 3, obs(200)).unwrap();
        assert_eq!(fresh.control_epoch, first.control_epoch + 2);
        assert_eq!(fresh.episode_id, first.episode_id + 1);
        assert!(fresh.episode_reset && fresh.recurrent_reset && !fresh.prev_tick_fallback);
        assert!(!d.accept(
            at(210),
            AgentActionReply {
                tick_id: 3,
                ..reply(&first)
            }
        ));
        d.new_episode(42);
        let world = d.step(at(220), 3, obs(220)).unwrap();
        assert_eq!(world.episode_id, fresh.episode_id + 1);
        assert_eq!(world.session_id, 42);
        assert!(world.episode_reset && world.recurrent_reset);
        assert!(!d.accept(at(225), reply(&fresh)));
        assert!(d.accept(at(225), reply(&world)));
        d.manual_input(226);
        d.disconnect();
        d.reconnect();
        assert!(d.step(at(300), 4, obs(300)).is_none());
    }
}
