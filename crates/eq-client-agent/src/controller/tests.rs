mod trace;

use super::*;
use crate::{
    AgentIntent, CombatRole, NavHintObs, TargetAction, commands::tests::scene,
    dispatch::tests::Queue,
};
use eq_client_core::{
    WorldEvent,
    control::{ControlAnswer, StunState},
    stamp::Admitted,
    world::NoSpells,
};

struct Host {
    world: ClientWorld,
    context: CommandContext,
    queue: Queue,
}

impl Host {
    fn new(policy: Option<PolicyChoice>) -> (Self, AgentController) {
        let (world, context, (spawn_id, revision)) = scene();
        let mut host = Self {
            world,
            context,
            queue: Queue::default(),
        };
        let goals = GoalSource::new(GoalDirective::EngageTarget {
            spawn_id,
            revision,
            role: CombatRole::Solo,
        });
        let mut agent = AgentController::start(1, 2, policy, 240., goals)
            .unwrap()
            .unwrap();
        for event in [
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
        ] {
            let update = WorldUpdate::Game(event);
            let changes = host
                .world
                .apply(&update, host.context.stamp.created, &NoSpells);
            agent
                .applied(host.frame(0).into(), &update, &changes)
                .unwrap();
        }
        (host, agent)
    }

    fn frame(&mut self, ms: u64) -> SimulationFrame<'_> {
        let elapsed = Duration::from_millis(ms);
        let mut commands = self.context;
        commands.stamp.created += elapsed;
        SimulationFrame {
            world: &mut self.world,
            sender: &self.queue,
            commands,
            observation: ObservationInput {
                now: commands.stamp.created,
                elapsed,
                velocity: [0.; 3],
                stuck: false,
                in_combat: false,
                assisted: None,
                nav_hint: NavHintObs {
                    navmesh_ready: false,
                    target_reachable: None,
                    target_los: None,
                    clearance_rays: [30.; 8],
                },
                water: None,
                nav_target: None,
            },
            radius: &|_| Some(2.),
            combat_ticks: true,
        }
    }
}

fn model() -> PolicyChoice {
    PolicyChoice::Ipc("127.0.0.1:1301".parse().unwrap())
}

fn swing(source_id: u16, target_id: u16) -> WorldEvent {
    use eq_client_core::combat::{Damage, DamageOutcome};
    WorldEvent::Damage(Damage {
        source_id,
        target_id,
        kind: 4,
        spell_id: None,
        outcome: DamageOutcome::Miss,
        push: None,
    })
}

#[test]
fn setup_defense_remembers_recent_attacks_after_a_victim_switch() {
    let (mut host, mut agent) = Host::new(Some(model()));
    let recent =
        |a: &AgentController, h: &Host, ms| a.under_attack(&h.world, Duration::from_millis(ms));
    host.apply(
        &mut agent,
        WorldEvent::Spawns(vec![crate::actors::tests::npc(43)]),
        0,
    );
    host.world.attack_sent(true);
    assert!(!recent(&agent, &host, 0));
    host.apply(&mut agent, swing(42, 7), 1);
    assert!(recent(&agent, &host, 5_000));
    assert!(!recent(&agent, &host, 5_001));
    host.apply(&mut agent, swing(42, 7), 5_002);
    host.apply(&mut agent, swing(42, 43), 5_003);
    assert!(recent(&agent, &host, 5_003));
    host.apply(&mut agent, swing(42, 7), 5_004);
    host.apply(
        &mut agent,
        WorldEvent::Spawns(vec![crate::actors::tests::npc(42)]),
        5_005,
    );
    host.apply(&mut agent, swing(42, 43), 5_005);
    assert!(!recent(&agent, &host, 5_005));
    host.apply(&mut agent, swing(99, 7), 5_006);
    assert!(recent(&agent, &host, 5_006));
    assert!(!recent(&agent, &host, 10_006));
}

#[test]
fn group_defense_keeps_the_assist_and_can_select_a_groupmates_attacker() {
    use eq_client_core::{SpawnKind, group::GroupUpdate};
    let (mut host, mut agent) = Host::new(Some(model()));
    let mut peer = crate::actors::tests::npc(22);
    peer.kind = SpawnKind::Player;
    peer.name = "Rin".into();
    host.apply(&mut agent, WorldEvent::Spawns(vec![peer]), 0);
    host.apply(
        &mut agent,
        WorldEvent::Group(GroupUpdate::Members {
            leader: "Example".into(),
            members: vec!["Rin".into()],
        }),
        0,
    );
    let assist = GoalDirective::AssistMember {
        member_spawn_id: 22,
        member_revision: host.world.spawn(22).unwrap().revision,
        role: CombatRole::MeleeDps,
    };
    agent.admission_goal(GoalSource::new(assist.clone()));
    host.apply(&mut agent, swing(42, 22), 0);
    agent.begin_group_defense();
    agent.arm(0);
    assert!(agent.beat(host.frame(0)).unwrap().request.is_none());
    let defense = agent.end_setup_defense().unwrap();
    assert_eq!(defense.source, TrajectorySource::Heuristic);
    assert_eq!(defense.obs.goal, assist);
    assert!(defense.obs.goal_has_live_target);
    assert!(matches!(
        defense.intent.combat.target,
        Some(TargetAction::Select { spawn_id: 42, .. })
    ));
}

#[test]
fn final_defense_cannot_start_a_new_camp_pull() {
    let (mut host, mut agent) = Host::new(Some(model()));
    agent.admission_goal(GoalSource::new(GoalDirective::HoldCamp {
        x: 0.,
        y: 0.,
        z: 0.,
        radius: 100.,
        role: CombatRole::MainTank,
        filter: crate::CampFilter::default(),
    }));
    agent.begin_group_defense();
    agent.arm(0);
    assert!(agent.beat(host.frame(0)).unwrap().request.is_none());
    let frame = agent.end_setup_defense().unwrap();
    assert_eq!(frame.obs.goal, GoalDirective::Idle);
    assert!(!frame.obs.goal_has_live_target);
    assert!(frame.intent.combat.target.is_none());
    assert_eq!(frame.intent.locomotion, LocomotionIntent::Idle);
    assert!(host.queue.sent.borrow().is_empty());
}

#[test]
fn setup_defense_ignores_the_selected_group_attack_and_restores_the_model() {
    use eq_client_core::{
        SpawnKind,
        group::GroupUpdate,
        targets::{TargetAnswer, TargetState},
    };

    let (mut host, mut agent) = Host::new(Some(model()));
    let mut peer = crate::actors::tests::npc(22);
    peer.kind = SpawnKind::Player;
    peer.name = "Rin".into();
    for event in [
        WorldEvent::Spawns(vec![peer, crate::actors::tests::npc(43)]),
        WorldEvent::Group(GroupUpdate::Members {
            leader: "Example".into(),
            members: vec!["Rin".into()],
        }),
        WorldEvent::TargetAnswer(Admitted {
            session_id: 2,
            event: TargetAnswer::Changed {
                request_id: 0,
                state: TargetState {
                    revision: 1,
                    spawn_id: Some(42),
                    available: true,
                },
            },
        }),
        swing(42, 22),
        swing(99, 7),
    ] {
        host.apply(&mut agent, event, 0);
    }
    agent.begin_setup_defense();
    agent.arm(0);
    assert!(agent.setup_defending());
    assert!(agent.beat(host.frame(0)).unwrap().request.is_none());
    assert!(host.queue.sent.borrow().is_empty());
    host.apply(&mut agent, swing(43, 7), 90);
    let request_id = host.world.next_target_request();
    let beat = agent.beat(host.frame(100)).unwrap();
    assert!(beat.request.is_none());
    let waiting = beat.completed.unwrap();
    assert_eq!(waiting.source, TrajectorySource::Heuristic);
    assert_eq!(waiting.obs.goal, GoalDirective::Idle);
    let target = waiting.obs.target.unwrap();
    assert_eq!(target.combat.hitting_group_member, Some(22));
    assert!(target.attackable && !target.combat.goal_authorized);
    assert!(!waiting.obs.goal_has_live_target);
    assert_eq!(waiting.intent, AgentIntent::default());

    let defense = agent.end_setup_defense().unwrap();
    assert_eq!(defense.source, TrajectorySource::Heuristic);
    assert!(defense.obs.goal_has_live_target);
    assert!(matches!(
        defense.intent.combat.target,
        Some(TargetAction::Select { spawn_id: 43, .. })
    ));
    assert_eq!(host.queue.sent.borrow().len(), 1);
    assert!(agent.end_setup_defense().is_none());
    assert!(!agent.setup_defending());
    // Selection still needs a correlated answer across the handoff.
    host.apply(
        &mut agent,
        WorldEvent::TargetAnswer(Admitted {
            session_id: 2,
            event: TargetAnswer::Sent {
                request_id,
                state: TargetState {
                    revision: 2,
                    spawn_id: Some(43),
                    available: true,
                },
            },
        }),
        150,
    );
    let next = agent.beat(host.frame(200)).unwrap().request.unwrap();
    assert_eq!(next.session_id, defense.session_id);
    assert_eq!(next.control_epoch, defense.control_epoch + 1);
    assert!(next.episode_reset && next.recurrent_reset);
    assert!(next.obs.action_outcomes.iter().any(|out| {
        out.origin_tick_id == defense.tick_id
            && out.stage
                == crate::ActionOutcomeStage::Confirmed(crate::ConfirmationKind::TargetChanged)
    }));
    assert!(matches!(
        next.obs.goal,
        GoalDirective::EngageTarget { spawn_id: 42, .. }
    ));
    assert_eq!(
        agent.close().unwrap().source,
        TrajectorySource::Model("ipc".into())
    );
}

#[test]
fn setup_defense_never_takes_recording_only_or_an_open_model_interval() {
    for policy in [None, Some(model())] {
        let (mut host, mut agent) = Host::new(policy);
        agent.arm(0);
        if policy.is_some() {
            assert!(agent.beat(host.frame(0)).unwrap().request.is_some());
        }
        agent.begin_setup_defense();
        assert!(!agent.setup_defending());
        assert!(agent.end_setup_defense().is_none());
        assert_eq!(agent.armed(), policy.is_some());
    }
}

#[test]
fn setup_defense_death_stays_local_and_keeps_heuristic_attribution() {
    let (mut host, mut agent) = Host::new(Some(model()));
    agent.begin_setup_defense();
    agent.arm(0);
    assert!(agent.beat(host.frame(0)).unwrap().request.is_none());
    host.death(&mut agent);
    assert_eq!(agent.close().unwrap().source, TrajectorySource::Heuristic);
    let mut death = host.terminal(&mut agent).unwrap();
    assert_eq!(death.source, TrajectorySource::Heuristic);
    assert!(agent.terminal_input(&death).is_none());
    death.source = TrajectorySource::Model("ipc".into());
    assert!(agent.terminal_input(&death).is_none());
}

#[test]
fn runner_invites_before_binding_use_the_real_queue_and_pending_peer() {
    use eq_client_core::{SpawnKind, group::GroupUpdate};
    let (mut host, mut agent) = Host::new(Some(model()));
    let mut peer = crate::actors::tests::npc(22);
    peer.name = "Rin".into();
    peer.kind = SpawnKind::Player;
    host.apply(&mut agent, WorldEvent::Spawns(vec![peer]), 0);
    host.apply(
        &mut agent,
        WorldEvent::HealthPercent {
            spawn_id: 22,
            percent: 0,
        },
        0,
    );
    let revision = host.world.spawn(22).unwrap().revision;
    let invite = |host: &Host, agent: &mut AgentController, revision| {
        agent.setup_group(
            &host.world,
            &host.queue,
            host.context,
            SocialAction::GroupInvite {
                spawn_id: 22,
                revision,
            },
        )
    };
    assert_eq!(
        invite(&host, &mut agent, revision + 1),
        Err(RejectionReason::StaleRevision)
    );
    host.queue.busy = true;
    assert_eq!(
        invite(&host, &mut agent, revision),
        Err(RejectionReason::QueueFull)
    );
    assert!(agent.evidence.group_idle());
    host.queue.busy = false;
    invite(&host, &mut agent, revision).unwrap();
    host.apply(
        &mut agent,
        WorldEvent::Group(GroupUpdate::Inviting {
            player: "Rin".into(),
        }),
        10,
    );
    assert!(!agent.armed() && agent.capture().is_none() && host.world.group().is_none());
    agent.expire(
        host.context.stamp.created + Duration::from_secs(3),
        Duration::from_secs(2),
    );
    assert_eq!(
        invite(&host, &mut agent, revision),
        Err(RejectionReason::ControlRevoked)
    );
    assert_eq!(
        host.queue.sent.borrow().as_slice(),
        [ClientCommand::Group(
            host.context.stamp.on(host.world.group_invite("Rin"))
        )]
    );
    host.apply(
        &mut agent,
        WorldEvent::Group(GroupUpdate::Members {
            leader: "Example".into(),
            members: vec!["Rin".into()],
        }),
        3100,
    );
    assert!(agent.evidence.group_idle());
    assert_eq!(
        invite(&host, &mut agent, revision),
        Err(RejectionReason::ControlRevoked)
    );
}

#[test]
fn runner_answers_only_the_current_invitation_once_and_never_disbands() {
    use eq_client_core::group::{GroupUpdate, InvitationId, InvitationKind};
    let (mut host, mut agent) = Host::new(None);
    host.apply(
        &mut agent,
        WorldEvent::Group(GroupUpdate::Invited {
            inviter: "Rin".into(),
            player: "Example".into(),
            kind: InvitationKind::Initial,
            id: InvitationId::new(7),
        }),
        0,
    );
    let mut send = |action| agent.setup_group(&host.world, &host.queue, host.context, action);
    for action in [
        SocialAction::GroupDisband,
        SocialAction::Chat {
            channel: crate::ChatChannel::Say,
            target: None,
            text: "Hello".into(),
        },
    ] {
        assert_eq!(send(action), Err(RejectionReason::ControlRevoked));
    }
    assert_eq!(
        send(SocialAction::GroupAccept { invitation_id: 6 }),
        Err(RejectionReason::StaleRevision)
    );
    assert_eq!(
        send(SocialAction::GroupDecline { invitation_id: 6 }),
        Err(RejectionReason::StaleRevision)
    );
    send(SocialAction::GroupAccept { invitation_id: 7 }).unwrap();
    assert_eq!(
        send(SocialAction::GroupDecline { invitation_id: 7 }),
        Err(RejectionReason::ControlRevoked)
    );
    assert_eq!(
        send(SocialAction::GroupAccept { invitation_id: 7 }),
        Err(RejectionReason::ControlRevoked)
    );
    assert_eq!(
        host.queue.sent.borrow().as_slice(),
        [ClientCommand::Group(
            host.context.stamp.on(host.world.group_follow())
        )]
    );
    host.apply(
        &mut agent,
        WorldEvent::Group(GroupUpdate::Following {
            inviter: "Rin".into(),
        }),
        10,
    );
    assert!(!agent.evidence.group_idle() && host.world.group().is_none());
}

fn action(step: &AgentStepInput) -> AgentActionReply {
    AgentActionReply {
        agent_id: step.agent_id,
        session_id: step.session_id,
        control_epoch: step.control_epoch,
        tick_id: step.tick_id,
        policy_version: 7,
        intent: AgentIntent {
            locomotion: LocomotionIntent::Steer {
                forward: 1.,
                strafe: 0.,
                turn: 0.25,
            },
            ..AgentIntent::default()
        },
    }
}

#[test]
fn model_and_baseline_consider_the_same_observed_actor_without_a_network_session() {
    for policy in [Some(model()), Some(PolicyChoice::Heuristic)] {
        let (mut host, mut agent) = Host::new(policy);
        assert!(!agent.armed());
        agent.arm(0);
        let beat = agent.beat(host.frame(0)).unwrap();
        if let Some(step) = beat.request {
            assert!(agent.reply(host.frame(5), action(&step)).unwrap());
        }
        let first = agent.close().unwrap();
        assert!(matches!(
            first.intent.combat.target,
            Some(TargetAction::Consider { spawn_id: 42, .. })
        ));
        assert_eq!(host.queue.sent.borrow().len(), 1);
        let next = agent.beat(host.frame(1_100)).unwrap();
        if let Some(step) = next.request {
            assert!(agent.reply(host.frame(1_105), action(&step)).unwrap());
        }
        // Never overlap two unnumbered queries of the same actor.
        assert_eq!(host.queue.sent.borrow().len(), 1);
        assert!(
            agent
                .close()
                .unwrap()
                .action_outcomes
                .iter()
                .any(|o| matches!(
                    o.stage,
                    crate::ActionOutcomeStage::Rejected(RejectionReason::TargetPendingConfirmation)
                ))
        );
    }
}

#[test]
fn model_cannot_send_a_helper_behind_an_attacker() {
    use eq_client_core::targets::{TargetAnswer, TargetState};
    let (mut host, mut agent) = Host::new(Some(model()));
    host.apply(
        &mut agent,
        WorldEvent::TargetAnswer(Admitted {
            session_id: 2,
            event: TargetAnswer::Changed {
                request_id: 0,
                state: TargetState {
                    revision: 1,
                    spawn_id: Some(42),
                    available: true,
                },
            },
        }),
        0,
    );
    host.apply(&mut agent, swing(42, 7), 1);
    agent.arm(0);
    let step = agent.beat(host.frame(10)).unwrap().request.unwrap();
    let target = step.obs.target.as_ref().unwrap();
    assert!(target.combat.is_hitting_me);
    let mut reply = action(&step);
    reply.intent.locomotion = LocomotionIntent::StickTarget {
        spawn_id: 42,
        revision: target.revision,
        desired_range: 9.,
        behind: true,
    };
    assert!(agent.reply(host.frame(15), reply).unwrap());
    let now = host.context.stamp.created + Duration::from_millis(16);
    assert!(matches!(
        agent.motion(now),
        LocomotionIntent::StickTarget {
            spawn_id: 42,
            behind: false,
            ..
        }
    ));
}

#[test]
fn a_new_hold_stops_only_walking_to_that_creature_and_keeps_the_episode() {
    let (mut host, mut agent) = Host::new(Some(model()));
    agent.arm(0);
    let step = agent.beat(host.frame(10)).unwrap().request.unwrap();
    assert!(agent.reply(host.frame(15), action(&step)).unwrap());
    let revision = host.world.spawn(42).unwrap().revision;
    let hold = || crate::PullHold::new(true, [(42, revision)]);
    agent.set_pull_hold(hold());
    let now = host.context.stamp.created + Duration::from_millis(16);
    assert!(matches!(agent.motion(now), LocomotionIntent::Steer { .. }));
    let next = agent.beat(host.frame(100)).unwrap();
    assert!(next.completed.is_some());
    let next = next.request.unwrap();
    assert_eq!(next.episode_id, step.episode_id);
    // A reply decided before the hold cannot walk to the creature either.
    agent.set_pull_hold(crate::PullHold::default());
    let mut chase = action(&next);
    chase.intent.locomotion = LocomotionIntent::StickTarget {
        spawn_id: 42,
        revision,
        desired_range: 9.,
        behind: false,
    };
    agent.motion = chase.intent.locomotion.clone();
    agent.set_pull_hold(hold());
    assert_eq!(agent.motion(now), &LocomotionIntent::Idle);
    let _ = agent.reply(host.frame(105), chase);
    let now = host.context.stamp.created + Duration::from_millis(106);
    assert_eq!(agent.motion(now), &LocomotionIntent::Idle);
}

#[test]
fn a_policy_attack_stop_reaches_the_recording_and_next_observation_once() {
    use crate::{ActionHead, ActionOutcomeStage as Stage, ConfirmationKind};
    let (mut host, mut agent) = Host::new(Some(model()));
    host.world.attack_sent(true);
    agent.arm(0);
    let step = agent.beat(host.frame(0)).unwrap().request.unwrap();
    let mut reply = action(&step);
    reply.intent.combat.auto_attack = Some(false);
    assert!(agent.reply(host.frame(5), reply).unwrap());
    assert!(!host.world.attack().on());
    let next = agent.beat(host.frame(100)).unwrap();
    let recorded = next.completed.unwrap().action_outcomes;
    let observed = next.request.unwrap().obs.action_outcomes;
    assert_eq!(recorded, observed);
    let stages = recorded
        .iter()
        .filter(|o| o.head == ActionHead::AutoAttack)
        .map(|o| {
            assert_eq!(o.origin_tick_id, step.tick_id);
            &o.stage
        })
        .collect::<Vec<_>>();
    assert_eq!(
        stages,
        [
            &Stage::Sent { command_seq: 1 },
            &Stage::Confirmed(ConfirmationKind::AttackChanged)
        ]
    );
    agent.expire(
        host.context.stamp.created + Duration::from_secs(5),
        Duration::from_secs(2),
    );
    let later = agent.beat(host.frame(5100)).unwrap().request.unwrap();
    assert!(
        later
            .obs
            .action_outcomes
            .iter()
            .all(|o| o.head != ActionHead::AutoAttack)
    );
}

#[test]
fn human_owns_every_frame_until_a_fresh_handback_sample() {
    let (mut host, mut agent) = Host::new(Some(model()));
    agent.arm(0);
    let step = agent.beat(host.frame(0)).unwrap().request.unwrap();
    let reply = action(&step);
    assert!(agent.reply(host.frame(10), reply.clone()).unwrap());
    let now = host.context.stamp.created;
    assert_ne!(
        agent.motion(now + Duration::from_millis(11)),
        &LocomotionIntent::Idle
    );
    assert!(agent.manual_input(20));
    assert_eq!(
        agent.motion(now + Duration::from_millis(20)),
        &LocomotionIntent::Idle
    );
    let human = agent.beat(host.frame(20)).unwrap();
    assert!(human.request.is_none());
    assert!(!agent.reply(host.frame(21), reply).unwrap());
    assert!(!agent.armed());
    agent.arm(100);
    let same = agent.beat(host.frame(100)).unwrap();
    assert!(same.request.is_none());
    assert_eq!(
        same.completed.unwrap().source,
        TrajectorySource::HumanTakeover
    );
    let resume = agent.beat(host.frame(200)).unwrap().request.unwrap();
    assert!(resume.recurrent_reset && !resume.episode_reset);
    let answer = action(&resume);
    assert!(agent.reply(host.frame(220), answer.clone()).unwrap());
    assert!(!agent.reply(host.frame(221), answer).unwrap());
    assert_eq!(
        agent.motion(now + Duration::from_millis(520)),
        &LocomotionIntent::Idle
    );
}

#[test]
fn recording_never_arms_and_invalid_navigation_cancels_outstanding_input() {
    let (mut host, mut agent) = Host::new(None);
    agent.arm(0);
    assert!(agent.beat(host.frame(0)).unwrap().request.is_none());
    assert_eq!(agent.close().unwrap().source, TrajectorySource::Human);
    let (mut host, mut agent) = Host::new(Some(model()));
    agent.arm(0);
    let step = agent.beat(host.frame(0)).unwrap().request.unwrap();
    let mut frame = host.frame(10);
    frame.observation.nav_hint.clearance_rays[0] = f32::NAN;
    assert_eq!(
        agent.reply(frame, action(&step)),
        Err(RejectionReason::ControlRevoked)
    );
    assert!(!agent.reply(host.frame(20), action(&step)).unwrap());
    assert!(agent.close().unwrap().fallback_tick);
    assert_eq!(host.queue.sent.borrow().len(), 0);
}

impl Host {
    fn apply(&mut self, agent: &mut AgentController, event: WorldEvent, ms: u64) {
        let update = WorldUpdate::Game(event);
        let now = self.context.stamp.created + Duration::from_millis(ms);
        let changes = self.world.apply(&update, now, &NoSpells);
        self.context.stamp.session_id = self.world.session_id().unwrap();
        agent
            .applied(self.frame(ms).into(), &update, &changes)
            .unwrap();
    }

    fn death(&mut self, agent: &mut AgentController) {
        self.apply(
            agent,
            WorldEvent::ZoningAnswer(Admitted {
                session_id: 2,
                event: eq_client_core::ZoningAnswer::DeathBind,
            }),
            40,
        );
        assert!(self.world.is_dead());
    }

    fn terminal(&self, agent: &mut AgentController) -> Result<TrajectoryFrame, ObservationGap> {
        let elapsed = Duration::from_millis(40);
        let wall = CollisionWorld::new([
            [[5., -10., -40.], [5., -10., 40.], [5., 10., 40.]],
            [[5., -10., -40.], [5., 10., 40.], [5., 10., -40.]],
        ])
        .unwrap();
        agent.terminal(
            &self.world,
            Some(&wall),
            self.context.stamp.created + elapsed,
            elapsed,
        )
    }
}

#[test]
fn gap_resets_once_without_forgetting_a_sent_target_switch() {
    use crate::{ActionOutcomeStage, ConfirmationKind};
    use eq_client_core::targets::{TargetAnswer, TargetState};
    let (mut host, mut agent) = Host::new(Some(model()));
    agent.arm(0);
    let first = agent.beat(host.frame(0)).unwrap().request.unwrap();
    let request_id = host.world.next_target_request();
    let mut reply = action(&first);
    reply.intent.combat.target = Some(TargetAction::Select {
        spawn_id: 42,
        revision: host.world.spawn(42).unwrap().revision,
    });
    assert!(agent.reply(host.frame(5), reply).unwrap());
    assert_eq!(host.queue.sent.borrow().len(), 1);
    let now = host.context.stamp.created + Duration::from_millis(6);
    assert_ne!(agent.motion(now), &LocomotionIntent::Idle);
    assert_eq!(agent.gap().unwrap().tick_id, first.tick_id);
    assert!(agent.gap().is_none());
    assert_eq!(agent.motion(now), &LocomotionIntent::Idle);
    host.apply(
        &mut agent,
        WorldEvent::TargetAnswer(Admitted {
            session_id: 2,
            event: TargetAnswer::Sent {
                request_id,
                state: TargetState {
                    revision: 1,
                    spawn_id: Some(42),
                    available: true,
                },
            },
        }),
        10,
    );
    let next = agent.beat(host.frame(20)).unwrap().request.unwrap();
    assert_eq!(next.episode_id, first.episode_id + 1);
    assert_eq!(next.control_epoch, first.control_epoch + 1);
    assert!(next.episode_reset && next.recurrent_reset && !next.prev_tick_fallback);
    let stages: Vec<_> = next
        .obs
        .action_outcomes
        .iter()
        .map(|outcome| {
            assert_eq!(outcome.origin_tick_id, first.tick_id);
            outcome.stage.clone()
        })
        .collect();
    assert_eq!(
        stages,
        [
            ActionOutcomeStage::Sent { command_seq: 1 },
            ActionOutcomeStage::Confirmed(ConfirmationKind::TargetChanged),
        ]
    );
    assert_eq!(host.queue.sent.borrow().len(), 1);
}

#[test]
fn gap_revokes_an_open_request_and_does_not_take_control_from_the_player() {
    let (mut host, mut agent) = Host::new(Some(model()));
    agent.arm(0);
    let first = agent.beat(host.frame(0)).unwrap().request.unwrap();
    assert!(agent.gap().unwrap().fallback_tick);
    let _ = agent.beat(host.frame(10)).unwrap();
    assert!(!agent.reply(host.frame(15), action(&first)).unwrap());
    assert!(agent.manual_input(20));
    let _ = agent.gap();
    assert!(agent.beat(host.frame(30)).unwrap().request.is_none());
    assert_eq!(
        agent.close().unwrap().source,
        TrajectorySource::HumanTakeover
    );
    assert!(host.queue.sent.borrow().is_empty());
}

#[test]
fn death_closes_on_its_update_without_sending_a_request_or_completing_handback() {
    let (mut host, mut agent) = Host::new(Some(model()));
    agent.arm(0);
    let first = agent.beat(host.frame(0)).unwrap().request.unwrap();
    assert!(agent.manual_input(10));
    assert!(agent.beat(host.frame(11)).unwrap().request.is_none());
    agent.arm(15);
    host.death(&mut agent);
    let prior = agent.close().unwrap();
    let terminal = host.terminal(&mut agent).unwrap();
    assert_eq!(terminal.tick_id, prior.tick_id + 1);
    assert_eq!(terminal.episode_id, first.episode_id);
    assert_eq!(terminal.control_epoch, prior.control_epoch);
    assert_eq!(terminal.obs.tick_ms, 40);
    assert_eq!(terminal.source, TrajectorySource::HumanTakeover);
    assert!(agent.terminal_input(&terminal).is_none());
    assert!(!terminal.fallback_tick && !agent.armed());
    assert_eq!(terminal.obs.events, [crate::AgentEvent::SelfDied]);
    assert_eq!(terminal.obs.self_state.posture, crate::PostureKind::Dead);
    assert_eq!(
        terminal.obs.nav_hint.navmesh_ready,
        prior.obs.nav_hint.navmesh_ready
    );
    assert!(terminal.obs.nav_hint.target_los.is_none());
    assert!(terminal.obs.nav_hint.target_reachable.is_none());
    assert!(agent.close().is_none());
    assert_eq!(host.terminal(&mut agent), Err(ObservationGap::Admission));
    assert!(host.queue.sent.borrow().is_empty());
}

#[test]
fn death_recasts_from_the_final_position_and_heading() {
    let (mut host, mut agent) = Host::new(Some(model()));
    agent.arm(0);
    let _ = agent.beat(host.frame(0)).unwrap();
    host.apply(
        &mut agent,
        WorldEvent::Position {
            spawn_id: 7,
            position: eq_client_core::WorldPosition {
                y: 2.,
                heading: eq_client_core::FULL_TURN / 4.,
                ..Default::default()
            },
            velocity: [0.; 3],
            forward: 0.,
            turn: 0.,
        },
        30,
    );
    host.death(&mut agent);
    assert!(agent.close().is_some());
    let terminal = host.terminal(&mut agent).unwrap();
    // Facing west, north is on the right. The wall is at EQ Y = 5.
    assert!((terminal.obs.nav_hint.clearance_rays[2] - 3.).abs() < 1e-4);
    assert!((terminal.obs.nav_hint.clearance_rays[0] - 50.).abs() < 1e-4);
}

#[test]
fn death_cannot_reuse_old_rays_for_missing_or_foreign_geometry() {
    for missing in [true, false] {
        let (mut host, mut agent) = Host::new(None);
        let _ = agent.beat(host.frame(0)).unwrap();
        host.death(&mut agent);
        assert!(agent.close().is_some());
        let result = if missing {
            let elapsed = Duration::from_millis(40);
            agent.terminal(
                &host.world,
                None,
                host.context.stamp.created + elapsed,
                elapsed,
            )
        } else {
            agent.navigation.as_mut().unwrap().admission += 1;
            host.terminal(&mut agent)
        };
        assert_eq!(result, Err(ObservationGap::Navigation));
        assert_eq!(host.terminal(&mut agent), Err(ObservationGap::Admission));
    }
}

#[test]
fn unavailable_navigation_keeps_the_respawn_marker_without_replaying_death() {
    check_respawn_after_death(true);
}

#[test]
fn skipping_terminal_capture_discards_death_before_the_next_update() {
    check_respawn_after_death(false);
}

fn check_respawn_after_death(attempt_capture: bool) {
    use crate::AgentEvent;
    let (mut host, mut agent) = Host::new(None);
    let player = host.world.player().unwrap().clone();
    host.death(&mut agent);
    assert!(agent.close().is_none());
    if attempt_capture {
        assert_eq!(host.terminal(&mut agent), Err(ObservationGap::Navigation));
    }
    assert!(agent.new_episode().is_none());
    host.apply(
        &mut agent,
        WorldEvent::Entered {
            capabilities: vec![],
            choices: vec![],
            session_id: 3,
            zone: "arena".into(),
            player: Box::new(player),
            far_clip: None,
            server: eq_client_core::server_rules::Server::EqEmu,
            zone_id: 0,
        },
        50,
    );
    agent.select_goal(GoalDirective::Idle, 50);
    host.apply(
        &mut agent,
        WorldEvent::HealthPercent {
            spawn_id: 7,
            percent: 78,
        },
        51,
    );
    host.apply(
        &mut agent,
        WorldEvent::ControlAnswer(Admitted {
            session_id: 3,
            event: ControlAnswer::Stun {
                revision: 0,
                state: StunState::Clear,
            },
        }),
        52,
    );
    let _ = agent.beat(host.frame(100)).unwrap();
    assert_eq!(
        agent.close().unwrap().obs.events,
        [
            AgentEvent::ZoneChanged {
                zone: "arena".into(),
                admission_id: 3
            },
            AgentEvent::SelfRespawned {
                zone: "arena".into()
            },
        ]
    );
}

#[test]
fn dying_with_an_outstanding_policy_request_records_exactly_one_missed_reply() {
    let (mut host, mut agent) = Host::new(Some(model()));
    agent.arm(0);
    let step = agent.beat(host.frame(0)).unwrap().request.unwrap();
    host.death(&mut agent);
    let prior = agent.close().unwrap();
    assert!(prior.fallback_tick);
    let death = host.terminal(&mut agent).unwrap();
    assert_eq!(death.source, TrajectorySource::Model("ipc".into()));
    assert_eq!(death.session_id, prior.session_id);
    assert_eq!(death.agent_id, prior.agent_id);
    assert_eq!(death.control_epoch, step.control_epoch);
    assert_eq!(death.episode_id, step.episode_id);
    assert!(!death.fallback_tick && !death.recurrent_reset && !death.episode_reset);
    assert_eq!(death.intent, AgentIntent::default());
    assert_eq!(death.obs.events, [crate::AgentEvent::SelfDied]);
    let notice = agent.terminal_input(&death).unwrap();
    assert!(notice.prev_tick_fallback);
    assert_eq!(notice.obs, death.obs);
    assert!(!agent.reply(host.frame(49), action(&notice)).unwrap());
    assert!(!agent.reply(host.frame(50), action(&step)).unwrap());
    assert!(agent.capture().is_none());
    assert!(host.queue.sent.borrow().is_empty());
}

#[test]
fn terminal_feedback_for_an_applied_action_cannot_arm_the_next_episode() {
    let (mut host, mut agent) = Host::new(Some(model()));
    agent.arm(0);
    let step = agent.beat(host.frame(0)).unwrap().request.unwrap();
    assert!(agent.reply(host.frame(10), action(&step)).unwrap());
    host.death(&mut agent);
    assert!(!agent.close().unwrap().fallback_tick);
    let death = host.terminal(&mut agent).unwrap();
    let notice = agent.terminal_input(&death).unwrap();
    assert!(notice.is_terminal());
    assert!(!notice.prev_tick_fallback && !notice.episode_reset && !notice.recurrent_reset);
    assert_eq!(notice.tick_id, step.tick_id + 1);
    assert_eq!(notice.episode_id, step.episode_id);
    assert_eq!(notice.control_epoch, step.control_epoch);
    assert!(agent.new_episode().is_none());
    assert!(agent.terminal_input(&death).is_none());
    assert!(!agent.reply(host.frame(50), action(&notice)).unwrap());
}

#[test]
fn an_unsent_first_request_has_no_transition_to_close() {
    let (mut host, mut agent) = Host::new(Some(model()));
    agent.arm(0);
    let step = agent.beat(host.frame(0)).unwrap().request.unwrap();
    agent.send_failed(&step);
    host.death(&mut agent);
    assert!(agent.close().unwrap().fallback_tick);
    let death = host.terminal(&mut agent).unwrap();
    assert!(agent.terminal_input(&death).is_none());
}

#[test]
fn terminal_feedback_requires_the_exact_previous_model_transition() {
    let (mut host, mut agent) = Host::new(Some(model()));
    agent.arm(0);
    let step = agent.beat(host.frame(0)).unwrap().request.unwrap();
    assert!(agent.reply(host.frame(10), action(&step)).unwrap());
    host.death(&mut agent);
    let _ = agent.close().unwrap();
    let death = host.terminal(&mut agent).unwrap();
    for case in 0..7 {
        let mut foreign = death.clone();
        match case {
            0 => foreign.agent_id += 1,
            1 => foreign.session_id ^= 1,
            2 => foreign.episode_id += 1,
            3 => foreign.control_epoch += 1,
            4 => foreign.tick_id += 1,
            5 => foreign.source = TrajectorySource::HumanTakeover,
            _ => foreign.obs.events.clear(),
        }
        assert!(agent.terminal_input(&foreign).is_none(), "case {case}");
    }
    assert!(agent.terminal_input(&death).unwrap().is_terminal());
    assert!(agent.capture().is_none());
}
