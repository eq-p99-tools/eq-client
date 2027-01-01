use super::*;

const BIND: f32 = -250.;
const WAIT: Phase = Phase::Defend([1., BIND, 4.]);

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

fn bound() -> Party {
    let mut p = Party::setup(Some(&mut camp_floor()));
    die(&mut p, 1, 1);
    respawn(&mut p, 1, 3, BIND);
    roster(&mut p, 1, 3);
    p
}

#[test]
fn neither_returnee_joins_one_survivor_fighting_three_creatures() {
    let mut p = Party::setup(Some(&mut camp_floor()));
    let mut plan: serde_json::Value =
        serde_json::from_str(include_str!("../../../examples/camp.json")).unwrap();
    plan["bind_wait_secs"] = 5.into();
    p.plan = serde_json::from_value(plan).unwrap();
    for slot in [1, 2] {
        die(&mut p, slot, 1);
    }
    for slot in [1, 2] {
        respawn(&mut p, slot, 3, BIND);
        roster(&mut p, slot, 3);
        show(&mut p, slot, 0, 2.);
        show(&mut p, slot, 3 - slot, BIND);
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
    nearby.position.y = BIND;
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
fn an_empty_camp_needs_the_group_at_bind_and_a_local_end_of_stun() {
    let mut p = bound();
    show(&mut p, 1, 0, BIND);
    show(&mut p, 1, 2, BIND);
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
        assert_eq!(p.slots[1].host.retreat.call_at_bind(), second == 12);
    }
    let now = p.start + Duration::from_secs(12);
    assert!(p.slots[1].host.group_line(now, false));
    assert!(
        roles::lines(&p, 1)
            .iter()
            .any(|line| line == "ready at bind")
    );
    line_at(&mut p, 1, "Rin", "ready at bind", 13);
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
                y: BIND + 8.,
                z: 4.,
                heading: 0.,
            },
            velocity: [0.; 3],
            forward: 0.,
            turn: 0.,
        },
    );
    line_at(&mut p, 1, "Tavi", "ready at bind", 14);
    p.step(14);
    assert_eq!(p.slots[1].host.camp_phase, Some(Phase::Return));
    p.event(1, 15, WorldEvent::Despawn(43));
    p.step(15);
    assert_eq!(p.slots[1].host.camp_phase, Some(Phase::Return));
}

#[test]
fn a_later_death_starts_its_own_wait_and_a_missing_peer_cannot_extend_it() {
    let mut p = bound();
    let mut plan: serde_json::Value =
        serde_json::from_str(include_str!("../../../examples/camp.json")).unwrap();
    plan["bind_wait_secs"] = 12.into();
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
