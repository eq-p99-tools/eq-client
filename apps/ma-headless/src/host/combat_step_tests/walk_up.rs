use super::*;

impl Party {
    fn outbound() -> Self {
        let mut party = Self::setup(true);
        assert_eq!(party.pull.stage(), "waiting");
        assert!(matches!(party.tick(0), Phase::WalkOut(_)));
        assert_eq!(party.pull.stage(), "out");
        party
    }

    fn tick(&mut self, second: u64) -> Phase {
        let now = self.start + Duration::from_secs(second);
        let orders = self
            .pull
            .coordinate(&self.plan, &mut self.slots, now, &mut self.output)
            .unwrap();
        for session in &mut self.slots {
            let host = &mut session.host;
            if let Some(phase) = orders.change(host.slot) {
                host.bind(now, &mut self.output, Some(phase));
            }
        }
        self.slots[0].host.camp_member(now).unwrap().phase.unwrap()
    }

    fn walk_to(&mut self, second: u64, x: f32, y: f32) {
        self.event(
            0,
            second,
            motion(MotionAnswer::Sent {
                created: self.start + Duration::from_secs(second),
                position: WorldPosition {
                    x,
                    y,
                    z: 4.,
                    heading: 0.,
                },
                refused: None,
            }),
        );
    }

    fn near_patrol() -> Self {
        let mut party = Self::outbound();
        party.walk_to(2, 27., 55.);
        assert!(matches!(party.tick(2), Phase::Tag(42, _)));
        assert_eq!(party.pull.stage(), "tag");
        assert!(matches!(
            party.slots[0].host.controller.as_ref().unwrap().goal(),
            GoalDirective::EngageTarget { spawn_id: 42, .. }
        ));
        party
    }
}

#[test]
fn one_missed_swing_turns_home_even_with_an_add_and_another_hit_halfway_back() {
    let mut party = Party::near_patrol();
    party.swing(0, 3, 9, 42);
    party.incoming(3, 45);
    assert_eq!(party.tick(3), Phase::Return);
    assert!(matches!(
        party.slots[0].host.controller.as_ref().unwrap().goal(),
        GoalDirective::MoveTo { .. }
    ));
    party.walk_to(5, 16., 32.);
    party.event(
        0,
        5,
        WorldEvent::Position {
            spawn_id: 42,
            position: WorldPosition {
                x: 20.,
                y: 40.,
                z: 4.,
                heading: 0.,
            },
            velocity: [0.; 3],
            forward: 0.,
            turn: 0.,
        },
    );
    for (slot, target_id) in [9, 43, 43].into_iter().enumerate() {
        party.event(
            slot,
            5,
            WorldEvent::Damage(Damage {
                source_id: 42,
                target_id,
                kind: 4,
                spell_id: None,
                outcome: DamageOutcome::Hit(1),
                push: None,
            }),
        );
    }
    assert_eq!(party.tick(5), Phase::Return);
    let now = party.start + Duration::from_secs(5);
    assert!(
        party
            .slots
            .iter()
            .all(|s| !s.host.camp_member(now).unwrap().fighting)
    );
    party.walk_to(7, 1., 2.);
    party.arrive(7, 42);
    assert_eq!(party.tick(7), Phase::Hold);
    assert_eq!(party.pull.stage(), "handover");
    party.arrive(8, 45);
    party.swing(1, 8, 9, 42);
    party.tick(8);
    assert_eq!(party.pull.stage(), "handover");
    party.swing(1, 9, 9, 45);
    party.tick(9);
    assert_eq!(party.pull.stage(), "done");
}

#[test]
fn the_puller_waits_for_the_group_and_a_fresh_sighting() {
    let mut party = Party::setup(true);
    party.event(
        1,
        0,
        WorldEvent::HealthPercent {
            spawn_id: 9,
            percent: 49,
        },
    );
    assert_eq!(party.tick(0), Phase::Hold);
    party.event(
        1,
        1,
        WorldEvent::HealthPercent {
            spawn_id: 9,
            percent: 95,
        },
    );
    assert_eq!(party.tick(1), Phase::Hold);
    assert_eq!(party.pull.stage(), "waiting");
}

#[test]
fn the_first_landed_blow_also_ends_the_tag_without_waiting_for_retaliation() {
    let mut party = Party::near_patrol();
    party.event(
        0,
        3,
        WorldEvent::Damage(Damage {
            source_id: 9,
            target_id: 42,
            kind: 4,
            spell_id: None,
            outcome: DamageOutcome::Hit(1),
            push: None,
        }),
    );
    assert_eq!(party.tick(3), Phase::Return);
    party.event(0, 4, WorldEvent::Despawn(42));
    assert_eq!(party.tick(4), Phase::Return);
    assert_eq!(party.pull.stage(), "done");
}

#[test]
fn an_incoming_miss_keeps_the_tank_home_but_allows_one_tag() {
    let mut party = Party::near_patrol();
    party.incoming(3, 42);
    assert!(matches!(party.tick(3), Phase::Tag(42, _)));
    let now = party.start + Duration::from_secs(3);
    assert!(!party.slots[1].host.camp_member(now).unwrap().fighting);
    party.swing(0, 4, 9, 42);
    assert_eq!(party.tick(4), Phase::Return);
}

#[test]
fn no_response_for_ten_seconds_ends_the_pull_even_if_already_home() {
    let mut party = Party::near_patrol();
    party.swing(0, 3, 9, 42);
    assert_eq!(party.tick(3), Phase::Return);
    party.walk_to(6, 1., 2.);
    assert_eq!(party.tick(6), Phase::Hold);
    party.tick(12);
    assert_eq!(party.pull.stage(), "home");
    party.tick(13);
    assert_eq!(party.pull.stage(), "done");
    party.incoming(14, 42);
    party.tick(14);
    assert!(
        party.slots[1]
            .host
            .camp_member(party.start + Duration::from_secs(14))
            .unwrap()
            .fighting
    );
}

#[test]
fn a_dead_missing_or_replaced_target_cannot_be_tagged() {
    for end in 0..3 {
        let mut party = Party::outbound();
        party.walk_to(1, 22., 42.);
        if end == 0 {
            party.event(
                0,
                1,
                WorldEvent::Death(eq_client_core::Death {
                    spawn_id: 42,
                    killer_id: 45,
                    corpse_id: 42,
                    bind_zone_id: 0,
                    killing_blow: None,
                    corpse_name: None,
                }),
            );
        } else {
            party.event(0, 1, WorldEvent::Despawn(42));
            if end == 2 {
                party.event(0, 1, WorldEvent::Spawns(vec![attacker()]));
            }
        }
        assert_eq!(party.tick(1), Phase::Return);
        assert_eq!(party.pull.stage(), "done");
    }
}

#[test]
fn another_players_first_swing_abandons_the_tag() {
    let mut party = Party::near_patrol();
    let mut stranger = attacker();
    stranger.spawn_id = 46;
    stranger.name = "Stranger".into();
    stranger.kind = SpawnKind::Player;
    party.event(0, 3, WorldEvent::Spawns(vec![stranger]));
    party.swing(0, 3, 46, 42);
    assert_eq!(party.tick(3), Phase::Return);
    assert_eq!(party.pull.stage(), "done");
}

#[test]
fn stalled_walk_unanswered_tag_and_an_early_add_all_turn_back() {
    let mut party = Party::outbound();
    party.walk_to(1, 20., 40.);
    assert!(matches!(party.tick(1), Phase::WalkOut(_)));
    assert_eq!(party.tick(6), Phase::Return);
    let mut party = Party::near_patrol();
    assert_eq!(party.tick(12), Phase::Return);
    let mut party = Party::outbound();
    party.walk_to(1, 20., 40.);
    party.incoming(1, 45);
    assert_eq!(party.tick(1), Phase::Return);
    assert_eq!(party.pull.stage(), "home");
}
