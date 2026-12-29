use super::*;

#[test]
fn fighting_or_still_returning_blocks_a_new_pull() {
    let mut party = Party::setup(Some(&mut camp_floor()));
    party.swing(2, 0, 45, 9);
    party.tick(0);
    assert_eq!(party.pull.stage(), "waiting");

    let mut party = Party::setup(Some(&mut camp_floor()));
    party.slots[2].host.camp_phase = Some(Phase::Return);
    assert_eq!(party.tick(0), Phase::Hold);
    assert!(matches!(party.retry(1), Phase::WalkOut(_)));
}

#[test]
fn gate_checks_each_slots_threshold_before_the_first_rest_decision() {
    let mut party = Party::setup(Some(&mut camp_floor()));
    let settings = args(&[
        "--sessions",
        "3",
        "--group",
        "--policy",
        "ipc://127.0.0.1:5000",
        "--eq-dir",
        "fixture",
        "--camp-plan",
        FILE,
        "--rest-below",
        "70",
    ]);
    party.slots[2].host.options = settings
        .clients(group::roster_field)
        .unwrap()
        .pop()
        .unwrap()
        .options;
    for percent in [69, 70] {
        party.event(
            2,
            0,
            WorldEvent::HealthPercent {
                spawn_id: 9,
                percent,
            },
        );
        assert_eq!(matches!(party.tick(0), Phase::WalkOut(_)), percent == 70);
    }
}

#[test]
fn departing_damage_dealer_does_not_block_pulls_but_departing_tank_does() {
    for slot in [1, 2] {
        let mut party = Party::setup(Some(&mut camp_floor()));
        let host = &mut party.slots[slot].host;
        host.receive(
            ClientEvent::Progress(ConnectionStage::ConnectingZone),
            party.start,
            &mut party.output,
        );
        let mut event = entered(8);
        if let ClientEvent::World(WorldEvent::Entered { zone, zone_id, .. }) = &mut event {
            *zone = "qeynos".into();
            *zone_id = 1;
        }
        host.receive(event, party.start, &mut party.output);
        host.receive(
            ClientEvent::Progress(ConnectionStage::Ready),
            party.start,
            &mut party.output,
        );
        assert_eq!(matches!(party.tick(0), Phase::WalkOut(_)), slot == 2);
        assert!(party.slots[slot].host.camp_due(party.start));
    }
}

#[test]
fn a_replacement_seen_during_a_fight_is_pulled_before_the_area_clock_expires() {
    let mut party = Party::setup(Some(&mut camp_floor()));
    let mut plan: serde_json::Value =
        serde_json::from_str(include_str!("../../../examples/camp.json")).unwrap();
    plan["spawns"][0]["respawn_secs"] = 30.into();
    plan["spawns"]
        .as_array_mut()
        .unwrap()
        .push(serde_json::json!({
            "position":[0,-80,4],"radius":5,"names":["a_bandit"],"respawn_secs":640
        }));
    party.plan = serde_json::from_value(plan).unwrap();
    let near = Phase::WalkOut([30., 60., 3.75]);
    assert_eq!(party.tick(0), near);
    party.arrive(1, 42);
    party.event(
        0,
        2,
        WorldEvent::Death(eq_client_core::Death {
            spawn_id: 42,
            killer_id: 9,
            corpse_id: 42,
            bind_zone_id: 0,
            killing_blow: None,
            corpse_name: None,
        }),
    );
    assert_eq!(party.tick(2), Phase::Hold);
    // Another attacker is still fighting us when a new patrol appears.
    party.swing(0, 3, 45, 9);
    let mut replacement = attacker();
    replacement.spawn_id = 49;
    replacement.name = "a_patrol002".into();
    replacement.position.x = 30.;
    replacement.position.y = 60.;
    party.event(0, 3, WorldEvent::Spawns(vec![replacement]));
    let obs = party.sighting.as_mut().unwrap();
    let patrol = obs
        .nearby
        .iter_mut()
        .chain(&mut obs.target)
        .find(|a| a.spawn_id == 42)
        .unwrap();
    patrol.spawn_id = 49;
    patrol.revision = party.slots[0].host.world.spawn(49).unwrap().revision;
    obs.goal_has_live_target = true;
    assert_eq!(party.retry(3), Phase::Hold);
    party.event(0, 4, WorldEvent::Despawn(45));
    party.sighting.as_mut().unwrap().goal_has_live_target = false;
    // No stale sample may start a pull. The fresh one wins at the first
    // retry, although the original patrol's clock runs until second 32.
    assert_eq!(party.tick(12), Phase::Hold);
    assert_eq!(party.retry(13), near);
}

#[test]
fn a_kill_leaves_the_second_creature_of_the_same_area_open_for_the_next_pull() {
    let mut party = Party::setup(Some(&mut camp_floor()));
    // Both creatures the puller can see stand in one planned area.
    let mut plan: serde_json::Value =
        serde_json::from_str(include_str!("../../../examples/camp.json")).unwrap();
    plan["spawns"] = serde_json::json!([{
        "position":[15,-10,4],"radius":90,"names":["a_patrol","a_bandit"],"respawn_secs":640
    }]);
    party.plan = serde_json::from_value(plan).unwrap();
    assert_eq!(party.tick(0), Phase::WalkOut([30., 60., 3.75]));
    party.event(
        0,
        1,
        WorldEvent::Death(eq_client_core::Death {
            spawn_id: 42,
            killer_id: 9,
            corpse_id: 42,
            bind_zone_id: 0,
            killing_blow: None,
            corpse_name: None,
        }),
    );
    assert_eq!(party.tick(1), Phase::Hold);
    assert_eq!(party.retry(12), Phase::WalkOut([0., -80., 3.75]));
}

#[test]
fn the_pullers_own_group_lines_gate_departure_but_never_cancel_an_approach() {
    use eq_client_core::chat::{ChannelName, ChatLine, Message, Source};
    let mut party = Party::setup(Some(&mut camp_floor()));
    let mut plan: serde_json::Value =
        serde_json::from_str(include_str!("../../../examples/camp.json")).unwrap();
    plan["roles"][2] = "healer".into();
    party.plan = serde_json::from_value(plan).unwrap();
    let mut caster = attacker();
    caster.spawn_id = 90;
    caster.class = Some(2);
    caster.kind = SpawnKind::Player;
    caster.name = "Tavi".into();
    party.event(0, 0, WorldEvent::Despawn(90));
    party.event(0, 0, WorldEvent::Spawns(vec![caster]));
    let line = |party: &mut Party, second, text: &str| {
        let update = WorldUpdate::Chat(ChatLine {
            channel: ChannelName::Group,
            sender: Some("Tavi".into()),
            target: None,
            message: Message {
                message: None,
                message_hex: None,
                text: text.into(),
                item_links: vec![],
            },
            source: Source::Server,
            message_type: None,
            tongue: None,
        });
        let now = party.start + Duration::from_secs(second);
        party.slots[0].host.apply(&update, now, &mut party.output);
    };
    line(&mut party, 0, "low mana, hold pulls");
    assert_eq!(party.tick(0), Phase::Hold);
    line(&mut party, 1, "ready");
    assert!(matches!(party.retry(1), Phase::WalkOut(_)));
    line(&mut party, 2, "oom");
    assert!(matches!(party.tick(2), Phase::WalkOut(_)));
}
