//! Keep ordered receipt correlation and observation evidence together for
//! one character. Feed all outbox owners and every applied world update in
//! order. Start a new owner on reconnect, even if admission IDs repeat.

use crate::{
    ActionOutcome, ActorEvidence, AgentObservation, AssistSelection, CommandEvidence, EventRing,
    GoalSource, ObservationGap, ObservationInput, Receipt, ReceiptBook, ReceiptEvent, observe,
    observed_roster,
};
use eq_client_core::{
    ClientCommand, WorldEvent, WorldUpdate,
    socials::SocialCommand,
    stamp::Stamped,
    targets::{TargetCommand, TargetState},
    world::{Changes, ClientWorld, Reset, Spawn},
};
use std::time::{Duration, Instant};

struct ConfirmedAssist {
    selection: AssistSelection,
    authority: TargetState,
    next_request: u64,
}

impl ConfirmedAssist {
    fn current(&self, world: &ClientWorld) -> bool {
        let (id, revision) = self.selection.target;
        world.target_intent() == Some(self.authority)
            && self.authority.spawn_id == Some(id)
            && world.next_target_request() == self.next_request
            && world.spawn(id).is_some_and(|s| s.revision == revision)
    }

    fn member_present(&self, world: &ClientWorld) -> bool {
        observed_roster(world)
            .iter()
            .any(|m| m.spawn_id.zip(m.revision) == Some(self.selection.member))
    }
}

/// A single connection's event stream and its current admission's evidence.
/// The host owns goals, receipt settlement and the simulation clock.
pub struct ObservationOwner {
    admission: u64,
    actors: ActorEvidence,
    book: ReceiptBook,
    events: EventRing,
    assisted: Option<ConfirmedAssist>,
}

impl ObservationOwner {
    pub(crate) fn under_attack(&self, world: &ClientWorld, elapsed: Duration) -> bool {
        self.actors.victims.under_attack(world, elapsed)
    }

    pub(crate) fn group_attacked(
        &self,
        world: &ClientWorld,
        elapsed: Duration,
        hold: &crate::PullHold,
    ) -> bool {
        self.actors.victims.group_attacked(world, elapsed, hold)
    }

    pub(crate) fn group_threats<'a>(
        &'a self,
        world: &'a ClientWorld,
        elapsed: Duration,
    ) -> impl Iterator<Item = (u16, u16)> + 'a {
        self.actors
            .victims
            .group_attackers(world, elapsed)
            .map(|(id, _, victim)| (id, victim))
    }

    pub(crate) fn consider_idle(&self, id: u16) -> bool {
        self.book.consider_idle(id)
    }

    pub(crate) fn assist_idle(&self) -> bool {
        self.book.assist_idle()
    }

    pub(crate) fn group_available(
        &self,
        group: &Stamped<eq_client_core::group::GroupCommand>,
    ) -> bool {
        self.admission == group.stamp.session_id && self.book.group_available(&group.command)
    }

    #[cfg(test)]
    pub(crate) fn group_idle(&self) -> bool {
        self.book.group_idle()
    }

    /// Construct before the first submission in this admission. A subsequent
    /// entry resets bindings while preserving the ordered lifecycle delta.
    pub fn new(admission: u64) -> Self {
        Self {
            admission,
            actors: ActorEvidence::new(admission),
            book: ReceiptBook::new(admission),
            events: EventRing::default(),
            assisted: None,
        }
    }

    /// After successful enqueue and before local projection, report every
    /// submission. Use None for non-agent input. Reuse an assist's sequence
    /// only for its immediate, validated follow-up selection.
    pub fn sent(&mut self, world: &ClientWorld, seq: Option<u64>, command: &ClientCommand) {
        if world.session_id() != Some(self.admission)
            || command.session_id() != Some(self.admission)
        {
            return;
        }
        if matches!(
            command,
            ClientCommand::Target(Stamped {
                command: TargetCommand::Select { .. },
                ..
            }) | ClientCommand::Social(Stamped {
                command: SocialCommand::Assist { .. },
                ..
            })
        ) {
            self.assisted = None;
        }
        self.book.sent(world, seq, command);
    }

    /// Expire alongside the arbiter before consuming updates, including while
    /// a human owns control. Only the arbiter produces timeout outcomes.
    pub fn expire(&mut self, now: Instant, timeout: Duration) {
        self.book.expire(now, timeout);
    }

    /// Call immediately after each world application, with the same instant
    /// and the same elapsed clock used by observations. Forward any receipt
    /// to the host. An assist candidate grants no permission to attack.
    #[must_use]
    pub fn applied(
        &mut self,
        world: &ClientWorld,
        update: &WorldUpdate,
        changes: &Changes,
        now: Instant,
        elapsed: Duration,
    ) -> Option<Receipt> {
        if matches!(
            changes.reset,
            Some(Reset::Camped | Reset::Lost { ended: true, .. })
        ) {
            *self = Self::new(self.admission);
            return None;
        }
        let admission = world.session_id()?;
        if changes.entered {
            self.admission = admission;
            self.actors = ActorEvidence::new(admission);
            self.book = ReceiptBook::new(admission);
            self.assisted = None;
        } else if admission != self.admission {
            return None;
        } else if changes.reset.is_some() {
            self.assisted = None;
            self.book.expire(now, Duration::ZERO);
        }
        self.events
            .record(world, update, changes, elapsed, &mut self.actors.victims);
        let receipt = self.book.observe(world, update, changes, now);
        if !changes.ignored()
            && let WorldUpdate::Game(WorldEvent::Consideration(reply)) = update
        {
            let request = match receipt.as_ref().map(|r| &r.event) {
                Some(ReceiptEvent::Evidence(CommandEvidence::Consider(id, revision))) => {
                    Some((admission, *id, *revision))
                }
                _ => None,
            };
            // An unattributed reply invalidates even a same-color prior fact.
            self.actors.considered(world, request, *reply);
        }
        if matches!(update, WorldUpdate::Game(WorldEvent::Assisted(_))) {
            self.assisted = None;
        }
        if let Some(ReceiptEvent::Selected(_, assisted)) = receipt.as_ref().map(|r| &r.event) {
            self.assisted = assisted
                .zip(world.target_intent())
                .map(|(selection, authority)| ConfirmedAssist {
                    selection,
                    authority,
                    next_request: world.next_target_request(),
                });
        }
        // A change followed by a return to the same ID must not revive an
        // old assist. Movement updates cannot change roster membership.
        if self.assisted.as_ref().is_some_and(|a| {
            !a.current(world)
                || (!matches!(update, WorldUpdate::Game(WorldEvent::Position { .. }))
                    && !a.member_present(world))
        }) {
            self.assisted = None;
        }
        receipt
    }

    /// Return only a settled assist that still refers to the same member
    /// and target. Never infer an assist from an optimistic selection.
    #[must_use]
    pub fn assisted(&self, world: &ClientWorld) -> Option<AssistSelection> {
        self.assisted
            .as_ref()
            .filter(|a| {
                world.session_id() == Some(self.admission)
                    && a.current(world)
                    && a.member_present(world)
            })
            .map(|a| a.selection)
    }

    /// Abandon an incomplete terminal delta without forgetting that the
    /// next admission is a respawn.
    pub(crate) fn discard_interval(&mut self) {
        let _ = self.events.drain();
    }

    fn bind(
        &self,
        world: &ClientWorld,
        mut tick: ObservationInput,
    ) -> Result<ObservationInput, ObservationGap> {
        if world.session_id() != Some(self.admission) {
            return Err(ObservationGap::Admission);
        }
        // Callers cannot inject a selection through the lower-level projection input.
        tick.assisted = self.assisted(world);
        Ok(tick)
    }

    /// Revalidate current gameplay for a reply or receipt without consuming
    /// the next beat's events or settled outcomes. Uses current threat evidence
    /// so an attack can still interrupt automatic rest.
    ///
    /// # Errors
    /// Refuses inactive admissions, event gaps and incomplete observations.
    pub fn live<R: Into<crate::ModelRadius>>(
        &self,
        world: &ClientWorld,
        goals: &mut GoalSource,
        tick: ObservationInput,
        radius: impl Fn(&Spawn) -> R,
    ) -> Result<AgentObservation, ObservationGap> {
        if !world.in_world() {
            return Err(ObservationGap::Admission);
        }
        let missed = self.events.missed();
        if missed != 0 {
            return Err(ObservationGap::Events(missed));
        }
        observe(
            world,
            goals,
            &self.actors,
            self.bind(world, tick)?,
            radius,
            &mut EventRing::default(),
            &mut Vec::new(),
        )
    }

    /// Project the scheduled observation, consuming the ordered deltas once.
    /// Pass an empty vector when the timeline owns all pending outcomes.
    /// A death frame is for terminal recording only.
    ///
    /// # Errors
    /// Returns the gap from [`observe`]. An overrun discards the incomplete
    /// interval. Other gaps leave pending events and outcomes intact.
    pub fn beat<R: Into<crate::ModelRadius>>(
        &mut self,
        world: &ClientWorld,
        goals: &mut GoalSource,
        tick: ObservationInput,
        radius: impl Fn(&Spawn) -> R,
        settled: &mut Vec<ActionOutcome>,
    ) -> Result<AgentObservation, ObservationGap> {
        let tick = self.bind(world, tick)?;
        observe(
            world,
            goals,
            &self.actors,
            tick,
            radius,
            &mut self.events,
            settled,
        )
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{
        ActionHead, ActionOutcomeStage, AgentEvent, CombatRole, ConColor, GoalDirective,
        NavHintObs,
        actors::tests::{admitted, npc},
    };
    use eq_client_core::{
        SpawnKind,
        combat::{
            CombatAnswer, CombatCommand, CombatRequest, CombatRequestStatus, Consideration, Damage,
            DamageOutcome,
        },
        control::{ControlAnswer, StunState},
        group::GroupUpdate,
        socials::Assisted,
        stamp::{Admitted, Stamp},
        targets::TargetAnswer,
        world::NoSpells,
    };

    struct Scene {
        world: ClientWorld,
        owner: ObservationOwner,
        goals: GoalSource,
        now: Instant,
    }

    impl Scene {
        fn new() -> Self {
            let mut s = Self {
                world: admitted(),
                owner: ObservationOwner::new(1),
                goals: GoalSource::new(GoalDirective::Idle),
                now: Instant::now(),
            };
            let mut friend = npc(22);
            friend.kind = SpawnKind::Player;
            friend.name = "Rin".into();
            let _ = s.receive(WorldEvent::HealthPercent {
                spawn_id: 7,
                percent: 95,
            });
            let _ = s.receive(WorldEvent::ControlAnswer(Admitted {
                session_id: 1,
                event: ControlAnswer::Stun {
                    revision: 0,
                    state: StunState::Clear,
                },
            }));
            let _ = s.receive(WorldEvent::Spawns(vec![npc(42), friend]));
            s.group();
            s.goals.set_goal(GoalDirective::AssistMember {
                member_spawn_id: 22,
                member_revision: s.world.spawn(22).unwrap().revision,
                role: CombatRole::MeleeDps,
            });
            s
        }

        fn group(&mut self) {
            let _ = self.receive(WorldEvent::Group(GroupUpdate::Members {
                leader: "Rin".into(),
                members: vec!["Rin".into()],
            }));
        }

        fn receive(&mut self, event: WorldEvent) -> Option<Receipt> {
            let update = WorldUpdate::Game(event);
            let changes = self.world.apply(&update, self.now, &NoSpells);
            self.owner
                .applied(&self.world, &update, &changes, self.now, Duration::ZERO)
        }

        fn tick(&self) -> ObservationInput {
            ObservationInput {
                now: self.now,
                elapsed: Duration::from_millis(20),
                velocity: [0.0; 3],
                stuck: false,
                in_combat: false,
                // A caller's guess must never substitute for assist evidence.
                assisted: Some(AssistSelection {
                    member: (22, self.world.spawn(22).unwrap().revision),
                    target: (42, self.world.spawn(42).unwrap().revision),
                }),
                nav_hint: NavHintObs {
                    navmesh_ready: false,
                    target_reachable: None,
                    target_los: None,
                    clearance_rays: [30.0; 8],
                },
                water: None,
                nav_target: None,
            }
        }

        fn live(&mut self) -> AgentObservation {
            let tick = self.tick();
            self.owner
                .live(&self.world, &mut self.goals, tick, |_| Some(2.0))
                .unwrap()
        }

        fn beat(&mut self, settled: &mut Vec<ActionOutcome>) -> AgentObservation {
            let tick = self.tick();
            self.owner
                .beat(&self.world, &mut self.goals, tick, |_| Some(2.0), settled)
                .unwrap()
        }

        fn consider(&mut self) {
            self.owner.sent(
                &self.world,
                Some(1),
                &ClientCommand::Combat(Stamp::now(1).on(CombatCommand::Consider {
                    own_id: 7,
                    target_id: 42,
                })),
            );
            let _ = self.receive(WorldEvent::CombatAnswer(Admitted {
                session_id: 1,
                event: CombatAnswer::Request {
                    request: CombatRequest::Consider { target_id: 42 },
                    status: CombatRequestStatus::Sent,
                },
            }));
            assert_eq!(self.receive(consideration()).unwrap().seq, 1);
        }

        fn assist(&mut self) {
            self.owner.sent(
                &self.world,
                Some(2),
                &ClientCommand::Social(Stamp::now(1).on(SocialCommand::Assist { spawn_id: 22 })),
            );
            let candidate = self
                .receive(WorldEvent::Assisted(Assisted { target: Some(42) }))
                .unwrap();
            assert!(matches!(candidate.event, ReceiptEvent::AssistCandidate(_)));
            assert!(!self.live().goal_has_live_target);
            let request_id = self.world.next_target_request();
            self.owner.sent(
                &self.world,
                Some(candidate.seq),
                &ClientCommand::Target(Stamp::now(1).on(TargetCommand::Select {
                    request_id,
                    spawn_id: Some(42),
                    expected_pet: None,
                })),
            );
            self.world.select_target(Some(42));
            let reply = self
                .receive(WorldEvent::TargetAnswer(Admitted {
                    session_id: 1,
                    event: TargetAnswer::Sent {
                        request_id,
                        state: TargetState {
                            revision: 1,
                            spawn_id: Some(42),
                            available: true,
                        },
                    },
                }))
                .unwrap();
            assert!(matches!(
                reply.event,
                ReceiptEvent::Selected(Some(_), Some(_))
            ));
            assert!(self.live().goal_has_live_target);
        }
    }

    fn consideration() -> WorldEvent {
        WorldEvent::Consideration(Consideration {
            target_id: 42,
            faction: 5,
            color: ConColor::Blue,
            hit_points: None,
        })
    }

    #[test]
    fn a_candidate_or_caller_input_cannot_authorize_a_neutral_actor() {
        let mut s = Scene::new();
        s.consider();
        let first = s.live();
        assert!(!first.goal_has_live_target);
        assert!(first.nearby.iter().any(|a| a.spawn_id == 42 && a.con_known));
        s.assist();
        assert!(s.receive(consideration()).is_none());
        let next = s.live();
        assert!(!next.goal_has_live_target && !next.target.unwrap().con_known);
    }

    #[test]
    fn membership_or_selection_changes_permanently_revoke_the_assist() {
        for roster in [true, false] {
            let mut s = Scene::new();
            s.consider();
            s.assist();
            if roster {
                let _ = s.receive(WorldEvent::Group(GroupUpdate::Disbanded));
                s.group();
            } else {
                let _ = s.receive(WorldEvent::TargetAnswer(Admitted {
                    session_id: 1,
                    event: TargetAnswer::Changed {
                        request_id: 1,
                        state: TargetState {
                            revision: 2,
                            spawn_id: Some(42),
                            available: true,
                        },
                    },
                }));
            }
            let obs = s.live();
            assert!(obs.target.unwrap().con_known);
            assert!(!obs.goal_has_live_target);
        }
    }

    #[test]
    fn live_revalidation_sees_aggro_without_draining_the_next_interval() {
        let mut s = Scene::new();
        let _ = s.receive(WorldEvent::Damage(Damage {
            source_id: 42,
            target_id: 7,
            kind: 0,
            spell_id: None,
            outcome: DamageOutcome::Hit(9),
            push: None,
        }));
        let mut outcomes = vec![ActionOutcome {
            origin_tick_id: 1,
            head: ActionHead::Target,
            stage: ActionOutcomeStage::TimedOut,
        }];
        for _ in 0..2 {
            let live = s.live();
            assert!(
                live.goal_has_live_target
                    && live.events.is_empty()
                    && live.action_outcomes.is_empty()
            );
        }
        let first = s.beat(&mut outcomes);
        assert!(matches!(
            first.events.as_slice(),
            [AgentEvent::CombatHit { damage: 9, .. }]
        ));
        assert_eq!(first.action_outcomes[0].origin_tick_id, 1);
        let next = s.beat(&mut outcomes);
        assert!(next.events.is_empty() && next.action_outcomes.is_empty());
    }

    #[test]
    fn an_overrun_blocks_revalidation_until_a_beat_reports_the_gap() {
        let mut s = Scene::new();
        for _ in 0..257 {
            let _ = s.receive(WorldEvent::Damage(Damage {
                source_id: 42,
                target_id: 7,
                kind: 0,
                spell_id: None,
                outcome: DamageOutcome::Hit(1),
                push: None,
            }));
        }
        for _ in 0..2 {
            let tick = s.tick();
            assert_eq!(
                s.owner.live(&s.world, &mut s.goals, tick, |_| Some(2.0)),
                Err(ObservationGap::Events(1))
            );
        }
        let mut settled = vec![ActionOutcome {
            origin_tick_id: 7,
            head: ActionHead::Ability,
            stage: ActionOutcomeStage::TimedOut,
        }];
        let tick = s.tick();
        assert_eq!(
            s.owner
                .beat(&s.world, &mut s.goals, tick, |_| Some(2.0), &mut settled),
            Err(ObservationGap::Events(1))
        );
        assert_eq!(s.live().events, [] as [AgentEvent; 0]);
        let next = s.beat(&mut settled);
        assert_eq!(next.events, [] as [AgentEvent; 0]);
        assert_eq!(next.action_outcomes[0].origin_tick_id, 7);
    }
}
