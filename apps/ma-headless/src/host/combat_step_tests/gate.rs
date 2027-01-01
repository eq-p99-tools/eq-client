use super::*;

// Keep the fixture's patrol and walkable ground. Translate both views
// of the tank from the reported camp to the fixture's anchor.
fn edge_party(floor: &mut ZoneCache, own: [f32; 3], seen: [f32; 3]) -> Party {
    let mut args = planned();
    let mut plan: serde_json::Value =
        serde_json::from_str(include_str!("../../../examples/camp.json")).unwrap();
    plan["radius"] = serde_json::json!(45);
    args.camp_plan = Some(serde_json::from_value(plan).unwrap());
    let mut party = Party::with_plan(Some(floor), args, &[2], 1);
    let translate = |[x, y, z]: [f32; 3]| WorldPosition {
        x: x - 60. + 1.,
        y: y - 3320. + 2.,
        z: z - 1. + 4.,
        heading: 0.,
    };
    party.event(
        1,
        0,
        motion(MotionAnswer::Sent {
            created: party.start,
            position: translate(own),
            refused: None,
        }),
    );
    party.event(
        0,
        0,
        WorldEvent::Position {
            spawn_id: 44,
            position: translate(seen),
            velocity: [0.; 3],
            forward: 0.,
            turn: 0.,
        },
    );
    party
}

fn expect_departure(mut party: Party) {
    for second in [0, 1, 6, 15] {
        let phase = party.retry(second);
        assert_eq!(party.slots[1].host.camp_phase, Some(Phase::Hold));
        if matches!(phase, Phase::WalkOut(_)) {
            return;
        }
        assert_eq!(phase, Phase::Hold);
    }
    panic!("healthy group still waiting despite fresh patrol sightings");
}

#[test]
fn camp_edge_rounded_tank_does_not_block_the_patrol() {
    expect_departure(edge_party(
        &mut camp_floor(),
        [15.02, 3319.41, -0.84],
        [15., 3319.375, -0.875],
    ));
}

#[test]
fn camp_edge_tank_on_a_slope_does_not_block_the_patrol() {
    let uphill = [18., 3320., 26.];
    expect_departure(edge_party(&mut camp_floor(), uphill, uphill));
}

#[test]
fn camp_edge_puller_can_leave_from_a_slope() {
    let mut party = Party::setup(Some(&mut camp_floor()));
    party.event(
        0,
        0,
        motion(MotionAnswer::Sent {
            created: party.start,
            position: WorldPosition {
                x: -27.,
                y: 2.,
                z: 20.,
                heading: 0.,
            },
            refused: None,
        }),
    );
    expect_departure(party);
}

#[test]
fn camp_edge_reunion_after_bind_checks_both_views() {
    let mut party = edge_party(&mut camp_floor(), [15.1, 3320., 21.], [14., 3320., 21.]);
    for slot in [0, 1] {
        let host = &mut party.slots[slot].host;
        host.retreat.own_death(&host.world, party.start);
    }
    party.step(0);
    assert!(!party.slots[0].host.retreat.bound());
    assert!(!party.slots[1].host.retreat.bound());
}

#[test]
fn camp_edge_allowance_is_limited_to_observers_and_respects_height() {
    let anchor = [60., 3320., 1.];
    let mut floor = camp_floor();
    for far in [[12.9, 3320., 1.], [60., 3320., 55.]] {
        let mut party = edge_party(&mut floor, anchor, far);
        assert_eq!(party.tick(0), Phase::Hold);
    }
    let mut party = edge_party(&mut floor, [14., 3320., 1.], [13., 3320., 1.]);
    assert!(matches!(party.tick(0), Phase::WalkOut(_)));
    assert_eq!(party.slots[1].host.camp_phase, Some(Phase::Return));
}

#[test]
fn camp_edge_rounding_and_delayed_positions_do_not_strand_healthy_groups() {
    let mut seed = 0x96d3_u32;
    let mut sample = || {
        seed = seed.wrapping_mul(1_664_525).wrapping_add(1_013_904_223);
        f32::from(u16::try_from(seed >> 16).unwrap()) / f32::from(u16::MAX)
    };
    let mut floor = camp_floor();
    for _ in 0..96 {
        let (sin, cos) = (sample() * std::f32::consts::TAU).sin_cos();
        let r = 45. - sample() * 3.;
        let own = [60. + r * cos, 3320. + r * sin, 1. + (sample() - 0.5) * 100.];
        // With rounding, at most 1.375 per axis, under two units horizontally.
        let reported = own.map(|v| (v + sample() * 1.75 - 0.875).round());
        expect_departure(edge_party(&mut floor, own, reported));
    }
}

#[test]
fn only_visible_fighting_and_position_block_the_pull() {
    let mut party = Party::setup(Some(&mut camp_floor()));
    party.swing(0, 0, 45, 90);
    party.tick(0);
    assert_eq!(party.pull.stage(), "waiting");

    let mut party = Party::setup(Some(&mut camp_floor()));
    // The tank appears outside, even though its own session is at camp.
    let position = |y| WorldEvent::Position {
        spawn_id: 44,
        position: WorldPosition {
            x: 1.,
            y,
            z: 4.,
            heading: 0.,
        },
        velocity: [0.; 3],
        forward: 0.,
        turn: 0.,
    };
    party.event(0, 0, position(50.));
    assert_eq!(party.tick(0), Phase::Hold);
    party.event(0, 1, position(2.));
    party.slots[2].host.camp_phase = Some(Phase::Return);
    party.swing(2, 1, 45, 9);
    assert!(matches!(party.retry(1), Phase::WalkOut(_)));
}

#[test]
fn gate_checks_the_support_health_visible_to_the_puller() {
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
    party.slots[0].host.options = settings
        .clients(group::roster_field)
        .unwrap()
        .pop()
        .unwrap()
        .options;
    for percent in [69, 70] {
        party.event(
            0,
            0,
            WorldEvent::HealthPercent {
                spawn_id: 44,
                percent,
            },
        );
        assert_eq!(matches!(party.tick(0), Phase::WalkOut(_)), percent == 70);
        if percent == 69 {
            assert_eq!(
                party.pull.wait_reason(),
                Some(crate::host::Wait::actor("support_health", 44))
            );
        }
    }
}

#[test]
fn departing_damage_dealer_does_not_block_pulls_but_departing_tank_does() {
    for slot in [1, 2] {
        let mut party = Party::setup(Some(&mut camp_floor()));
        party.event(0, 0, WorldEvent::Despawn([43, 44, 90][slot]));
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
fn a_replacement_seen_during_a_fight_is_pulled_on_a_fresh_quiet_sighting() {
    let mut party = Party::setup(Some(&mut camp_floor()));
    let mut plan: serde_json::Value =
        serde_json::from_str(include_str!("../../../examples/camp.json")).unwrap();
    plan["spawns"]
        .as_array_mut()
        .unwrap()
        .push(serde_json::json!({
            "position":[0,-80,4],"radius":5,"names":["a_bandit"]
        }));
    party.plan = serde_json::from_value(plan).unwrap();
    let near = Phase::WalkOut([30., 60., 0.]);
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
    // No stale sample may start a pull. A fresh sighting makes the
    // replacement eligible even though we just killed its predecessor.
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
        "position":[15,-10,4],"radius":90,"names":["a_patrol","a_bandit"]
    }]);
    party.plan = serde_json::from_value(plan).unwrap();
    assert_eq!(party.tick(0), Phase::WalkOut([30., 60., 0.]));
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
    assert_eq!(party.retry(12), Phase::WalkOut([0., -80., 0.]));
}

fn with_healer(hard: bool) -> Party {
    let mut party = Party::setup(Some(&mut camp_floor()));
    let mut plan: serde_json::Value =
        serde_json::from_str(include_str!("../../../examples/camp.json")).unwrap();
    plan["roles"][2] = "healer".into();
    plan["spawns"][0]["hard"] = hard.into();
    party.plan = serde_json::from_value(plan).unwrap();
    let mut caster = attacker();
    caster.spawn_id = 90;
    caster.class = Some(2);
    caster.kind = SpawnKind::Player;
    caster.name = "Tavi".into();
    party.event(0, 0, WorldEvent::Despawn(90));
    party.event(0, 0, WorldEvent::Spawns(vec![caster]));
    party
}

fn line(party: &mut Party, second: u64, text: &str) {
    use eq_client_core::chat::{ChannelName, ChatLine, Message, Source};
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
}

#[test]
fn a_seated_warrior_still_holds_the_pull() {
    let mut party = Party::setup(Some(&mut camp_floor()));
    party.event(
        0,
        0,
        WorldEvent::Posture {
            spawn_id: 44,
            posture: PostureState::Sitting,
        },
    );
    assert_eq!(party.tick(0), Phase::Hold);
    assert_eq!(
        party.pull.wait_reason(),
        Some(crate::host::Wait::actor("support_sitting", 44))
    );
    party.event(
        0,
        1,
        WorldEvent::Posture {
            spawn_id: 44,
            posture: PostureState::Standing,
        },
    );
    assert!(matches!(party.retry(1), Phase::WalkOut(_)));
}

#[test]
fn a_seated_cleric_can_be_ready_but_a_low_mana_call_still_holds_the_pull() {
    let mut party = with_healer(false);
    party.event(
        0,
        0,
        WorldEvent::Posture {
            spawn_id: 90,
            posture: PostureState::Sitting,
        },
    );
    line(&mut party, 0, "low mana, hold pulls");
    assert_eq!(party.tick(0), Phase::Hold);
    line(&mut party, 1, "ready");
    party.event(
        0,
        1,
        WorldEvent::HealthPercent {
            spawn_id: 90,
            percent: 40,
        },
    );
    assert_eq!(party.retry(1), Phase::Hold);
    party.event(
        0,
        2,
        WorldEvent::HealthPercent {
            spawn_id: 90,
            percent: 100,
        },
    );
    assert!(matches!(party.retry(2), Phase::WalkOut(_)));
}

#[test]
fn even_an_easy_pull_needs_fresh_cleric_readiness_after_a_group_death() {
    let mut party = with_healer(false);
    let ready = |p: &mut Party, second| {
        let now = p.start + Duration::from_secs(second);
        p.slots[0].host.mana_gate(&p.plan, false, now)
    };
    assert!(!ready(&mut party, 0));
    line(&mut party, 1, "ready");
    assert!(ready(&mut party, 1));
    // The cleric is still alive and in view. Its earlier answer no longer
    // covers the buffs needed after the tank's death.
    party.event(0, 2, roles::death(44));
    assert!(!ready(&mut party, 2));
    line(&mut party, 3, "ready");
    assert!(ready(&mut party, 3));
}

#[test]
fn the_pullers_own_group_lines_gate_departure_but_never_cancel_an_approach() {
    let mut party = with_healer(false);
    line(&mut party, 0, "low mana, hold pulls");
    assert_eq!(party.tick(0), Phase::Hold);
    line(&mut party, 1, "ready");
    assert!(matches!(party.retry(1), Phase::WalkOut(_)));
    line(&mut party, 2, "oom");
    assert!(matches!(party.tick(2), Phase::WalkOut(_)));
}

#[test]
fn a_quick_hard_pull_announces_the_tag_right_after_the_mana_check() {
    use eq_network_game::chat::{ChatCommand, OutboundChat};
    let mut party = with_healer(true);
    assert_eq!(party.tick(0), Phase::Hold);
    assert!(party.slots[0].host.group_line(party.start, false));
    line(&mut party, 1, "ready");
    assert!(matches!(party.retry(1), Phase::WalkOut(_)));
    party.walk_to(2, 27., 55.);
    assert!(matches!(party.tick(2), Phase::Tag(42, _)));
    party.swing(0, 3, 9, 42);
    assert_eq!(party.tick(3), Phase::Return);
    let now = party.start + Duration::from_secs(3);
    let host = &mut party.slots[0].host;
    assert!(host.group_line(now, true));
    assert!(!host.group_line(now + Duration::from_secs(1), true));
    let lines: Vec<_> = party.sent[0]
        .try_iter()
        .filter_map(|command| {
            if let ClientCommand::Chat(stamped) = command
                && let ChatCommand::InAdmission {
                    message: OutboundChat::Group(text),
                    ..
                } = stamped.command
            {
                return Some(text);
            }
            None
        })
        .collect();
    assert_eq!(lines, ["mana check", "inc a patrol"]);
}

#[test]
fn only_the_same_incoming_line_waits_ten_seconds() {
    let mut party = Party::setup(Some(&mut camp_floor()));
    let host = &mut party.slots[0].host;
    let at = |second| party.start + Duration::from_secs(second);
    host.announce_pull(42, at(0));
    assert!(host.group_line(at(0), true));
    host.announce_pull(45, at(1));
    assert!(host.group_line(at(1), true));
    host.announce_pull(42, at(2));
    assert!(!host.group_line(at(9), true));
    assert!(host.group_line(at(10), true));
    assert!(!host.group_line(at(11), true));
}

#[test]
fn an_essential_player_without_a_session_can_hold_and_release_pulls() {
    let mut party = Party::setup(Some(&mut camp_floor()));
    let mut plan: serde_json::Value =
        serde_json::from_str(include_str!("../../../examples/camp.json")).unwrap();
    plan["players"] = serde_json::json!(["Lina"]);
    plan["essential_players"] = serde_json::json!(["Lina"]);
    party.plan = serde_json::from_value(plan).unwrap();
    party.event(
        0,
        1,
        WorldEvent::Group(eq_client_core::group::GroupUpdate::Members {
            leader: "Rin".into(),
            members: ["Rin", "Tarin", "Tavi", "Lina"].map(String::from).to_vec(),
        }),
    );
    let mut healer = attacker();
    healer.name = "Lina".into();
    healer.spawn_id = 91;
    healer.class = Some(2);
    healer.kind = SpawnKind::Player;
    party.event(0, 1, WorldEvent::Spawns(vec![healer]));
    retreat::line(&mut party, 0, "Lina", "low mana");
    assert_eq!(party.retry(1), Phase::Hold);
    retreat::line(&mut party, 0, "Lina", "ready");
    assert!(matches!(party.retry(2), Phase::WalkOut(_)));
}

#[test]
fn only_an_essential_person_keeps_pulls_on_hold_after_leaving() {
    for essential in [true, false] {
        let mut party = Party::setup(Some(&mut camp_floor()));
        party.plan.players = vec!["Guest".into()];
        if essential {
            party.plan.essential_players.clone_from(&party.plan.players);
        }
        for members in [
            vec!["Rin", "Tarin", "Tavi", "Guest"],
            vec!["Rin", "Tarin", "Tavi"],
        ] {
            party.event(
                0,
                1,
                WorldEvent::Group(eq_client_core::group::GroupUpdate::Members {
                    leader: "Rin".into(),
                    members: members.into_iter().map(String::from).collect(),
                }),
            );
        }
        assert_eq!(matches!(party.retry(1), Phase::WalkOut(_)), !essential);
        assert!(
            party.slots[0]
                .host
                .in_run(party.start + Duration::from_secs(1))
        );
    }
}

#[test]
fn an_approach_stops_when_the_puller_loses_the_tank() {
    let mut party = Party::setup(Some(&mut camp_floor()));
    assert!(matches!(party.tick(0), Phase::WalkOut(_)));
    party.event(0, 1, WorldEvent::Despawn(44));
    assert_eq!(party.tick(1), Phase::Hold);
    assert!(!party.pull.in_flight(1));
}
