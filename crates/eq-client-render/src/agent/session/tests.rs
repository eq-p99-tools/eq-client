//! Device ownership and asynchronous dispatch use the same live controller.
#[path = "route_tests.rs"]
mod routes;
use super::super::Runtime;
use super::*;
use crate::keys::player::Activity;
use eq_client_agent::{
    AgentActionReply, AgentIntent, GoalDirective, GoalSource, LocomotionIntent, NavHintObs,
    ObservationInput, TrajectorySource,
};
use eq_client_core::{
    PostureState, WorldEvent, WorldUpdate,
    control::{ControlAnswer, StunState},
    stamp::Admitted,
    world::NoSpells,
};
use eq_client_state::testing;

fn host(start: Instant) -> Runtime {
    let policy = PolicyChoice::Ipc("127.0.0.1:4321".parse().unwrap());
    let goals = GoalSource::new(GoalDirective::Idle);
    let selector = GoalSelector::new(&goals);
    let controller =
        AgentController::start(0, 4, Some(policy), eq_client_movement::TURN_RATE, goals)
            .unwrap()
            .unwrap();
    Runtime {
        session: Some(Session {
            controller: Arc::new(Mutex::new(controller)),
            selector,
            driver: AgentMovement::default(),
            recording: Recording::Off,
            start,
            next: start + PERIOD,
            revision: 1,
            admission: 4,
            launch: None,
            waiting: false,
            attack_on_assist: false,
            link: None,
            outage: Some(start),
            stop_attack: None,
            camp_after: None,
            gap: false,
            pause: None,
            terminal: None,
            batch: 0,
        }),
        arm: true,
        ..Runtime::default()
    }
}

fn admission(start: Instant) -> ClientWorld {
    let mut world = ClientWorld::default();
    testing::enter(&mut world, 4, testing::player(7));
    for event in [
        WorldEvent::Posture {
            spawn_id: 7,
            posture: PostureState::Standing,
        },
        WorldEvent::HealthPercent {
            spawn_id: 7,
            percent: 95,
        },
        WorldEvent::ControlAnswer(Admitted {
            session_id: 4,
            event: ControlAnswer::Stun {
                revision: 0,
                state: StunState::Clear,
            },
        }),
    ] {
        world.apply(&WorldUpdate::Game(event), start, &NoSpells);
    }
    world
}

fn frame<'a>(
    world: &'a mut ClientWorld,
    sender: &'a Outbox,
    start: Instant,
    ms: u64,
) -> SimulationFrame<'a> {
    let elapsed = Duration::from_millis(ms);
    let now = start + elapsed;
    let commands = CommandContext {
        stamp: Stamp {
            session_id: 4,
            created: now,
        },
        ready: sender.readiness(world),
        velocity: [0.; 3],
        in_liquid: false,
        swimming: false,
        attack_on_assist: false,
    };
    SimulationFrame {
        world,
        sender,
        commands,
        combat_ticks: true,
        radius: &|_| None,
        observation: ObservationInput {
            now,
            elapsed,
            velocity: [0.; 3],
            stuck: false,
            in_combat: false,
            assisted: None,
            water: None,
            nav_target: None,
            nav_hint: NavHintObs {
                navmesh_ready: true,
                target_los: None,
                target_reachable: None,
                clearance_rays: [50.; 8],
            },
        },
    }
}

#[test]
fn failed_recording_start_is_said_once_per_connection_without_a_panel() {
    use crate::chat::ChatState;
    let mut chat = ChatState::default();
    let mut runtime = Runtime::default();
    let mut online = OnlineState::new(true);
    online.world = admission(Instant::now());
    for revision in [1, 1, 2] {
        online.connection_revision = revision;
        runtime.start_if_needed(&online, 0, &mut chat, || Err("File exists".into()));
        assert!(runtime.session.is_none());
    }
    let lines = chat.history.lines(eq_client_core::chat::ChatTab::All);
    assert_eq!(lines.len(), 2);
    assert!(
        lines
            .iter()
            .all(|(_, line)| line.message.text.contains("File exists"))
    );
}

#[test]
fn failed_beats_keep_the_current_reason_until_a_good_sample() {
    let start = Instant::now();
    let mut runtime = host(start);
    let session = runtime.session.as_mut().unwrap();
    let controller = session.controller.clone();
    let mut agent = lock(&controller);
    agent.arm(0);
    let mut world = admission(start);
    let sender = Outbox::new(None);
    session.beat::<Option<f32>>(&mut agent, start, None);
    assert_eq!(session.pause, Some(Pause::Scene));
    for ms in [100, 200] {
        let mut bad = frame(&mut world, &sender, start, ms);
        bad.observation.nav_hint.clearance_rays[0] = f32::NAN;
        session.beat(&mut agent, bad.observation.now, Some(bad));
        assert_eq!(
            session.pause,
            Some(Pause::Evidence(ObservationGap::Navigation))
        );
    }
    let good = frame(&mut world, &sender, start, 300);
    session.beat(&mut agent, good.observation.now, Some(good));
    assert_eq!(session.pause, None);
    assert!(!session.gap);
}

#[test]
fn a_death_is_queued_for_the_next_beat_before_the_dead_world_is_skipped() {
    let start = Instant::now();
    let mut runtime = host(start);
    let mut online = OnlineState::new(true);
    online.connection_revision = 1;
    online.world = admission(start);
    let sender = Outbox::new(None);
    let controller = runtime.session.as_ref().unwrap().controller.clone();
    let step = {
        let mut agent = lock(&controller);
        agent.arm(0);
        agent
            .beat(frame(&mut online.world, &sender, start, 0))
            .unwrap()
            .request
            .unwrap()
    };
    let wall = eq_client_core::movement::CollisionWorld::new([
        [[5., -10., -40.], [5., -10., 40.], [5., 10., 40.]],
        [[5., -10., -40.], [5., 10., 40.], [5., 10., -40.]],
    ])
    .unwrap();
    let movement = WorldUpdate::Game(WorldEvent::Position {
        spawn_id: 7,
        position: eq_client_core::WorldPosition {
            y: 2.,
            ..Default::default()
        },
        velocity: [0.; 3],
        forward: 0.,
        turn: 0.,
    });
    let moved = start + Duration::from_millis(30);
    let changes = online.world.apply(&movement, moved, &NoSpells);
    runtime.applied(
        &mut online,
        &sender,
        &movement,
        &changes,
        Some(&wall),
        moved,
    );
    let death = WorldUpdate::Game(WorldEvent::ZoningAnswer(Admitted {
        session_id: 4,
        event: eq_client_core::ZoningAnswer::DeathBind,
    }));
    let at = start + Duration::from_millis(40);
    let changes = online.world.apply(&death, at, &NoSpells);
    runtime.applied(&mut online, &sender, &death, &changes, Some(&wall), at);
    assert!(online.world.is_dead());
    let session = runtime.session.as_mut().unwrap();
    assert!(session.take_terminal(at).is_none());
    let terminal = session.take_terminal(start + PERIOD).unwrap();
    assert!(terminal.is_terminal() && terminal.prev_tick_fallback);
    assert_eq!(terminal.obs.tick_ms, 40);
    assert!((terminal.obs.nav_hint.clearance_rays[0] - 3.).abs() < 1e-4);
    assert_eq!(terminal.tick_id, step.tick_id + 1);
    assert_eq!(terminal.episode_id, step.episode_id);
    assert_eq!(session.next, start + PERIOD * 2);
    assert!(session.take_terminal(start + PERIOD * 2).is_none());
    session.terminal = Some(terminal);
    let _ = session.poll(
        &mut lock(&controller),
        &online.world,
        start + PERIOD,
        Some(PolicyEvent::Disconnected(IpcError::Closed)),
    );
    assert!(session.terminal.is_none());
}

#[test]
fn only_an_armed_policy_stops_attack_once_on_disconnect_or_observation_gap() {
    for disconnect in [false, true] {
        for armed in [false, true] {
            let start = Instant::now();
            let mut runtime = host(start);
            let session = runtime.session.as_mut().unwrap();
            let controller = session.controller.clone();
            let mut world = admission(start);
            world.follow_attack(true, false, start);
            world.attack_sent(true);
            let (tx, rx) = std::sync::mpsc::sync_channel(2);
            let sender = Outbox::new(Some(tx));
            if armed {
                lock(&controller).arm(0);
            }
            let mut interrupt = |world: &mut ClientWorld| {
                if disconnect {
                    let _ = session.poll(
                        &mut lock(&controller),
                        world,
                        start,
                        Some(PolicyEvent::Disconnected(IpcError::Closed)),
                    );
                } else {
                    session.interrupt(&mut lock(&controller));
                }
                session.flush_stop(world, &sender);
            };
            interrupt(&mut world);
            assert_eq!(world.attack().on(), !armed);
            if armed {
                let ClientCommand::Combat(sent) = rx.try_recv().unwrap() else {
                    panic!("expected attack off");
                };
                assert_eq!(sent.stamp.session_id, 4);
                assert!(matches!(
                    sent.command,
                    CombatCommand::AutoAttack { enabled: false }
                ));
            }
            // A continued outage must not cancel a subsequent manual toggle.
            world.attack_sent(true);
            interrupt(&mut world);
            assert!(world.attack().on() && rx.try_recv().is_err());
        }
    }
}

#[test]
fn a_full_queue_can_retry_the_stop_until_manual_takeover() {
    for takeover in [false, true] {
        let start = Instant::now();
        let mut runtime = host(start);
        let session = runtime.session.as_mut().unwrap();
        let controller = session.controller.clone();
        let mut world = admission(start);
        world.follow_attack(true, false, start);
        world.attack_sent(true);
        let (full, _held) = std::sync::mpsc::sync_channel(0);
        lock(&controller).arm(0);
        session.interrupt(&mut lock(&controller));
        session.flush_stop(&mut world, &Outbox::new(Some(full)));
        assert!(world.attack().on());
        assert_eq!(session.stop_attack, Some(4));
        if takeover {
            runtime.manual(
                Activity {
                    revision: 1,
                    active: true,
                },
                start + PERIOD,
            );
        }
        let (tx, rx) = std::sync::mpsc::sync_channel(1);
        let session = runtime.session.as_mut().unwrap();
        session.flush_stop(&mut world, &Outbox::new(Some(tx)));
        assert_eq!(world.attack().on(), takeover);
        assert_eq!(rx.try_recv().is_err(), takeover);
        assert_eq!(session.stop_attack, None);
    }
}

#[test]
fn a_finished_press_still_revokes_the_in_flight_reply_before_dispatch() {
    let start = Instant::now();
    let mut host = host(start);
    let controller = host.session.as_ref().unwrap().controller.clone();
    let mut world = admission(start);
    let sender = Outbox::new(None);
    let mut agent = lock(&controller);
    assert!(!agent.armed());
    agent.arm(0);
    let step = agent
        .beat(frame(&mut world, &sender, start, 0))
        .unwrap()
        .request
        .unwrap();
    let reply = AgentActionReply {
        agent_id: step.agent_id,
        session_id: step.session_id,
        control_epoch: step.control_epoch,
        tick_id: step.tick_id,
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
    drop(agent);
    let device = Activity {
        revision: 1,
        active: false,
    };
    let now = start + Duration::from_millis(25);
    host.manual(device, now);
    let session = host.session.as_ref().unwrap();
    assert!(!host.arm && session.outage.is_none());
    assert_eq!(session.next, now);
    let mut agent = lock(&controller);
    assert!(
        !agent
            .reply(frame(&mut world, &sender, start, 25), reply)
            .unwrap()
    );
    assert_eq!(*agent.motion(now), LocomotionIntent::Idle);
    let manual = agent.beat(frame(&mut world, &sender, start, 25)).unwrap();
    assert!(manual.request.is_none());
    assert_eq!(manual.completed.unwrap().episode_id, step.episode_id);
    drop(agent);
    host.manual(device, now + PERIOD);
    let mut agent = lock(&controller);
    assert!(!agent.armed());
    agent.arm(125);
    let stale = agent.beat(frame(&mut world, &sender, start, 125)).unwrap();
    assert!(stale.request.is_none());
    assert_eq!(
        stale.completed.unwrap().source,
        TrajectorySource::HumanTakeover
    );
    let fresh = agent
        .beat(frame(&mut world, &sender, start, 225))
        .unwrap()
        .request
        .unwrap();
    assert_eq!(fresh.episode_id, step.episode_id);
    assert_eq!(fresh.control_epoch, step.control_epoch + 2);
    assert!(fresh.recurrent_reset && !fresh.episode_reset);
}

#[test]
fn waiting_for_the_first_connection_never_grants_control_or_overrides_takeover() {
    let start = Instant::now();
    let mut runtime = host(start);
    let session = runtime.session.as_mut().unwrap();
    let controller = session.controller.clone();
    let mut world = admission(start);
    let sender = Outbox::new(None);
    let mut agent = lock(&controller);
    agent.arm(0);
    session.wait_for_model(&mut agent, start);
    assert!(!agent.armed());
    assert_eq!(session.outage, Some(start));
    assert_eq!(session.stop_attack, None);
    let beat = agent.beat(frame(&mut world, &sender, start, 0)).unwrap();
    assert!(beat.request.is_none());
    drop(agent);
    runtime.manual(
        Activity {
            revision: 1,
            active: true,
        },
        start + PERIOD,
    );
    let session = runtime.session.as_mut().unwrap();
    assert_eq!(session.outage, None);
    let mut agent = lock(&controller);
    session.poll(
        &mut agent,
        &world,
        start + PERIOD,
        Some(PolicyEvent::Connected),
    );
    let beat = agent.beat(frame(&mut world, &sender, start, 100)).unwrap();
    assert!(beat.request.is_none());
    assert!(!agent.armed());
}
