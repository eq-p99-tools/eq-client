use super::*;
use eq_client_agent::Ability;

fn agent_tank() -> Party {
    let mut args = planned();
    let mut plan: serde_json::Value =
        serde_json::from_str(include_str!("../../../examples/camp.json")).unwrap();
    plan["roles"] = serde_json::json!(["puller", "melee-dps", "main-tank"]);
    args.camp_plan = Some(serde_json::from_value(plan).unwrap());
    Party::with_plan(Some(&mut camp_floor()), args, &[2, 3], 9)
}

fn taunts(party: &mut Party, second: u64) -> bool {
    let input = handover::decision(party, 1, second);
    HeuristicMeleePolicy::default()
        .decide(&input)
        .combat
        .ability
        == Some(Ability::Taunt)
}

#[test]
fn frozen_tank_gets_one_warrior_after_eight_seconds_until_the_next_miss() {
    for (mut party, tank) in [(person::with_puller(9), 91), (agent_tank(), 90)] {
        party.arrive(1, 42);
        for second in [1, 4, 8, 9, 10] {
            party.incoming(second, 42);
            if second == 10 {
                for i in 0..3 {
                    party.swing(i, second, tank, 42);
                }
            }
            party.tick(second);
            let assigned = party
                .slots
                .iter()
                .enumerate()
                .filter_map(|(i, s)| {
                    matches!(s.host.camp_phase, Some(Phase::Cover(42, _))).then_some(i)
                })
                .collect::<Vec<_>>();
            if second == 9 {
                assert_eq!(assigned, [1]);
            } else {
                assert_eq!(assigned, Vec::<usize>::new());
            }
            assert_eq!(taunts(&mut party, second), second == 9, "second {second}");
        }
    }
}

#[test]
fn death_needs_no_delay_but_disappearance_is_not_death() {
    for (mut party, tank) in [(person::with_puller(9), 91), (agent_tank(), 90)] {
        party.arrive(1, 42);
        party.incoming(1, 42);
        party.event(1, 1, roles::death(tank));
        party.tick(1);
        assert!(taunts(&mut party, 1));
    }
    let mut party = person::with_puller(9);
    party.arrive(1, 42);
    party.incoming(1, 42);
    party.event(1, 1, WorldEvent::Despawn(91));
    party.tick(1);
    assert!(!taunts(&mut party, 1));
}

#[test]
fn cover_reserves_one_warrior_per_attacker_in_victim_health_order() {
    let mut party = person::party();
    party.arrive(1, 42);
    party.arrive(1, 45);
    for second in [1, 5, 9] {
        for i in 0..3 {
            let victim = if i == 2 { 9 } else { 90 };
            party.event(
                i,
                second,
                WorldEvent::HealthPercent {
                    spawn_id: victim,
                    percent: 20,
                },
            );
            party.swing(i, second, 42, 91);
            party.swing(i, second, 45, victim);
        }
        party.tick(second);
    }
    assert!(matches!(
        party.slots[0].host.camp_phase,
        Some(Phase::Cover(45, _))
    ));
    assert!(matches!(
        party.slots[1].host.camp_phase,
        Some(Phase::Cover(42, _))
    ));
    assert!(!matches!(
        party.slots[2].host.camp_phase,
        Some(Phase::Cover(..))
    ));
}

#[test]
fn low_warrior_and_other_classes_do_not_take_the_first_assignment() {
    for (class, hp, should_cover) in [(1, 29, true), (2, 100, true), (1, 30, false)] {
        let mut party = person::party();
        party.arrive(1, 42);
        party.event(1, 1, roles::death(91));
        party.event(1, 1, WorldEvent::Despawn(43));
        let mut first = attacker();
        first.name = "Rin".into();
        first.kind = SpawnKind::Player;
        first.spawn_id = 43;
        first.class = Some(class);
        party.event(1, 1, WorldEvent::Spawns(vec![first]));
        party.event(
            1,
            1,
            WorldEvent::HealthPercent {
                spawn_id: 43,
                percent: hp,
            },
        );
        party.event(
            1,
            1,
            WorldEvent::HealthPercent {
                spawn_id: 90,
                percent: 20,
            },
        );
        party.swing(1, 1, 42, 90);
        party.tick(1);
        assert_eq!(taunts(&mut party, 1), should_cover);
    }
}

#[test]
fn two_short_fights_do_not_make_a_frozen_tank() {
    let mut party = person::with_puller(9);
    party.arrive(1, 42);
    party.incoming(1, 42);
    party.tick(1);
    party.tick(7);
    party.incoming(10, 42);
    party.tick(10);
    assert!(!taunts(&mut party, 10));
}

#[test]
fn a_respawn_outside_camp_keeps_cover_until_the_tank_returns() {
    let mut party = person::with_puller(9);
    party.arrive(1, 42);
    party.event(1, 1, roles::death(91));
    party.incoming(1, 42);
    party.tick(1);
    assert!(taunts(&mut party, 1));

    let mut tank = attacker();
    tank.kind = SpawnKind::Player;
    tank.name = "Guest".into();
    tank.spawn_id = 92;
    tank.position.y = 500.;
    party.event(1, 2, WorldEvent::Spawns(vec![tank]));
    party.event(
        1,
        2,
        WorldEvent::HealthPercent {
            spawn_id: 92,
            percent: 100,
        },
    );
    for second in [2, 3, 7, 10, 11] {
        if second == 3 {
            party.arrive(second, 92);
        }
        party.incoming(second, 42);
        party.tick(second);
        assert_eq!(
            matches!(party.slots[1].host.camp_phase, Some(Phase::Cover(42, _))),
            matches!(second, 2 | 11),
            "second {second}"
        );
    }
}

#[test]
fn a_warrior_holding_an_attacker_is_reserved_until_below_thirty_percent() {
    let mut party = person::party();
    party.arrive(1, 42);
    party.arrive(1, 45);
    party.event(1, 1, roles::death(91));
    party.incoming(1, 42);
    party.event(
        0,
        1,
        WorldEvent::HealthPercent {
            spawn_id: 9,
            percent: 30,
        },
    );
    party.tick(1);
    assert!(!matches!(
        party.slots[1].host.camp_phase,
        Some(Phase::Cover(..))
    ));
    // The unprotected victim has lower health. Reserve the first Warrior
    // before assigning help, regardless of which attacker sorts first.
    party.event(
        1,
        2,
        WorldEvent::HealthPercent {
            spawn_id: 90,
            percent: 20,
        },
    );
    party.swing(1, 2, 45, 90);
    party.tick(2);
    assert!(matches!(
        party.slots[1].host.camp_phase,
        Some(Phase::Cover(45, _))
    ));
    party.event(1, 3, WorldEvent::Despawn(45));
    party.event(
        0,
        3,
        WorldEvent::HealthPercent {
            spawn_id: 9,
            percent: 29,
        },
    );
    party.incoming(3, 42);
    party.tick(3);
    assert!(matches!(
        party.slots[1].host.camp_phase,
        Some(Phase::Cover(42, _))
    ));
}
