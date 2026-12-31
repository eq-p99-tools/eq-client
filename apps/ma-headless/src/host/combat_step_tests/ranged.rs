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

fn shot_answer(party: &mut Party, second: u64, kind: RangedKind, status: CombatRequestStatus) {
    party.event(
        0,
        second,
        WorldEvent::CombatAnswer(Admitted {
            session_id: 7,
            event: CombatAnswer::Request {
                request: CombatRequest::RangedAttack {
                    target_id: Some(42),
                    kind,
                },
                status,
            },
        }),
    );
}

// Report the heading that the puller asks its body to take.
fn turn(party: &mut Party, second: u64) {
    let now = party.start + Duration::from_secs(second);
    let host = &mut party.slots[0].host;
    let LocomotionIntent::FaceHeading(heading) = *host.controller.as_mut().unwrap().motion(now)
    else {
        panic!("the puller does not turn to its target");
    };
    let mut position = host.world.player().unwrap().position;
    position.heading = heading;
    party.event(
        0,
        second,
        motion(MotionAnswer::Sent {
            created: now,
            position,
            refused: None,
        }),
    );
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
    turn(party, 1);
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
        // The session only confirms sending. Wait for the server's result.
        assert!(matches!(party.tick(2), Phase::Aim(42, _)));
        shot_answer(&mut party, 2, kind, CombatRequestStatus::Sent);
        assert!(matches!(party.tick(2), Phase::Aim(..)));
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
        assert_eq!(party.tick(3), Phase::Return);
        assert_eq!(party.pull.stage(), "home");
        assert_eq!(shots(&party), []);
    }
}

#[test]
fn approach_until_in_range_and_split_only_the_pullers_episode() {
    let mut party = Party::setup(Some(&mut camp_floor()));
    equip(&mut party, vec![item(11, 19, 25)]);
    assert!(matches!(party.tick(0), Phase::WalkOut(_)));
    let before = decide(&mut party, 0, 0).unwrap();
    let tank = decide(&mut party, 1, 0).unwrap();
    assert_eq!(shots(&party), []);
    party.walk_to(1, 15., 28.);
    consider(&mut party, 7);
    let during = decide(&mut party, 1, 1).unwrap();
    assert_eq!(during.episode_id, tank.episode_id);
    assert!(decide(&mut party, 0, 2).is_none());
    assert_eq!(shots(&party), [RangedKind::Throwing]);
    shot_answer(
        &mut party,
        2,
        RangedKind::Throwing,
        CombatRequestStatus::Sent,
    );
    spend(&mut party, RangedKind::Throwing, 2);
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
        assert_eq!(shots(&party), []);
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
    assert_eq!(shots(&party), []);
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
    assert_eq!(shots(&party), []);
}

#[test]
fn a_puller_with_its_back_to_the_creature_turns_before_the_shot() {
    let mut party = Party::setup(Some(&mut camp_floor()));
    equip(&mut party, vec![item(11, 19, 80)]);
    party.tick(0);
    consider(&mut party, 7);
    let mut away = party.slots[0].host.world.player().unwrap().position;
    away.heading = (away.heading + 256.) % 512.;
    party.event(
        0,
        2,
        motion(MotionAnswer::Sent {
            created: party.start + Duration::from_secs(2),
            position: away,
            refused: None,
        }),
    );
    assert!(decide(&mut party, 0, 2).is_none());
    assert_eq!(shots(&party), []);
    turn(&mut party, 2);
    assert!(decide(&mut party, 0, 3).is_none());
    assert_eq!(shots(&party), [RangedKind::Throwing]);
}

#[test]
fn a_shot_the_session_refuses_is_replaced_by_the_walk_up_tag() {
    let mut party = Party::setup(Some(&mut camp_floor()));
    equip(&mut party, vec![item(11, 19, 80)]);
    party.tick(0);
    consider(&mut party, 7);
    assert!(decide(&mut party, 0, 2).is_none());
    assert_eq!(shots(&party), [RangedKind::Throwing]);
    shot_answer(
        &mut party,
        2,
        RangedKind::Throwing,
        CombatRequestStatus::Refused("The ranged skill rank is unavailable".into()),
    );
    // Only a session's refusal rules out another try. Time does not.
    for (second, y) in [(2, 5.), (4, 15.), (7, 25.)] {
        party.walk_to(second, 1., y);
        assert!(matches!(party.tick(second), Phase::WalkOut(_)));
    }
    party.walk_to(8, 27., 55.);
    assert!(matches!(party.tick(8), Phase::Tag(42, _)));
    assert_eq!(shots(&party), []);
}

#[test]
fn a_creature_at_the_edge_of_range_does_not_cut_the_recording_on_every_step() {
    let mut party = Party::setup(Some(&mut camp_floor()));
    // The limit of 64 units lies between the two positions.
    equip(&mut party, vec![item(11, 19, 44)]);
    let mut aims = 0;
    for step in 0..40_u64 {
        let now = party.start + Duration::from_millis(step * 100);
        party.slots[0].host.receive(
            ClientEvent::World(WorldEvent::Position {
                spawn_id: 42,
                position: WorldPosition {
                    x: 30.,
                    y: if step % 2 == 0 { 60. } else { 53. },
                    z: 3.75,
                    heading: 0.,
                },
                velocity: [0.; 3],
                forward: 0.,
                turn: 0.,
            }),
            now,
            &mut party.output,
        );
        let orders = party
            .pull
            .coordinate(&party.plan, &mut party.slots, now)
            .unwrap();
        if let Some(phase) = orders.change(1) {
            party.slots[0]
                .host
                .bind(now, &mut party.output, Some(phase));
            aims += usize::from(matches!(phase, Phase::Aim(..)));
        }
    }
    assert_eq!(aims, 2);
}

#[test]
fn a_queued_shot_counts_even_if_the_creature_leaves_range_before_the_answer() {
    let mut party = Party::setup(Some(&mut camp_floor()));
    equip(&mut party, vec![item(11, 19, 80)]);
    party.tick(0);
    consider(&mut party, 7);
    assert!(decide(&mut party, 0, 2).is_none());
    assert_eq!(shots(&party), [RangedKind::Throwing]);
    party.event(
        0,
        2,
        WorldEvent::Position {
            spawn_id: 42,
            position: WorldPosition {
                x: 30.,
                y: 160.,
                z: 3.75,
                heading: 0.,
            },
            velocity: [0.; 3],
            forward: 0.,
            turn: 0.,
        },
    );
    assert!(matches!(party.tick(2), Phase::Aim(42, _)));
    shot_answer(
        &mut party,
        3,
        RangedKind::Throwing,
        CombatRequestStatus::Sent,
    );
    assert!(matches!(party.tick(3), Phase::Aim(..)));
    spend(&mut party, RangedKind::Throwing, 3);
    assert_eq!(party.tick(3), Phase::Return);
}

fn kit(kind: RangedKind) -> Vec<InventoryItem> {
    match kind {
        RangedKind::Archery => vec![item(11, 5, 70), item(21, 27, 20)],
        RangedKind::Throwing => vec![item(11, 19, 80)],
    }
}

fn spend(party: &mut Party, kind: RangedKind, second: u64) {
    let mut items = kit(kind);
    items.last_mut().unwrap().stack_count = Some(4);
    party.event(
        0,
        second,
        WorldEvent::Inventory(InventoryUpdate::Snapshot(items)),
    );
}

fn queued(kind: RangedKind) -> Party {
    let mut party = Party::setup(Some(&mut camp_floor()));
    equip(&mut party, kit(kind));
    party.tick(0);
    consider(&mut party, 7);
    decide(&mut party, 0, 2);
    assert_eq!(shots(&party), [kind]);
    party
}

#[test]
fn a_silent_throw_or_bow_shot_walks_up_without_calling_incoming() {
    for kind in [RangedKind::Throwing, RangedKind::Archery] {
        for answer in [true, false] {
            let mut party = queued(kind);
            if answer {
                shot_answer(&mut party, 2, kind, CombatRequestStatus::Sent);
            }
            // Neither unchanged ammo nor an unrelated hit is confirmation.
            party.event(
                0,
                2,
                WorldEvent::Inventory(InventoryUpdate::Snapshot(kit(kind))),
            );
            party.event(
                0,
                2,
                WorldEvent::Damage(Damage {
                    source_id: 9,
                    target_id: 45,
                    kind: kind.skill(),
                    spell_id: None,
                    outcome: DamageOutcome::Hit(3),
                    push: None,
                }),
            );
            assert!(matches!(party.tick(3), Phase::Aim(..)));
            assert!(matches!(party.tick(4), Phase::WalkOut(_)));
            assert_eq!(party.pull.stage(), "out");
            assert_eq!(party.pull.skipped_targets(), 0);
            assert!(!party.slots[0].host.signals.has_incoming());
            party.walk_to(5, 27., 55.);
            assert!(matches!(party.tick(5), Phase::Tag(42, _)));
            assert_eq!(shots(&party), []);
        }
    }
}

/// The creature reports itself two units nearer, moving with this input.
fn closer(party: &mut Party, forward: f32) {
    let event = WorldEvent::Position {
        spawn_id: 42,
        position: WorldPosition {
            x: 27.,
            y: 54.,
            z: 3.75,
            heading: 0.,
        },
        velocity: [0.; 3],
        forward,
        turn: 0.,
    };
    party.event(0, 3, event);
}

#[test]
fn a_creature_that_wanders_closer_confirms_no_shot() {
    // An ordinary creature walks at 0.45 and stands at 0.
    for forward in [0., 0.45] {
        let mut party = queued(RangedKind::Throwing);
        shot_answer(
            &mut party,
            2,
            RangedKind::Throwing,
            CombatRequestStatus::Sent,
        );
        closer(&mut party, forward);
        assert!(matches!(party.tick(3), Phase::Aim(..)));
        assert!(matches!(party.tick(4), Phase::WalkOut(_)));
        assert!(!party.slots[0].host.signals.has_incoming());
    }
}

#[test]
fn a_consumed_projectile_or_an_approaching_target_confirms_the_shot() {
    for kind in [RangedKind::Throwing, RangedKind::Archery] {
        for spent in [false, true] {
            let mut party = queued(kind);
            if spent {
                spend(&mut party, kind, 2);
            }
            shot_answer(&mut party, 2, kind, CombatRequestStatus::Sent);
            if !spent {
                closer(&mut party, 1.25);
            }
            assert_eq!(party.tick(3), Phase::Return);
            assert!(party.slots[0].host.signals.has_incoming());
        }
    }
}

#[test]
fn waiting_for_a_long_swing_and_a_silent_shot_does_not_use_the_walk_deadline() {
    let mut party = Party::setup(Some(&mut camp_floor()));
    let mut weapon = item(13, 0, 0);
    weapon.details.stats[0].value = 60;
    equip(&mut party, vec![weapon, item(11, 19, 80)]);
    party.tick(0);
    consider(&mut party, 7);
    party.swing(0, 1, 9, 45);
    for second in 2..=7 {
        assert!(matches!(party.tick(second), Phase::Aim(..)));
        decide(&mut party, 0, second);
    }
    assert_eq!(shots(&party), [RangedKind::Throwing]);
    assert!(matches!(party.tick(9), Phase::WalkOut(_)));
    spend(&mut party, RangedKind::Throwing, 10);
    assert!(matches!(party.tick(10), Phase::WalkOut(_)));
    assert!(!party.slots[0].host.signals.has_incoming());
}

#[test]
fn only_our_own_melee_swing_delays_both_kinds_of_projectile() {
    for kind in [RangedKind::Throwing, RangedKind::Archery] {
        for own in [true, false] {
            let mut party = Party::setup(Some(&mut camp_floor()));
            let mut items = kit(kind);
            let mut weapon = item(13, 0, 0);
            weapon.details.stats[0].value = 40;
            items.push(weapon);
            equip(&mut party, items);
            party.tick(0);
            consider(&mut party, 7);
            party.swing(0, 1, if own { 9 } else { 44 }, 45);
            decide(&mut party, 0, 4);
            if own {
                assert_eq!(shots(&party), []);
                decide(&mut party, 0, 5);
            }
            assert_eq!(shots(&party), [kind]);
        }
    }
}

#[test]
fn losing_the_tank_during_a_shot_waits_for_proof_or_the_original_deadline() {
    interrupted_shot(|party| party.event(0, 3, WorldEvent::Despawn(91)));
}

#[test]
fn a_hold_during_a_shot_waits_for_proof_without_firing_again() {
    interrupted_shot(|party| retreat::line_at(party, 0, "Guest", "hold", 3));
}

fn interrupted_shot(interrupt: impl Fn(&mut Party)) {
    let kind = RangedKind::Throwing;
    for lands in [true, false] {
        let mut party = person::party();
        equip(&mut party, kit(kind));
        party.tick(0);
        consider(&mut party, 7);
        decide(&mut party, 0, 2);
        assert_eq!(shots(&party), [kind]);
        interrupt(&mut party);
        assert!(matches!(party.tick(3), Phase::Aim(42, _)));
        decide(&mut party, 0, 3);
        assert_eq!(shots(&party), []);
        if lands {
            spend(&mut party, kind, 3);
            assert_eq!(party.tick(3), Phase::Return);
        } else {
            assert_eq!(party.tick(4), Phase::Hold);
            assert!(!party.pull.in_flight(1));
        }
        assert_eq!(party.slots[0].host.signals.has_incoming(), lands);
    }
}
