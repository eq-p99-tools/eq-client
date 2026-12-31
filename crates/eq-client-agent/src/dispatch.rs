//! Synchronous bridge from arbitrated actions to the ordinary outbox. Feed
//! every update here before either host handles an assist or starts combat.
//! The host owns input arbitration, motion execution and the simulation clock.

use crate::{
    ActionArbiter, ActionDispatch, CombatRequest, CommandContext, LocomotionIntent,
    ObservationOwner, Receipt, ReceiptEvent, RejectionReason as Why, TargetAction, observed_roster,
};
use eq_client_core::{
    ClientCommand, PostureCommand, WorldEvent, WorldUpdate,
    outbox::{Refusal, Sender},
    socials::SocialCommand,
    stamp::Stamped,
    world::{Changes, ClientWorld},
};
use std::time::{Duration, Instant};

#[derive(Default)]
enum Assist {
    #[default]
    Ready,
    Waiting {
        admission: u64,
        epoch: u64,
        seq: u64,
        member: (u16, u64),
    },
    // Only suppress answers that could still belong to an overlapping
    // agent and human request. The book owns untagged-reply ambiguity.
    Native {
        ambiguous: usize,
    },
}

/// Retain one per agent connection. Admission changes invalidate assist
/// bindings without recycling command sequences.
#[derive(Default)]
pub struct AgentDispatch {
    last: u64,
    assist: Assist,
}

/// Borrowed for one synchronous decision, or for one received update.
pub struct DispatchFrame<'a> {
    state: &'a mut AgentDispatch,
    world: &'a mut ClientWorld,
    owner: &'a mut ObservationOwner,
    sender: &'a dyn Sender,
    context: CommandContext,
    epoch: Option<u64>,
    motion: &'a mut LocomotionIntent,
}

impl AgentDispatch {
    /// Supply the active policy's control epoch, or None when paused, under
    /// manual control, disconnected or otherwise unable to act. Never cache
    /// the frame across input processing or world updates.
    pub fn frame<'a>(
        &'a mut self,
        world: &'a mut ClientWorld,
        owner: &'a mut ObservationOwner,
        sender: &'a dyn Sender,
        context: CommandContext,
        epoch: Option<u64>,
        motion: &'a mut LocomotionIntent,
    ) -> DispatchFrame<'a> {
        DispatchFrame {
            state: self,
            world,
            owner,
            sender,
            context,
            epoch,
            motion,
        }
    }

    /// Report each successful ordinary human or scripted enqueue exactly
    /// once before projection. Untagged replies cannot safely distinguish
    /// concurrent assists. A purely human assist stays on the native path.
    pub fn external_sent(
        &mut self,
        world: &ClientWorld,
        owner: &mut ObservationOwner,
        command: &ClientCommand,
    ) {
        if world.in_world()
            && world.session_id() == command.session_id()
            && matches!(
                command,
                ClientCommand::Social(Stamped {
                    command: SocialCommand::Assist { .. },
                    ..
                })
            )
        {
            // A quiet interval can retire a lost reply even when the
            // original request never received a native answer.
            if owner.assist_idle() {
                self.assist = Assist::Ready;
            }
            let ambiguous = match self.assist {
                Assist::Ready | Assist::Native { ambiguous: 0 } => 0,
                Assist::Waiting { .. } => 2,
                Assist::Native { ambiguous } => ambiguous.saturating_add(1),
            };
            self.assist = Assist::Native { ambiguous };
        }
        owner.sent(world, None, command);
    }
}

impl DispatchFrame<'_> {
    fn deliver(&mut self, request: CombatRequest, seq: u64) -> Result<u64, Why> {
        let sender = self.sender;
        let owner = &mut *self.owner;
        self.context.submit(self.world, request, |world, command| {
            if let ClientCommand::Group(group) = &command
                && !owner.group_available(group)
            {
                return Err(Refusal::Away);
            }
            if let ClientCommand::Posture(Stamped {
                command: PostureCommand::Set { posture, .. },
                ..
            }) = &command
                && !sender.posture_allowed(world, *posture)
            {
                return Err(Refusal::Away);
            }
            sender.deliver(world, command.clone())?;
            owner.sent(world, Some(seq), &command);
            Ok(seq)
        })
    }

    /// Replace the call to [`ObservationOwner::applied`] immediately after
    /// applying one update, before native targeting and attack processing.
    /// Pass the host's normal combat tick setting. Expire the book and
    /// arbiter together before consuming updates. Settle returned receipts
    /// normally. The assist follow-up never settles or enables attack itself.
    ///
    /// # Errors
    /// A revoked or ambiguous assist or a refused follow-up is consumed
    /// without retry. Leave the original request to the arbiter's timeout.
    pub fn applied(
        &mut self,
        update: &WorldUpdate,
        changes: &Changes,
        now: Instant,
        elapsed: Duration,
        arbiter: &ActionArbiter,
        combat_ticks: bool,
    ) -> Result<Option<Receipt>, Why> {
        let receipt = self
            .owner
            .applied(self.world, update, changes, now, elapsed);
        if changes.entered {
            self.state.assist = Assist::Ready;
        }
        if !matches!(update, WorldUpdate::Game(WorldEvent::Assisted(_))) {
            return Ok(receipt);
        }
        if matches!(
            self.state.assist,
            Assist::Ready | Assist::Native { ambiguous: 0 }
        ) {
            return Ok(receipt);
        }
        // Only this update may act on an agent answer. Consume the native
        // selection AND advance the separate Attack On Assist answer count,
        // even after a takeover, a timeout or a refused follow-up.
        let named = self.world.take_assisted();
        let attacking = self.world.attack().on() || self.world.attack_off_waits();
        self.world.follow_attack(combat_ticks, false, now);
        let pending = std::mem::replace(&mut self.state.assist, Assist::Native { ambiguous: 0 });
        let Assist::Waiting {
            admission,
            epoch,
            seq,
            member,
        } = pending
        else {
            if let Assist::Native { ambiguous } = pending {
                self.state.assist = Assist::Native {
                    ambiguous: ambiguous.saturating_sub(1),
                };
            }
            return Err(Why::ControlRevoked);
        };
        // A solitary no-target answer drains the unnumbered reply lane.
        // It proves no selection. Keep the arbiter's timeout and explicit
        // reconciliation barrier, even after a handback.
        if named.is_none() && self.owner.assist_idle() && receipt.is_none() {
            return Ok(None);
        }
        let Some(Receipt {
            admission: received,
            seq: original,
            event: ReceiptEvent::AssistCandidate(candidate),
        }) = receipt
        else {
            return Err(Why::ControlRevoked);
        };
        if received != admission
            || self.world.session_id() != Some(admission)
            || self.context.stamp.session_id != admission
            || self.epoch != Some(epoch)
            || seq != original
            || !arbiter.pending_assist(admission, seq)
            || attacking
            || self.world.attack_off_waits()
            || self.context.attack_on_assist
        {
            return Err(Why::ControlRevoked);
        }
        let (spawn_id, revision) = candidate.target;
        if named != Some(spawn_id)
            || member != candidate.member
            || !observed_roster(self.world)
                .iter()
                .any(|m| m.spawn_id.zip(m.revision) == Some(member))
        {
            return Err(Why::StaleRevision);
        }
        // CommandContext checks the exact visible target incarnation again.
        self.deliver(
            CombatRequest::Target(TargetAction::Select { spawn_id, revision }),
            seq,
        )?;
        self.state.assist = Assist::Ready;
        Ok(None)
    }
}

impl ActionDispatch for DispatchFrame<'_> {
    fn attack_state(&self) -> Option<bool> {
        Some(self.world.attack().on())
    }

    fn assisted(&self) -> Option<crate::AssistSelection> {
        self.owner.assisted(self.world)
    }
    fn submit(&mut self, request: CombatRequest) -> Result<u64, Why> {
        let epoch = self.epoch.ok_or(Why::ControlRevoked)?;
        if let CombatRequest::Target(TargetAction::Consider { spawn_id, .. }) = &request
            && !self.owner.consider_idle(*spawn_id)
        {
            return Err(Why::TargetPendingConfirmation);
        }
        let seq = self.state.last.checked_add(1).ok_or(Why::ControlRevoked)?;
        let assist = if let CombatRequest::Target(TargetAction::Assist {
            member_spawn_id,
            member_revision,
        }) = &request
        {
            // The receipt book owns recovery after unanswered requests.
            // Keep suppressing stale native answers until a fresh enqueue.
            if !self.owner.assist_idle() || self.world.attack().on() {
                return Err(Why::TargetPendingConfirmation);
            }
            Some(Assist::Waiting {
                admission: self.context.stamp.session_id,
                epoch,
                seq,
                member: (*member_spawn_id, *member_revision),
            })
        } else {
            None
        };
        self.deliver(request, seq)?;
        self.state.last = seq;
        if let Some(waiting) = assist {
            self.state.assist = waiting;
        }
        Ok(seq)
    }
    fn drive(&mut self, motion: LocomotionIntent) {
        *self.motion = if self.epoch.is_some()
            && self.world.in_world()
            && self.world.session_id() == Some(self.context.stamp.session_id)
        {
            motion
        } else {
            LocomotionIntent::Idle
        };
    }
}

#[cfg(test)]
pub(crate) mod tests {
    mod attack;
    mod group;

    use super::*;
    use crate::{
        ActionHead, ActionOutcomeStage as Stage, AgentIntent, AgentObservation, GoalDirective,
        GoalSource, NavHintObs, ObservationInput, actors::tests::npc, commands::tests::scene,
    };
    use eq_client_core::{
        Posture, SpawnKind,
        control::{ControlAnswer, StunState},
        group::GroupUpdate,
        socials::Assisted,
        stamp::{Admitted, Stamp},
        targets::{TargetAnswer, TargetCommand, TargetState},
        world::NoSpells,
    };
    use std::cell::RefCell;

    #[derive(Default)]
    pub(crate) struct Queue {
        pub(crate) busy: bool,
        pub(crate) sent: RefCell<Vec<ClientCommand>>,
    }

    impl Sender for Queue {
        fn peek(&self, w: &ClientWorld) -> Option<Stamp> {
            w.session_id().map(Stamp::now)
        }
        fn stamp_now(&self, w: &ClientWorld) -> Result<Stamp, Refusal> {
            self.peek(w).ok_or(Refusal::NotAdmitted)
        }
        fn deliver(&self, w: &ClientWorld, command: ClientCommand) -> Result<(), Refusal> {
            if self.busy {
                return Err(Refusal::Busy);
            }
            if let ClientCommand::Target(Stamped {
                command: TargetCommand::Select { request_id, .. },
                ..
            }) = &command
            {
                assert_eq!(*request_id, w.next_target_request());
            }
            self.sent.borrow_mut().push(command);
            Ok(())
        }
        fn refused(&self, _: Refusal) {
            panic!("policy refusals must not be printed")
        }
        fn check_command(&self, _: &ClientWorld, _: &ClientCommand) -> Result<(), Refusal> {
            Ok(())
        }
        fn posture_allowed(&self, _: &ClientWorld, _: Posture) -> bool {
            true
        }
    }

    struct Scene {
        state: AgentDispatch,
        world: ClientWorld,
        owner: ObservationOwner,
        queue: Queue,
        context: CommandContext,
        epoch: Option<u64>,
        motion: LocomotionIntent,
        arbiter: ActionArbiter,
    }

    impl Scene {
        fn new() -> Self {
            let (mut world, context, _) = scene();
            world.follow_attack(true, false, context.stamp.created);
            let mut s = Self {
                state: AgentDispatch::default(),
                world,
                owner: ObservationOwner::new(2),
                queue: Queue::default(),
                context,
                epoch: Some(3),
                motion: LocomotionIntent::Idle,
                arbiter: ActionArbiter::default(),
            };
            let mut ally = npc(22);
            ally.name = "Rin".into();
            ally.kind = SpawnKind::Player;
            for event in [
                WorldEvent::Spawns(vec![ally]),
                WorldEvent::HealthPercent {
                    spawn_id: 7,
                    percent: 95,
                },
                WorldEvent::ControlAnswer(Admitted {
                    session_id: 2,
                    event: ControlAnswer::Stun {
                        revision: 0,
                        state: StunState::Clear,
                    },
                }),
                WorldEvent::Group(GroupUpdate::Members {
                    leader: "Rin".into(),
                    members: vec!["Rin".into()],
                }),
            ] {
                assert!(s.apply(event).unwrap().is_none());
            }
            s
        }

        fn frame(&mut self) -> DispatchFrame<'_> {
            self.state.frame(
                &mut self.world,
                &mut self.owner,
                &self.queue,
                self.context,
                self.epoch,
                &mut self.motion,
            )
        }

        fn apply(&mut self, event: WorldEvent) -> Result<Option<Receipt>, Why> {
            let update = WorldUpdate::Game(event);
            let now = self.context.stamp.created;
            let changes = self.world.apply(&update, now, &NoSpells);
            self.state
                .frame(
                    &mut self.world,
                    &mut self.owner,
                    &self.queue,
                    self.context,
                    self.epoch,
                    &mut self.motion,
                )
                .applied(&update, &changes, now, Duration::ZERO, &self.arbiter, true)
        }

        fn view(&self) -> AgentObservation {
            let tick = ObservationInput {
                now: self.context.stamp.created,
                elapsed: Duration::ZERO,
                velocity: [0.0; 3],
                stuck: false,
                in_combat: false,
                assisted: None,
                nav_hint: NavHintObs {
                    navmesh_ready: false,
                    target_reachable: None,
                    target_los: None,
                    clearance_rays: [30.0; 8],
                },
                water: None,
                nav_target: None,
            };
            self.owner
                .live(
                    &self.world,
                    &mut GoalSource::new(GoalDirective::Idle),
                    tick,
                    |_| Some(2.0),
                )
                .unwrap()
        }

        fn ask(&mut self) -> u64 {
            let obs = self.view();
            let mut intent = AgentIntent::default();
            intent.combat.target = Some(TargetAction::Assist {
                member_spawn_id: 22,
                member_revision: self.world.spawn(22).unwrap().revision,
            });
            intent.combat.auto_attack = Some(true);
            let mut frame = self.state.frame(
                &mut self.world,
                &mut self.owner,
                &self.queue,
                self.context,
                self.epoch,
                &mut self.motion,
            );
            let result = self
                .arbiter
                .dispatch(1, &obs, &obs, intent, &mut frame)
                .unwrap();
            assert!(result.iter().any(|o| o.head == ActionHead::AutoAttack
                && o.stage == Stage::Rejected(Why::TargetPendingConfirmation)));
            let seq = self.state.last;
            assert!(self.arbiter.pending_assist(2, seq));
            seq
        }

        fn ordinary(&mut self) {
            let cmd = ClientCommand::Social(
                self.context
                    .stamp
                    .on(SocialCommand::Assist { spawn_id: 22 }),
            );
            self.queue.deliver(&self.world, cmd.clone()).unwrap();
            self.state.external_sent(&self.world, &mut self.owner, &cmd);
        }

        fn no_replay(&mut self) {
            assert_eq!(self.world.take_assisted(), None);
            self.world.select_target(Some(42));
            self.world
                .follow_attack(true, true, self.context.stamp.created);
            assert!(!self.world.take_assisted_attack(self.context.stamp.created));
        }
    }

    fn assisted() -> WorldEvent {
        WorldEvent::Assisted(Assisted { target: Some(42) })
    }

    #[test]
    fn disband_is_unavailable_even_before_an_invitation_arrives() {
        let mut session = Scene::new();
        assert!(session.world.group().is_some() && session.world.group_invitation().is_none());
        let request = CombatRequest::Social(crate::SocialAction::GroupDisband);
        assert_eq!(session.frame().submit(request), Err(Why::ControlRevoked));
        assert_eq!(session.queue.sent.borrow().len(), 0);
    }

    #[test]
    fn assist_selects_once_on_the_original_sequence_and_never_attacks() {
        let mut s = Scene::new();
        s.world.attack_sent(true);
        let seq = s.ask();
        assert_eq!(seq, 2);
        assert!(!s.world.attack().on());
        s.apply(WorldEvent::HealthPercent {
            spawn_id: 22,
            percent: 0,
        })
        .unwrap();
        let request_id = s.world.next_target_request();
        assert!(s.apply(assisted()).unwrap().is_none());
        assert_eq!(s.world.target().selected, Some(42));
        assert!(s.world.target_intent().is_none());
        assert!(s.arbiter.pending_assist(2, seq));
        assert_eq!(s.world.take_assisted(), None);
        s.world.follow_attack(true, true, s.context.stamp.created);
        assert!(!s.world.take_assisted_attack(s.context.stamp.created));
        let receipt = s
            .apply(WorldEvent::TargetAnswer(Admitted {
                session_id: 2,
                event: TargetAnswer::Sent {
                    request_id,
                    state: TargetState {
                        revision: 1,
                        spawn_id: Some(42),
                        available: true,
                    },
                },
            }))
            .unwrap()
            .unwrap();
        assert_eq!(receipt.seq, seq);
        let live = s.view();
        assert!(receipt.settle(&mut s.arbiter, &live).is_some());
        assert_eq!(s.queue.sent.borrow().len(), 3);
        assert_eq!(s.frame().submit(CombatRequest::AttackOff), Ok(3));
    }

    #[test]
    fn empty_assist_drains_only_its_request_and_allows_a_fresh_decision_after_clear() {
        let mut s = Scene::new();
        let seq = s.ask();
        assert!(
            s.apply(WorldEvent::Assisted(Assisted { target: None }))
                .unwrap()
                .is_none()
        );
        assert!(s.owner.assist_idle());
        assert!(s.arbiter.pending_assist(2, seq));
        assert_eq!(s.queue.sent.borrow().len(), 1);
        assert!(s.frame().assisted().is_none());
        assert_eq!(
            s.arbiter.expire(Instant::now(), Duration::ZERO)[0].stage,
            Stage::TimedOut
        );
        let request_id = s.world.next_target_request();
        for (tick, action) in [
            (2, TargetAction::Clear),
            (
                3,
                TargetAction::Assist {
                    member_spawn_id: 22,
                    member_revision: s.world.spawn(22).unwrap().revision,
                },
            ),
        ] {
            let obs = s.view();
            let mut intent = AgentIntent::default();
            intent.combat.target = Some(action);
            let mut frame = s.state.frame(
                &mut s.world,
                &mut s.owner,
                &s.queue,
                s.context,
                s.epoch,
                &mut s.motion,
            );
            let outcomes = s
                .arbiter
                .dispatch(tick, &obs, &obs, intent, &mut frame)
                .unwrap();
            assert_eq!(outcomes[0].stage, Stage::Sent { command_seq: tick });
            if tick == 2 {
                let receipt = s
                    .apply(WorldEvent::TargetAnswer(Admitted {
                        session_id: 2,
                        event: TargetAnswer::Sent {
                            request_id,
                            state: TargetState {
                                revision: 1,
                                spawn_id: None,
                                available: true,
                            },
                        },
                    }))
                    .unwrap()
                    .unwrap();
                let live = s.view();
                assert!(receipt.settle(&mut s.arbiter, &live).is_some());
            }
        }
        assert!(s.apply(assisted()).unwrap().is_none());
        assert_eq!(s.world.target().selected, Some(42));
        assert!(!s.world.attack().on());
    }

    #[test]
    fn takeover_expiry_and_replacement_cannot_redirect_native_targeting() {
        for case in 0..5 {
            let mut s = Scene::new();
            s.ask();
            match case {
                0 => s.epoch = None,
                1 => s.epoch = Some(5),
                2 => {
                    let _ = s.arbiter.expire(Instant::now(), Duration::ZERO);
                }
                3 => {
                    let _ = s.apply(WorldEvent::Spawns(vec![npc(22)])).unwrap();
                }
                _ => s.context.attack_on_assist = true,
            }
            assert!(s.apply(assisted()).is_err());
            assert_eq!(s.world.target().selected, None);
            assert_eq!(s.queue.sent.borrow().len(), 1);
            s.no_replay();
        }
    }

    #[test]
    fn refused_enqueue_leaves_selection_sequence_and_book_untouched() {
        let mut s = Scene::new();
        s.queue.busy = true;
        let select = TargetAction::Select {
            spawn_id: 42,
            revision: s.world.spawn(42).unwrap().revision,
        };
        assert_eq!(
            s.frame().submit(CombatRequest::Target(select)),
            Err(Why::QueueFull)
        );
        assert_eq!(s.state.last, 0);
        assert_eq!(s.world.target().selected, None);
        s.queue.busy = false;
        assert_eq!(s.ask(), 1);
        s.queue.busy = true;
        assert!(matches!(s.apply(assisted()), Err(Why::QueueFull)));
        assert_eq!(s.world.target().selected, None);
        s.no_replay();
    }

    #[test]
    fn an_ordinary_assist_stays_native_and_does_not_poison_handback() {
        let mut s = Scene::new();
        s.epoch = None;
        s.ordinary();
        assert!(!s.owner.assist_idle());
        assert!(s.apply(assisted()).unwrap().is_none());
        assert_eq!(s.world.take_assisted(), Some(42));
        assert!(s.owner.assist_idle());
        assert!(s.frame().assisted().is_none());
        s.epoch = Some(5);
        assert_eq!(s.ask(), 1);
        assert!(s.apply(assisted()).unwrap().is_none());
        assert_eq!(s.world.take_assisted(), None);
        assert_eq!(s.world.target().selected, Some(42));
    }

    #[test]
    fn only_overlapping_human_answers_are_suppressed() {
        let mut s = Scene::new();
        s.ask();
        s.epoch = None;
        s.ordinary();
        for _ in 0..2 {
            assert!(s.apply(assisted()).is_err());
            assert_eq!(s.world.take_assisted(), None);
        }
        s.ordinary();
        assert!(s.apply(assisted()).unwrap().is_none());
        assert_eq!(s.world.take_assisted(), Some(42));
        s.world.select_target(Some(42));
        s.world.follow_attack(true, true, s.context.stamp.created);
        assert!(s.world.take_assisted_attack(s.context.stamp.created));
    }

    #[test]
    fn a_failed_assist_selection_does_not_leak_to_native_input() {
        let mut s = Scene::new();
        let seq = s.ask();
        let request = s.world.next_target_request();
        s.queue.busy = true;
        assert!(matches!(s.apply(assisted()), Err(Why::QueueFull)));
        assert_eq!(s.world.next_target_request(), request);
        assert_eq!(s.world.target().selected, None);
        assert_eq!(s.queue.sent.borrow().len(), 1);
        assert!(s.arbiter.pending_assist(2, seq));
        assert!(s.frame().assisted().is_none());
        s.no_replay();
    }

    #[test]
    fn handback_or_a_stale_stamp_refuses_even_a_stop_before_enqueue() {
        for handed_back in [true, false] {
            let mut s = Scene::new();
            if handed_back {
                s.epoch = None;
            } else {
                s.context.stamp.session_id += 1;
            }
            assert_eq!(
                s.frame().submit(CombatRequest::AttackOff),
                Err(Why::ControlRevoked)
            );
            assert_eq!(s.state.last, 0);
            assert_eq!(s.queue.sent.borrow().len(), 0);
        }
    }

    #[test]
    fn an_unanswered_assist_cannot_block_a_fresh_request_after_quiet() {
        for overlap in [false, true] {
            let mut s = Scene::new();
            s.ask();
            if overlap {
                s.ordinary();
            }
            let member_revision = s.world.spawn(22).unwrap().revision;
            let request = || {
                CombatRequest::Target(TargetAction::Assist {
                    member_spawn_id: 22,
                    member_revision,
                })
            };
            let timeout = Duration::from_secs(2);
            let expired = Instant::now() + timeout;
            s.owner.expire(expired, timeout);
            let _ = s.arbiter.expire(expired, timeout);
            assert_eq!(
                s.frame().submit(request()),
                Err(Why::TargetPendingConfirmation)
            );
            s.context.stamp.created = expired + 2 * timeout;
            s.owner.expire(s.context.stamp.created, timeout);
            assert!(s.owner.assist_idle());
            assert_eq!(s.frame().submit(request()), Ok(2));
        }
    }

    #[test]
    fn a_native_assist_after_quiet_does_not_inherit_a_missing_policy_reply() {
        let mut s = Scene::new();
        s.ask();
        s.epoch = None;
        let timeout = Duration::from_secs(2);
        let now = Instant::now() + timeout;
        s.owner.expire(now, timeout);
        s.context.stamp.created = now + 2 * timeout;
        s.owner.expire(s.context.stamp.created, timeout);
        assert!(s.owner.assist_idle());
        s.ordinary();
        assert!(s.apply(assisted()).unwrap().is_none());
        assert_eq!(s.world.take_assisted(), Some(42));
        assert!(s.frame().assisted().is_none());
    }
}
