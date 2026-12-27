//! Ordered, single-use policy dispatch. Both observations are trusted Rust
//! projections. The host checks session and control ownership before entry and
//! holds one fresh world view through the synchronous calls below.

use crate::{
    Ability, ActionHead as Head, ActionOutcome, ActionOutcomeStage as Stage, ActorKind, ActorObs,
    AgentIntent, AgentObservation as Obs, ConfirmationKind, FeedbackKind, GoalDirective,
    LocomotionIntent as Motion, MELEE_ABILITIES, PostureChoice, PostureKind,
    RejectionReason as Why, SocialAction, TargetAction,
};

type Key = (u16, u64);
use crate::{CommandEvidence, outcomes::OutcomeTracker};
use std::time::{Duration, Instant};

/// One validated request. Actor keys are (spawn ID, revision). The adapter
/// must preserve the binding all the way to submission.
#[derive(Debug, PartialEq)]
pub enum CombatRequest {
    /// Explicit disable, including a safety stop before an unsafe switch.
    AttackOff,
    /// Enable against this confirmed target only.
    AttackOn(Key),
    /// Skill and required selection. Bind Wound uses the selected player
    /// or self with no selection. Mend is independent of the selection.
    Ability(Ability, Option<Key>),
    /// Stand or sit.
    Posture(PostureChoice),
    /// Change or consider a selection.
    Target(TargetAction),
    /// One group request or literal message.
    Social(SocialAction),
}

/// Synchronous host boundary. Do not defer, retry or reinterpret a request.
pub trait ActionDispatch {
    /// Local attack flag for hosts that apply toggles synchronously.
    fn attack_state(&self) -> Option<bool> {
        None
    }

    /// A confirmed assist for the current target, when one is still valid.
    fn assisted(&self) -> Option<crate::AssistSelection> {
        None
    }

    /// Return a unique admission-local sequence only after outbox submission.
    ///
    /// # Errors
    /// Report a local refusal, including a full queue or changed binding.
    fn submit(&mut self, request: CombatRequest) -> Result<u64, Why>;
    /// Replace the current movement intent, including explicit stops.
    fn drive(&mut self, motion: Motion);
}

/// Evidence from the target request identified by the original command sequence.
#[derive(Clone, Copy, Debug)]
pub enum TargetSettlement {
    /// Authoritative selection including its observed revision, or a clear.
    Selected(Option<Key>),
    /// Definitive negative response.
    Failed(FeedbackKind),
    /// No decisive response. Report once and retain the safety barrier.
    TimedOut,
}

#[derive(Debug)]
struct Pending {
    sent: Instant,
    tick: u64,
    seq: u64,
    change: TargetAction,
}

/// Per-agent arbitration state. Never infer confirmation from a new snapshot:
/// the local selection may be optimistic, and assist can return the old actor.
#[derive(Default, Debug)]
pub struct ActionArbiter {
    outcomes: OutcomeTracker,
    admission: u64,
    latest: Option<u64>,
    pending: Option<Pending>,
    uncertain: bool,
}

impl ActionArbiter {
    /// Whether this admission and command sequence still identify an outstanding
    /// assist. Check this before associating a receipt with an assist result.
    #[must_use]
    pub fn pending_assist(&self, admission: u64, seq: u64) -> bool {
        self.admission == admission
            && self
                .pending
                .as_ref()
                .is_some_and(|p| p.seq == seq && matches!(p.change, TargetAction::Assist { .. }))
    }

    /// Resolve a previously sent command exactly once. Selection and assist
    /// use the stronger live selection check in [`Self::settle_target`].
    #[must_use]
    pub fn settle(
        &mut self,
        admission: u64,
        seq: u64,
        evidence: CommandEvidence,
    ) -> Option<ActionOutcome> {
        if admission != self.admission {
            return None;
        }
        self.outcomes.settle(seq, evidence)
    }

    /// Retire unresolved submissions, including during manual control.
    /// A timed-out target change still requires reconciliation.
    #[must_use]
    pub fn expire(&mut self, now: Instant, timeout: Duration) -> Vec<ActionOutcome> {
        let mut expired = self.outcomes.expire(now, timeout);
        if self
            .pending
            .as_ref()
            .is_some_and(|p| now.saturating_duration_since(p.sent) >= timeout)
            && let Some(p) = self.pending.take()
        {
            self.uncertain = true;
            expired.push(ActionOutcome {
                origin_tick_id: p.tick,
                head: Head::Target,
                stage: Stage::TimedOut,
            });
        }
        expired
    }

    /// Resolve only correlated evidence from this admission. A timeout retires
    /// the sequence but blocks attacks until a fresh explicit Select or Clear
    /// reconciles. Never use an optimistic local selection as evidence.
    #[must_use]
    pub fn settle_target(
        &mut self,
        seq: u64,
        live: &Obs,
        evidence: TargetSettlement,
    ) -> Option<ActionOutcome> {
        if let TargetSettlement::Selected(key) = evidence
            && (live.target.as_ref().map(identity) != key
                || key.is_some_and(|k| actor_in(live, k).is_none()))
        {
            return None;
        }
        self.settle_bound(seq, live.admission_id, evidence)
    }

    // Caller has checked the selection and incarnation on this exact update.
    pub(crate) fn settle_bound(
        &mut self,
        seq: u64,
        admission: u64,
        evidence: TargetSettlement,
    ) -> Option<ActionOutcome> {
        let p = self.pending.as_ref()?;
        if admission != self.admission || p.seq != seq {
            return None;
        }
        let stage = match evidence {
            TargetSettlement::Selected(key) => {
                let matches = match p.change {
                    TargetAction::Select { spawn_id, revision } => {
                        key == Some((spawn_id, revision))
                    }
                    TargetAction::Clear => key.is_none(),
                    TargetAction::Assist { .. } => key.is_some(),
                    TargetAction::Consider { .. } => false,
                };
                if !matches {
                    return None;
                }
                self.uncertain = false;
                Stage::Confirmed(ConfirmationKind::TargetChanged)
            }
            TargetSettlement::Failed(reason) => Stage::Failed(reason),
            TargetSettlement::TimedOut => {
                self.uncertain = true;
                Stage::TimedOut
            }
        };
        let origin_tick_id = p.tick;
        self.pending = None;
        Some(ActionOutcome {
            origin_tick_id,
            head: Head::Target,
            stage,
        })
    }

    /// Dispatch one policy tick in order. Pass the observation used to decide
    /// as source and the latest world projection as live. A changed admission
    /// invalidates any outstanding request, even when spawn numbers repeat.
    ///
    /// # Errors
    /// Refuse superseded decisions and decisions from another admission.
    pub fn dispatch(
        &mut self,
        tick: u64,
        source: &Obs,
        live: &Obs,
        intent: AgentIntent,
        sink: &mut impl ActionDispatch,
    ) -> Result<Vec<ActionOutcome>, Why> {
        if self.admission != live.admission_id {
            *self = Self {
                admission: live.admission_id,
                ..Self::default()
            };
        }
        if source.admission_id != live.admission_id
            || source.zone != live.zone
            || source.self_state.spawn_id != live.self_state.spawn_id
            || source.tick_ms > live.tick_ms
            || self.latest.is_some_and(|last| tick <= last)
        {
            return Err(Why::ControlRevoked);
        }
        self.latest = Some(tick);
        let mut t = Turn {
            outcomes: &mut self.outcomes,
            tick,
            source,
            live,
            sink,
            out: Vec::new(),
        };
        let c = intent.combat;
        // A running attack outlives one decision. Even NoOp cannot keep it
        // aimed at a replaced, newly friendly or no longer authorized actor.
        let off = (c.auto_attack == Some(false)
            || (live.self_state.auto_attack_on && t.opponent(false).is_err()))
        .then(|| t.send(Head::AutoAttack, Ok(CombatRequest::AttackOff)));
        let attacking = live.self_state.auto_attack_on && !matches!(off, Some(Ok(_)));
        let sit = c.posture == Some(PostureChoice::Sit);
        if let Some(posture) = c.posture {
            t.posture(posture, attacking);
        }
        let change = c
            .target
            .filter(|a| !matches!(a, TargetAction::Consider { .. }));
        let barrier = self.pending.is_some() || self.uncertain || change.is_some();
        if let Some(action) = change {
            let request = if self.pending.is_some()
                || (self.uncertain && matches!(action, TargetAction::Assist { .. }))
            {
                Err(Why::TargetPendingConfirmation)
            } else {
                t.change(action, attacking, off.and_then(Result::err), self.uncertain)
            };
            if let Ok(seq) = t.send(Head::Target, request) {
                self.pending = Some(Pending {
                    sent: Instant::now(),
                    tick,
                    seq,
                    change: action,
                });
            }
        }
        let ready = if sit {
            Err(Why::PostureConflict)
        } else if live.self_state.posture != PostureKind::Standing {
            Err(Why::NotStanding)
        } else {
            Ok(())
        };
        let target = ready.and_then(|()| t.opponent(barrier));
        if c.auto_attack == Some(true) && (!attacking || target.is_err()) {
            let _ = t.send(Head::AutoAttack, target.map(CombatRequest::AttackOn));
        }
        if let Some(skill) = c.ability {
            let request = ready.and_then(|()| t.skill(skill, target, barrier));
            let _ = t.send(Head::Ability, request);
        }
        if let Some(action @ TargetAction::Consider { spawn_id, revision }) = c.target {
            let request = t
                .actor((spawn_id, revision))
                .map(|_| CombatRequest::Target(action));
            let _ = t.send(Head::Target, request);
        }
        let motion = if sit {
            Motion::Idle
        } else {
            t.motion(intent.locomotion, barrier, target.ok())
        };
        t.sink.drive(motion);
        for action in intent.social {
            let valid = valid_social(source, live, &action);
            let _ = t.send(
                Head::Social,
                valid
                    .then_some(CombatRequest::Social(action))
                    .ok_or(Why::StaleRevision),
            );
        }
        Ok(t.out)
    }
}

fn identity(actor: &ActorObs) -> Key {
    (actor.spawn_id, actor.revision)
}

// The selection may also appear once among nearby actors. Do not
// resolve a conflicting identity by picking whichever happens to be first.
fn actor_in(obs: &Obs, key: Key) -> Option<&ActorObs> {
    let selected = obs.target.as_ref().filter(|a| a.spawn_id == key.0);
    let mut nearby = obs.nearby.iter().filter(|a| a.spawn_id == key.0);
    let first = nearby.next();
    let actor = selected.or(first)?;
    (key.0 != 0
        && identity(actor) == key
        && nearby.next().is_none()
        && first.is_none_or(|a| identity(a) == key && a.kind == actor.kind))
    .then_some(actor)
}

fn living(actor: &ActorObs) -> bool {
    actor.posture != PostureKind::Dead && actor.hp_pct != Some(0)
}

pub(crate) fn member(obs: &Obs, key: Key) -> bool {
    let mut matching = obs.group.iter().filter(|m| m.spawn_id == Some(key.0));
    let Some(entry) = matching.next() else {
        return false;
    };
    key.0 != 0 && key.1 != 0 && key.0 != obs.self_state.spawn_id && matching.next().is_none()
        && entry.revision == Some(key.1) && entry.hp_pct != Some(0)
        && obs.group.iter().filter(|m| m.roster_index == entry.roster_index).count() == 1
        // Distant members can be absent from the bounded actor list.
        && (!obs.target.iter().chain(&obs.nearby).any(|a| a.spawn_id == key.0)
            || actor_in(obs, key).is_some_and(|a| a.kind == ActorKind::Player && living(a)))
}

// A crowded scene may push the member out of the nearest 24. Position
// still belongs to the same uniquely resolved roster entry in this admission.
pub(crate) fn follow_position(obs: &Obs, key: Key) -> Option<[f32; 3]> {
    if !member(obs, key) {
        return None;
    }
    obs.group
        .iter()
        .find(|m| m.spawn_id == Some(key.0))?
        .pos
        .or_else(|| actor_in(obs, key).map(|a| a.pos))
        .filter(|pos| pos.iter().all(|v| v.is_finite()))
}

fn same_roster(source: &Obs, live: &Obs) -> bool {
    // A change in health or position does not change roster identity.
    source.group.len() == live.group.len()
        && source.group.iter().zip(&live.group).all(|(a, b)| {
            a.roster_index == b.roster_index
                && a.spawn_id == b.spawn_id
                && a.revision == b.revision
                && a.name == b.name
                && a.is_leader == b.is_leader
        })
}

fn valid_social(source: &Obs, live: &Obs, action: &SocialAction) -> bool {
    [source, live].iter().all(|o| social_binding(o, action))
        && match action {
            SocialAction::GroupDisband => same_roster(source, live),
            SocialAction::GroupAccept { .. } | SocialAction::GroupDecline { .. } => {
                source.pending_invite == live.pending_invite
            }
            _ => true,
        }
}

fn social_binding(obs: &Obs, action: &SocialAction) -> bool {
    match *action {
        SocialAction::GroupInvite { spawn_id, revision } => {
            spawn_id != obs.self_state.spawn_id
                && actor_in(obs, (spawn_id, revision))
                    .is_some_and(|a| a.kind == ActorKind::Player && living(a) && !a.is_group_member)
                && !obs.group.iter().any(|m| m.spawn_id == Some(spawn_id))
        }
        SocialAction::GroupAccept { invitation_id }
        | SocialAction::GroupDecline { invitation_id } => obs
            .pending_invite
            .as_ref()
            .is_some_and(|i| i.invitation_id == invitation_id),
        SocialAction::GroupDisband => !obs.group.is_empty(),
        SocialAction::Chat { .. } => true,
    }
}

struct Turn<'a> {
    outcomes: &'a mut OutcomeTracker,
    tick: u64,
    source: &'a Obs,
    live: &'a Obs,
    sink: &'a mut dyn ActionDispatch,
    out: Vec<ActionOutcome>,
}

impl Turn<'_> {
    fn send(&mut self, head: Head, request: Result<CombatRequest, Why>) -> Result<u64, Why> {
        let mut confirmed = None;
        let result = request.and_then(|command| {
            let expected = CommandEvidence::expected(&command);
            let before = self.sink.attack_state();
            let seq = self.sink.submit(command)?;
            // The session never echoes attack toggles. Only a change of
            // the local flag during this exact submission can settle one.
            if let Some(CommandEvidence::Attack(on)) = expected
                && let (Some(previous), Some(current)) = (before, self.sink.attack_state())
            {
                if previous != current && current == on {
                    confirmed = Some(CommandEvidence::Attack(current).stage());
                }
            } else if let Some(expected) = expected {
                self.outcomes.sent(self.tick, seq, head, expected);
            }
            Ok(seq)
        });
        let stage = result.map_or_else(Stage::Rejected, |command_seq| Stage::Sent { command_seq });
        self.out.push(ActionOutcome {
            origin_tick_id: self.tick,
            head,
            stage,
        });
        if let Some(stage) = confirmed {
            self.out.push(ActionOutcome {
                origin_tick_id: self.tick,
                head,
                stage,
            });
        }
        result
    }

    fn posture(&mut self, posture: PostureChoice, attacking: bool) {
        let hit = self
            .live
            .target
            .iter()
            .chain(&self.live.nearby)
            .any(|a| a.combat.is_hitting_me);
        let request = if posture == PostureChoice::Sit && (attacking || hit) {
            Err(Why::InCombat)
        } else if posture == PostureChoice::Sit
            && matches!(self.source.goal, GoalDirective::Rest { .. })
            && !self.goal_current()
        {
            // Rest can end before an incoming attack has a visible source.
            Err(Why::StaleRevision)
        } else {
            Ok(CombatRequest::Posture(posture))
        };
        let _ = self.send(Head::Posture, request);
    }

    fn actor(&self, key: Key) -> Result<&ActorObs, Why> {
        let original = actor_in(self.source, key).ok_or(Why::StaleRevision)?;
        actor_in(self.live, key)
            .filter(|a| original.kind == a.kind)
            .ok_or(Why::StaleRevision)
    }

    fn goal_current(&self) -> bool {
        self.source.goal == self.live.goal
            && match self.live.goal {
                GoalDirective::EngageTarget {
                    spawn_id, revision, ..
                } => self
                    .actor((spawn_id, revision))
                    .is_ok_and(|a| a.kind == ActorKind::Npc && living(a)),
                GoalDirective::AssistMember {
                    member_spawn_id,
                    member_revision,
                    ..
                }
                | GoalDirective::FollowMember {
                    member_spawn_id,
                    member_revision,
                    ..
                } => [self.source, self.live]
                    .iter()
                    .all(|o| member(o, (member_spawn_id, member_revision))),
                _ => true,
            }
    }

    fn authorized(&self, key: Key) -> bool {
        if let GoalDirective::EngageTarget {
            spawn_id, revision, ..
        } = self.live.goal
            && key != (spawn_id, revision)
        {
            return false;
        }
        [self.source, self.live].iter().all(|o| {
            key.0 != o.self_state.spawn_id
                && !o.group.iter().any(|m| m.spawn_id == Some(key.0))
                && actor_in(o, key).is_some_and(|a| {
                    a.attackable
                        && a.combat.goal_authorized
                        && a.kind == ActorKind::Npc
                        && living(a)
                })
        })
    }

    fn change(
        &mut self,
        action: TargetAction,
        attacking: bool,
        rejected_stop: Option<Why>,
        uncertain: bool,
    ) -> Result<CombatRequest, Why> {
        let safe = match action {
            TargetAction::Select { spawn_id, revision } => {
                self.goal_current() && self.authorized((spawn_id, revision))
            }
            _ => false,
        };
        if attacking && (!safe || uncertain || rejected_stop.is_some()) {
            if let Some(why) = rejected_stop {
                return Err(why);
            }
            self.send(Head::AutoAttack, Ok(CombatRequest::AttackOff))?;
        }
        match action {
            TargetAction::Select { spawn_id, revision } => {
                self.actor((spawn_id, revision))?;
            }
            TargetAction::Assist {
                member_spawn_id,
                member_revision,
            } => {
                let requested = (member_spawn_id, member_revision);
                if ![self.source, self.live]
                    .iter()
                    .all(|o| member(o, requested))
                    || self.source.goal != self.live.goal
                    || matches!(self.live.goal, GoalDirective::AssistMember { member_spawn_id: id, member_revision: rev, .. } if requested != (id,rev))
                {
                    return Err(Why::StaleRevision);
                }
            }
            _ => {}
        }
        Ok(CombatRequest::Target(action))
    }

    fn opponent(&self, barrier: bool) -> Result<Key, Why> {
        if barrier {
            return Err(Why::TargetPendingConfirmation);
        }
        let actor = self.live.target.as_ref().ok_or(Why::TargetNotAttackable)?;
        if self.source.target.as_ref().map(identity) != Some(identity(actor)) {
            return Err(Why::StaleRevision);
        }
        self.actor(identity(actor))?;
        if !self.goal_current() {
            return Err(Why::StaleRevision);
        }
        if !self.authorized(identity(actor)) {
            return Err(Why::TargetNotAttackable);
        }
        Ok(identity(actor))
    }

    fn skill(
        &self,
        skill: Ability,
        target: Result<Key, Why>,
        barrier: bool,
    ) -> Result<CombatRequest, Why> {
        if !MELEE_ABILITIES.contains(&skill) {
            return Err(Why::AbilityNotReady);
        }
        let bound = match skill {
            Ability::Mend => None,
            Ability::BindWound if barrier => return Err(Why::TargetPendingConfirmation),
            Ability::BindWound => {
                let selected = self.live.target.as_ref().map(identity);
                if self.source.target.as_ref().map(identity) != selected {
                    return Err(Why::StaleRevision);
                }
                if let Some(key) = selected {
                    let actor = self.actor(key)?;
                    if actor.kind != ActorKind::Player || !living(actor) {
                        return Err(Why::TargetNotAttackable);
                    }
                }
                selected
            }
            _ => Some(target?),
        };
        let me = &self.live.self_state;
        if me.status.stunned
            || me.status.unconscious
            || !me
                .abilities
                .iter()
                .any(|s| s.ability == skill && s.has_skill && s.ready && s.remaining_ms == 0)
        {
            return Err(Why::AbilityNotReady);
        }
        if skill.at_target()
            && !self
                .live
                .target
                .as_ref()
                .is_some_and(|a| a.combat.in_melee_range)
        {
            return Err(Why::OutOfMeleeRange);
        }
        Ok(CombatRequest::Ability(skill, bound))
    }

    fn motion(&self, motion: Motion, barrier: bool, opponent: Option<Key>) -> Motion {
        let me = &self.live.self_state;
        if me.posture != PostureKind::Standing
            || me.status.stunned
            || me.status.unconscious
            || !self.goal_current()
        {
            return Motion::Idle;
        }
        match motion {
            Motion::Steer {
                forward,
                strafe,
                turn,
            } if [forward, strafe, turn].into_iter().all(f32::is_finite) => Motion::Steer {
                forward: forward.clamp(-1., 1.),
                strafe: strafe.clamp(-1., 1.),
                turn: turn.clamp(-1., 1.),
            },
            Motion::FaceHeading(h) if h.is_finite() => Motion::FaceHeading(h.rem_euclid(512.)),
            Motion::NavigateTo {
                x,
                y,
                z,
                stop_radius,
            } if stop_radius >= 0. && [x, y, z, stop_radius].into_iter().all(f32::is_finite) => {
                motion
            }
            Motion::StickTarget {
                spawn_id,
                revision,
                desired_range,
                ..
            } if !barrier
                && desired_range.is_finite()
                && desired_range >= 0.
                && (opponent == Some((spawn_id, revision))
                    || self.follows((spawn_id, revision))) =>
            {
                motion
            }
            _ => Motion::Idle,
        }
    }

    fn follows(&self, key: Key) -> bool {
        // Follow is the sole non-combat pursuit. It does not require
        // changing the player's selection to the member being followed.
        if let GoalDirective::FollowMember {
            member_spawn_id,
            member_revision,
            ..
        } = self.live.goal
            && key == (member_spawn_id, member_revision)
        {
            return follow_position(self.source, key).is_some()
                && follow_position(self.live, key).is_some()
                && self.source.target.as_ref().map(identity)
                    == self.live.target.as_ref().map(identity);
        }
        false
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use CombatRequest::{Ability as Skill, AttackOff, AttackOn, Target};
    use TargetSettlement::{Failed, Selected, TimedOut};

    #[derive(Default)]
    struct Log {
        sent: Vec<CombatRequest>,
        motion: Motion,
        fail_off: bool,
    }

    impl ActionDispatch for Log {
        fn submit(&mut self, request: CombatRequest) -> Result<u64, Why> {
            if self.fail_off && request == AttackOff {
                return Err(Why::QueueFull);
            }
            self.sent.push(request);
            Ok(self.sent.len() as u64)
        }
        fn drive(&mut self, motion: Motion) {
            self.motion = motion;
        }
    }

    fn scene() -> (ActionArbiter, Log, Obs, AgentIntent) {
        let mut o: Obs =
            serde_json::from_str(include_str!("../fixtures/v1/observation_group.json")).unwrap();
        let kick = &mut o.self_state.abilities[0];
        kick.ready = true;
        kick.remaining_ms = 0;
        let mut intent = AgentIntent::default();
        intent.combat.auto_attack = Some(true);
        intent.combat.ability = Some(Ability::Kick);
        intent.locomotion = Motion::StickTarget {
            spawn_id: 91,
            revision: 12,
            desired_range: 4.0,
            behind: false,
        };
        (ActionArbiter::default(), Log::default(), o, intent)
    }

    #[test]
    fn an_available_taunt_still_requires_melee_reach() {
        let (mut arb, mut log, mut obs, mut intent) = scene();
        let taunt = obs
            .self_state
            .abilities
            .iter_mut()
            .find(|s| s.ability == Ability::Taunt)
            .unwrap();
        taunt.ready = true;
        taunt.has_skill = true;
        taunt.remaining_ms = 0;
        intent.combat.ability = Some(Ability::Taunt);
        obs.target.as_mut().unwrap().combat.in_melee_range = false;
        let out = arb.dispatch(1, &obs, &obs, intent, &mut log).unwrap();
        assert!(refused(&out, Head::Ability, Why::OutOfMeleeRange));
        assert_eq!(log.sent, [] as [CombatRequest; 0]);
    }

    #[test]
    fn late_evidence_is_bound_to_submission_and_survives_manual_control() {
        let (mut arb, mut log, mut obs, intent) = scene();
        obs.self_state.auto_attack_on = false;
        let id = obs.admission_id;
        let out = arb.dispatch(41, &obs, &obs, intent, &mut log).unwrap();
        assert_eq!(out[1].stage, Stage::Sent { command_seq: 2 });
        // Subsequent human activity cannot reattribute either command.
        let hit = CommandEvidence::Ability(Ability::Kick, Some((91, 12)));
        assert!(arb.settle(id + 1, 2, hit).is_none());
        assert!(arb.settle(id, 1, hit).is_none());
        assert!(
            arb.settle(
                id,
                2,
                CommandEvidence::Ability(Ability::Kick, Some((91, 13)))
            )
            .is_none()
        );
        assert_eq!(
            arb.settle(id, 2, hit),
            Some(ActionOutcome {
                origin_tick_id: 41,
                head: Head::Ability,
                stage: Stage::Confirmed(ConfirmationKind::AbilityStarted),
            })
        );
        assert!(arb.settle(id, 2, hit).is_none());
        let failure = FeedbackKind::TargetDead;
        assert_eq!(
            arb.settle(id, 1, CommandEvidence::Failed(failure))
                .unwrap()
                .stage,
            Stage::Failed(failure)
        );
        assert_eq!(
            arb.expire(Instant::now(), Duration::ZERO),
            [] as [ActionOutcome; 0]
        );
    }

    #[test]
    fn expiry_is_final_and_releases_no_uncertain_target() {
        let (mut arb, mut log, obs, attack) = scene();
        let mut intent = attack.clone();
        intent.combat.target = Some(TargetAction::Clear);
        arb.dispatch(3, &obs, &obs, intent, &mut log).unwrap();
        let now = Instant::now();
        let wait = Duration::from_secs(5);
        assert_eq!(arb.expire(now, wait), [] as [ActionOutcome; 0]);
        let expired = arb.expire(now + wait, wait);
        assert_eq!(expired.len(), 2);
        assert!(
            expired
                .iter()
                .all(|o| o.origin_tick_id == 3 && o.stage == Stage::TimedOut)
        );
        assert!(
            arb.settle(obs.admission_id, 1, CommandEvidence::Attack(false))
                .is_none()
        );
        assert!(arb.settle_target(2, &obs, Selected(None)).is_none());
        let out = arb.dispatch(4, &obs, &obs, attack, &mut log).unwrap();
        assert!(refused(&out, Head::Ability, Why::TargetPendingConfirmation));
    }

    fn refused(out: &[ActionOutcome], head: Head, why: Why) -> bool {
        out.iter()
            .any(|o| o.head == head && o.stage == Stage::Rejected(why))
    }

    #[test]
    fn assist_waits_for_correlated_selection_then_requires_a_new_decision() {
        let (mut arb, mut log, old, attack) = scene();
        let assist = TargetAction::Assist {
            member_spawn_id: 8,
            member_revision: 3,
        };
        let mut switch = attack.clone();
        switch.combat.target = Some(assist);
        let out = arb.dispatch(1, &old, &old, switch, &mut log).unwrap();
        assert_eq!(log.sent, [AttackOff, Target(assist)]);
        assert_eq!(log.motion, Motion::Idle);
        for h in [Head::AutoAttack, Head::Ability] {
            assert!(refused(&out, h, Why::TargetPendingConfirmation));
        }
        let mut new = old.clone();
        new.self_state.auto_attack_on = false;
        new.target.as_mut().unwrap().revision = 13;
        new.nearby[1].revision = 13;
        let key = Some((91, 13));
        assert!(arb.settle_target(9, &new, Selected(key)).is_none());
        assert!(arb.settle_target(2, &old, Selected(key)).is_none());
        let out = arb
            .dispatch(2, &new, &new, attack.clone(), &mut log)
            .unwrap();
        assert!(refused(&out, Head::Ability, Why::TargetPendingConfirmation));
        let mut stop = attack.clone();
        stop.combat.auto_attack = Some(false);
        arb.dispatch(3, &new, &new, stop, &mut log).unwrap();
        assert_eq!(log.sent, [AttackOff, Target(assist), AttackOff]);
        let confirmed = arb.settle_target(2, &new, Selected(key)).unwrap();
        assert_eq!(confirmed.origin_tick_id, 1);
        assert_eq!(
            confirmed.stage,
            Stage::Confirmed(ConfirmationKind::TargetChanged)
        );
        let out = arb
            .dispatch(4, &old, &new, attack.clone(), &mut log)
            .unwrap();
        assert!(refused(&out, Head::Ability, Why::StaleRevision));
        assert_eq!(log.motion, Motion::Idle);
        arb.dispatch(5, &new, &new, attack, &mut log).unwrap();
        assert_eq!(
            log.sent[3..],
            [AttackOn((91, 13)), Skill(Ability::Kick, key)]
        );
    }

    #[test]
    fn stop_failure_never_submits_clear_and_timeout_does_not_unlock_attacks() {
        let (mut arb, mut log, mut o, attack) = scene();
        let mut clear = attack.clone();
        clear.combat.target = Some(TargetAction::Clear);
        log.fail_off = true;
        let out = arb.dispatch(1, &o, &o, clear.clone(), &mut log).unwrap();
        assert!(refused(&out, Head::Target, Why::QueueFull));
        assert!(refused(&out, Head::AutoAttack, Why::QueueFull));
        log.fail_off = false;
        arb.dispatch(2, &o, &o, clear, &mut log).unwrap();
        assert_eq!(log.sent, [AttackOff, Target(TargetAction::Clear)]);
        assert_eq!(
            arb.settle_target(2, &o, TimedOut).unwrap().stage,
            Stage::TimedOut
        );
        assert!(arb.settle_target(2, &o, TimedOut).is_none());
        let out = arb.dispatch(3, &o, &o, attack.clone(), &mut log).unwrap();
        assert!(refused(&out, Head::Ability, Why::TargetPendingConfirmation));
        o.admission_id += 1;
        arb.dispatch(1, &o, &o, attack, &mut log).unwrap();
        assert_eq!(log.sent[2], Skill(Ability::Kick, Some((91, 12))));
        assert!(
            arb.settle_target(2, &o, Failed(FeedbackKind::TargetDead))
                .is_none()
        );
    }

    #[test]
    fn unanswered_assist_recovers_only_with_a_new_confirmed_choice() {
        let (mut arb, mut log, mut old, attack) = scene();
        let mut switch = attack.clone();
        switch.combat.target = Some(TargetAction::Assist {
            member_spawn_id: 8,
            member_revision: 3,
        });
        arb.dispatch(1, &old, &old, switch.clone(), &mut log)
            .unwrap();
        assert_eq!(
            arb.settle_target(2, &old, TimedOut).unwrap().origin_tick_id,
            1
        );
        let out = arb
            .dispatch(2, &old, &old, switch.clone(), &mut log)
            .unwrap();
        assert!(refused(&out, Head::Target, Why::TargetPendingConfirmation));
        let select = TargetAction::Select {
            spawn_id: 91,
            revision: 12,
        };
        switch.combat.target = Some(select);
        arb.dispatch(3, &old, &old, switch.clone(), &mut log)
            .unwrap();
        assert_eq!(log.sent[2..], [AttackOff, Target(select)]);
        assert!(
            arb.settle_target(4, &old, Failed(FeedbackKind::CannotSeeTarget))
                .is_some()
        );
        old.self_state.auto_attack_on = false;
        let out = arb
            .dispatch(4, &old, &old, attack.clone(), &mut log)
            .unwrap();
        assert!(refused(
            &out,
            Head::AutoAttack,
            Why::TargetPendingConfirmation
        ));
        arb.dispatch(5, &old, &old, switch, &mut log).unwrap();
        let key = Some((91, 12));
        assert!(arb.settle_target(2, &old, Selected(key)).is_none());
        let out = arb
            .dispatch(6, &old, &old, attack.clone(), &mut log)
            .unwrap();
        assert!(refused(&out, Head::Ability, Why::TargetPendingConfirmation));
        assert_eq!(
            arb.settle_target(5, &old, Selected(key))
                .unwrap()
                .origin_tick_id,
            5
        );
        let mut late = old.clone();
        late.target.as_mut().unwrap().revision += 1;
        let out = arb
            .dispatch(7, &old, &late, attack.clone(), &mut log)
            .unwrap();
        assert!(refused(&out, Head::AutoAttack, Why::StaleRevision));
        arb.dispatch(8, &old, &old, attack, &mut log).unwrap();
        assert_eq!(
            log.sent[5..],
            [AttackOn((91, 12)), Skill(Ability::Kick, key)]
        );
    }

    #[test]
    fn an_active_attack_stops_when_the_live_opponent_loses_authorization() {
        let (mut arb, mut log, source, _) = scene();
        assert!(source.self_state.auto_attack_on);
        let idle = AgentIntent::default();
        assert_eq!(
            arb.dispatch(1, &source, &source, idle.clone(), &mut log)
                .unwrap(),
            [] as [ActionOutcome; 0]
        );
        for case in 0..5 {
            let mut live = source.clone();
            match case {
                0 => live.target.as_mut().unwrap().attackable = false,
                1 => live.target.as_mut().unwrap().combat.goal_authorized = false,
                2 => live.target = None,
                3 => {
                    live.target.as_mut().unwrap().revision += 1;
                    live.nearby[1].revision += 1;
                }
                _ => live.group.clear(),
            }
            let out = arb
                .dispatch(case + 2, &source, &live, idle.clone(), &mut log)
                .unwrap();
            assert_eq!(log.sent.last(), Some(&AttackOff));
            assert_eq!(out[0].head, Head::AutoAttack);
            assert_eq!(
                out[0].stage,
                Stage::Sent {
                    command_seq: case + 1
                }
            );
            live.self_state.auto_attack_on = false;
            let mut separate = ActionArbiter::default();
            assert_eq!(
                separate
                    .dispatch(1, &source, &live, idle.clone(), &mut log)
                    .unwrap(),
                [] as [ActionOutcome; 0]
            );
        }
    }

    #[test]
    fn a_refused_safety_stop_blocks_retargeting_even_to_a_safe_actor() {
        let (mut arb, mut log, mut obs, _) = scene();
        obs.target = None;
        let mut intent = AgentIntent::default();
        intent.combat.target = Some(TargetAction::Select {
            spawn_id: 91,
            revision: 12,
        });
        log.fail_off = true;
        let out = arb.dispatch(1, &obs, &obs, intent, &mut log).unwrap();
        assert!(refused(&out, Head::AutoAttack, Why::QueueFull));
        assert!(refused(&out, Head::Target, Why::QueueFull));
        assert_eq!(log.sent, [] as [CombatRequest; 0]);
    }

    #[test]
    fn safe_select_needs_no_stop_and_definitive_failure_removes_barrier() {
        let (mut arb, mut log, o, mut intent) = scene();
        let select = TargetAction::Select {
            spawn_id: 91,
            revision: 12,
        };
        intent.combat.target = Some(select);
        arb.dispatch(1, &o, &o, intent.clone(), &mut log).unwrap();
        assert_eq!(log.sent, [Target(select)]);
        let failure = Failed(FeedbackKind::CannotSeeTarget);
        assert!(arb.settle_target(1, &o, failure).is_some());
        assert!(arb.settle_target(1, &o, failure).is_none());
        let consider = TargetAction::Consider {
            spawn_id: 91,
            revision: 12,
        };
        intent.combat.target = Some(consider);
        arb.dispatch(2, &o, &o, intent, &mut log).unwrap();
        assert_eq!(
            log.sent[1..],
            [Skill(Ability::Kick, Some((91, 12))), Target(consider)]
        );
    }

    #[test]
    fn an_interrupted_rest_cannot_submit_a_late_sit() {
        let (mut arb, mut log, mut live, _) = scene();
        live.self_state.auto_attack_on = false;
        live.target = None;
        live.nearby.clear();
        let mut resting = live.clone();
        resting.goal = GoalDirective::Rest { target_hp_pct: 90 };
        let mut intent = AgentIntent::default();
        intent.combat.posture = Some(PostureChoice::Sit);
        let out = arb
            .dispatch(1, &resting, &live, intent.clone(), &mut log)
            .unwrap();
        assert!(refused(&out, Head::Posture, Why::StaleRevision));
        assert_eq!(log.sent, [] as [CombatRequest; 0]);
        arb.dispatch(2, &resting, &resting, intent, &mut log)
            .unwrap();
        assert_eq!(log.sent, [CombatRequest::Posture(PostureChoice::Sit)]);
    }

    #[test]
    fn posture_and_current_facts_override_the_requested_combination() {
        let (mut arb, mut log, o, mut intent) = scene();
        intent.combat.posture = Some(PostureChoice::Sit);
        let out = arb.dispatch(1, &o, &o, intent.clone(), &mut log).unwrap();
        assert!(refused(&out, Head::Posture, Why::InCombat));
        assert!(refused(&out, Head::Ability, Why::PostureConflict));
        assert_eq!(log.motion, Motion::Idle);
        intent.combat.auto_attack = Some(false);
        arb.dispatch(2, &o, &o, intent.clone(), &mut log).unwrap();
        assert_eq!(
            log.sent,
            [AttackOff, CombatRequest::Posture(PostureChoice::Sit)]
        );
        let mut live = o.clone();
        live.self_state.posture = PostureKind::Sitting;
        intent.combat.posture = Some(PostureChoice::Stand);
        intent.combat.auto_attack = Some(true);
        let out = arb
            .dispatch(3, &o, &live, intent.clone(), &mut log)
            .unwrap();
        assert!(refused(&out, Head::Ability, Why::NotStanding));
        intent.combat.posture = None;
        live.self_state.posture = PostureKind::Standing;
        live.target.as_mut().unwrap().combat.in_melee_range = false;
        let out = arb
            .dispatch(4, &o, &live, intent.clone(), &mut log)
            .unwrap();
        assert!(refused(&out, Head::Ability, Why::OutOfMeleeRange));
        assert_eq!(
            arb.dispatch(4, &o, &live, intent, &mut log),
            Err(Why::ControlRevoked)
        );
    }

    fn drive(source: &Obs, live: &Obs, locomotion: Motion) -> Motion {
        let mut log = Log {
            motion: Motion::FaceHeading(1.),
            ..Log::default()
        };
        let intent = AgentIntent {
            locomotion,
            ..AgentIntent::default()
        };
        ActionArbiter::default()
            .dispatch(1, source, live, intent, &mut log)
            .unwrap();
        assert_eq!(log.sent, [] as [CombatRequest; 0]);
        log.motion
    }

    #[test]
    fn untrusted_axes_are_clamped_and_invalid_motion_releases_previous_input() {
        let (_, _, obs, intent) = scene();
        let apply = |m| drive(&obs, &obs, m);
        let steer = |forward, strafe, turn| Motion::Steer {
            forward,
            strafe,
            turn,
        };
        let navigate = |x, y, z, stop_radius| Motion::NavigateTo {
            x,
            y,
            z,
            stop_radius,
        };
        assert_eq!(apply(steer(-9., 0.25, f32::MAX)), steer(-1., 0.25, 1.));
        assert_eq!(apply(steer(2., -3., -2.)), steer(1., -1., -1.));
        assert_eq!(apply(Motion::FaceHeading(-4.)), Motion::FaceHeading(508.));
        assert_eq!(apply(navigate(-5., 3., 0., 0.)), navigate(-5., 3., 0., 0.));
        assert_eq!(apply(intent.locomotion.clone()), intent.locomotion);
        for bad in [f32::NAN, f32::INFINITY, f32::NEG_INFINITY] {
            for motion in [
                steer(bad, 1., 0.),
                steer(1., bad, 0.),
                steer(1., 0., bad),
                Motion::FaceHeading(bad),
                navigate(bad, 0., 1., 3.),
                navigate(1., bad, 2., 3.),
                navigate(1., 2., bad, 3.),
            ] {
                assert_eq!(apply(motion), Motion::Idle);
            }
        }
        for bad in [-0.1, f32::NAN, f32::INFINITY, f32::NEG_INFINITY] {
            assert_eq!(apply(navigate(0., 0., 0., bad)), Motion::Idle);
            let stick = Motion::StickTarget {
                spawn_id: 91,
                revision: 12,
                desired_range: bad,
                behind: false,
            };
            assert_eq!(apply(stick), Motion::Idle);
        }
    }

    #[test]
    fn only_the_selected_opponent_or_pinned_follow_member_can_be_pursued() {
        let (_, _, mut obs, intent) = scene();
        obs.self_state.auto_attack_on = false;
        let stick = Motion::StickTarget {
            spawn_id: 8,
            revision: 3,
            desired_range: 4.,
            behind: false,
        };
        assert_eq!(drive(&obs, &obs, stick.clone()), Motion::Idle);
        let mut live = obs.clone();
        live.target.as_mut().unwrap().combat.goal_authorized = false;
        assert_eq!(drive(&obs, &live, intent.locomotion.clone()), Motion::Idle);
        obs.target = None;
        assert_eq!(drive(&obs, &obs, intent.locomotion), Motion::Idle);
        obs.goal = GoalDirective::FollowMember {
            member_spawn_id: 8,
            member_revision: 3,
            distance: 4.,
        };
        assert_eq!(drive(&obs, &obs, stick.clone()), stick);
        let mut live = obs.clone();
        live.group[0].revision = Some(4);
        assert_eq!(drive(&obs, &live, stick.clone()), Motion::Idle);
        live = obs.clone();
        live.self_state.status.stunned = true;
        assert_eq!(drive(&obs, &live, stick), Motion::Idle);
    }

    #[test]
    fn follow_can_cross_the_nearby_cutoff_but_never_lose_its_binding() {
        let (_, _, mut before, _) = scene();
        before.self_state.auto_attack_on = false;
        before.goal = GoalDirective::FollowMember {
            member_spawn_id: 8,
            member_revision: 3,
            distance: 4.,
        };
        let stick = Motion::StickTarget {
            spawn_id: 8,
            revision: 3,
            desired_range: 4.,
            behind: false,
        };
        let mut crowded = before.clone();
        crowded.nearby.retain(|a| a.spawn_id != 8);
        crowded.group[0].pos = Some([0., 35., 0.]);
        for (source, live) in [
            (&before, &crowded),
            (&crowded, &crowded),
            (&crowded, &before),
        ] {
            assert_eq!(drive(source, live, stick.clone()), stick);
        }
        let mut stale = crowded.clone();
        stale.group[0].revision = Some(4);
        let mut absent = crowded.clone();
        absent.group[0].pos = None;
        let mut invalid = crowded.clone();
        invalid.group[0].pos = Some([0., f32::NAN, 0.]);
        let mut duplicate = crowded.clone();
        duplicate.group.push(crowded.group[0].clone());
        let mut conflict = before;
        conflict.nearby[0].revision += 1;
        for other in [stale, absent, invalid, duplicate, conflict] {
            assert_eq!(drive(&crowded, &other, stick.clone()), Motion::Idle);
            assert_eq!(drive(&other, &crowded, stick.clone()), Motion::Idle);
        }
    }

    #[test]
    fn conflicting_actor_copies_or_ambiguous_rosters_cannot_authorize_combat() {
        let (_, _, mut source, mut intent) = scene();
        source.self_state.auto_attack_on = false;
        intent.combat.target = Some(TargetAction::Consider {
            spawn_id: 91,
            revision: 12,
        });
        let mut conflict = source.clone();
        conflict.nearby[1].revision += 1;
        let mut duplicate = source.clone();
        duplicate.group[1].spawn_id = Some(8);
        for (from, to) in [(&conflict, &source), (&source, &conflict)] {
            let mut log = Log::default();
            let out = ActionArbiter::default()
                .dispatch(1, from, to, intent.clone(), &mut log)
                .unwrap();
            for head in [Head::Target, Head::AutoAttack, Head::Ability] {
                assert!(refused(&out, head, Why::StaleRevision));
            }
            assert_eq!(log.sent, [] as [CombatRequest; 0]);
            assert_eq!(log.motion, Motion::Idle);
        }
        let mut log = Log::default();
        intent.combat.target = None;
        let out = ActionArbiter::default()
            .dispatch(1, &source, &duplicate, intent.clone(), &mut log)
            .unwrap();
        assert!(refused(&out, Head::AutoAttack, Why::StaleRevision));
        assert_eq!(log.motion, Motion::Idle);
        intent.combat.target = Some(TargetAction::Assist {
            member_spawn_id: 8,
            member_revision: 3,
        });
        intent.social.push(SocialAction::GroupDisband);
        let out = ActionArbiter::default()
            .dispatch(2, &source, &duplicate, intent, &mut log)
            .unwrap();
        assert!(refused(&out, Head::Target, Why::StaleRevision));
        assert!(refused(&out, Head::Social, Why::StaleRevision));
        assert_eq!(log.sent, [] as [CombatRequest; 0]);
    }

    #[test]
    fn bandage_requires_a_player_or_an_unchanged_empty_selection() {
        let (mut arb, mut log, mut obs, _) = scene();
        obs.self_state.auto_attack_on = false;
        obs.self_state
            .abilities
            .iter_mut()
            .find(|s| s.ability == Ability::BindWound)
            .unwrap()
            .ready = true;
        let mut intent = AgentIntent::default();
        intent.combat.ability = Some(Ability::BindWound);
        let out = arb
            .dispatch(1, &obs, &obs, intent.clone(), &mut log)
            .unwrap();
        assert!(refused(&out, Head::Ability, Why::TargetNotAttackable));
        obs.target = Some(obs.nearby[0].clone());
        arb.dispatch(2, &obs, &obs, intent.clone(), &mut log)
            .unwrap();
        let mut cleared = obs.clone();
        cleared.target = None;
        let out = arb
            .dispatch(3, &obs, &cleared, intent.clone(), &mut log)
            .unwrap();
        assert!(refused(&out, Head::Ability, Why::StaleRevision));
        arb.dispatch(4, &cleared, &cleared, intent, &mut log)
            .unwrap();
        assert_eq!(
            log.sent,
            [
                Skill(Ability::BindWound, Some((8, 3))),
                Skill(Ability::BindWound, None)
            ]
        );
    }

    #[test]
    fn pending_assist_belongs_to_one_sequence_until_it_expires() {
        let (mut arb, mut log, obs, mut intent) = scene();
        intent.combat.target = Some(TargetAction::Assist {
            member_spawn_id: 8,
            member_revision: 3,
        });
        arb.dispatch(1, &obs, &obs, intent, &mut log).unwrap();
        let admission = obs.admission_id;
        assert!(!arb.pending_assist(admission, 1)); // safety stop
        assert!(!arb.pending_assist(admission + 1, 2));
        assert!(arb.pending_assist(admission, 2));
        assert_eq!(arb.expire(Instant::now(), Duration::ZERO).len(), 2);
        assert!(!arb.pending_assist(admission, 2));
    }

    #[test]
    fn a_replayed_tick_or_another_admission_never_resubmits_a_social_action() {
        let (mut arb, mut log, mut source, _) = scene();
        let action = SocialAction::GroupAccept { invitation_id: 41 };
        let intent = AgentIntent {
            social: vec![action.clone()],
            ..AgentIntent::default()
        };
        source.self_state.auto_attack_on = false;
        source.group.clear();
        source.pending_invite = Some(crate::PendingInviteObs {
            invitation_id: 41,
            inviter: "Rin".into(),
        });
        let mut live = source.clone();
        live.pending_invite.as_mut().unwrap().inviter = "Ira".into();
        let out = arb
            .dispatch(1, &source, &live, intent.clone(), &mut log)
            .unwrap();
        assert!(refused(&out, Head::Social, Why::StaleRevision));
        arb.dispatch(2, &source, &source, intent.clone(), &mut log)
            .unwrap();
        assert_eq!(
            arb.dispatch(2, &source, &source, intent.clone(), &mut log),
            Err(Why::ControlRevoked)
        );
        live = source.clone();
        live.admission_id += 1;
        assert_eq!(
            arb.dispatch(3, &source, &live, intent, &mut log),
            Err(Why::ControlRevoked)
        );
        assert_eq!(log.sent, [CombatRequest::Social(action)]);
    }

    #[test]
    fn disband_accepts_changing_health_but_never_a_changed_roster() {
        let (mut arb, mut log, source, _) = scene();
        let intent = AgentIntent {
            social: vec![SocialAction::GroupDisband],
            ..AgentIntent::default()
        };
        let mut live = source.clone();
        live.group[0].hp_pct = Some(17);
        arb.dispatch(1, &source, &live, intent.clone(), &mut log)
            .unwrap();
        live.group[0].is_leader = false;
        live.group[1].is_leader = true;
        let out = arb.dispatch(2, &source, &live, intent, &mut log).unwrap();
        assert!(refused(&out, Head::Social, Why::StaleRevision));
        assert_eq!(
            log.sent,
            [CombatRequest::Social(SocialAction::GroupDisband)]
        );
    }
}
