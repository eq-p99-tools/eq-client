use super::*;

const WATCH: f32 = -97.;
const WAIT: Phase = Phase::Defend([1., WATCH, 4.]);

fn show(p: &mut Party, slot: usize, other: usize, y: f32) {
    let mut peer = attacker();
    peer.kind = SpawnKind::Player;
    peer.name = ["Rin", "Tarin", "Tavi"][other].into();
    peer.spawn_id = [43, 44, 90][other];
    peer.position.y = y;
    p.event(slot, 3, WorldEvent::Spawns(vec![peer]));
}

fn hp(p: &mut Party, slot: usize, second: u64, spawn_id: u16, percent: u8) {
    p.event(
        slot,
        second,
        WorldEvent::HealthPercent { spawn_id, percent },
    );
}

// Include the zone header and collision view so the same direct-walk
// probe used by the live walker decides when the agent stops.
fn wake(p: &mut Party, slot: usize, y: f32) {
    let now = p.start + Duration::from_secs(3);
    let host = &mut p.slots[slot].host;
    host.receive(
        ClientEvent::Progress(ConnectionStage::ConnectingZone),
        now,
        &mut p.output,
    );
    for update in entry() {
        let WorldUpdate::Game(mut event) = update else {
            continue;
        };
        if let WorldEvent::Entered {
            session_id,
            player,
            capabilities,
            ..
        } = &mut event
        {
            *session_id = 8;
            capabilities.extend([Capability::Moving, Capability::Talking, Capability::Combat]);
            player.name = ["Rin", "Tarin", "Tavi"][slot].into();
            player.position.x = 1.;
            player.position.y = y;
        }
        host.receive(ClientEvent::World(event), now, &mut p.output);
    }
    host.receive(
        ClientEvent::Progress(ConnectionStage::Ready),
        now,
        &mut p.output,
    );
    let mut cache = zone::cache::tests::meshed_zone(eq_client_movement::fixtures::solid_box(
        [-280., -3., -60.].into(),
        [70., 0., 60.].into(),
    ));
    host.motion
        .prepare(&mut cache, &host.world, &host.queue, now);
    roster(p, slot, 3);
}

fn bound() -> Party {
    let mut p = Party::setup(Some(&mut camp_floor()));
    die(&mut p, 1, 1);
    wake(&mut p, 1, WATCH);
    p
}

#[test]
fn neither_returnee_joins_one_survivor_fighting_three_creatures() {
    let mut p = Party::setup(Some(&mut camp_floor()));
    for slot in [1, 2] {
        die(&mut p, slot, 1);
    }
    for slot in [1, 2] {
        wake(&mut p, slot, WATCH);
        show(&mut p, slot, 0, 2.);
        show(&mut p, slot, 3 - slot, WATCH);
        hp(&mut p, slot, 3, 43, 90);
        for id in 50..53 {
            let mut npc = attacker();
            npc.spawn_id = id;
            p.event(slot, 3, WorldEvent::Spawns(vec![npc]));
        }
    }
    for second in [3, 7, 11] {
        for slot in [1, 2] {
            for id in 50..53 {
                p.swing(slot, second, id, 43);
            }
        }
        p.step(second);
        for slot in [1, 2] {
            assert_eq!(p.slots[slot].host.camp_phase, Some(WAIT));
            let now = p.start + Duration::from_secs(second);
            assert!(!p.slots[slot].host.camp_member(now).unwrap().fighting);
        }
    }
    let mut nearby = attacker();
    nearby.spawn_id = 55;
    nearby.position.y = WATCH;
    p.event(1, 12, WorldEvent::Spawns(vec![nearby]));
    p.swing(1, 12, 55, 9);
    p.step(12);
    let now = p.start + Duration::from_secs(12);
    assert!(p.slots[1].host.camp_member(now).unwrap().fighting);
}

#[test]
fn group_bars_show_two_fighters_or_five_quiet_seconds_even_without_swings() {
    for held in [false, true] {
        let mut p = bound();
        show(&mut p, 1, 0, 2.);
        show(&mut p, 1, 2, 3.);
        hp(&mut p, 1, 3, 43, 90);
        p.step(3);
        p.step(10);
        // No health report yet for the second member.
        assert_eq!(p.slots[1].host.camp_phase, Some(WAIT));
        hp(&mut p, 1, 11, 90, 95);
        hp(&mut p, 1, 11, 43, 70);
        p.step(11);
        hp(&mut p, 1, 15, 43, 80);
        if held {
            hp(&mut p, 1, 15, 90, 85);
        }
        p.step(15);
        assert_eq!(
            p.slots[1].host.camp_phase,
            Some(if held { Phase::Return } else { WAIT })
        );
        p.step(16);
        assert_eq!(p.slots[1].host.camp_phase, Some(Phase::Return));
    }
}

#[test]
fn an_empty_camp_needs_the_group_at_watch_and_a_local_end_of_stun() {
    let mut p = bound();
    show(&mut p, 1, 0, WATCH);
    show(&mut p, 1, 2, WATCH);
    for (second, state) in [(3, StunState::Stunned), (12, StunState::Clear)] {
        p.event(
            1,
            second,
            WorldEvent::ControlAnswer(Admitted {
                session_id: 8,
                event: ControlAnswer::Stun {
                    revision: second,
                    state,
                },
            }),
        );
        p.step(second);
        assert_eq!(p.slots[1].host.camp_phase, Some(WAIT));
        assert_eq!(p.slots[1].host.retreat.call_at_watch(), second == 12);
    }
    let now = p.start + Duration::from_secs(12);
    assert!(p.slots[1].host.group_line(now, false));
    assert!(
        roles::lines(&p, 1)
            .iter()
            .any(|line| line == "ready to return")
    );
    line_at(&mut p, 1, "Rin", "ready to return", 13);
    line_at(&mut p, 1, "Tavi", "ready", 13);
    p.step(13);
    assert_eq!(p.slots[1].host.camp_phase, Some(WAIT));
    p.event(
        1,
        14,
        WorldEvent::Position {
            spawn_id: 43,
            position: WorldPosition {
                x: 1.,
                y: WATCH + 8.,
                z: 4.,
                heading: 0.,
            },
            velocity: [0.; 3],
            forward: 0.,
            turn: 0.,
        },
    );
    line_at(&mut p, 1, "Tavi", "ready to return", 14);
    p.step(14);
    assert_eq!(p.slots[1].host.camp_phase, Some(Phase::Return));
    p.event(1, 15, WorldEvent::Despawn(43));
    p.step(15);
    assert_eq!(p.slots[1].host.camp_phase, Some(Phase::Return));
}

#[test]
fn a_later_death_restarts_the_one_wait_and_a_missing_peer_cannot_extend_it() {
    let mut p = bound();
    let mut plan: serde_json::Value =
        serde_json::from_str(include_str!("../../../examples/camp.json")).unwrap();
    plan["longest_wait_secs"] = 12.into();
    p.plan = serde_json::from_value(plan).unwrap();
    show(&mut p, 1, 0, 2.);
    p.step(3);
    p.event(1, 5, roles::death(43));
    for second in [6, 15, 16, 17] {
        p.step(second);
        assert_eq!(
            p.slots[1].host.camp_phase,
            Some(if second == 17 { Phase::Return } else { WAIT })
        );
    }
}

#[test]
fn two_walk_from_distant_bind_then_wait_even_when_the_survivor_takes_no_damage() {
    let mut p = Party::setup(Some(&mut camp_floor()));
    for slot in [1, 2] {
        die(&mut p, slot, 1);
    }
    for slot in [1, 2] {
        wake(&mut p, slot, -248.);
        show(&mut p, slot, 0, 2.);
        show(&mut p, slot, 3 - slot, WATCH);
        hp(&mut p, slot, 3, 43, 100);
        let mut enemy = attacker();
        enemy.name = "a_patrol003".into();
        p.event(slot, 3, WorldEvent::Spawns(vec![enemy]));
    }
    p.step(3);
    for slot in [1, 2] {
        assert_eq!(p.slots[slot].host.camp_phase, Some(Phase::Return));
        p.event(
            slot,
            15,
            WorldEvent::MotionAnswer(Admitted {
                session_id: 8,
                event: MotionAnswer::Sent {
                    created: p.start + Duration::from_secs(15),
                    position: WorldPosition {
                        x: 1.,
                        y: WATCH,
                        z: 4.,
                        heading: 0.,
                    },
                    refused: None,
                },
            }),
        );
    }
    for second in [15, 21, 30] {
        p.step(second);
        for slot in [1, 2] {
            assert_eq!(p.slots[slot].host.camp_phase, Some(WAIT));
        }
    }
}

#[test]
fn one_deadline_overrides_missing_health_a_losing_fight_and_an_unreachable_enemy() {
    for case in ["unknown", "one fighter", "unreachable"] {
        let mut p = bound();
        for session in &mut p.slots {
            session.host.until = Some(p.start + Duration::from_secs(200));
        }
        show(&mut p, 1, 0, 2.);
        if case != "unknown" {
            hp(&mut p, 1, 3, 43, 100);
            let mut npc = attacker();
            npc.name = "a_patrol002".into();
            if case == "unreachable" {
                npc.position.y = 30.;
            }
            p.event(1, 3, WorldEvent::Spawns(vec![npc]));
        }
        for second in [3, 10, 180, 181, 182] {
            p.step(second);
            let expected = if second < 181 { WAIT } else { Phase::Return };
            assert_eq!(
                p.slots[1].host.camp_phase,
                Some(expected),
                "{case} at {second}"
            );
        }
    }
}

#[test]
fn stale_motion_cannot_supply_five_seconds_of_quiet() {
    let mut p = bound();
    show(&mut p, 1, 0, 2.);
    hp(&mut p, 1, 3, 43, 100);
    let mut npc = attacker();
    npc.name = "a_patrol001".into();
    npc.position.y = 55.;
    let position = npc.position;
    p.event(1, 3, WorldEvent::Spawns(vec![npc]));
    for second in [3, 12] {
        p.event(
            1,
            second,
            WorldEvent::Position {
                spawn_id: 42,
                position,
                velocity: [0., 1., 0.],
                forward: 1.,
                turn: 0.,
            },
        );
        p.step(second);
        if second == 3 {
            p.step(11);
            assert_eq!(p.slots[1].host.camp_phase, Some(WAIT));
        }
    }
    assert_eq!(p.slots[1].host.camp_phase, Some(Phase::Return));
}

#[test]
fn waking_in_another_zone_leaves_the_plan_even_at_a_planned_escape() {
    let mut p = zone_line_party();
    die(&mut p, 1, 1);
    let now = p.start + Duration::from_secs(3);
    enter_destination(&mut p, 1, now);
    p.step(3);
    assert!(!p.slots[1].host.in_run(now));
    assert!(!p.slots[1].host.retreat.gathered());
}

fn attack_at(p: &mut Party, second: u64, (enemy, victim): (u16, u16), y: f32) {
    let mut npc = attacker();
    npc.spawn_id = enemy;
    npc.position.y = y;
    p.event(1, second, WorldEvent::Spawns(vec![npc]));
    p.swing(1, second, enemy, victim);
}

#[test]
fn companions_attacked_at_the_watch_send_nobody_to_camp() {
    for survivor in [true, false] {
        let mut p = bound();
        show(&mut p, 1, 0, if survivor { 2. } else { WATCH });
        show(&mut p, 1, 2, WATCH);
        hp(&mut p, 1, 3, 43, 100);
        hp(&mut p, 1, 3, 90, 100);
        p.step(3);
        attack_at(&mut p, 4, (55, 43), if survivor { 2. } else { WATCH });
        attack_at(&mut p, 4, (56, 90), WATCH);
        p.step(4);
        assert_eq!(p.slots[1].host.camp_phase, Some(WAIT), "{survivor}");
    }
}

#[test]
fn a_person_who_is_not_essential_counts_in_the_fight_at_camp() {
    for beside in [false, true] {
        let mut p = bound();
        let members = ["Rin", "Tarin", "Tavi", "Guest"].map(String::from);
        p.event(
            1,
            3,
            WorldEvent::Group(eq_client_core::group::GroupUpdate::Members {
                leader: "Rin".into(),
                members: members.to_vec(),
            }),
        );
        show(&mut p, 1, 0, if beside { 2. } else { WATCH });
        show(&mut p, 1, 2, WATCH);
        let mut guest = attacker();
        guest.kind = SpawnKind::Player;
        guest.name = "Guest".into();
        guest.spawn_id = 91;
        guest.position.y = 2.;
        p.event(1, 3, WorldEvent::Spawns(vec![guest]));
        for id in [43, 90, 91] {
            hp(&mut p, 1, 3, id, 100);
        }
        p.step(3);
        attack_at(&mut p, 4, (55, 91), 2.);
        if beside {
            attack_at(&mut p, 4, (56, 43), 2.);
        }
        // The others are ready, but nobody walks into the guest's lone fight.
        let now = p.start + Duration::from_secs(4);
        p.slots[1].host.group_line(now, false);
        line_at(&mut p, 1, "Rin", "ready to return", 4);
        line_at(&mut p, 1, "Tavi", "ready to return", 4);
        p.step(5);
        let expected = if beside { Phase::Return } else { WAIT };
        assert_eq!(p.slots[1].host.camp_phase, Some(expected), "{beside}");
    }
}

#[test]
fn a_returnee_defends_itself_before_reaching_the_watch() {
    let mut p = Party::setup(Some(&mut camp_floor()));
    die(&mut p, 1, 1);
    wake(&mut p, 1, -248.);
    p.step(3);
    assert_eq!(p.slots[1].host.camp_phase, Some(Phase::Return));
    let mut enemy = attacker();
    enemy.position.y = -248.;
    p.event(1, 4, WorldEvent::Spawns(vec![enemy]));
    p.swing(1, 4, 42, 9);
    p.step(4);
    let host = &p.slots[1].host;
    assert_eq!(host.camp_phase, Some(Phase::Defend([1., -248., 4.])));
    assert!(
        host.camp_member(p.start + Duration::from_secs(4))
            .unwrap()
            .fighting
    );
}
