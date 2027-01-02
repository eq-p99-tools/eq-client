use super::*;
use eq_network_game::movement::{
    GroundSampleResult, MotionSession, TITANIUM_FLAGS, TITANIUM_UPDATE_COUNTER, UpdateGate,
};

fn run_to_deadline(frame: Duration) -> (Rig, ZoneCache, MotionSession) {
    run_as(frame, admitted)
}

fn run_as(frame: Duration, admit: impl FnOnce(&mut Rig)) -> (Rig, ZoneCache, MotionSession) {
    let mut rig = Rig::new(
        16,
        &["--policy", "ipc://127.0.0.1:5000", "--eq-dir", "fixture"],
    );
    let mut cache = ready_zone();
    admit(&mut rig);
    let mut session = MotionSession::new(7, 9, rig.host.world.player().unwrap().position, rig.now)
        .unwrap()
        .with_falls(true)
        .with_heading_snapshots(true)
        .with_gate(Some(UpdateGate::Flagged {
            pack: |sample| sample.packet(),
            rule: TITANIUM_FLAGS,
        }))
        .with_counter(TITANIUM_UPDATE_COUNTER)
        .with_history(true);
    session
        .calibrate(
            eq_client_core::MotionCalibration {
                swim: None,
                swim_backward_units_per_second: None,
                diagonal: eq_client_core::DiagonalRates::default(),
                strafe: None,
                walk: None,
                backward: None,
                units_per_second: 22.,
                velocity_scale: 1.,
                animation: 1,
            },
            rig.now,
        )
        .unwrap();
    let end = rig.host.until.unwrap();
    rig.now = end.checked_sub(Duration::from_millis(1_500)).unwrap();
    rig.host.motion.test_clock(rig.now);
    rig.host.prepare(Some(&mut cache), rig.now, &mut rig.output);
    rig.host.advance(rig.now);
    acknowledge_speed(&mut rig, true);
    let mut decision = rig.now;
    while rig.now + frame < end {
        rig.now += frame;
        rig.host.motion.test_clock(rig.now);
        rig.host.prepare(Some(&mut cache), rig.now, &mut rig.output);
        if rig.now >= decision {
            walk(&mut rig, false);
            decision = rig.now + Duration::from_millis(100);
        }
        rig.host.advance(rig.now);
        answer_motion(&mut rig, &mut session);
    }
    assert!(session.travel_pending());
    assert!(session.position().y > 20.);
    (rig, cache, session)
}

fn answer_motion(rig: &mut Rig, session: &mut MotionSession) {
    assert!(!answer_until_skill(rig, session));
}

fn answer_until_skill(rig: &mut Rig, session: &mut MotionSession) -> bool {
    answer_steps(rig, session, &mut 0)
}

fn answer_steps(rig: &mut Rig, session: &mut MotionSession, refuse_stops: &mut u8) -> bool {
    while let Ok(command) = rig.sent.try_recv() {
        let step = match command {
            ClientCommand::Skill(_) => return true,
            ClientCommand::Motion(eq_client_core::stamp::Stamped {
                stamp,
                command: MotionCommand::AtRest { position },
            }) => {
                use eq_network_game::movement::{MovementMode, MovementRequest};
                let request = MovementRequest::new(MovementMode::Forward, position).unasked();
                if !session.is_trailing_stop(stamp.on(&request)) {
                    continue;
                }
                let refused = if *refuse_stops > 0 {
                    *refuse_stops -= 1;
                    Some("stop refused".into())
                } else {
                    session
                        .send_move_sample(stamp.on(&request), rig.now, |_| Ok(()))
                        .unwrap();
                    None
                };
                rig.receive(ClientEvent::World(motion(MotionAnswer::Sent {
                    created: stamp.created,
                    position: session.position(),
                    refused,
                })));
                continue;
            }
            ClientCommand::Step(step) => step,
            ClientCommand::Combat(_) | ClientCommand::Motion(_) => continue,
            other => panic!("unexpected command in motion: {other:?}"),
        };
        let StepCommand::Ground { request, state } = step.command else {
            panic!("expected a ground step");
        };
        if *refuse_stops > 0 && !state.held() && state.velocity().iter().all(|speed| *speed == 0.) {
            assert!(session.travel_pending());
            *refuse_stops -= 1;
            rig.receive(ClientEvent::World(motion(MotionAnswer::Sent {
                created: step.stamp.created,
                position: session.position(),
                refused: Some("stop refused".into()),
            })));
            continue;
        }
        let mode = request.mode;
        let result = session
            .try_send_ground_sample(step.stamp.on(request).as_ref(), state, rig.now, |_| Ok(()))
            .unwrap();
        if result == GroundSampleResult::WaitingForInterval {
            session
                .observe_ground_input(step.stamp, mode, state.held(), rig.now)
                .unwrap();
            continue;
        }
        rig.receive(ClientEvent::World(motion(MotionAnswer::Sent {
            created: step.stamp.created,
            position: session.position(),
            refused: None,
        })));
    }
    session.tick_sample(rig.now, |_| Ok(())).unwrap();
    false
}

#[test]
fn an_idle_agent_retries_a_refused_stop_until_the_session_stands_still() {
    for frame in [16, 50, 95].map(Duration::from_millis) {
        let (mut rig, mut cache, mut session) = run_to_deadline(frame);
        let start = rig.now;
        rig.host.until = Some(start + Duration::from_secs(90));
        let mut left = 2;
        let mut decision = start;
        // Allow the body to coast, two refused stops and Titanium's full update tick.
        let end =
            start + Duration::from_millis(1500) + eq_network_game::movement::TITANIUM_UPDATE_TICK;
        while rig.now + frame <= end {
            rig.now += frame;
            rig.host.motion.test_clock(rig.now);
            rig.host.prepare(Some(&mut cache), rig.now, &mut rig.output);
            if rig.now >= decision {
                let row = rig.host.decide(rig.now, None, &mut rig.output).unwrap();
                let reply = AgentActionReply {
                    agent_id: row.agent_id,
                    session_id: row.session_id,
                    control_epoch: row.control_epoch,
                    tick_id: row.tick_id,
                    policy_version: 1,
                    intent: AgentIntent::default(),
                };
                assert!(rig.host.apply_reply(rig.now, reply, &mut rig.output));
                decision = rig.now + Duration::from_millis(100);
            }
            rig.host.advance(rig.now);
            assert!(!answer_steps(&mut rig, &mut session, &mut left));
        }
        assert_eq!(left, 0, "stop was not retried at {frame:?}");
        assert!(!session.stop_pending(), "still moving at {frame:?}");
        assert!(rig.host.motion.at_rest());
    }
}

#[test]
fn feign_in_full_stride_stops_before_the_skill_and_stays_still() {
    for frame in [16, 50, 95].map(Duration::from_millis) {
        let (mut rig, mut cache, mut session) = run_as(frame, |rig| {
            admit_fight(rig, 0, |player, _| {
                player.class = Some(7);
                let mut skills = vec![0; 80];
                skills[usize::try_from(eq_client_agent::Ability::FeignDeath.skill()).unwrap()] = 50;
                player.skills = Some(skills);
            });
        });
        let start = rig.now;
        rig.host.until = Some(start + Duration::from_secs(90));
        let mut add = attacker();
        add.spawn_id = 45;
        rig.receive(ClientEvent::World(WorldEvent::Spawns(vec![add])));
        for source_id in [42, 45] {
            rig.receive(ClientEvent::World(WorldEvent::Damage(Damage {
                source_id,
                target_id: 9,
                kind: 4,
                spell_id: None,
                outcome: DamageOutcome::Miss,
                push: None,
            })));
        }
        loop {
            rig.now += frame;
            assert!(
                rig.now < start + Duration::from_secs(3),
                "no feign at {frame:?}"
            );
            rig.host.motion.test_clock(rig.now);
            rig.host.consider_split(true, true, rig.now);
            rig.host.prepare(Some(&mut cache), rig.now, &mut rig.output);
            rig.host.advance(rig.now);
            if answer_until_skill(&mut rig, &mut session) {
                assert!(!session.travel_pending(), "still running at {frame:?}");
                assert!(rig.host.motion.at_rest());
                break;
            }
        }
        rig.receive(ClientEvent::World(WorldEvent::Posture {
            spawn_id: 9,
            posture: PostureState::Lying,
        }));
        for _ in 0..50 {
            rig.now += frame;
            rig.host.motion.test_clock(rig.now);
            rig.host.prepare(Some(&mut cache), rig.now, &mut rig.output);
            assert!(rig.host.decide(rig.now, None, &mut rig.output).is_none());
            rig.host.advance(rig.now);
            assert!(
                !rig.sent
                    .try_iter()
                    .any(|cmd| matches!(cmd, ClientCommand::Step(_)))
            );
            session
                .tick_sample(rig.now, |sample| {
                    // Stationary heartbeats are still due.
                    assert_eq!(sample.delta.map(f32::to_bits), [0; 3]);
                    assert_eq!((sample.delta_heading, sample.animation), (0, 0));
                    Ok(())
                })
                .unwrap();
        }
    }
}

#[test]
fn camp_after_a_run_in_full_stride_waits_for_the_stop() {
    for frame in [16, 50, 95].map(Duration::from_millis) {
        let (mut rig, mut cache, mut session) = run_to_deadline(frame);
        let start = session.position();
        let end = rig.now + Duration::from_secs(3);
        let mut delayed = false;
        loop {
            rig.now += frame;
            assert!(rig.now < end, "did not camp at {frame:?}");
            rig.host.motion.test_clock(rig.now);
            rig.host.prepare(Some(&mut cache), rig.now, &mut rig.output);
            assert!(rig.host.decide(rig.now, None, &mut rig.output).is_none());
            rig.host.advance(rig.now);
            if rig.host.phase.waiting_for_reply() {
                assert!(!rig.host.motion.test_controls().moving());
                check_camp(&rig.sent);
                break;
            }
            if !rig.host.motion.test_controls().moving() && !delayed {
                // The body stopped locally, but the worker has not replied yet.
                rig.now += frame;
                rig.host.motion.test_clock(rig.now);
                rig.host.prepare(Some(&mut cache), rig.now, &mut rig.output);
                assert!(!rig.host.phase.waiting_for_reply());
                delayed = true;
            }
            answer_motion(&mut rig, &mut session);
        }
        assert!(delayed);
        assert!(session.position().y > start.y);
        // Camp::request can wait on a stop held by the update gate. Only
        // the session timer runs after submission, with no more host steps.
        while session.travel_pending() {
            rig.now += frame;
            assert!(rig.now < end, "camp still waiting for a stop at {frame:?}");
            session.tick_sample(rig.now, |_| Ok(())).unwrap();
        }
        for event in [
            CampStatus::Preparing,
            CampStatus::LoggingOut,
            CampStatus::Camped,
        ] {
            status(&mut rig, event);
        }
        assert_eq!(rig.host.outcome(), Ok(()));
    }
}

#[test]
fn an_attack_in_full_stride_during_shutdown_keeps_the_original_deadline() {
    let frame = Duration::from_millis(50);
    let (mut rig, mut cache, mut session) = run_to_deadline(frame);
    rig.now += frame;
    let end = rig.now;
    rig.host.motion.test_clock(rig.now);
    rig.host.prepare(Some(&mut cache), rig.now, &mut rig.output);
    rig.host.advance(rig.now);
    answer_motion(&mut rig, &mut session);
    assert!(session.travel_pending());
    rig.now += frame;
    punched(&mut rig);
    rig.tick(0);
    still_defending(&rig);
    assert_eq!(rig.host.camp_deadline, Some(end + Duration::from_secs(180)));
}

fn forming(policy: &str) -> Rig {
    let mut rig = Rig::new(32, &["--policy", policy, "--eq-dir", "fixture"]);
    rig.host.group = Some(crate::group::Group::new(
        1,
        &["Example".into(), "Friend".into()],
        None,
    ));
    admit_fight(&mut rig, 4, |player, enemy| {
        enemy.position = player.position;
    });
    rig
}

fn punched(rig: &mut Rig) {
    swing_at(rig, 9);
}

fn swing_at(rig: &mut Rig, target_id: u16) {
    rig.receive(ClientEvent::World(WorldEvent::Damage(Damage {
        source_id: 42,
        target_id,
        kind: 4,
        spell_id: None,
        outcome: DamageOutcome::Hit(1),
        push: None,
    })));
}

#[test]
fn three_fighters_record_only_their_decision_commands_in_order() {
    use crate::run::timing::Decisions;
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("fighter.csv");
    let mut output = Output::default();
    output.decisions = Some(Decisions::open(&path).unwrap());
    let clients = args(&[
        "--sessions",
        "3",
        "--group",
        "--policy",
        "heuristic",
        "--eq-dir",
        "fixture",
    ])
    .clients(group::roster_field)
    .unwrap();
    for launch in clients {
        let mut rig = Rig::for_slot(launch.slot, launch.options, 32);
        rig.host.group = launch.group;
        rig.output = output;
        admit_fight(&mut rig, 4, |player, enemy| {
            enemy.position = player.position;
        });
        let mut cache = ready_zone();
        rig.host.prepare(Some(&mut cache), rig.now, &mut rig.output);
        acknowledge_speed(&mut rig, true);
        rig.now += Duration::from_millis(50);
        rig.host.motion.test_clock(rig.now);
        rig.host.prepare(Some(&mut cache), rig.now, &mut rig.output);
        rig.sent.try_iter().for_each(drop);
        if launch.slot == 3 {
            drop(rig.sent);
        }
        assert!(rig.host.decide(rig.now, None, &mut rig.output).is_none());
        output = rig.output;
    }
    output.decisions.take().unwrap().finish().unwrap();
    let csv = std::fs::read_to_string(path).unwrap();
    assert_eq!(csv.lines().count(), 4, "{csv}");
    for (slot, line) in (1..=3).zip(csv.lines().skip(1)) {
        let fields: Vec<_> = line.split(',').collect();
        assert_eq!(fields.len(), 9);
        assert_eq!(fields[0], slot.to_string());
        let time = |i: usize| fields[i].parse::<u128>().unwrap();
        assert!(time(2) <= time(3) && time(3) <= time(4));
        if slot == 3 {
            assert_eq!(fields[5], "");
            assert_eq!(fields[6], "refused");
            assert!(time(8) > 0);
        } else {
            assert!(time(4) <= time(5));
            assert_eq!(fields[6], "queued");
            assert!(time(7) > 0);
        }
    }
}

#[test]
fn setup_defense_uses_local_decisions_until_the_group_clock_starts() {
    for policy in ["heuristic", "ipc://127.0.0.1:5000"] {
        let mut rig = forming(policy);
        let mut cache = ready_zone();
        rig.host.prepare(Some(&mut cache), rig.now, &mut rig.output);
        acknowledge_speed(&mut rig, true);
        rig.now += Duration::from_millis(50);
        rig.host.motion.test_clock(rig.now);
        rig.host.prepare(Some(&mut cache), rig.now, &mut rig.output);
        assert!(rig.host.decide(rig.now, None, &mut rig.output).is_none());
        assert!(rig.host.world.attack().on());
        assert!(!rig.host.goal_bound);
        assert!(rig.host.group.is_some());
        assert!(
            rig.sent
                .try_iter()
                .any(|c| matches!(c, ClientCommand::Combat(request)
            if request.command == CombatCommand::AutoAttack { enabled: true }))
        );
        rig.host.start_group_run(rig.now, &mut rig.output);
        assert!(!rig.host.defending());
        rig.now += Duration::from_millis(100);
        rig.host.motion.test_clock(rig.now);
        rig.host.prepare(Some(&mut cache), rig.now, &mut rig.output);
        let next = rig.host.decide(rig.now, None, &mut rig.output);
        assert!(rig.host.goal_bound);
        assert_eq!(next.is_some(), policy != "heuristic");
        if let Some(step) = next {
            assert!(step.recurrent_reset);
        }
    }
}

#[test]
fn setup_defense_is_local_during_an_outage_and_respects_it_after_handoff() {
    let mut rig = forming("ipc://127.0.0.1:5000");
    let mut cache = ready_zone();
    rig.host.disconnected(rig.now);
    rig.host.prepare(Some(&mut cache), rig.now, &mut rig.output);
    acknowledge_speed(&mut rig, true);
    rig.host.disconnected(rig.now);
    rig.now += Duration::from_millis(50);
    rig.host.motion.test_clock(rig.now);
    rig.host.prepare(Some(&mut cache), rig.now, &mut rig.output);
    assert!(rig.host.decide(rig.now, None, &mut rig.output).is_none());
    assert!(rig.host.world.attack().on());
    rig.host.start_group_run(rig.now, &mut rig.output);
    rig.host.prepare(Some(&mut cache), rig.now, &mut rig.output);
    assert!(rig.host.decide(rig.now, None, &mut rig.output).is_none());
    assert!(!rig.host.world.attack().on());
    rig.host.connected();
    rig.now += Duration::from_millis(100);
    rig.host.motion.test_clock(rig.now);
    rig.host.prepare(Some(&mut cache), rig.now, &mut rig.output);
    let step = rig.host.decide(rig.now, None, &mut rig.output).unwrap();
    assert!(step.recurrent_reset);
}

#[test]
fn final_camp_stops_model_decisions_but_a_recent_hit_defers_sitting() {
    let mut rig = forming("ipc://127.0.0.1:5000");
    let mut cache = ready_zone();
    rig.host.start_group_run(rig.now, &mut rig.output);
    rig.host.prepare(Some(&mut cache), rig.now, &mut rig.output);
    acknowledge_speed(&mut rig, true);
    rig.now += Duration::from_millis(50);
    rig.host.motion.test_clock(rig.now);
    rig.host.prepare(Some(&mut cache), rig.now, &mut rig.output);
    assert!(rig.host.decide(rig.now, None, &mut rig.output).is_some());
    rig.now += Duration::from_secs(20);
    punched(&mut rig);
    rig.host.motion.test_clock(rig.now);
    rig.host.prepare(Some(&mut cache), rig.now, &mut rig.output);
    assert!(rig.host.decide(rig.now, None, &mut rig.output).is_none());
    assert!(rig.host.world.attack().on());
    assert!(!rig.host.phase.waiting_for_reply());
    assert!(
        rig.sent
            .try_iter()
            .all(|c| !matches!(c, ClientCommand::Leave(_)))
    );
    rig.tick(6);
    assert!(
        matches!(rig.sent.try_recv(), Ok(ClientCommand::Combat(request))
        if request.command == CombatCommand::AutoAttack { enabled: false })
    );
    check_camp(&rig.sent);
}

#[test]
fn zero_percent_attackers_hold_camp_until_the_death_message() {
    let mut rig = forming("heuristic");
    rig.host.start_group_run(rig.now, &mut rig.output);
    rig.now += Duration::from_secs(20);
    rig.receive(ClientEvent::World(WorldEvent::HealthPercent {
        spawn_id: 42,
        percent: 0,
    }));
    punched(&mut rig);
    rig.tick(0);
    assert!(rig.host.defending());
    assert!(rig.sent.try_recv().is_err());
    rig.receive(ClientEvent::World(WorldEvent::Death(
        eq_client_core::Death {
            spawn_id: 42,
            killer_id: 9,
            corpse_id: 42,
            bind_zone_id: 0,
            killing_blow: None,
            corpse_name: None,
        },
    )));
    rig.tick(0);
    check_camp(&rig.sent);
}

#[test]
fn final_camp_accepts_logout_at_seventy_seconds_after_a_forty_second_fight() {
    let mut rig = forming("heuristic");
    rig.host.start_group_run(rig.now, &mut rig.output);
    rig.now += Duration::from_secs(20);
    let end = rig.now;
    for elapsed in (0..=40).step_by(4) {
        rig.now = end + Duration::from_secs(elapsed);
        punched(&mut rig);
        rig.tick(0);
        assert!(rig.sent.try_recv().is_err());
    }
    rig.tick(6);
    check_camp(&rig.sent);
    rig.tick(20);
    assert!(!rig.host.done());
    rig.now = end + Duration::from_secs(70);
    for status in [
        CampStatus::Preparing,
        CampStatus::LoggingOut,
        CampStatus::Camped,
    ] {
        rig.receive(ClientEvent::World(WorldEvent::Camp(status)));
    }
    assert_eq!(rig.host.outcome(), Ok(()));
    assert!(rig.sent.try_recv().is_err());
}

#[test]
fn setup_defense_allows_one_full_reply_timeout_after_sitting() {
    let mut rig = forming("heuristic");
    rig.now += Duration::from_secs(120);
    punched(&mut rig);
    rig.tick(0);
    assert!(!rig.host.group_ready());
    assert!(rig.sent.try_recv().is_err());
    rig.tick(6);
    check_camp(&rig.sent);
    rig.tick(65);
    assert!(!rig.host.done());
    rig.tick(66);
    assert_eq!(rig.host.outcome(), Err("camp reply timed out"));
    assert!(rig.sent.try_recv().is_err());
}

#[test]
fn setup_defense_does_not_camp_through_an_ongoing_fight_or_extend_the_deadline() {
    let mut rig = forming("heuristic");
    rig.now += Duration::from_secs(120);
    for _ in 0..=45 {
        punched(&mut rig);
        rig.tick(0);
        rig.now += Duration::from_secs(4);
    }
    assert_eq!(
        rig.host.outcome(),
        Err("fight continued until camp deadline")
    );
    assert!(rig.sent.try_recv().is_err());
}

fn grouped() -> Rig {
    let mut rig = forming("heuristic");
    rig.host.start_group_run(rig.now, &mut rig.output);
    rig.now += Duration::from_secs(20);
    rig
}

fn group_frame(helper: &mut Rig, tank: &mut Rig, now: Instant) {
    let fighting = Host::group_under_attack([&helper.host, &tank.host], now);
    for rig in [helper, tank] {
        rig.host.prepare_frame(None, now, &mut rig.output, fighting);
    }
}

fn with_friend() -> Rig {
    let mut rig = grouped();
    let mut peer = attacker();
    peer.spawn_id = 22;
    peer.kind = SpawnKind::Player;
    peer.name = "Friend".into();
    rig.receive(ClientEvent::World(WorldEvent::Spawns(vec![peer])));
    rig
}

fn still_defending(rig: &Rig) {
    assert!(rig.host.defending());
    assert!(rig.sent.try_recv().is_err());
}

fn check_victim_switch(mut rig: Rig) {
    let hit = rig.now;
    rig.tick(0);
    still_defending(&rig);
    rig.now = hit + Duration::from_millis(100);
    swing_at(&mut rig, 22);
    rig.tick(0);
    still_defending(&rig);
    rig.now = hit + Duration::from_millis(4_999);
    rig.tick(0);
    still_defending(&rig);
    rig.now = hit + Duration::from_secs(5);
    rig.tick(0);
    check_camp(&rig.sent);
}

#[test]
fn switching_victims_preserves_the_first_camp_quiet_window() {
    let mut rig = with_friend();
    punched(&mut rig);
    check_victim_switch(rig);
}

#[test]
fn switching_victims_preserves_the_retry_quiet_window() {
    let mut rig = with_friend();
    seated(&mut rig);
    rig.now += Duration::from_secs(5);
    interrupted(&mut rig);
    check_victim_switch(rig);
}

// Each slot sees the other player as spawn 22.
fn group_swing(victim: &mut Rig, peer: &mut Rig, now: Instant) {
    victim.now = now;
    peer.now = now;
    punched(victim);
    swing_at(peer, 22);
    group_frame(victim, peer, now);
    still_defending(victim);
    still_defending(peer);
}

fn check_group_quiet(helper: &mut Rig, tank: &mut Rig, last: Instant) {
    group_frame(helper, tank, last + Duration::from_secs(4));
    still_defending(helper);
    still_defending(tank);
    group_frame(helper, tank, last + Duration::from_secs(5));
    check_camp(&helper.sent);
    check_camp(&tank.sent);
}

#[test]
fn two_interrupted_slots_keep_helping_while_only_one_is_attacked() {
    let mut helper = with_friend();
    let mut tank = with_friend();
    let start = tank.now + Duration::from_secs(5);
    for rig in [&mut helper, &mut tank] {
        seated(rig);
        rig.now = start;
        interrupted(rig);
    }
    for seconds in (0..=14).step_by(2) {
        group_swing(&mut tank, &mut helper, start + Duration::from_secs(seconds));
    }
    check_group_quiet(&mut helper, &mut tank, start + Duration::from_secs(14));
}

#[test]
fn alternating_victims_keep_both_slots_up_during_the_first_wait() {
    let mut helper = with_friend();
    let mut tank = with_friend();
    let start = tank.now;
    for turn in 0..10 {
        let now = start + Duration::from_secs(2 * turn);
        if turn % 2 == 0 {
            group_swing(&mut tank, &mut helper, now);
        } else {
            group_swing(&mut helper, &mut tank, now);
        }
    }
    check_group_quiet(&mut helper, &mut tank, start + Duration::from_secs(18));
}

fn finishing_tank(cache: &mut ZoneCache) -> Rig {
    use eq_client_agent::{CampFilter, CombatRole, GoalDirective, GoalSource};
    let mut tank = forming("heuristic");
    tank.host.start_group_run(tank.now, &mut tank.output);
    tank.host.prepare(Some(cache), tank.now, &mut tank.output);
    acknowledge_speed(&mut tank, true);
    let agent = tank.host.controller.as_mut().unwrap();
    agent.admission_goal(GoalSource::new(GoalDirective::HoldCamp {
        x: 0.,
        y: 0.,
        z: 0.,
        radius: 10.,
        role: CombatRole::MainTank,
        filter: CampFilter::default(),
    }));
    tank
}

#[test]
fn the_group_keeps_an_earned_fight_through_the_last_swing_window() {
    chase_runner(0, 15, 35.);
}

#[test]
fn a_one_percent_runner_is_still_fought_past_thirty_seconds() {
    chase_runner(28, 1, 2.);
}

fn chase_runner(last_swing: u64, percent: u8, distance: f32) {
    let mut helper = grouped();
    let mut cache = ready_zone();
    let mut tank = finishing_tank(&mut cache);
    tank.now += Duration::from_secs(18);
    tank.receive(ClientEvent::World(WorldEvent::HealthPercent {
        spawn_id: 42,
        percent,
    }));
    punched(&mut tank);
    tank.now += Duration::from_secs(1);
    tank.host.motion.test_clock(tank.now);
    tank.host
        .prepare(Some(&mut cache), tank.now, &mut tank.output);
    tank.host.decide(tank.now, None, &mut tank.output);
    let _ = tank.sent.try_iter().count();
    tank.now += Duration::from_secs(1);
    let start = tank.now.max(helper.now);
    group_frame(&mut helper, &mut tank, start);
    for slot in [&tank, &helper] {
        assert!(slot.host.defending());
    }
    for second in (4..=last_swing).step_by(4) {
        tank.now = start + Duration::from_secs(second);
        punched(&mut tank);
        let now = tank.now;
        group_frame(&mut helper, &mut tank, now);
        tank.host.motion.test_clock(now);
        tank.host.decide(now, None, &mut tank.output);
        let _ = tank.sent.try_iter().count();
    }
    tank.now = start + Duration::from_secs(if last_swing == 0 { 4 } else { last_swing + 6 });
    tank.receive(ClientEvent::World(WorldEvent::Position {
        spawn_id: 42,
        position: WorldPosition {
            y: distance,
            z: 3.75,
            ..WorldPosition::default()
        },
        velocity: [0.; 3],
        forward: 0.5,
        turn: 0.,
    }));
    let now = tank.now;
    group_frame(&mut helper, &mut tank, now);
    assert!(
        tank.host.defending() && helper.host.defending(),
        "camped on withdrawal"
    );
    tank.host.motion.test_clock(now);
    tank.host
        .prepare_frame(Some(&mut cache), now, &mut tank.output, true);
    tank.host.decide(now, None, &mut tank.output);
    assert!(matches!(
        tank.host.controller.as_mut().unwrap().motion(now),
        eq_client_agent::LocomotionIntent::StickTarget { spawn_id: 42, .. }
    ));
    tank.receive(ClientEvent::World(WorldEvent::Death(
        eq_client_core::Death {
            spawn_id: 42,
            killer_id: 9,
            corpse_id: 42,
            bind_zone_id: 0,
            killing_blow: None,
            corpse_name: None,
        },
    )));
    group_frame(&mut helper, &mut tank, now + Duration::from_millis(100));
    assert!(helper.host.phase.waiting_for_reply());
    assert!(!tank.host.defending());
}

#[test]
fn hits_after_the_finish_window_are_fought_without_restarting_it() {
    use eq_client_agent::{GoalDirective, LocomotionIntent};
    let mut cache = zone::cache::tests::withdrawal_zone();
    let mut tank = finishing_tank(&mut cache);
    let start = tank.now + Duration::from_secs(20);
    for seconds in (0..90).step_by(4).chain([90, 91, 97, 98, 99]) {
        tank.now = start + Duration::from_secs(seconds);
        tank.receive(ClientEvent::World(WorldEvent::Position {
            spawn_id: 42,
            position: WorldPosition {
                y: 6.,
                z: 3.75,
                ..WorldPosition::default()
            },
            velocity: [0.; 3],
            forward: 0.,
            turn: 0.,
        }));
        // The opponent rests from second 91 to 98, then follows and hits.
        let hit = seconds <= 91 || seconds == 98;
        if hit {
            punched(&mut tank);
        }
        tank.host.motion.test_clock(tank.now);
        tank.host
            .prepare(Some(&mut cache), tank.now, &mut tank.output);
        tank.host.decide(tank.now, None, &mut tank.output);
        assert!(tank.host.defending());
        let agent = tank.host.controller.as_mut().unwrap();
        if seconds >= 90 {
            let frame = agent.close().unwrap();
            let allowed = frame.obs.target.unwrap().combat.goal_authorized;
            let leaving = matches!(frame.obs.goal, GoalDirective::MoveTo { y, .. } if y < -15.);
            // The attack counts for five seconds after the last swing.
            let fights = seconds != 97;
            assert_eq!(
                (frame.obs.goal_has_live_target, allowed, leaving),
                (fights, fights, !fights),
                "{seconds}"
            );
            let locomotion = &frame.intent.locomotion;
            assert_eq!(
                matches!(locomotion, LocomotionIntent::NavigateTo { y, .. } if *y < -15.),
                !fights,
                "{seconds} {locomotion:?}"
            );
            if !fights {
                assert!(!matches!(frame.intent.combat.auto_attack, Some(true)));
            }
        }
        assert!(
            tank.sent
                .try_iter()
                .all(|c| !matches!(c, ClientCommand::Leave(_)))
        );
    }
    // A quiet window alone cannot authorize sitting at the old location.
    tank.now = start + Duration::from_secs(105);
    tank.tick(0);
    assert!(tank.host.defending() && !tank.host.phase.waiting_for_reply());
    let mut position = tank.host.world.player().unwrap().position;
    position.y -= 24.;
    tank.receive(ClientEvent::World(WorldEvent::Position {
        spawn_id: 9,
        position,
        velocity: [0.; 3],
        forward: 0.,
        turn: 0.,
    }));
    tank.tick(0);
    assert!(tank.host.phase.waiting_for_reply());
}

#[test]
fn an_unhit_helper_waits_for_the_last_group_attack_before_sitting() {
    let mut helper = grouped();
    let mut tank = grouped();
    let now = tank.now;
    punched(&mut tank);
    group_frame(&mut helper, &mut tank, now);
    assert!(helper.host.defending());
    assert!(helper.sent.try_recv().is_err());
    helper.now = now + Duration::from_secs(4);
    punched(&mut helper);
    group_frame(&mut helper, &mut tank, now + Duration::from_secs(8));
    assert!(tank.host.defending());
    assert!(tank.sent.try_recv().is_err());
    group_frame(&mut helper, &mut tank, now + Duration::from_secs(9));
    check_camp(&helper.sent);
    check_camp(&tank.sent);
}

#[test]
fn every_slot_shares_the_first_fight_deadline() {
    let mut helper = grouped();
    let mut tank = grouped();
    let start = tank.now;
    for seconds in (0..=180).step_by(4) {
        tank.now = start + Duration::from_secs(seconds);
        punched(&mut tank);
        group_frame(&mut helper, &mut tank, start + Duration::from_secs(seconds));
    }
    for rig in [&helper, &tank] {
        assert_eq!(
            rig.host.outcome(),
            Err("fight continued until camp deadline")
        );
        assert!(rig.sent.try_recv().is_err());
    }
}

fn status(rig: &mut Rig, status: CampStatus) {
    rig.receive(ClientEvent::World(WorldEvent::Camp(status)));
}

fn posture(rig: &mut Rig, posture: PostureState) {
    rig.receive(ClientEvent::World(WorldEvent::Posture {
        spawn_id: 9,
        posture,
    }));
}

fn seated(rig: &mut Rig) {
    rig.tick(0);
    check_camp(&rig.sent);
    posture(rig, PostureState::Sitting);
    status(rig, CampStatus::Preparing);
}

fn interrupted(rig: &mut Rig) {
    posture(rig, PostureState::Standing);
    status(
        rig,
        CampStatus::Abandoned {
            by: eq_client_core::CampEnd::Other,
        },
    );
    rig.tick(0);
    assert!(rig.sent.try_recv().is_err());
    punched(rig);
}

#[test]
fn a_hit_during_preparation_allows_one_new_fight_and_reply_window() {
    let mut rig = grouped();
    seated(&mut rig);
    rig.now += Duration::from_secs(59);
    interrupted(&mut rig);
    let start = rig.now;
    for seconds in (0..=52).step_by(4) {
        rig.now = start + Duration::from_secs(seconds);
        punched(&mut rig);
        rig.tick(0);
        assert!(rig.host.defending());
        assert!(rig.sent.try_recv().is_err());
    }
    rig.now = start + Duration::from_secs(59);
    seated(&mut rig);
    rig.now += Duration::from_secs(59);
    status(&mut rig, CampStatus::LoggingOut);
    status(&mut rig, CampStatus::Camped);
    assert_eq!(rig.host.outcome(), Ok(()));
}

#[test]
fn repeated_attacks_cannot_extend_the_recovery_window() {
    let mut rig = grouped();
    seated(&mut rig);
    rig.now += Duration::from_secs(55);
    interrupted(&mut rig);
    let start = rig.now;
    for seconds in (0..125).step_by(4) {
        rig.now = start + Duration::from_secs(seconds);
        punched(&mut rig);
        rig.tick(0);
        assert!(!rig.host.done());
    }
    rig.now = start + Duration::from_secs(125);
    rig.tick(0);
    assert_eq!(
        rig.host.outcome(),
        Err("fight continued until camp deadline")
    );
    assert!(rig.sent.try_recv().is_err());
}

fn bind_after_death(rig: &mut Rig, admission: u64) {
    rig.receive(ClientEvent::World(WorldEvent::ZoningAnswer(Admitted {
        session_id: admission,
        event: eq_client_core::ZoningAnswer::DeathBind,
    })));
    assert!(rig.host.world.is_dead());
}

#[test]
fn a_second_death_during_logout_waits_for_the_new_bind_and_camps_once() {
    for interrupted_first in [true, false] {
        let mut rig = forming("heuristic");
        rig.host.start_group_run(rig.now, &mut rig.output);
        punched(&mut rig);
        rig.receive(ClientEvent::World(WorldEvent::Death(
            eq_client_core::Death {
                spawn_id: 9,
                killer_id: 42,
                corpse_id: 9,
                bind_zone_id: 0,
                killing_blow: None,
                corpse_name: None,
            },
        )));
        assert!(rig.host.world.is_dead());
        rig.receive(ClientEvent::Progress(ConnectionStage::ConnectingZone));
        rig.ready(8);
        rig.host.leave_plan(rig.now);
        rig.tick(0);
        check_camp_in(&rig.sent, 8);
        let limit = rig.host.camp_deadline.unwrap();
        status(&mut rig, CampStatus::Preparing);
        // The live interruption arrived before death. Exercise either order.
        let abandon = |rig: &mut Rig| {
            status(
                rig,
                CampStatus::Abandoned {
                    by: eq_client_core::CampEnd::Other,
                },
            );
        };
        if interrupted_first {
            abandon(&mut rig);
        }
        bind_after_death(&mut rig, 8);
        rig.now += Duration::from_secs(1);
        rig.tick(0);
        assert!(!rig.host.done());
        if !interrupted_first {
            abandon(&mut rig);
        }
        rig.receive(ClientEvent::Progress(ConnectionStage::ConnectingZone));
        rig.tick(0);
        rig.receive(entered(9));
        rig.tick(0);
        assert!(!rig.host.done() && rig.sent.try_recv().is_err());
        rig.receive(ClientEvent::Progress(ConnectionStage::Ready));
        rig.tick(0);
        check_camp_in(&rig.sent, 9);
        assert_eq!(rig.host.camp_deadline, Some(limit));
        for event in [
            CampStatus::Preparing,
            CampStatus::LoggingOut,
            CampStatus::Camped,
        ] {
            status(&mut rig, event);
        }
        assert_eq!(rig.host.outcome(), Ok(()));
    }
}

#[test]
fn a_camp_refused_in_the_moment_of_death_is_tried_again_after_the_bind() {
    let mut rig = grouped();
    rig.tick(0);
    check_camp(&rig.sent);
    let limit = rig.host.camp_deadline;
    // The session refuses a camp that reaches it after the death.
    bind_after_death(&mut rig, 7);
    status(&mut rig, CampStatus::Rejected("The player is dead".into()));
    rig.tick(1);
    assert!(!rig.host.done());
    rig.receive(ClientEvent::Progress(ConnectionStage::ConnectingZone));
    rig.ready(8);
    rig.tick(0);
    check_camp_in(&rig.sent, 8);
    assert_eq!(rig.host.camp_deadline, limit);
}

#[test]
fn a_death_after_the_logout_went_out_neither_repeats_nor_fails_it() {
    let mut rig = grouped();
    seated(&mut rig);
    status(&mut rig, CampStatus::LoggingOut);
    bind_after_death(&mut rig, 7);
    rig.tick(1);
    assert!(!rig.host.done() && rig.sent.try_recv().is_err());
    status(&mut rig, CampStatus::Camped);
    assert_eq!(rig.host.outcome(), Ok(()));
}

#[test]
fn the_clock_can_run_out_between_zones_but_not_extend_the_shutdown_window() {
    for finish in [true, false] {
        let mut rig = forming("heuristic");
        rig.host.start_group_run(rig.now, &mut rig.output);
        let end = rig.host.until.unwrap();
        rig.receive(ClientEvent::World(WorldEvent::ZoneTransfer(
            eq_client_core::ZoneOffer {
                zone_id: 2,
                instance_id: 0,
                position: WorldPosition::default(),
                reason: 0,
                to_bind: false,
                solicited: true,
            },
        )));
        rig.now = end;
        rig.tick(0);
        assert!(!rig.host.done());
        rig.receive(ClientEvent::Progress(ConnectionStage::ConnectingZone));
        rig.tick(1);
        assert!(!rig.host.done() && rig.sent.try_recv().is_err());
        if finish {
            rig.now += Duration::from_secs(2);
            rig.receive(entered(8));
            rig.tick(0);
            assert!(!rig.host.done() && rig.sent.try_recv().is_err());
            rig.receive(ClientEvent::Progress(ConnectionStage::Ready));
            rig.tick(0);
            check_camp_in(&rig.sent, 8);
            assert_eq!(rig.host.camp_deadline, Some(end + SHUTDOWN_LIMIT));
        } else {
            rig.tick(180);
            assert_eq!(
                rig.host.outcome(),
                Err("fight continued until camp deadline")
            );
        }
    }
}

#[test]
fn losing_the_connection_without_a_transfer_is_still_an_error() {
    let mut rig = grouped();
    rig.host.apply(
        &WorldUpdate::Connection(Link::LoggingIn),
        rig.now,
        &mut rig.output,
    );
    rig.tick(0);
    assert_eq!(
        rig.host.outcome(),
        Err("unable to camp outside a live admission")
    );
}

fn own_hp(rig: &mut Rig, current: i32) {
    rig.receive(ClientEvent::World(WorldEvent::HitPoints {
        spawn_id: 9,
        current,
        maximum: 150,
        items: eq_client_core::ItemHitPoints::LeftOut,
    }));
}

#[test]
fn camp_waits_for_consciousness_and_submits_once_after_waking() {
    let mut rig = grouped();
    own_hp(&mut rig, 0);
    assert!(rig.host.world.is_unconscious());
    rig.tick(0);
    assert!(!rig.host.done(), "{:?}", rig.host.outcome());
    assert!(rig.sent.try_recv().is_err());
    let limit = rig.host.camp_deadline.unwrap();
    rig.now += Duration::from_secs(10);
    rig.tick(0);
    assert!(rig.sent.try_recv().is_err());
    own_hp(&mut rig, 1);
    assert!(!rig.host.world.is_unconscious());
    seated(&mut rig);
    assert_eq!(rig.host.camp_deadline, Some(limit));
    rig.now += Duration::from_secs(1);
    rig.tick(0);
    assert!(rig.sent.try_recv().is_err());
    status(&mut rig, CampStatus::LoggingOut);
    status(&mut rig, CampStatus::Camped);
    assert_eq!(rig.host.outcome(), Ok(()));
}

#[test]
fn death_while_waiting_to_wake_moves_the_camp_to_the_bind() {
    let mut rig = grouped();
    own_hp(&mut rig, 0);
    rig.tick(0);
    let limit = rig.host.camp_deadline.unwrap();
    rig.now += Duration::from_secs(5);
    bind_after_death(&mut rig, 7);
    rig.tick(0);
    assert!(!rig.host.done() && rig.sent.try_recv().is_err());
    rig.receive(ClientEvent::Progress(ConnectionStage::ConnectingZone));
    rig.now += Duration::from_secs(10);
    rig.ready(8);
    rig.tick(0);
    check_camp_in(&rig.sent, 8);
    assert_eq!(rig.host.camp_deadline, Some(limit));
    rig.tick(1);
    assert!(rig.sent.try_recv().is_err());
}

#[test]
fn a_local_sit_block_waits_for_room_or_times_out() {
    for clear in [true, false] {
        let mut rig = grouped();
        posture(&mut rig, PostureState::Ducking);
        rig.tick(0);
        assert!(!rig.host.done() && rig.sent.try_recv().is_err());
        if clear {
            posture(&mut rig, PostureState::Standing);
            rig.tick(1);
            check_camp(&rig.sent);
        } else {
            rig.tick(SHUTDOWN_LIMIT.as_secs());
            assert_eq!(rig.host.outcome(), Err("sit unavailable at camp deadline"));
        }
    }
}

#[test]
fn interrupted_camp_waits_for_consciousness_before_standing() {
    let mut rig = grouped();
    seated(&mut rig);
    own_hp(&mut rig, 0);
    status(
        &mut rig,
        CampStatus::Abandoned {
            by: eq_client_core::CampEnd::Other,
        },
    );
    rig.tick(0);
    assert!(!rig.host.done() && rig.sent.try_recv().is_err());
    own_hp(&mut rig, 10);
    rig.tick(1);
    assert!(
        matches!(rig.sent.try_recv(), Ok(ClientCommand::Posture(command))
        if matches!(command.command, PostureCommand::Set { posture: Posture::Standing, .. }))
    );
}

#[test]
fn unconscious_until_the_camp_deadline_is_an_explicit_error() {
    let mut rig = grouped();
    own_hp(&mut rig, -1);
    rig.tick(0);
    rig.tick(SHUTDOWN_LIMIT.as_secs() - 1);
    assert!(!rig.host.done());
    rig.tick(SHUTDOWN_LIMIT.as_secs());
    assert_eq!(
        rig.host.outcome(),
        Err("still unconscious at camp deadline")
    );
    assert!(rig.sent.try_recv().is_err());
}

#[test]
fn waiting_for_a_bind_cannot_extend_the_shutdown_clock() {
    let mut rig = grouped();
    bind_after_death(&mut rig, 7);
    rig.tick(1);
    assert!(!rig.host.done());
    rig.now = rig.host.until.unwrap() + Duration::from_secs(180);
    rig.tick(0);
    assert_eq!(
        rig.host.outcome(),
        Err("still waiting for bind after death at camp deadline")
    );
    assert!(rig.sent.try_recv().is_err());
}

#[test]
fn logout_already_sent_cannot_repeat() {
    let mut rig = grouped();
    seated(&mut rig);
    status(&mut rig, CampStatus::LoggingOut);
    interrupted(&mut rig);
    rig.tick(6);
    assert_eq!(rig.host.outcome(), Err("camp refused or interrupted"));
    assert!(rig.sent.try_recv().is_err());
}

#[test]
fn only_the_clock_ends_interrupted_camps() {
    let mut rig = grouped();
    let end = rig.now;
    // A new opponent interrupts every camp, as in a busy place.
    while rig.now < end + Duration::from_secs(180) {
        seated(&mut rig);
        interrupted(&mut rig);
        assert!(!rig.host.done());
        rig.tick(0);
        assert!(rig.host.defending());
        rig.now += Duration::from_secs(6);
    }
    rig.tick(0);
    assert_eq!(
        rig.host.outcome(),
        Err("fight continued until camp deadline")
    );
    assert!(rig.sent.try_recv().is_err());
}

#[test]
fn a_hit_while_seated_brings_both_helpers_back_to_defense() {
    let mut party: Vec<_> = (0..3).map(|_| grouped()).collect();
    for rig in &mut party {
        seated(rig);
    }
    let now = party[2].now + Duration::from_secs(3);
    for rig in &mut party {
        rig.now = now;
    }
    interrupted(&mut party[0]);
    let frame = |party: &mut [Rig], time| {
        let fighting = Host::group_under_attack(party.iter().map(|rig| &rig.host), time);
        for rig in party {
            rig.host
                .prepare_frame(None, time, &mut rig.output, fighting);
        }
    };
    frame(&mut party, now);
    frame(&mut party, now);
    assert!(party[0].host.defending());
    for helper in &mut party[1..] {
        assert!(
            matches!(helper.sent.try_recv(), Ok(ClientCommand::Posture(command))
            if matches!(command.command, PostureCommand::Set { posture: Posture::Standing, .. }))
        );
        status(
            helper,
            CampStatus::Abandoned {
                by: eq_client_core::CampEnd::Standing,
            },
        );
        posture(helper, PostureState::Standing);
    }
    frame(&mut party, now);
    assert!(party.iter().all(|rig| rig.host.defending()));
    frame(&mut party, now + Duration::from_secs(6));
    for rig in &mut party {
        check_camp(&rig.sent);
        status(rig, CampStatus::LoggingOut);
        status(rig, CampStatus::Camped);
        assert_eq!(rig.host.outcome(), Ok(()));
    }
}

#[test]
fn a_stun_waits_for_control_and_a_confirmed_stand_before_retry() {
    let mut rig = grouped();
    seated(&mut rig);
    let stun = |revision, state| {
        ClientEvent::World(WorldEvent::ControlAnswer(Admitted {
            session_id: 7,
            event: ControlAnswer::Stun { revision, state },
        }))
    };
    rig.receive(stun(1, StunState::Stunned));
    status(
        &mut rig,
        CampStatus::Abandoned {
            by: eq_client_core::CampEnd::Stunned,
        },
    );
    rig.tick(0);
    assert!(rig.sent.try_recv().is_err());
    rig.receive(stun(2, StunState::Clear));
    rig.tick(0);
    assert!(
        matches!(rig.sent.try_recv(), Ok(ClientCommand::Posture(command))
        if matches!(command.command, PostureCommand::Set { posture: Posture::Standing, .. }))
    );
    rig.tick(0);
    assert!(rig.sent.try_recv().is_err());
    posture(&mut rig, PostureState::Standing);
    rig.now += Duration::from_secs(5);
    seated(&mut rig);
    rig.tick(60);
    assert_eq!(rig.host.outcome(), Err("camp reply timed out"));
}

#[test]
fn a_camp_ended_in_any_order_of_reports_can_be_repeated() {
    use eq_client_core::CampEnd;
    type Report = fn(&mut Rig, CampEnd);
    let up: Report = |rig, _| posture(rig, PostureState::Standing);
    let hit: Report = |rig, _| punched(rig);
    let ended: Report = |rig, by| status(rig, CampStatus::Abandoned { by });
    let orders: [&[Report]; 5] = [
        &[up, ended, hit],
        &[ended, up, hit],
        &[hit, ended, up],
        &[up, hit, ended],
        // A hit that is never reported.
        &[ended, up],
    ];
    for by in [CampEnd::Other, CampEnd::Moving, CampEnd::Standing] {
        for (at, order) in orders.into_iter().enumerate() {
            let mut rig = grouped();
            seated(&mut rig);
            rig.now += Duration::from_secs(7);
            for report in order {
                report(&mut rig, by);
            }
            rig.tick(0);
            assert!(!rig.host.done(), "{by:?} {at}");
            assert_eq!(rig.host.defending(), at < 4, "{by:?} {at}");
            rig.tick(4);
            assert!(rig.sent.try_recv().is_err(), "{by:?} {at}");
            rig.tick(5);
            check_camp(&rig.sent);
            status(&mut rig, CampStatus::LoggingOut);
            status(&mut rig, CampStatus::Camped);
            assert_eq!(rig.host.outcome(), Ok(()));
        }
    }
}

#[test]
fn a_refused_camp_ends_the_run() {
    let mut rig = grouped();
    seated(&mut rig);
    status(&mut rig, CampStatus::Rejected("refused".into()));
    assert_eq!(rig.host.outcome(), Err("camp refused or interrupted"));
}

#[test]
fn only_the_last_hunting_interval_is_flushed_at_time_up() {
    let mut cache = ready_zone();
    let mut tank = finishing_tank(&mut cache);
    let end = tank.host.until.unwrap();
    tank.now = end.checked_sub(Duration::from_millis(100)).unwrap();
    tank.host.motion.test_clock(tank.now);
    tank.host
        .prepare(Some(&mut cache), tank.now, &mut tank.output);
    tank.host.decide(tank.now, None, &mut tank.output);
    assert_eq!(tank.output.recorded, []);
    tank.now = end;
    punched(&mut tank);
    tank.host.prepare(Some(&mut cache), end, &mut tank.output);
    assert_eq!(tank.output.recorded, [(1, 1)]);
    assert!(!tank.output.timed_out(2));
    for ms in [0, 100, 200] {
        tank.now = end + Duration::from_millis(ms);
        tank.host.motion.test_clock(tank.now);
        tank.host
            .prepare(Some(&mut cache), tank.now, &mut tank.output);
        tank.host.decide(tank.now, None, &mut tank.output);
        assert!(tank.host.defending());
    }
    tank.host.close(tank.now, &mut tank.output);
    assert_eq!(tank.output.recorded, [(1, 1)]);
    assert!(tank.output.timed_out(1));
}

#[test]
fn a_late_camp_keeps_its_reply_time_but_cannot_repeat() {
    for hit in [false, true] {
        let mut rig = grouped();
        let end = rig.now;
        seated(&mut rig);
        rig.now = end + Duration::from_secs(55);
        interrupted(&mut rig);
        for seconds in (55..=155).step_by(4) {
            rig.now = end + Duration::from_secs(seconds);
            punched(&mut rig);
            rig.tick(0);
        }
        rig.now = end + Duration::from_secs(161);
        seated(&mut rig);
        rig.now = end + Duration::from_secs(181);
        // Standing up for a groupmate would forfeit the only way out.
        rig.host.prepare_frame(None, rig.now, &mut rig.output, true);
        assert!(!rig.host.done() && rig.sent.try_recv().is_err());
        if hit {
            interrupted(&mut rig);
            rig.tick(0);
            assert_eq!(
                rig.host.outcome(),
                Err("fight continued until camp deadline")
            );
        } else {
            status(&mut rig, CampStatus::LoggingOut);
            rig.tick(3);
            status(&mut rig, CampStatus::Camped);
            assert_eq!(rig.host.outcome(), Ok(()));
        }
    }
}

#[test]
fn a_hit_that_leaves_the_character_seated_requests_one_stand() {
    let mut rig = grouped();
    seated(&mut rig);
    punched(&mut rig);
    let now = rig.now;
    assert!(Host::group_under_attack([&rig.host], now));
    rig.tick(0);
    rig.tick(0);
    assert!(
        matches!(rig.sent.try_recv(), Ok(ClientCommand::Posture(command))
        if matches!(command.command, PostureCommand::Set { posture: Posture::Standing, .. }))
    );
    assert!(rig.sent.try_recv().is_err());
    status(
        &mut rig,
        CampStatus::Abandoned {
            by: eq_client_core::CampEnd::Standing,
        },
    );
    rig.tick(0);
    assert!(!rig.host.defending());
    posture(&mut rig, PostureState::Standing);
    rig.tick(0);
    assert!(rig.host.defending());
    rig.tick(6);
    check_camp(&rig.sent);
}
