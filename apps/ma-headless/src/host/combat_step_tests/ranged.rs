//! Exercise the decision and recording boundaries for the puller and tank.
use super::*;
use eq_client_core::{
    ItemDetails, ItemStat,
    combat::{CombatAnswer, CombatRequest, CombatRequestStatus, Consideration, ranged::RangedKind},
    inventory::{InventoryItem, InventorySlot, ItemActivation, ItemPlacement},
};

fn item(slot: i32, item_type: u8, range: i32) -> InventoryItem {
    InventoryItem {
        activation: ItemActivation::default(),
        scroll_spell: None,
        book: None,
        rules: ItemPlacement {
            item_type,
            ..ItemPlacement::default()
        },
        slot: InventorySlot(slot),
        details: ItemDetails {
            base_held_model: None,
            equipment: None,
            bonuses: None,
            id: u32::from(item_type),
            name: "Test projectile".into(),
            lore: String::new(),
            weight_tenths: 1,
            slots: 1 << slot,
            classes: u32::MAX,
            races: u32::MAX,
            flags: Vec::new(),
            stats: vec![
                ItemStat {
                    label: "Delay".into(),
                    value: 25,
                },
                ItemStat {
                    label: "Range".into(),
                    value: range,
                },
            ],
            price: None,
            icon: None,
        },
        stack_count: Some(5),
        charges: 0,
        bag_slots: 0,
        augments: Default::default(),
    }
}

fn equip(party: &mut Party, items: Vec<InventoryItem>) {
    party.event(
        0,
        0,
        WorldEvent::Inventory(InventoryUpdate::Snapshot(items)),
    );
}

fn decide(party: &mut Party, slot: usize, second: u64) -> Option<AgentStepInput> {
    let now = party.start + Duration::from_secs(second);
    let host = &mut party.slots[slot].host;
    host.motion.test_clock(now);
    host.decide(now, None, &mut party.output)
}

fn shots(party: &Party) -> Vec<RangedKind> {
    party.sent[0]
        .try_iter()
        .filter_map(|command| {
            if let ClientCommand::Combat(c) = command
                && let CombatCommand::Ranged(shot) = c.command
            {
                assert_eq!(shot.target.spawn_id, Some(42));
                return Some(shot.loadout.kind());
            }
            None
        })
        .collect()
}

fn consider(party: &mut Party, faction: u32) {
    assert!(matches!(party.tick(1), Phase::Aim(42, _)));
    assert!(decide(party, 0, 1).is_none());
    assert!(party.sent[0].try_iter().any(|command| matches!(
        command, ClientCommand::Combat(c) if matches!(c.command, CombatCommand::Consider { target_id: 42, .. })
    )));
    party.event(
        0,
        1,
        WorldEvent::CombatAnswer(Admitted {
            session_id: 7,
            event: CombatAnswer::Request {
                request: CombatRequest::Consider { target_id: 42 },
                status: CombatRequestStatus::Sent,
            },
        }),
    );
    party.event(
        0,
        1,
        WorldEvent::Consideration(Consideration {
            target_id: 42,
            faction,
            color: eq_client_agent::ConColor::Blue,
            hit_points: None,
        }),
    );
}

#[test]
fn one_shot_then_home_for_a_hit_or_miss() {
    for (items, kind, outcome) in [
        (
            vec![item(11, 19, 80)],
            RangedKind::Throwing,
            DamageOutcome::Hit(3),
        ),
        (
            vec![item(11, 5, 40), item(21, 27, 20)],
            RangedKind::Archery,
            DamageOutcome::Miss,
        ),
    ] {
        let mut party = Party::setup(Some(&mut camp_floor()));
        equip(&mut party, items);
        assert!(matches!(party.tick(0), Phase::Aim(42, _)));
        consider(&mut party, 7);
        assert!(decide(&mut party, 0, 2).is_none());
        assert!(decide(&mut party, 0, 2).is_none());
        assert_eq!(shots(&party), [kind]);
        // The pull turns home before the server reports the result.
        assert_eq!(party.tick(2), Phase::Return);
        party.event(
            0,
            3,
            WorldEvent::Damage(Damage {
                source_id: 9,
                target_id: 42,
                kind: kind.skill(),
                spell_id: None,
                outcome,
                push: None,
            }),
        );
        party.tick(3);
        assert_eq!(party.pull.stage(), "home");
        assert!(shots(&party).is_empty());
    }
}

#[test]
fn approach_until_in_range_and_split_only_the_pullers_episode() {
    let mut party = Party::setup(Some(&mut camp_floor()));
    equip(&mut party, vec![item(11, 19, 25)]);
    assert!(matches!(party.tick(0), Phase::WalkOut(_)));
    let before = decide(&mut party, 0, 0).unwrap();
    let tank = decide(&mut party, 1, 0).unwrap();
    assert!(shots(&party).is_empty());
    party.walk_to(1, 15., 28.);
    consider(&mut party, 7);
    let during = decide(&mut party, 1, 1).unwrap();
    assert_eq!(during.episode_id, tank.episode_id);
    assert!(decide(&mut party, 0, 2).is_none());
    assert_eq!(shots(&party), [RangedKind::Throwing]);
    assert_eq!(party.tick(2), Phase::Return);
    let after = decide(&mut party, 0, 3).unwrap();
    assert!(after.episode_reset);
    assert_ne!(after.episode_id, before.episode_id);
    assert_eq!(after.tick_id, before.tick_id + 1);
    assert!(matches!(after.obs.goal, GoalDirective::MoveTo { .. }));
    let _ = decide(&mut party, 1, 3).unwrap();
    assert!(party.output.recorded.contains(&(2, during.tick_id)));
    let recorded: Vec<_> = party
        .output
        .recorded
        .iter()
        .filter_map(|&(id, tick)| (id == 1 && tick >= before.tick_id).then_some(tick))
        .collect();
    assert_eq!(recorded, [before.tick_id]);
}

#[test]
fn missing_arrows_or_weapon_uses_the_walk_up_tag() {
    for items in [vec![item(11, 5, 90)], vec![item(21, 27, 60)]] {
        let mut party = Party::setup(Some(&mut camp_floor()));
        equip(&mut party, items);
        assert!(matches!(party.tick(0), Phase::WalkOut(_)));
        party.walk_to(1, 27., 55.);
        assert!(matches!(party.tick(1), Phase::Tag(42, _)));
        assert!(shots(&party).is_empty());
    }
}

#[test]
fn a_wall_keeps_the_puller_walking_until_the_ray_clears() {
    let faces = [
        ([-110., -3., -60.], [90., 0., 60.]),
        ([15., 0., -30.], [16., 25., 30.]),
    ]
    .into_iter()
    .flat_map(|(a, b)| eq_client_movement::fixtures::solid_box(a.into(), b.into()))
    .collect();
    let mut party = Party::setup(Some(&mut zone::cache::tests::meshed_zone(faces)));
    equip(&mut party, vec![item(11, 19, 80)]);
    assert!(matches!(party.tick(0), Phase::WalkOut(_)));
    party.walk_to(1, 10., 22.);
    assert!(matches!(party.tick(1), Phase::Aim(42, _)));
}

#[test]
fn a_new_selection_waits_for_the_session_before_considering() {
    let mut party = Party::setup(Some(&mut camp_floor()));
    equip(&mut party, vec![item(11, 19, 80)]);
    party.event(
        0,
        0,
        WorldEvent::TargetAnswer(Admitted {
            session_id: 7,
            event: TargetAnswer::Changed {
                request_id: 0,
                state: TargetState {
                    revision: 2,
                    spawn_id: None,
                    available: true,
                },
            },
        }),
    );
    let request_id = party.slots[0].host.world.next_target_request();
    assert!(matches!(party.tick(0), Phase::Aim(42, _)));
    assert!(decide(&mut party, 0, 0).is_none());
    assert_eq!(party.slots[0].host.world.target().selected, Some(42));
    assert!(party.slots[0].host.world.target_intent().is_none());
    assert!(shots(&party).is_empty());
    party.event(
        0,
        1,
        WorldEvent::TargetAnswer(Admitted {
            session_id: 7,
            event: TargetAnswer::Sent {
                request_id,
                state: TargetState {
                    revision: 3,
                    spawn_id: Some(42),
                    available: true,
                },
            },
        }),
    );
    consider(&mut party, 7);
    assert!(decide(&mut party, 0, 2).is_none());
    assert_eq!(shots(&party), [RangedKind::Throwing]);
}

#[test]
fn a_friendly_consideration_prevents_the_shot() {
    let mut party = Party::setup(Some(&mut camp_floor()));
    equip(&mut party, vec![item(11, 19, 80)]);
    party.tick(0);
    consider(&mut party, 1);
    assert!(decide(&mut party, 0, 2).is_none());
    assert!(shots(&party).is_empty());
}
