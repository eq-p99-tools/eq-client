//! Correlate accepted outbox commands with the ordered world update stream.
//! One book per admission, from entry, including human and scripted input.
//! Untagged replies require exclusive, ordered use with at most one answer
//! per request. Do not use this adapter for a partial stream. In particular
//! the SDK cannot distinguish a duplicate assist reply from a new answer.
//! Neither toggle submissions, free-form refusals nor social sends establish
//! an effect. Group worker receipts confirm submission only. Leave unsupported
//! outcomes to the arbiter's timeout.

mod group;

use crate::{
    Ability, ActionArbiter, ActionOutcome, AgentObservation, AssistSelection, CommandEvidence,
    PostureChoice, TargetSettlement, observed_roster,
};
use eq_client_core::{
    ClientCommand, Posture, PostureCommand, PostureState, SpawnKind, WorldEvent, WorldUpdate,
    abilities::{AbilityAnswer, SkillCommand},
    combat::{CombatAnswer, CombatCommand, CombatRequest, CombatRequestStatus},
    socials::SocialCommand,
    stamp::{Admitted, Stamped},
    targets::{TargetAnswer, TargetCommand, TargetState},
    world::{Changes, ClientWorld},
};
use std::{
    collections::BTreeMap,
    time::{Duration, Instant},
};

type Key = (u16, u64);

/// Evidence for a single submitted sequence. A target receipt reports
/// session selection authority only, never a server acknowledgement.
#[derive(Debug)]
pub struct Receipt {
    /// Session that owned both the command and update.
    pub admission: u64,
    /// Original outbox sequence, including for a completed assist.
    pub seq: u64,
    /// What was observed.
    pub event: ReceiptEvent,
}

/// A typed observation or an intermediate choice for the host.
#[derive(Debug)]
pub enum ReceiptEvent {
    /// Outcome for a non-selection action.
    Evidence(CommandEvidence),
    /// A fresh, available session selection with matching actor revision.
    Selected(Option<Key>, Option<AssistSelection>),
    /// Unnumbered assist answer. Only while still in control and pending,
    /// request this selection through the normal validated outbox, passing
    /// the original sequence to [`ReceiptBook::sent`]. Never enable attack.
    AssistCandidate(AssistSelection),
}

impl Receipt {
    /// Settle against a fresh observation after the same update. Feed the
    /// result to the timeline. An assist candidate cannot settle anything.
    #[must_use]
    pub fn settle(
        self,
        arbiter: &mut ActionArbiter,
        live: &AgentObservation,
    ) -> Option<ActionOutcome> {
        if self.admission != live.admission_id {
            return None;
        }
        match self.event {
            ReceiptEvent::Evidence(e) => arbiter.settle(self.admission, self.seq, e),
            ReceiptEvent::Selected(key, _) => {
                arbiter.settle_target(self.seq, live, TargetSettlement::Selected(key))
            }
            ReceiptEvent::AssistCandidate(_) => None,
        }
    }
}

pub(crate) fn visible(w: &ClientWorld, id: u16) -> Option<Key> {
    let s = w.spawn(id)?;
    (id != 0
        && s.revision != 0
        && !w.is_player(id)
        && !s.state.invisible
        && w.can_see(&s.state)
        && !w.hides_by_body(&s.state)
        && !matches!(s.state.kind, SpawnKind::Unknown(_)))
    .then_some((id, s.revision))
}

fn member(w: &ClientWorld, key: Key) -> bool {
    observed_roster(w)
        .iter()
        .any(|m| m.spawn_id.zip(m.revision) == Some(key))
}

#[derive(Clone, Copy, Debug)]
struct Pending<T, S = u64> {
    seq: S,
    sent: Instant,
    value: T,
}

impl<T, S> Pending<T, S> {
    fn expired(&self, now: Instant, timeout: Duration) -> bool {
        now.saturating_duration_since(self.sent) >= timeout
    }
}

// Once replies overlap or time out, discard them without attributing any
// action. Only a fresh request after a quiet interval can earn a receipt.
#[derive(Debug, Default)]
enum Lane<T> {
    #[default]
    Idle,
    // A solitary external request drains the same evidence as a policy
    // command. Its absent sequence prevents it from issuing a receipt.
    Waiting(Pending<T, Option<u64>>),
    Ambiguous(Instant),
}

impl<T> Lane<T> {
    fn start(&mut self, seq: Option<u64>, sent: Instant, value: Option<T>) {
        *self = match (&*self, value) {
            (Self::Idle, Some(value)) => Self::Waiting(Pending { seq, sent, value }),
            (Self::Ambiguous(last), _) => Self::Ambiguous(sent.max(*last)),
            _ => Self::Ambiguous(sent),
        };
    }

    fn take(&mut self, now: Instant) -> Option<Pending<T, Option<u64>>> {
        match std::mem::take(self) {
            Self::Waiting(p) => Some(p),
            Self::Idle => None,
            Self::Ambiguous(last) => {
                *self = Self::Ambiguous(now.max(last));
                None
            }
        }
    }

    fn expire(&mut self, now: Instant, timeout: Duration) {
        if let Self::Waiting(p) = self
            && p.expired(now, timeout)
        {
            *self = Self::Ambiguous(p.sent + timeout);
        }
        // Two more receipt windows without a request or reply. A world
        // reset passes zero to expire pending work, never to waive the wait.
        let quiet = timeout.saturating_mul(2).max(Duration::from_secs(4));
        if let Self::Ambiguous(last) = self
            && now.saturating_duration_since(*last) >= quiet
        {
            *self = Self::Idle;
        }
    }
}

#[derive(Debug)]
struct Choice {
    request: u64,
    before: u64,
    key: Option<Key>,
    assisted: Option<AssistSelection>,
}

#[derive(Debug)]
struct Assist {
    member: Key,
    answer: u32,
    before: Option<TargetState>,
    request: u64,
    candidate: Option<Key>,
}

impl Assist {
    fn current(&self, w: &ClientWorld) -> bool {
        self.before == w.target_intent()
            && self.request == w.next_target_request()
            && member(w, self.member)
    }
}

#[derive(Debug)]
struct Use {
    ability: Ability,
    target: Option<TargetState>,
    key: Option<Key>,
}

impl Use {
    fn current(&self, w: &ClientWorld) -> bool {
        (self.target.is_none() || self.target == w.target_intent())
            && self.key.is_none_or(|k| visible(w, k.0) == Some(k))
    }

    fn capture(w: &ClientWorld, ability: Ability, target: Option<TargetState>) -> Option<Self> {
        if !ability.at_target() && ability != Ability::BindWound {
            return Some(Self {
                ability,
                target: None,
                key: None,
            });
        }
        let state = target?;
        if target != w.target_intent() {
            return None;
        }
        let key = match state.spawn_id {
            Some(id) => Some(visible(w, id)?),
            None if ability == Ability::BindWound => None,
            None => return None,
        };
        Some(Self {
            ability,
            target,
            key,
        })
    }
}

/// Tracks submitted work only. Discard on a change of admission.
#[derive(Debug)]
pub struct ReceiptBook {
    admission: u64,
    groups: group::Groups,
    selection: Option<Pending<Choice>>,
    assist: Lane<Assist>,
    queries: BTreeMap<u16, Lane<(Key, bool)>>,
    skill: Lane<Use>,
    posture: Lane<(u16, PostureState, u32)>,
}

impl ReceiptBook {
    /// Begin recording before the first command of this admission.
    pub fn new(admission: u64) -> Self {
        Self {
            admission,
            groups: group::Groups::default(),
            selection: None,
            assist: Lane::Idle,
            queries: BTreeMap::new(),
            skill: Lane::Idle,
            posture: Lane::Idle,
        }
    }

    /// True when no unanswered or ambiguous assist remains in this admission.
    /// This does not grant permission to act or authorize a target.
    #[must_use]
    pub fn assist_idle(&self) -> bool {
        matches!(self.assist, Lane::Idle)
    }

    pub(crate) fn consider_idle(&self, id: u16) -> bool {
        matches!(self.queries.get(&id), None | Some(Lane::Idle))
    }

    pub(crate) fn group_available(&self, command: &eq_client_core::group::GroupCommand) -> bool {
        self.groups.available(command)
    }

    #[cfg(test)]
    pub(crate) fn group_idle(&self) -> bool {
        self.groups.idle()
    }

    /// Call after successful enqueue, before applying the local projection.
    /// Use unique agent sequences and `None` for all other owners. The sole
    /// exception is the immediate follow-up select for an assist candidate,
    /// which must explicitly carry that assist's sequence here.
    pub fn sent(&mut self, w: &ClientWorld, seq: Option<u64>, command: &ClientCommand) {
        if !self.current(w) || command.session_id() != Some(self.admission) {
            return;
        }
        match command {
            ClientCommand::Group(Stamped { stamp, command }) => {
                self.groups.sent(w, command, seq, stamp.created);
            }
            ClientCommand::Target(Stamped {
                stamp,
                command:
                    TargetCommand::Select {
                        request_id,
                        spawn_id,
                        ..
                    },
            }) => {
                self.selection = self.choice(w, seq, stamp.created, *request_id, *spawn_id);
            }
            ClientCommand::Social(Stamped {
                stamp,
                command: SocialCommand::Assist { spawn_id },
            }) => {
                let value = visible(w, *spawn_id)
                    .filter(|k| member(w, *k))
                    .map(|member| Assist {
                        member,
                        answer: w.assist_answer().0,
                        before: w.target_intent(),
                        request: w.next_target_request(),
                        candidate: None,
                    });
                self.assist.start(seq, stamp.created, value);
            }
            ClientCommand::Combat(Stamped {
                stamp,
                command: CombatCommand::Consider { target_id, .. },
            }) => {
                self.queries.entry(*target_id).or_default().start(
                    seq,
                    stamp.created,
                    visible(w, *target_id).map(|k| (k, false)),
                );
            }
            ClientCommand::Skill(Stamped {
                stamp,
                command:
                    SkillCommand::Use {
                        ability, target, ..
                    },
            }) => {
                self.skill
                    .start(seq, stamp.created, Use::capture(w, *ability, *target));
            }
            ClientCommand::Posture(Stamped {
                stamp,
                command: PostureCommand::Set { spawn_id, posture },
            }) => {
                let wanted = match posture {
                    Posture::Sitting => Some(PostureState::Sitting),
                    Posture::Standing => Some(PostureState::Standing),
                    Posture::Ducking if seq.is_none() => Some(PostureState::Ducking),
                    Posture::Ducking => None,
                };
                let current = w.posture(*spawn_id).or_else(|| w.player()?.posture);
                // A redundant press needs no answer. With a change still
                // in flight the prior posture cannot rule out an overlap.
                if w.is_player(*spawn_id)
                    && (wanted != current || matches!(self.posture, Lane::Waiting(_)))
                {
                    let change = wanted.map(|s| (*spawn_id, s, w.player_posture_changes()));
                    self.posture.start(seq, stamp.created, change);
                }
            }
            _ => {}
        }
    }

    fn current(&self, w: &ClientWorld) -> bool {
        w.in_world() && w.session_id() == Some(self.admission)
    }

    fn choice(
        &mut self,
        w: &ClientWorld,
        seq: Option<u64>,
        mut sent: Instant,
        request: u64,
        id: Option<u16>,
    ) -> Option<Pending<Choice>> {
        let seq = seq?;
        if request != w.next_target_request() {
            return None;
        }
        let key = match id {
            Some(id) => Some(visible(w, id)?),
            None => None,
        };
        let assisted = if matches!(&self.assist, Lane::Waiting(p) if p.seq == Some(seq)) {
            let p = self.assist.take(sent)?;
            let a = p.value;
            let target = a.candidate?;
            if key != Some(target) || !a.current(w) {
                return None;
            }
            sent = p.sent;
            Some(AssistSelection {
                member: a.member,
                target,
            })
        } else {
            None
        };
        let before = w.target_intent().map_or(0, |s| s.revision);
        Some(Pending {
            seq,
            sent,
            value: Choice {
                request,
                before,
                key,
                assisted,
            },
        })
    }

    /// Run before consuming events and alongside arbiter expiry, including
    /// during manual control. The arbiter alone emits timeout outcomes.
    pub fn expire(&mut self, now: Instant, timeout: Duration) {
        if self
            .selection
            .as_ref()
            .is_some_and(|p| p.expired(now, timeout))
        {
            self.selection = None;
        }
        self.assist.expire(now, timeout);
        self.groups.expire(now, timeout);
        self.skill.expire(now, timeout);
        self.posture.expire(now, timeout);
        for q in self.queries.values_mut() {
            q.expire(now, timeout);
        }
    }

    /// Consume each ordered update exactly once immediately after world
    /// application. For each accepted consideration also call
    /// [`crate::ActorEvidence::considered`] with the returned Consider key
    /// and admission, or `None` when no matching receipt was produced.
    #[must_use]
    pub fn observe(
        &mut self,
        w: &ClientWorld,
        update: &WorldUpdate,
        changes: &Changes,
        now: Instant,
    ) -> Option<Receipt> {
        if !self.current(w) || changes.ignored() {
            return None;
        }
        let WorldUpdate::Game(event) = update else {
            return None;
        };
        let (seq, event) = match event {
            WorldEvent::Group(update) => (
                self.groups.observe(w, update)?,
                ReceiptEvent::Evidence(CommandEvidence::SocialSubmitted),
            ),
            WorldEvent::TargetAnswer(Admitted {
                session_id,
                event: TargetAnswer::Sent { request_id, state },
            }) if *session_id == self.admission => self.selected(w, *request_id, *state)?,
            WorldEvent::Assisted(reply) => self.assisted(w, reply.target, now)?,
            WorldEvent::CombatAnswer(Admitted {
                session_id,
                event:
                    CombatAnswer::Request {
                        request: CombatRequest::Consider { target_id },
                        status,
                    },
            }) if *session_id == self.admission => {
                self.consider_status(*target_id, status, now);
                return None;
            }
            WorldEvent::Consideration(reply) => {
                let lane = self.queries.get_mut(&reply.target_id)?;
                let p = lane.take(now)?;
                let ((id, revision), submitted) = p.value;
                if !submitted {
                    *lane = Lane::Ambiguous(now);
                    return None;
                }
                if visible(w, id) != Some((id, revision)) || w.considered(id) != Some(reply.color) {
                    return None;
                }
                (
                    p.seq?,
                    ReceiptEvent::Evidence(CommandEvidence::Consider(id, revision)),
                )
            }
            WorldEvent::AbilityAnswer(Admitted {
                session_id,
                event:
                    AbilityAnswer::Used {
                        ability, ready_in, ..
                    },
            }) if *session_id == self.admission => self.used(w, *ability, *ready_in, now)?,
            WorldEvent::AbilityAnswer(Admitted {
                session_id,
                event: AbilityAnswer::Refused { string_id, .. },
            }) if *session_id == self.admission => {
                // The worker answers a SkillCommand::Use with Used or
                // Refused. Either drains a single request, including manual
                // input. Only official string 124 identifies melee reach.
                let p = self.skill.take(now)?;
                if *string_id != Some(124) || !p.value.ability.at_target() || !p.value.current(w) {
                    return None;
                }
                (
                    p.seq?,
                    ReceiptEvent::Evidence(CommandEvidence::Failed(
                        crate::FeedbackKind::TooFarAway,
                    )),
                )
            }
            WorldEvent::Posture { spawn_id, posture } if w.is_player(*spawn_id) => {
                let p = self.posture.take(now)?;
                let (id, wanted, count) = p.value;
                if id != *spawn_id
                    || *posture != wanted
                    || w.posture(id) != Some(wanted)
                    || w.player_posture_changes() != count.wrapping_add(1)
                {
                    self.posture = Lane::Ambiguous(now);
                    return None;
                }
                let seq = p.seq?;
                let choice = if wanted == PostureState::Standing {
                    PostureChoice::Stand
                } else {
                    PostureChoice::Sit
                };
                (
                    seq,
                    ReceiptEvent::Evidence(CommandEvidence::Posture(choice)),
                )
            }
            _ => {
                self.refusal(event, now);
                return None;
            }
        };
        Some(Receipt {
            admission: self.admission,
            seq,
            event,
        })
    }

    fn used(
        &mut self,
        w: &ClientWorld,
        ability: Ability,
        ready_in: Duration,
        now: Instant,
    ) -> Option<(u64, ReceiptEvent)> {
        // An unrelated timer cannot drain the pending skill.
        if matches!(&self.skill, Lane::Waiting(p) if p.value.ability != ability) {
            return None;
        }
        let p = self.skill.take(now)?;
        let expected = p.value;
        if ready_in.is_zero() || w.ability_wait(ability, now)?.is_zero() || !expected.current(w) {
            return None;
        }
        Some((
            p.seq?,
            ReceiptEvent::Evidence(CommandEvidence::Ability(ability, expected.key)),
        ))
    }

    // A string is not typed failure evidence. A broad refusal may however
    // leave a waiting request without any attributable answer.
    fn refusal(&mut self, event: &WorldEvent, now: Instant) {
        match event {
            WorldEvent::TargetAnswer(Admitted {
                session_id,
                event: TargetAnswer::Rejected { request_id, .. },
            }) if *session_id == self.admission
                && self
                    .selection
                    .as_ref()
                    .is_some_and(|p| p.value.request == *request_id) =>
            {
                self.selection = None;
            }
            WorldEvent::SocialAnswer(answer)
                if answer.session_id == self.admission && !matches!(self.assist, Lane::Idle) =>
            {
                self.assist = Lane::Ambiguous(now);
            }
            _ => {}
        }
    }

    fn consider_status(&mut self, id: u16, status: &CombatRequestStatus, now: Instant) {
        let Some(lane) = self.queries.get_mut(&id) else {
            return;
        };
        let Lane::Waiting(p) = lane else {
            let _ = lane.take(now);
            return;
        };
        if p.value.1 {
            *lane = Lane::Ambiguous(now);
        } else if matches!(status, CombatRequestStatus::Sent) {
            p.value.1 = true;
        } else {
            // The worker sent nothing. It provides no stable typed reason.
            *lane = Lane::Idle;
        }
    }

    fn selected(
        &mut self,
        w: &ClientWorld,
        request: u64,
        state: TargetState,
    ) -> Option<(u64, ReceiptEvent)> {
        if self.selection.as_ref()?.value.request != request {
            return None;
        }
        let p = self.selection.take()?;
        let c = p.value;
        if !state.available
            || state.revision <= c.before
            || w.target_intent() != Some(state)
            || request.checked_add(1) != Some(w.next_target_request())
            || c.key.map(|k| k.0) != state.spawn_id
            || c.key.is_some_and(|k| visible(w, k.0) != Some(k))
            || c.assisted.is_some_and(|a| !member(w, a.member))
        {
            return None;
        }
        Some((p.seq, ReceiptEvent::Selected(c.key, c.assisted)))
    }

    fn assisted(
        &mut self,
        w: &ClientWorld,
        id: Option<u16>,
        now: Instant,
    ) -> Option<(u64, ReceiptEvent)> {
        let mut p = self.assist.take(now)?;
        let a = &mut p.value;
        // A no-target answer does not increment ClientWorld's named-answer
        // counter. It ends a single wait without suggesting a selection.
        if id.is_none() && a.candidate.is_none() && w.assist_answer().0 == a.answer && a.current(w)
        {
            return None;
        }
        if a.candidate.is_some()
            || w.assist_answer() != (a.answer.wrapping_add(1), id)
            || !a.current(w)
        {
            self.assist = Lane::Ambiguous(now);
            return None;
        }
        let seq = p.seq?;
        let target = visible(w, id?)?;
        a.candidate = Some(target);
        let result = (
            seq,
            ReceiptEvent::AssistCandidate(AssistSelection {
                member: a.member,
                target,
            }),
        );
        self.assist = Lane::Waiting(p);
        Some(result)
    }
}

#[cfg(test)]
mod tests {
    mod recovery;

    use super::*;
    use crate::{
        ConColor,
        actors::tests::{admitted, npc},
    };
    use eq_client_core::{
        combat::Consideration, group::GroupUpdate, socials::Assisted, stamp::Stamp, world::NoSpells,
    };

    struct Scene {
        w: ClientWorld,
        book: ReceiptBook,
    }
    impl Scene {
        fn new() -> Self {
            let mut scene = Self {
                w: admitted(),
                book: ReceiptBook::new(1),
            };
            let mut friend = npc(22);
            friend.kind = SpawnKind::Player;
            friend.name = "Friend".into();
            let _ = scene.receive(WorldEvent::Group(GroupUpdate::Members {
                leader: "Friend".into(),
                members: vec!["Friend".into()],
            }));
            let _ = scene.receive(WorldEvent::Spawns(vec![npc(42), friend]));
            scene
        }

        fn receive(&mut self, event: WorldEvent) -> Option<Receipt> {
            let update = WorldUpdate::Game(event);
            let now = Instant::now();
            let changes = self.w.apply(&update, now, &NoSpells);
            self.book.observe(&self.w, &update, &changes, now)
        }

        fn select(&mut self, seq: u64, spawn_id: Option<u16>) -> u64 {
            let request_id = self.w.next_target_request();
            self.book.sent(
                &self.w,
                Some(seq),
                &ClientCommand::Target(Stamp::now(1).on(TargetCommand::Select {
                    request_id,
                    spawn_id,
                    expected_pet: None,
                })),
            );
            self.w.select_target(spawn_id);
            request_id
        }

        fn assist(&mut self, seq: Option<u64>) {
            self.book.sent(
                &self.w,
                seq,
                &ClientCommand::Social(Stamp::now(1).on(SocialCommand::Assist { spawn_id: 22 })),
            );
        }

        fn skill(&mut self, seq: Option<u64>, ability: Ability) {
            self.book.sent(
                &self.w,
                seq,
                &ClientCommand::Skill(Stamp::now(1).on(SkillCommand::Use {
                    ability,
                    target: self.w.target_intent(),
                    in_liquid: false,
                })),
            );
        }

        fn posture(&mut self, seq: Option<u64>, posture: Posture) {
            self.book.sent(
                &self.w,
                seq,
                &ClientCommand::Posture(Stamp::now(1).on(PostureCommand::Set {
                    spawn_id: 7,
                    posture,
                })),
            );
        }

        fn consider(&mut self, seq: u64) {
            self.book.sent(
                &self.w,
                Some(seq),
                &ClientCommand::Combat(Stamp::now(1).on(CombatCommand::Consider {
                    own_id: 7,
                    target_id: 42,
                })),
            );
        }
    }

    fn answer(
        session_id: u64,
        request_id: u64,
        revision: u64,
        spawn_id: Option<u16>,
    ) -> WorldEvent {
        WorldEvent::TargetAnswer(Admitted {
            session_id,
            event: TargetAnswer::Sent {
                request_id,
                state: TargetState {
                    revision,
                    spawn_id,
                    available: true,
                },
            },
        })
    }

    fn submitted(request: CombatRequest) -> WorldEvent {
        WorldEvent::CombatAnswer(Admitted {
            session_id: 1,
            event: CombatAnswer::Request {
                request,
                status: CombatRequestStatus::Sent,
            },
        })
    }

    fn used(ability: Ability) -> WorldEvent {
        WorldEvent::AbilityAnswer(Admitted {
            session_id: 1,
            event: AbilityAnswer::Used {
                ability,
                ready_in: Duration::from_secs(3),
                string_id: None,
            },
        })
    }

    fn consideration() -> WorldEvent {
        WorldEvent::Consideration(Consideration {
            target_id: 42,
            faction: 6,
            color: ConColor::Blue,
            hit_points: None,
        })
    }

    #[test]
    fn only_fresh_numbered_selection_authority_settles() {
        let mut s = Scene::new();
        let key = visible(&s.w, 42).unwrap();
        let old = s.select(5, Some(42));
        let request = s.select(6, Some(42));
        assert!(s.w.target_intent().is_none());
        assert!(s.receive(answer(2, request, 9, Some(42))).is_none());
        assert!(s.receive(answer(1, old, 1, Some(42))).is_none());
        let result = s.receive(answer(1, request, 2, Some(42))).unwrap();
        assert_eq!(result.seq, 6);
        assert!(matches!(result.event, ReceiptEvent::Selected(Some(k), None) if k == key));
        assert!(s.receive(answer(1, request, 3, Some(42))).is_none());
        let clear = s.select(7, None);
        assert!(matches!(
            s.receive(answer(1, clear, 4, None)).unwrap().event,
            ReceiptEvent::Selected(None, None)
        ));
    }

    #[test]
    fn a_newly_invisible_target_loses_policy_authority_even_with_see_invisible() {
        use eq_client_core::vision::{Invisibility, SightAnswer};
        let mut s = Scene::new();
        let mut ordinary = npc(42);
        ordinary.appearance.titanium_gm = Some(0);
        let _ = s.receive(WorldEvent::Spawns(vec![ordinary]));
        let _ = s.receive(WorldEvent::SightAnswer(Admitted {
            session_id: 1,
            event: SightAnswer::Observer {
                sees_invisible: true,
            },
        }));
        let request = s.select(5, Some(42));
        let _ = s.receive(WorldEvent::Visibility {
            spawn_id: 42,
            state: Invisibility::Titanium(1),
        });
        let receipt = s.receive(answer(1, request, 1, Some(42)));
        assert_eq!(s.w.target_intent().unwrap().spawn_id, Some(42));
        assert!(receipt.is_none());
    }

    #[test]
    fn replacement_cannot_inherit_selection_or_consideration() {
        let mut s = Scene::new();
        let request = s.select(5, Some(42));
        s.consider(6);
        assert!(
            s.receive(submitted(CombatRequest::Consider { target_id: 42 }))
                .is_none()
        );
        let old = visible(&s.w, 42).unwrap();
        let _ = s.receive(WorldEvent::Spawns(vec![npc(42)]));
        assert_ne!(visible(&s.w, 42), Some(old));
        assert!(s.receive(answer(1, request, 1, Some(42))).is_none());
        assert!(s.receive(consideration()).is_none());
    }

    #[test]
    fn assist_needs_its_own_follow_up_even_if_already_selected() {
        let mut s = Scene::new();
        let old = s.select(3, Some(42));
        let _ = s.receive(answer(1, old, 1, Some(42))).unwrap();
        s.assist(Some(4));
        let reply = s
            .receive(WorldEvent::Assisted(Assisted { target: Some(42) }))
            .unwrap();
        assert!(matches!(reply.event, ReceiptEvent::AssistCandidate(_)));
        let request = s.select(reply.seq, Some(42));
        let result = s.receive(answer(1, request, 2, Some(42))).unwrap();
        assert_eq!(result.seq, 4);
        assert!(
            matches!(result.event, ReceiptEvent::Selected(Some(k), Some(a))
                if k == a.target && Some(a.member) == visible(&s.w, 22))
        );
    }

    #[test]
    fn a_server_directed_selection_cannot_name_the_assist_that_caused_it() {
        let mut s = Scene::new();
        s.assist(Some(4));
        let change = WorldEvent::TargetAnswer(Admitted {
            session_id: 1,
            event: TargetAnswer::Changed {
                request_id: 0,
                state: TargetState {
                    revision: 1,
                    spawn_id: Some(42),
                    available: true,
                },
            },
        });
        assert!(s.receive(change).is_none());
        assert_eq!(s.w.target_intent().unwrap().spawn_id, Some(42));
        assert!(
            s.receive(WorldEvent::Assisted(Assisted { target: Some(42) }))
                .is_none()
        );
    }

    #[test]
    fn overlapping_expired_and_replaced_assists_fail_closed() {
        for case in 0..3 {
            let mut s = Scene::new();
            s.assist(Some(4));
            match case {
                0 => s.assist(None),
                1 => {
                    s.book.expire(Instant::now(), Duration::ZERO);
                    s.assist(Some(5));
                }
                _ => {
                    let _ = s.receive(WorldEvent::Spawns(vec![npc(22)]));
                }
            }
            assert!(
                s.receive(WorldEvent::Assisted(Assisted { target: Some(42) }))
                    .is_none()
            );
        }
    }

    #[test]
    fn an_early_consider_reply_cannot_confirm_an_unsubmitted_command() {
        let mut s = Scene::new();
        s.consider(4);
        assert!(s.receive(consideration()).is_none());
        assert!(!s.book.consider_idle(42));
        assert!(
            s.receive(submitted(CombatRequest::Consider { target_id: 42 }))
                .is_none()
        );
        assert!(s.receive(consideration()).is_none());
        assert!(!s.book.consider_idle(42));
    }

    #[test]
    fn transport_and_unsolicited_replies_do_not_confirm_actions() {
        let mut s = Scene::new();
        s.book.sent(
            &s.w,
            Some(5),
            &ClientCommand::Combat(Stamp::now(1).on(CombatCommand::AutoAttack { enabled: true })),
        );
        s.w.attack_sent(true);
        assert!(
            s.receive(submitted(CombatRequest::AutoAttack { enabled: true }))
                .is_none()
        );
        assert!(s.receive(consideration()).is_none());
        s.consider(6);
        assert!(
            s.receive(submitted(CombatRequest::Consider { target_id: 42 }))
                .is_none()
        );
        let result = s.receive(consideration()).unwrap();
        let rev = s.w.spawn(42).unwrap().revision;
        assert_eq!(result.seq, 6);
        assert!(
            matches!(result.event, ReceiptEvent::Evidence(CommandEvidence::Consider(42, r)) if r == rev)
        );
        assert!(s.receive(consideration()).is_none());
        s.consider(7);
        s.consider(8);
        assert!(
            s.receive(submitted(CombatRequest::Consider { target_id: 42 }))
                .is_none()
        );
        assert!(s.receive(consideration()).is_none());
    }

    #[test]
    fn a_solo_manual_assist_drains_without_selecting_on_behalf_of_the_policy() {
        for target in [Some(42), None] {
            let mut s = Scene::new();
            s.assist(None);
            assert!(!s.book.assist_idle());
            assert!(
                s.receive(WorldEvent::Assisted(Assisted { target }))
                    .is_none()
            );
            assert!(s.book.assist_idle());
            assert_eq!(s.w.take_assisted(), target);
            s.assist(Some(15));
            let candidate = s
                .receive(WorldEvent::Assisted(Assisted { target: Some(42) }))
                .unwrap();
            assert_eq!(candidate.seq, 15);
            assert!(matches!(candidate.event, ReceiptEvent::AssistCandidate(_)));
        }
    }

    #[test]
    fn manual_consideration_is_drained_before_the_next_policy_query() {
        let mut s = Scene::new();
        s.book.sent(
            &s.w,
            None,
            &ClientCommand::Combat(Stamp::now(1).on(CombatCommand::Consider {
                own_id: 7,
                target_id: 42,
            })),
        );
        let send = || submitted(CombatRequest::Consider { target_id: 42 });
        assert!(s.receive(send()).is_none());
        assert!(s.receive(consideration()).is_none());
        s.consider(11);
        assert!(s.receive(send()).is_none());
        assert_eq!(s.receive(consideration()).unwrap().seq, 11);
    }

    #[test]
    fn handback_after_manual_skill_and_posture_can_confirm_new_actions() {
        let mut s = Scene::new();
        let request = s.select(1, Some(42));
        let _ = s.receive(answer(1, request, 1, Some(42))).unwrap();
        s.skill(None, Ability::Kick);
        assert!(s.receive(used(Ability::Kick)).is_none());
        for (press, posture) in [
            (Posture::Ducking, PostureState::Ducking),
            (Posture::Standing, PostureState::Standing),
            (Posture::Sitting, PostureState::Sitting),
        ] {
            s.posture(None, press);
            assert!(
                s.receive(WorldEvent::Posture {
                    spawn_id: 7,
                    posture
                })
                .is_none()
            );
        }
        s.posture(Some(2), Posture::Standing);
        let stand = s
            .receive(WorldEvent::Posture {
                spawn_id: 7,
                posture: PostureState::Standing,
            })
            .unwrap();
        assert_eq!(stand.seq, 2);
        assert!(matches!(
            stand.event,
            ReceiptEvent::Evidence(CommandEvidence::Posture(PostureChoice::Stand))
        ));
        s.skill(Some(3), Ability::Taunt);
        let skill = s.receive(used(Ability::Taunt)).unwrap();
        assert_eq!(skill.seq, 3);
        assert!(matches!(
            skill.event,
            ReceiptEvent::Evidence(CommandEvidence::Ability(Ability::Taunt, Some(_)))
        ));
    }

    #[test]
    fn an_unrelated_skill_or_late_answer_cannot_release_an_outstanding_manual_use() {
        for expired in [false, true] {
            let mut s = Scene::new();
            let request = s.select(1, Some(42));
            let _ = s.receive(answer(1, request, 1, Some(42))).unwrap();
            s.skill(None, Ability::Kick);
            if expired {
                s.book.expire(Instant::now(), Duration::ZERO);
                assert!(s.receive(used(Ability::Kick)).is_none());
            } else {
                assert!(s.receive(used(Ability::Mend)).is_none());
            }
            s.skill(Some(3), Ability::Taunt);
            assert!(s.receive(used(Ability::Taunt)).is_none());
        }
    }

    #[test]
    fn skill_refusal_drains_a_single_request_and_confirms_only_an_official_reach_failure() {
        for (seq, code) in [(Some(2), Some(124)), (None, Some(124)), (Some(2), None)] {
            let mut s = Scene::new();
            let request = s.select(1, Some(42));
            let _ = s.receive(answer(1, request, 1, Some(42))).unwrap();
            s.skill(seq, Ability::Kick);
            assert!(s.receive(skill_refused(2, Some(124))).is_none());
            let refusal = s.receive(skill_refused(1, code));
            if seq.is_some() && code.is_some() {
                let failure = refusal.unwrap();
                assert_eq!(failure.seq, 2);
                assert!(matches!(
                    failure.event,
                    ReceiptEvent::Evidence(CommandEvidence::Failed(
                        crate::FeedbackKind::TooFarAway
                    ))
                ));
            } else {
                assert!(refusal.is_none());
            }
            assert!(s.receive(skill_refused(1, code)).is_none());
            s.skill(Some(3), Ability::Kick);
            let used = s.receive(used(Ability::Kick)).unwrap();
            assert_eq!(used.seq, 3);
            assert!(matches!(
                used.event,
                ReceiptEvent::Evidence(CommandEvidence::Ability(Ability::Kick, Some(_)))
            ));
        }
    }

    fn skill_refused(session_id: u64, string_id: Option<u32>) -> WorldEvent {
        WorldEvent::AbilityAnswer(Admitted {
            session_id,
            event: AbilityAnswer::Refused {
                reason: "Your target is out of reach".into(),
                string_id,
                arguments: Vec::new(),
            },
        })
    }

    #[test]
    fn skill_refusal_never_attributes_an_overlap_timeout_replacement_or_untargeted_use() {
        for case in 0..4 {
            let mut s = Scene::new();
            let request = s.select(1, Some(42));
            let _ = s.receive(answer(1, request, 1, Some(42))).unwrap();
            s.skill(
                Some(2),
                if case == 3 {
                    Ability::Mend
                } else {
                    Ability::Kick
                },
            );
            match case {
                0 => s.skill(None, Ability::Kick),
                1 => s.book.expire(Instant::now(), Duration::ZERO),
                2 => {
                    let _ = s.receive(WorldEvent::Spawns(vec![npc(42)]));
                }
                _ => {}
            }
            assert!(s.receive(skill_refused(1, Some(124))).is_none());
            if case < 2 {
                s.skill(Some(3), Ability::Kick);
                assert!(s.receive(used(Ability::Kick)).is_none());
            }
        }
    }

    #[test]
    fn new_posture_and_skill_recovery_are_specific_observations() {
        let mut s = Scene::new();
        let request = s.select(1, Some(42));
        let _ = s.receive(answer(1, request, 1, Some(42))).unwrap();
        s.skill(Some(2), Ability::Kick);
        let skill = s.receive(used(Ability::Kick)).unwrap();
        assert!(
            matches!(skill.event, ReceiptEvent::Evidence(CommandEvidence::Ability(Ability::Kick, Some(k)))
                if Some(k) == visible(&s.w, 42))
        );
        s.posture(Some(3), Posture::Sitting);
        let posture = s
            .receive(WorldEvent::Posture {
                spawn_id: 7,
                posture: PostureState::Sitting,
            })
            .unwrap();
        assert!(matches!(
            posture.event,
            ReceiptEvent::Evidence(CommandEvidence::Posture(PostureChoice::Sit))
        ));
    }
}
