use super::*;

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
    rig.receive(ClientEvent::World(WorldEvent::Damage(Damage {
        source_id: 42,
        target_id: 9,
        kind: 4,
        spell_id: None,
        outcome: DamageOutcome::Hit(1),
        push: None,
    })));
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
    assert!(!rig.host.camping);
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
    for _ in 0..=15 {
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
