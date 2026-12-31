//! Exercise the actual windowless host from a speed report through a policy
//! reply to its stamped attack and physical movement proposals.
use super::*;
use eq_client_agent::{AgentIntent, LocomotionIntent};
use eq_client_core::{
    BaseAttributes, Coins, PostureState, SpawnKind, SpawnState, SpeedInputAcceptance,
    SpeedInputState, StepCommand,
    combat::{Damage, DamageOutcome},
    control::{ControlAnswer, StunState},
    inventory::InventoryUpdate,
    movement::{MotionAnswer, MotionCommand},
    stamp::Admitted,
    targets::{TargetAnswer, TargetState},
};
use zone::cache::tests::{entry, ready_zone};

#[path = "combat_step_tests/camp_plan.rs"]
mod camp_plan;
#[path = "combat_step_tests/defense.rs"]
mod defense;
#[path = "combat_step_tests/routes.rs"]
mod routes;
#[path = "combat_step_tests/speed.rs"]
mod speed;
#[path = "combat_step_tests/swim_camp.rs"]
mod swim_camp;

fn attacker() -> SpawnState {
    SpawnState {
        body_type: None,
        class: Some(1),
        spawn_id: 42,
        name: "a_bandit".into(),
        kind: SpawnKind::Npc,
        race: 1,
        gender: 0,
        position: WorldPosition {
            y: 6.,
            z: 3.75,
            ..WorldPosition::default()
        },
        velocity: [0.; 3],
        forward: 0.,
        walk_speed: 0.,
        run_speed: 0.,
        size: 6.,
        invisible: false,
        appearance: eq_client_core::appearance::Appearance::default(),
        level: 1,
        listing: eq_client_core::listing::Listing::default(),
        name_parts: eq_client_core::names::NameParts::default(),
        pet_owner: None,
        hp_percent: Some(100),
        posture: Some(PostureState::Standing),
    }
}

fn motion(event: MotionAnswer) -> WorldEvent {
    WorldEvent::MotionAnswer(Admitted {
        session_id: 7,
        event,
    })
}

fn admitted(rig: &mut Rig) {
    admit_fight(rig, 0, |_, _| {});
}

fn admit_fight(rig: &mut Rig, kind: u8, setup: impl Fn(&mut PlayerState, &mut SpawnState)) {
    admit_beside(rig, setup);
    rig.receive(ClientEvent::World(WorldEvent::Damage(Damage {
        source_id: 42,
        target_id: 9,
        kind,
        spell_id: None,
        outcome: DamageOutcome::Hit(1),
        push: None,
    })));
}

/// Select an opponent that has not attacked anyone yet.
fn admit_beside(rig: &mut Rig, setup: impl Fn(&mut PlayerState, &mut SpawnState)) {
    admit_with(rig, &[], setup);
}

fn admit_with(
    rig: &mut Rig,
    extra: &[Capability],
    setup: impl Fn(&mut PlayerState, &mut SpawnState),
) {
    let mut enemy = attacker();
    rig.host.connected();
    for mut update in entry() {
        if let WorldUpdate::Game(WorldEvent::Entered {
            capabilities,
            player,
            ..
        }) = &mut update
        {
            capabilities.extend([
                Capability::Combat,
                Capability::RangedCombat,
                Capability::Moving,
                Capability::Targeting,
                Capability::Assisting,
                Capability::Talking,
            ]);
            capabilities.extend_from_slice(extra);
            player.base_attributes = Some(BaseAttributes {
                strength: 90,
                ..BaseAttributes::default()
            });
            let body = eq_client_movement::body_model::NativeBody::read(
                eq_client_assets::body::DefinitionRadius::for_testing(3.),
                "",
                "HUM",
                eq_client_movement::body_model::Identity {
                    session: 7,
                    class: 1,
                    form: (1, 0, 6.),
                },
            )
            .unwrap()
            .dimensions(Some(0))
            .unwrap();
            player.position.z = body.feet_offset;
            player.walk_speed = 0.7;
            player.run_speed = 1.25;
            setup(player, &mut enemy);
            if player.skills.is_some() {
                capabilities.push(Capability::Abilities);
            }
        }
        rig.host.apply(&update, rig.now, &mut rig.output);
    }
    rig.host.motion.test_clock(rig.now);
    for event in [
        WorldEvent::BuffSnapshot(vec![]),
        WorldEvent::Inventory(InventoryUpdate::Snapshot(vec![])),
        WorldEvent::Coins(Coins::default()),
        WorldEvent::CoinsElsewhere {
            cursor: Coins::default(),
            bank: Coins::default(),
            given: Coins::default(),
            offered: Coins::default(),
        },
        WorldEvent::HealthPercent {
            spawn_id: 9,
            percent: 95,
        },
        WorldEvent::ControlAnswer(Admitted {
            session_id: 7,
            event: ControlAnswer::Stun {
                revision: 0,
                state: StunState::Clear,
            },
        }),
        motion(MotionAnswer::SpeedInputsRequired { revision: 1 }),
        WorldEvent::Spawns(vec![enemy]),
        WorldEvent::TargetAnswer(Admitted {
            session_id: 7,
            event: TargetAnswer::Changed {
                request_id: 0,
                state: TargetState {
                    revision: 1,
                    spawn_id: Some(42),
                    available: true,
                },
            },
        }),
    ] {
        rig.receive(ClientEvent::World(event));
    }
}

fn acknowledge_speed(rig: &mut Rig, granted: bool) {
    acknowledge_speed_at(rig, granted, 22.);
}

fn acknowledge_speed_at(rig: &mut Rig, granted: bool, speed: f32) {
    grant_motion(rig, granted, speed, None);
}

fn grant_motion(
    rig: &mut Rig,
    granted: bool,
    speed: f32,
    swim: Option<eq_client_core::movement::SwimCalibration>,
) {
    let ClientCommand::Motion(command) = rig.sent.try_recv().unwrap() else {
        panic!("expected speed report")
    };
    let MotionCommand::SpeedInputs {
        revision,
        report_id,
        state: SpeedInputState::Ready(inputs),
    } = command.command
    else {
        panic!("expected measured speed inputs")
    };
    rig.receive(ClientEvent::World(motion(MotionAnswer::State {
        swim,
        diagonal: eq_client_core::DiagonalRates::default(),
        units_per_second: Some(speed),
        backward_units_per_second: Some(2.),
        walk_units_per_second: None,
        strafe_units_per_second: Some(3.),
        strafe_walk_units_per_second: None,
        swim_backward_units_per_second: None,
        falls: true,
        jump_factor: 1.,
    })));
    rig.receive(ClientEvent::World(WorldEvent::SpeedInputsAccepted(
        SpeedInputAcceptance {
            session_id: command.stamp.session_id,
            revision,
            report_id,
            inputs,
            granted,
        },
    )));
}

fn walk(rig: &mut Rig, attack: bool) {
    let row = rig
        .host
        .decide(rig.now, None, &mut rig.output)
        .expect("complete observation");
    let mut intent = AgentIntent {
        locomotion: LocomotionIntent::Steer {
            forward: 1.,
            strafe: 0.,
            turn: 0.,
        },
        ..AgentIntent::default()
    };
    if attack {
        let actor = row.obs.target.as_ref().expect("selected attacker");
        assert!(actor.attackable && actor.combat.goal_authorized);
        intent.combat.auto_attack = Some(true);
    }
    let reply = AgentActionReply {
        agent_id: row.agent_id,
        session_id: row.session_id,
        control_epoch: row.control_epoch,
        tick_id: row.tick_id,
        policy_version: 1,
        intent,
    };
    assert!(rig.host.apply_reply(rig.now, reply, &mut rig.output));
}

/// The first proposal establishes the start. Only advance from the worker's
/// reported position, while the original steering decision is still valid.
fn advancing(rig: &mut Rig, cache: &mut ZoneCache, mut stamp: Stamp, mut position: WorldPosition) {
    for _ in 0..2 {
        rig.receive(ClientEvent::World(motion(MotionAnswer::Sent {
            created: stamp.created,
            position,
            refused: None,
        })));
        rig.now += Duration::from_millis(50);
        rig.host.motion.test_clock(rig.now);
        rig.host.prepare(Some(cache), rig.now, &mut rig.output);
        rig.host.advance(rig.now);
        let ClientCommand::Step(step) = rig.sent.try_recv().expect("sustained movement") else {
            panic!("expected another step without replaying attack");
        };
        let StepCommand::Ground { request, state } = step.command else {
            panic!("expected a grounded step");
        };
        assert!(state.held() && state.velocity()[1] > 0.);
        assert_eq!(step.stamp.session_id, stamp.session_id);
        assert_eq!(step.stamp.created, rig.now);
        assert!(rig.host.world.attack().on());
        assert!(rig.sent.try_recv().is_err());
        stamp = step.stamp;
        assert!(request.position.y > position.y);
        position = request.position;
    }
}

#[test]
fn a_named_member_requires_a_fresh_unambiguous_spawn_after_replacement() {
    use eq_client_agent::GoalDirective;
    use eq_client_core::group::GroupUpdate;
    let mut rig = Rig::new(
        12,
        &[
            "--policy",
            "heuristic",
            "--eq-dir",
            "fixture",
            "--goal",
            "assist:Rin,melee-dps",
        ],
    );
    rig.ready(7);
    let mut member = attacker();
    member.kind = SpawnKind::Player;
    member.name = "Rin".into();
    rig.receive(ClientEvent::World(WorldEvent::Group(
        GroupUpdate::Members {
            leader: "Rin".into(),
            members: vec!["Rin".into()],
        },
    )));
    rig.tick(0);
    assert!(!rig.host.goal_bound);
    rig.receive(ClientEvent::World(WorldEvent::Spawns(vec![member.clone()])));
    rig.tick(1);
    let original = rig.host.controller.as_ref().unwrap().base_goal().clone();
    assert!(matches!(
        original,
        GoalDirective::AssistMember {
            member_spawn_id: 42,
            ..
        }
    ));
    member.spawn_id = 43;
    rig.receive(ClientEvent::World(WorldEvent::Spawns(vec![member.clone()])));
    rig.tick(2);
    assert!(!rig.host.goal_bound);
    assert_eq!(
        rig.host.controller.as_ref().unwrap().base_goal(),
        &GoalDirective::Idle
    );
    member.spawn_id = 42;
    member.name = "SomeoneElse".into();
    rig.receive(ClientEvent::World(WorldEvent::Spawns(vec![member])));
    rig.tick(3);
    let revision = rig.host.world.spawn(43).unwrap().revision;
    assert!(matches!(rig.host.controller.as_ref().unwrap().base_goal(),
        GoalDirective::AssistMember {member_spawn_id: 43, member_revision, ..}
        if *member_revision == revision));
}

#[test]
fn assist_reply_expires_before_receive_can_submit_a_followup_selection() {
    use eq_client_agent::TargetAction;
    use eq_client_core::{
        group::GroupUpdate,
        socials::{Assisted, SocialCommand},
    };
    for delay in [1, 3] {
        let mut rig = Rig::new(
            8,
            &["--policy", "ipc://127.0.0.1:5000", "--eq-dir", "fixture"],
        );
        let mut cache = ready_zone();
        admitted(&mut rig);
        let ally = SpawnState {
            spawn_id: 22,
            name: "Rin".into(),
            kind: SpawnKind::Player,
            ..attacker()
        };
        rig.receive(ClientEvent::World(WorldEvent::Spawns(vec![ally])));
        rig.receive(ClientEvent::World(WorldEvent::Group(
            GroupUpdate::Members {
                leader: "Rin".into(),
                members: vec!["Rin".into()],
            },
        )));
        rig.host.prepare(Some(&mut cache), rig.now, &mut rig.output);
        acknowledge_speed(&mut rig, true);
        rig.now += Duration::from_millis(50);
        rig.host.prepare(Some(&mut cache), rig.now, &mut rig.output);
        let row = rig.host.decide(rig.now, None, &mut rig.output).unwrap();
        let mut intent = AgentIntent::default();
        intent.combat.target = Some(TargetAction::Assist {
            member_spawn_id: 22,
            member_revision: row.obs.group[0].revision.unwrap(),
        });
        let reply = AgentActionReply {
            agent_id: row.agent_id,
            session_id: row.session_id,
            control_epoch: row.control_epoch,
            tick_id: row.tick_id,
            policy_version: 1,
            intent,
        };
        assert!(rig.host.apply_reply(rig.now, reply, &mut rig.output));
        let ClientCommand::Social(ask) = rig.sent.try_recv().unwrap() else {
            panic!("expected assist");
        };
        assert!(matches!(
            ask.command,
            SocialCommand::Assist { spawn_id: 22 }
        ));
        // The runner drains updates before the next prepare() tick.
        rig.now += Duration::from_secs(delay);
        rig.receive(ClientEvent::World(WorldEvent::Assisted(Assisted {
            target: Some(42),
        })));
        if delay == 1 {
            assert!(matches!(rig.sent.try_recv(), Ok(ClientCommand::Target(_))));
        }
        if let Ok(command) = rig.sent.try_recv() {
            panic!("unexpected follow-up after {delay}s: {command:?}");
        }
        assert!(!rig.host.world.attack().on());
    }
}

#[test]
fn a_headless_frame_moves_a_walker_before_the_next_decision() {
    let mut rig = Rig::new(16, &["--policy", "heuristic", "--eq-dir", "fixture"]);
    admit_fight(&mut rig, 0, |_, enemy| enemy.forward = 0.5);
    let before = rig.host.world.spawn(42).unwrap().state.position;
    rig.host
        .prepare(None, rig.now + Duration::from_millis(51), &mut rig.output);
    assert!(rig.host.world.spawn(42).unwrap().state.position.y > before.y);
}

#[test]
fn one_policy_beat_can_attack_and_move_only_with_a_current_speed_grant() {
    for granted in [true, false] {
        let mut rig = Rig::new(
            16,
            &[
                "--policy",
                "ipc://127.0.0.1:5000",
                "--eq-dir",
                "fixture",
                "--goal",
                "hold-camp:0,0,4,20,solo",
            ],
        );
        let mut cache = ready_zone();
        admitted(&mut rig);
        rig.host.prepare(Some(&mut cache), rig.now, &mut rig.output);
        rig.host.advance(rig.now);
        acknowledge_speed(&mut rig, granted);
        rig.now += Duration::from_millis(50);
        rig.host.motion.test_clock(rig.now);
        rig.host.prepare(Some(&mut cache), rig.now, &mut rig.output);
        walk(&mut rig, true);
        rig.host.advance(rig.now);
        let mut attack = None;
        let mut moved = None;
        for command in rig.sent.try_iter() {
            match command {
                ClientCommand::Combat(request)
                    if matches!(request.command, CombatCommand::AutoAttack { enabled: true }) =>
                {
                    assert!(attack.replace(request.stamp).is_none());
                }
                ClientCommand::Step(step) => {
                    if let StepCommand::Ground { request, .. } | StepCommand::Move(request) =
                        step.command
                    {
                        assert!(request.asked);
                        assert_eq!(request.mode, eq_client_core::MovementMode::Forward);
                        assert!(request.position.y > 0.);
                        assert!(moved.replace((step.stamp, request.position)).is_none());
                    } else {
                        panic!("expected a forward ground step");
                    }
                }
                ClientCommand::Motion(m)
                    if matches!(m.command, MotionCommand::ClimbReach { .. }) => {}
                ClientCommand::Combat(c)
                    if matches!(
                        c.command,
                        CombatCommand::Consider {
                            own_id: 9,
                            target_id: 42
                        }
                    ) => {}
                other => panic!("unexpected command {other:?}"),
            }
        }
        let attack = attack.expect("autoattack submitted");
        assert_eq!(attack.session_id, 7);
        assert_eq!(moved.map(|(stamp, _)| stamp), granted.then_some(attack));
        assert!(rig.host.world.attack().on());
        if let Some((stamp, position)) = moved {
            advancing(&mut rig, &mut cache, stamp, position);
        }
    }
}

/// Drain the worker's actual proposals before polling the policy. A sent
/// step updates the character between the frame's ground sample and reply.
fn acknowledge_steps(rig: &mut Rig, frame: Instant) -> bool {
    let before = rig.host.world.player().unwrap().position.y;
    while let Ok(command) = rig.sent.try_recv() {
        let ClientCommand::Step(step) = command else {
            continue;
        };
        let (StepCommand::Ground { request, .. } | StepCommand::Move(request)) = step.command
        else {
            panic!("expected a ground step");
        };
        assert_eq!(step.stamp.session_id, 7);
        assert_eq!(step.stamp.created, frame);
        rig.receive(ClientEvent::World(motion(MotionAnswer::Sent {
            created: step.stamp.created,
            position: request.position,
            refused: None,
        })));
    }
    rig.host.world.player().unwrap().position.y > before
}

fn stationary_on_handback(goal: &str) {
    use eq_client_core::movement::keys::{Act, ActSet};

    let mut rig = Rig::new(
        16,
        &[
            "--policy",
            "heuristic",
            "--eq-dir",
            "fixture",
            "--goal",
            goal,
        ],
    );
    let mut cache = ready_zone();
    admitted(&mut rig);
    rig.receive(ClientEvent::World(WorldEvent::Despawn(42)));
    rig.host.prepare(Some(&mut cache), rig.now, &mut rig.output);
    rig.host.advance(rig.now);
    acknowledge_speed(&mut rig, true);

    // The admission reset itself clears autorun. Hand back only after the
    // first movement grant, with the player's forward and strafe latched.
    let start = rig.host.world.player().unwrap().position;
    let agent = rig.host.controller.as_mut().unwrap();
    assert!(agent.manual_input(0));
    rig.host
        .motion
        .test_controls()
        .choices
        .latch(ActSet::of(&[Act::Forward, Act::StrafeRight]));
    agent.arm(0);
    for tick in 0..80 {
        rig.now += Duration::from_millis(50);
        let frame = rig.now;
        rig.host.motion.test_clock(frame);
        rig.host.prepare(Some(&mut cache), frame, &mut rig.output);
        if tick % 2 == 0 {
            assert!(rig.host.decide(frame, None, &mut rig.output).is_none());
            assert!(rig.host.gap.is_none());
            assert!(rig.host.controller.as_ref().unwrap().armed());
        }
        rig.host.advance(frame);
        acknowledge_steps(&mut rig, frame);
        let at = rig.host.world.player().unwrap().position;
        assert_eq!((at.x, at.y), (start.x, start.y));
    }
    assert_eq!(
        rig.host.motion.test_controls().choices.latched(),
        ActSet::NONE
    );
}

#[test]
fn inherited_movement_stops_when_arming_idle() {
    stationary_on_handback("idle");
}

#[test]
fn inherited_movement_stops_when_arming_hold_camp_here() {
    stationary_on_handback("hold-camp:0,0,4,10,solo");
}

#[test]
fn inherited_movement_ends_follow_only_under_policy_control() {
    for manual in [true, false] {
        let mut rig = Rig::new(16, &["--policy", "heuristic", "--eq-dir", "fixture"]);
        let mut cache = ready_zone();
        admitted(&mut rig);
        rig.host.prepare(Some(&mut cache), rig.now, &mut rig.output);
        rig.host.advance(rig.now);
        acknowledge_speed(&mut rig, true);
        if manual {
            let _ = rig.host.controller.as_mut().unwrap().manual_input(0);
        }
        let following = eq_client_movement::follow::start(&rig.host.world, true).unwrap();
        rig.host.motion.test_controls().following = Some(following);
        rig.now += Duration::from_millis(50);
        rig.host.motion.test_clock(rig.now);
        rig.host.prepare(Some(&mut cache), rig.now, &mut rig.output);
        rig.host.advance(rig.now);
        assert_eq!(rig.host.motion.test_controls().following.is_some(), manual);
    }
}

#[test]
fn ordinary_step_does_not_block_headless_ground_frames() {
    for (speed, frames) in [(22., [50, 50]), (29.87, [46, 54])] {
        resume_ground_frames(speed, frames);
    }
}

fn resume_ground_frames(speed: f32, frames: [u64; 2]) {
    let mut rig = Rig::new(
        16,
        &["--policy", "ipc://127.0.0.1:5000", "--eq-dir", "fixture"],
    );
    let mut cache = ready_zone();
    admitted(&mut rig);
    rig.host.prepare(Some(&mut cache), rig.now, &mut rig.output);
    rig.host.advance(rig.now);
    acknowledge_speed_at(&mut rig, true, speed);
    let mut previous = rig.host.world.player().unwrap().position.y;
    let mut distances = Vec::new();
    for i in 1..=26 {
        rig.now += Duration::from_millis(frames[(i - 1) % 2]);
        let now = rig.now;
        rig.host.motion.test_clock(now);
        // Send ordinary steps first, then let the dry ground controller
        // take over. The worker acknowledges every proposal immediately.
        rig.host.motion.test_controls().test.suppress_ground = i <= 4;
        rig.host.prepare(Some(&mut cache), now, &mut rig.output);
        if i % 2 == 1 {
            walk(&mut rig, false);
        }
        rig.host.advance(now);
        acknowledge_steps(&mut rig, now);
        let pos = rig.host.world.player().unwrap().position.y;
        if i == 4 {
            let controls = rig.host.motion.test_controls();
            assert!(controls.ground.current.is_none());
            assert!(
                controls
                    .display
                    .visual
                    .as_ref()
                    .is_some_and(|v| !v.finished())
            );
        }
        distances.push(pos - previous);
        previous = pos;
    }
    // A full 250 ms catch-up step can give the same total distance while
    // leaving four frames stationary. Check individual frames as well.
    let steady = &distances[6..];
    assert!(
        steady.iter().all(|&d| d > 0. && d < speed * 0.06),
        "{distances:?}"
    );
    assert!(
        (steady.iter().sum::<f32>() - speed).abs() < 0.1,
        "{distances:?}"
    );
    assert!(rig.host.motion.test_controls().ground.current.is_some());
}

#[test]
fn moving_ipc_replies_survive_earlier_step_acknowledgements() {
    let mut rig = Rig::new(
        16,
        &["--policy", "ipc://127.0.0.1:5000", "--eq-dir", "fixture"],
    );
    let mut cache = ready_zone();
    admitted(&mut rig);
    rig.host.prepare(Some(&mut cache), rig.now, &mut rig.output);
    rig.host.advance(rig.now);
    acknowledge_speed(&mut rig, true);

    let mut resets = Vec::new();
    let mut moving = 0;
    let mut accepted = 0;
    let mut gaps = 0;
    let mut fallbacks = 0;
    let start = rig.now;
    for index in 0..40 {
        let frame = start + Duration::from_millis(50 * (index + 1));
        rig.now = frame;
        rig.host.motion.test_clock(frame);
        rig.host.prepare(Some(&mut cache), frame, &mut rig.output);
        let row = (index % 2 == 0).then(|| {
            rig.host
                .decide(frame, None, &mut rig.output)
                .expect("one IPC request every other frame")
        });
        rig.host.advance(frame);

        rig.now = frame + Duration::from_millis(5);
        let changed = acknowledge_steps(&mut rig, frame);
        let Some(row) = row else { continue };
        moving += usize::from(changed);
        if row.episode_reset {
            resets.push(index);
        }
        fallbacks += usize::from(row.prev_tick_fallback);
        let reply = AgentActionReply {
            agent_id: row.agent_id,
            session_id: row.session_id,
            control_epoch: row.control_epoch,
            tick_id: row.tick_id,
            policy_version: 1,
            intent: AgentIntent {
                locomotion: LocomotionIntent::Steer {
                    forward: 1.,
                    strafe: 0.,
                    turn: 0.,
                },
                ..AgentIntent::default()
            },
        };
        rig.now += Duration::from_millis(5);
        assert!(rig.host.apply_reply(rig.now, reply, &mut rig.output));
        gaps += usize::from(rig.host.gap.is_some());
        if changed {
            assert!(rig.host.motion.velocity()[1] > 0.);
        }
        // Only accepting this reply can renew the lease from this instant.
        let wake = rig.host.motion_wake(rig.now, None);
        accepted += usize::from(wake == Some(rig.now + Duration::from_millis(280)));
    }
    assert_eq!((accepted, gaps, fallbacks), (20, 0, 0));
    assert_eq!(resets, [0]);
    assert!(moving >= 10, "only {moving} requests saw forward progress");
}

#[test]
fn a_step_answered_while_polling_counts_from_the_last_decision() {
    let mut rig = Rig::new(
        16,
        &[
            "--policy",
            "ipc://127.0.0.1:5000",
            "--eq-dir",
            "fixture",
            "--goal",
            "hold-camp:0,0,4,20,solo",
        ],
    );
    let mut cache = ready_zone();
    admitted(&mut rig);
    rig.host.prepare(Some(&mut cache), rig.now, &mut rig.output);
    rig.host.advance(rig.now);
    acknowledge_speed(&mut rig, true);

    let first = rig.now + Duration::from_millis(50);
    rig.now = first;
    rig.host.motion.test_clock(first);
    rig.host.prepare(Some(&mut cache), first, &mut rig.output);
    walk(&mut rig, true);
    let before = rig.host.world.player().unwrap().position.y;
    rig.host.advance(first);
    assert!(acknowledge_steps(&mut rig, first));

    let walking = first + Duration::from_millis(50);
    rig.now = walking;
    rig.host.motion.test_clock(walking);
    rig.host.prepare(Some(&mut cache), walking, &mut rig.output);
    rig.host.advance(walking);

    // The worker's answer misses the initial drain. The next frame samples
    // no displacement, then poll() drains a whole step just before submit().
    rig.now += Duration::from_millis(50);
    rig.host.motion.test_clock(rig.now);
    rig.host.prepare(Some(&mut cache), rig.now, &mut rig.output);
    assert!(rig.host.motion.velocity()[1].abs() < f32::EPSILON);
    rig.now += Duration::from_millis(3);
    assert!(acknowledge_steps(&mut rig, walking));
    let row = rig
        .host
        .decide(rig.now, None, &mut rig.output)
        .expect("next IPC request");
    // Stationary-only actions must still see that the character moved.
    assert!(rig.host.motion.velocity()[1] > 0.);
    // The policy sees neither the empty frame nor a whole step in 3 ms.
    let me = &row.obs.self_state;
    let moved = (me.pos[1] - before) / 0.103;
    assert!(moved > 0.);
    assert!((me.vel[1] - moved).abs() < 0.01, "{moved} {:?}", me.vel);
}

#[test]
fn a_punch_on_the_warriors_spot_allows_attack_and_kick_without_a_step() {
    use eq_client_core::abilities::{Ability, SkillCommand};

    let mut rig = Rig::new(
        16,
        &[
            "--policy",
            "heuristic",
            "--eq-dir",
            "fixture",
            "--goal",
            "hold-camp:0,0,4,20,solo",
        ],
    );
    let mut cache = ready_zone();
    admit_fight(&mut rig, 4, |player, enemy| {
        let mut skills = vec![0; 80];
        skills[usize::try_from(Ability::Kick.skill()).unwrap()] = 50;
        player.skills = Some(skills);
        // Looking south catches a spurious north bearing at zero displacement.
        player.position.heading = 256.;
        enemy.position = player.position;
        enemy.position.heading = 0.;
    });
    rig.host.prepare(Some(&mut cache), rig.now, &mut rig.output);
    acknowledge_speed(&mut rig, true);
    rig.now += Duration::from_millis(50);
    rig.host.motion.test_clock(rig.now);
    rig.host.prepare(Some(&mut cache), rig.now, &mut rig.output);
    let _ = rig.host.decide(rig.now, None, &mut rig.output);
    assert_eq!(rig.host.gap, None);
    assert!(rig.host.world.attack().on());

    // The first heuristic decision goes straight to the real SDK queue.
    let commands: Vec<_> = rig.sent.try_iter().collect();
    let stamp = Stamp {
        session_id: 7,
        created: rig.now,
    };
    assert!(commands.contains(&ClientCommand::Combat(
        stamp.on(CombatCommand::AutoAttack { enabled: true })
    )));
    assert!(commands.iter().any(|command| matches!(command,
        ClientCommand::Skill(request) if request.stamp == stamp && matches!(request.command,
            SkillCommand::Use {
                ability: Ability::Kick,
                target: Some(TargetState { spawn_id: Some(42), revision: 1, available: true }),
                ..
            })
    )));
    assert!(!commands.iter().any(|c| matches!(c, ClientCommand::Step(_))));
}

#[derive(Clone, Copy, Debug, PartialEq)]
enum Interruption {
    Stun,
    SpeedReport,
    RefusedStep,
}

#[test]
fn ground_frames_resume_after_stun() {
    interrupt_then_step(Interruption::Stun);
}

#[test]
fn ground_frames_resume_after_speed_report() {
    interrupt_then_step(Interruption::SpeedReport);
}

#[test]
fn ground_frames_resume_after_refused_step() {
    interrupt_then_step(Interruption::RefusedStep);
}

/// An interruption asks for the character to be drawn at the accepted place.
/// Ordinary steps afterwards must still hand over to ground frames.
fn interrupt_then_step(kind: Interruption) {
    let mut rig = Rig::new(
        16,
        &["--policy", "ipc://127.0.0.1:5000", "--eq-dir", "fixture"],
    );
    let mut cache = ready_zone();
    admitted(&mut rig);
    rig.host.prepare(Some(&mut cache), rig.now, &mut rig.output);
    rig.host.advance(rig.now);
    acknowledge_speed_at(&mut rig, true, 22.);
    let mut previous = rig.host.world.player().unwrap().position.y;
    let mut distances = Vec::new();
    for i in 1..=56_u64 {
        rig.now += Duration::from_millis(50);
        let now = rig.now;
        rig.host.motion.test_clock(now);
        let stunned = kind == Interruption::Stun && (21..25).contains(&i);
        match (kind, i) {
            (Interruption::Stun, 21 | 25) => {
                let state = if stunned {
                    StunState::Stunned
                } else {
                    StunState::Clear
                };
                rig.receive(ClientEvent::World(WorldEvent::ControlAnswer(Admitted {
                    session_id: 7,
                    event: ControlAnswer::Stun { revision: i, state },
                })));
            }
            (Interruption::SpeedReport, 21) => rig.receive(ClientEvent::World(motion(
                MotionAnswer::SpeedInputsRequired { revision: 2 },
            ))),
            _ => {}
        }
        rig.host.motion.test_controls().test.suppress_ground = (30..34).contains(&i);
        rig.host.prepare(Some(&mut cache), now, &mut rig.output);
        if stunned {
            let _ = rig.host.decide(now, None, &mut rig.output);
        } else if i % 2 == 1 {
            walk(&mut rig, false);
        }
        rig.host.advance(now);
        answer_commands(&mut rig, kind == Interruption::RefusedStep && i == 21);
        let pos = rig.host.world.player().unwrap().position.y;
        distances.push(pos - previous);
        previous = pos;
    }
    let steady = &distances[40..];
    assert!(
        steady.iter().all(|&d| d > 0. && d < 1.32),
        "{kind:?}: {distances:?}"
    );
    assert!(rig.host.motion.test_controls().ground.current.is_some());
}

fn answer_commands(rig: &mut Rig, refuse: bool) {
    while let Ok(command) = rig.sent.try_recv() {
        match command {
            ClientCommand::Step(step) => {
                let (StepCommand::Ground { request, .. } | StepCommand::Move(request)) =
                    step.command
                else {
                    continue;
                };
                let position = if refuse {
                    rig.host.world.player().unwrap().position
                } else {
                    request.position
                };
                rig.receive(ClientEvent::World(motion(MotionAnswer::Sent {
                    created: step.stamp.created,
                    position,
                    refused: refuse.then(|| "test".into()),
                })));
            }
            ClientCommand::Motion(command) => {
                if let MotionCommand::SpeedInputs {
                    revision,
                    report_id,
                    state: SpeedInputState::Ready(inputs),
                } = command.command
                {
                    rig.receive(ClientEvent::World(WorldEvent::SpeedInputsAccepted(
                        SpeedInputAcceptance {
                            session_id: 7,
                            revision,
                            report_id,
                            inputs,
                            granted: true,
                        },
                    )));
                }
            }
            _ => {}
        }
    }
}
