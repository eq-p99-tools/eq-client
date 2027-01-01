use super::*;
use crate::host::Wait;

impl Party {
    // Replay the unchanged view from the anchor at a new decision time.
    pub(super) fn retry(&mut self, second: u64) -> Phase {
        let obs = self.sighting.as_ref().unwrap();
        let keys: Vec<_> = obs.nearby.iter().chain(&obs.target)
            .filter(|a| matches!(&obs.goal, GoalDirective::HoldCamp { filter, .. } if filter.permits_pull(a)))
            .map(|a| (a.spawn_id, a.revision))
            .collect();
        self.slots[0]
            .host
            .sight
            .sample(obs, &keys, self.start + Duration::from_secs(second));
        self.tick(second)
    }

    fn outbound() -> Self {
        let mut party = Self::setup(Some(&mut camp_floor()));
        assert_eq!(party.pull.stage(), "waiting");
        assert!(matches!(party.tick(0), Phase::WalkOut(_)));
        assert_eq!(party.pull.stage(), "out");
        party
    }

    pub(super) fn tick(&mut self, second: u64) -> Phase {
        self.step(second);
        let now = self.start + Duration::from_secs(second);
        self.slots[0].host.camp_member(now).unwrap().phase.unwrap()
    }

    pub(super) fn step(&mut self, second: u64) {
        let now = self.start + Duration::from_secs(second);
        let orders = self
            .pull
            .coordinate(&self.plan, &mut self.slots, now)
            .unwrap();
        for session in &mut self.slots {
            let host = &mut session.host;
            if let Some(phase) = orders.change(host.slot) {
                host.bind(now, &mut self.output, Some(phase));
            }
        }
    }

    pub(super) fn walk_to(&mut self, second: u64, x: f32, y: f32) {
        self.walk_slot_to(0, second, x, y);
    }

    pub(super) fn walk_slot_to(&mut self, slot: usize, second: u64, x: f32, y: f32) {
        self.event(
            slot,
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
fn a_fresh_empty_look_is_distinct_from_a_stale_look() {
    let mut party = Party::setup(Some(&mut camp_floor()));
    let obs = party.sighting.as_mut().unwrap();
    obs.nearby.clear();
    obs.target = None;
    party.slots[0].host.sight.sample(obs, &[], party.start);
    party.start += Duration::from_millis(250);
    assert_eq!(party.tick(0), Phase::Hold);
    assert_eq!(party.pull.wait_reason(), Some(Wait::new("none_seen")));
    party.start += Duration::from_millis(1);
    assert_eq!(party.tick(0), Phase::Hold);
    assert_eq!(party.pull.wait_reason(), Some(Wait::new("looking_stale")));
}

#[test]
fn a_live_goal_reports_the_authorized_spawn_and_a_new_look_clears_it() {
    let mut party = Party::setup(Some(&mut camp_floor()));
    let original = party.sighting.clone();
    let obs = party.sighting.as_mut().unwrap();
    obs.goal_has_live_target = true;
    // The bandit keeps the goal busy while the patrol is selected.
    obs.nearby
        .iter_mut()
        .find(|a| a.spawn_id == 45)
        .unwrap()
        .combat
        .goal_authorized = true;
    assert_eq!(party.retry(1), Phase::Hold);
    assert_eq!(
        party.pull.wait_reason(),
        Some(Wait::actor("live_target", 45))
    );
    party.sighting = original;
    assert!(matches!(party.retry(2), Phase::WalkOut(_)));
    assert_eq!(party.pull.wait_reason(), None);
}

#[test]
fn a_new_goal_replaces_the_previous_look_even_when_it_cannot_pull() {
    let mut party = Party::setup(Some(&mut camp_floor()));
    let obs = party.sighting.as_mut().unwrap();
    let target = obs.target.as_ref().unwrap();
    obs.goal = GoalDirective::EngageTarget {
        spawn_id: target.spawn_id,
        revision: target.revision,
        role: CombatRole::MeleeDps,
    };
    assert_eq!(party.retry(0), Phase::Hold);
    assert_eq!(
        party.pull.wait_reason(),
        Some(Wait::actor("not_holding", 42))
    );
    party.sighting.as_mut().unwrap().goal = GoalDirective::Idle;
    assert_eq!(party.retry(1), Phase::Hold);
    assert_eq!(party.pull.wait_reason(), Some(Wait::new("not_holding")));
    assert_eq!(party.tick(2), Phase::Hold);
    assert_eq!(party.pull.wait_reason(), Some(Wait::new("looking_stale")));
}

#[test]
fn the_nearer_rejection_explains_the_wait_but_never_hides_a_valid_pull() {
    let mut party = Party::setup(Some(&mut camp_floor()));
    let mut stranger = attacker();
    stranger.spawn_id = 46;
    stranger.name = "Stranger".into();
    stranger.kind = SpawnKind::Player;
    party.event(0, 0, WorldEvent::Spawns(vec![stranger]));
    party.swing(0, 0, 46, 42);
    // The claimed patrol is nearer than the bandit outside the plan.
    assert_eq!(party.retry(0), Phase::Hold);
    assert_eq!(
        party.pull.wait_reason(),
        Some(Wait::actor("all_skipped", 42))
    );
    // Bring the bandit closer, still outside the planned area.
    party.event(
        0,
        1,
        WorldEvent::Position {
            spawn_id: 45,
            position: WorldPosition {
                x: 1.,
                y: -40.,
                z: 4.,
                heading: 0.,
            },
            velocity: [0.; 3],
            forward: 0.,
            turn: 0.,
        },
    );
    assert_eq!(party.retry(1), Phase::Hold);
    assert_eq!(
        party.pull.wait_reason(),
        Some(Wait::actor("outside_plan", 45))
    );
    // The nearer bandit is still outside the plan when the claim expires.
    assert!(matches!(party.retry(10), Phase::WalkOut(_)));
    assert_eq!(party.pull.wait_reason(), None);
}

#[test]
fn thirty_closer_guards_do_not_hide_a_planned_goblin_from_the_puller() {
    for invisible in [false, true] {
        let mut args = planned();
        let mut plan: serde_json::Value =
            serde_json::from_str(include_str!("../../../examples/camp.json")).unwrap();
        plan["spawns"][0]["names"] = serde_json::json!(["a_goblin"]);
        args.camp_plan = Some(serde_json::from_value(plan).unwrap());
        let mut crowd: Vec<_> = (100..130)
            .map(|id| {
                let mut guard = attacker();
                guard.spawn_id = id;
                guard.name = format!("a_guard{id}");
                guard.position.y = 40.;
                guard
            })
            .collect();
        let mut goblin = attacker();
        goblin.spawn_id = 130;
        goblin.name = "a_goblin001".into();
        goblin.position.x = 30.;
        goblin.position.y = 60.;
        goblin.invisible = invisible;
        crowd.push(goblin);
        let mut party = Party::with_scene(Some(&mut camp_floor()), args, &[2], 1, crowd);
        let obs = party.sighting.as_ref().unwrap();
        assert_eq!(obs.nearby.len(), eq_client_agent::MAX_NEARBY_ACTORS);
        assert!(obs.nearby.iter().all(|a| a.spawn_id != 130));
        assert_eq!(obs.target.as_ref().unwrap().spawn_id, 42);
        if invisible {
            assert_eq!(party.tick(0), Phase::Hold);
        } else {
            assert_eq!(party.tick(0), Phase::WalkOut([30., 60., 0.]));
            party.walk_to(1, 27., 55.);
            assert!(matches!(party.tick(1), Phase::Tag(130, _)));
        }
    }
}

#[test]
fn a_hanging_patrol_gets_a_walkable_destination_without_changing_the_spawn() {
    for height in [6.75, 10.125] {
        let mut party = Party::setup(Some(&mut camp_floor()));
        party.event(
            0,
            0,
            WorldEvent::Position {
                spawn_id: 42,
                position: WorldPosition {
                    x: 30.,
                    y: 60.,
                    z: height,
                    heading: 0.,
                },
                velocity: [0.; 3],
                forward: 0.,
                turn: 0.,
            },
        );
        assert!(matches!(party.tick(0), Phase::WalkOut([30., 60., z]) if z.abs() < 0.001));
        assert_eq!(
            party.slots[0]
                .host
                .world
                .spawn(42)
                .unwrap()
                .state
                .position
                .z,
            height
        );
    }
}

fn plan_with_a_second_patrol() -> crate::run::camp::Plan {
    let mut plan: serde_json::Value =
        serde_json::from_str(include_str!("../../../examples/camp.json")).unwrap();
    plan["spawns"]
        .as_array_mut()
        .unwrap()
        .push(serde_json::json!({
            "position":[0,-80,4],"radius":5,"names":["a_bandit"]
        }));
    serde_json::from_value(plan).unwrap()
}

#[test]
fn a_wall_skips_only_the_nearer_patrol_for_one_minute() {
    // The wall spans the floor between camp and the patrol at y=60.
    // The second planned NPC is on the camp side at y=-80.
    let faces = [
        ([-110., -3., -60.], [90., 0., 60.]),
        ([40., 0., -65.], [43., 25., 65.]),
    ]
    .into_iter()
    .flat_map(|(a, b)| eq_client_movement::fixtures::solid_box(a.into(), b.into()))
    .collect();
    let mut cache = zone::cache::tests::meshed_zone(faces);
    let mut party = Party::setup(Some(&mut cache));
    party.plan = plan_with_a_second_patrol();
    let near = Phase::WalkOut([30., 60., 0.]);
    assert_eq!(party.tick(0), near);
    let jobs = std::sync::Arc::new(eq_client_movement::fixtures::HeldRoutes::default());
    *party.slots[0].host.motion.test_driver() =
        eq_client_agent::AgentMovement::with_background(jobs.clone());
    let mut arrived = false;
    for frame in 1..=40 {
        let now = party.start + Duration::from_millis(frame * 50);
        // The planner leads as near as it can. Stand at the end of that way.
        if !arrived && party.slots[0].host.route_left([30., 60., 0.]).is_some() {
            arrived = true;
            party.walk_to(0, 30., 38.);
        }
        let host = &mut party.slots[0].host;
        host.motion.test_clock(now);
        host.prepare_ordered(
            Some(&mut cache),
            now,
            &mut party.output,
            false,
            Some(&crate::run::camp::Orders::default()),
        );
        if let Some(step) = host.decide(now, None, &mut party.output) {
            let GoalDirective::MoveTo {
                x,
                y,
                z,
                stop_radius,
            } = step.obs.goal
            else {
                panic!("expected walk out")
            };
            let reply = AgentActionReply {
                agent_id: step.agent_id,
                session_id: step.session_id,
                control_epoch: step.control_epoch,
                tick_id: step.tick_id,
                policy_version: 1,
                intent: AgentIntent {
                    locomotion: LocomotionIntent::NavigateTo {
                        x,
                        y,
                        z,
                        stop_radius,
                    },
                    ..AgentIntent::default()
                },
            };
            assert!(host.apply_reply(now, reply, &mut party.output));
        }
        host.advance(now);
        jobs.run();
        if host.walk_failure().is_some() {
            break;
        }
    }
    assert!(arrived && party.slots[0].host.motion.test_driver().blocked());
    assert_eq!(party.tick(1), Phase::Return);
    party.walk_to(2, 1., 2.);
    assert_eq!(party.tick(2), Phase::Hold);
    let lines = &party.pull.tracks[0].withdrawals;
    assert_eq!(lines.len(), 1);
    assert!(lines[0].starts_with("slot 1 withdrew pull target=42 stage=out reason="));
    assert!(!lines[0].ends_with("no progress"));
    assert_eq!(party.retry(10), Phase::Hold);
    assert_eq!(party.retry(11), Phase::WalkOut([0., -80., 0.]));
    // End the second walk without moving the clock for the first one.
    party.event(
        0,
        12,
        WorldEvent::HealthPercent {
            spawn_id: 9,
            percent: 29,
        },
    );
    assert_eq!(party.tick(12), Phase::Hold);
    party.event(
        0,
        13,
        WorldEvent::HealthPercent {
            spawn_id: 9,
            percent: 95,
        },
    );
    assert_eq!(party.retry(61), near);
}

#[test]
fn a_successful_handover_does_not_defer_the_patrol() {
    let mut party = Party::near_patrol();
    party.swing(0, 3, 9, 42);
    assert_eq!(party.tick(3), Phase::Return);
    party.walk_to(6, 1., 2.);
    party.arrive(6, 42);
    party.tick(6);
    party.swing(1, 7, 9, 42);
    party.tick(7);
    assert_eq!(party.pull.stage(), "done");
    assert_eq!(party.pull.tracks[0].withdrawals, [""; 0]);
    for slot in 0..3 {
        party.event(
            slot,
            16,
            WorldEvent::Position {
                spawn_id: 42,
                position: WorldPosition {
                    x: 30.,
                    y: 60.,
                    z: 3.75,
                    heading: 0.,
                },
                velocity: [0.; 3],
                forward: 0.,
                turn: 0.,
            },
        );
    }
    // The others stop assisting first.
    party.tick(16);
    assert!(matches!(party.retry(17), Phase::WalkOut(_)));
}

#[test]
fn failed_tags_and_silent_pulls_skip_the_spawn_but_low_health_does_not() {
    let mut party = Party::near_patrol();
    assert_eq!(party.tick(12), Phase::Return);
    party.walk_to(13, 1., 2.);
    assert_eq!(party.tick(13), Phase::Hold);
    assert_eq!(party.retry(71), Phase::Hold);
    assert_eq!(
        party.pull.wait_reason(),
        Some(Wait::actor("all_skipped", 42))
    );
    assert!(matches!(party.retry(72), Phase::WalkOut(_)));

    for low in [false, true] {
        let mut party = Party::near_patrol();
        party.swing(0, 3, 9, 42);
        assert_eq!(party.tick(3), Phase::Return);
        party.walk_to(6, 1., 2.);
        assert_eq!(party.tick(6), Phase::Hold);
        if low {
            party.event(
                0,
                13,
                WorldEvent::HealthPercent {
                    spawn_id: 9,
                    percent: 29,
                },
            );
        }
        party.tick(13);
        party.event(
            0,
            14,
            WorldEvent::HealthPercent {
                spawn_id: 9,
                percent: 95,
            },
        );
        assert_eq!(matches!(party.retry(23), Phase::WalkOut(_)), low);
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
    let mut party = Party::setup(Some(&mut camp_floor()));
    party.event(
        0,
        0,
        WorldEvent::HealthPercent {
            spawn_id: 44,
            percent: 49,
        },
    );
    assert_eq!(party.tick(0), Phase::Hold);
    party.event(
        0,
        1,
        WorldEvent::HealthPercent {
            spawn_id: 44,
            percent: 95,
        },
    );
    assert_eq!(party.tick(1), Phase::Hold);
    assert_eq!(party.pull.stage(), "waiting");
    assert_eq!(party.pull.wait_reason(), Some(Wait::new("looking_stale")));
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
fn losing_the_announced_target_calls_it_off_even_during_chat_spacing() {
    let mut party = Party::near_patrol();
    party.swing(0, 3, 9, 42);
    assert_eq!(party.tick(3), Phase::Return);
    let now = party.start + Duration::from_secs(3);
    assert!(party.slots[0].host.group_line(now, true));
    party.event(0, 4, WorldEvent::Despawn(42));
    party.tick(4);
    assert!(
        party.slots[0]
            .host
            .group_line(now + Duration::from_secs(1), false)
    );
    assert_eq!(roles::lines(&party, 0), ["inc a patrol", "pull cancelled"]);
}

#[test]
fn a_hurt_puller_never_calls_off_a_creature_that_still_follows() {
    let mut party = Party::near_patrol();
    party.swing(0, 3, 9, 42);
    assert_eq!(party.tick(3), Phase::Return);
    let at = |second| party.start + Duration::from_secs(second);
    let (called, later) = (at(3), at(5));
    assert!(party.slots[0].host.group_line(called, true));
    party.incoming(4, 42);
    party.tick(4);
    party.event(
        0,
        5,
        WorldEvent::HealthPercent {
            spawn_id: 9,
            percent: 20,
        },
    );
    party.tick(5);
    assert_eq!(
        party.pull.tracks[0].withdrawals,
        ["slot 1 withdrew pull target=42 stage=home reason=low health"]
    );
    party.slots[0].host.group_line(later, false);
    assert!(!roles::lines(&party, 0).contains(&"pull cancelled".into()));
}

#[test]
fn the_puller_calls_off_only_an_announced_pull() {
    for announced in [false, true] {
        let mut party = Party::near_patrol();
        party.swing(0, 3, 9, 42);
        assert_eq!(party.tick(3), Phase::Return);
        if announced {
            assert!(
                party.slots[0]
                    .host
                    .group_line(party.start + Duration::from_secs(3), true)
            );
            assert_eq!(roles::lines(&party, 0), ["inc a patrol"]);
        }
        party.walk_to(6, 1., 2.);
        party.tick(6);
        party.tick(13);
        let host = &mut party.slots[0].host;
        let now = party.start + Duration::from_secs(13);
        assert_eq!(host.group_line(now, false), announced);
        assert!(!host.group_line(now + Duration::from_secs(1), false));
        let lines = roles::lines(&party, 0);
        if announced {
            assert_eq!(lines, ["pull cancelled"]);
        } else {
            assert_eq!(lines, [""; 0]);
        }
    }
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
    assert_eq!(
        party.pull.tracks[0].withdrawals,
        ["slot 1 withdrew pull target=42 stage=home reason=no response"]
    );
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
    assert_eq!(
        party.pull.tracks[0].withdrawals,
        ["slot 1 withdrew pull target=42 stage=tag reason=claimed"]
    );
}

#[test]
fn a_creature_in_another_fight_or_dead_leaves_the_puller_waiting_at_camp() {
    let mut party = Party::setup(Some(&mut camp_floor()));
    let mut stranger = attacker();
    stranger.spawn_id = 46;
    stranger.name = "Stranger".into();
    stranger.kind = SpawnKind::Player;
    party.event(0, 0, WorldEvent::Spawns(vec![stranger]));
    for second in (0..=30).step_by(5) {
        party.swing(0, second, 46, 42);
        assert_eq!(party.retry(second), Phase::Hold, "{second}");
    }
    assert_eq!(party.retry(39), Phase::Hold);
    party.event(
        0,
        39,
        WorldEvent::Death(eq_client_core::Death {
            spawn_id: 42,
            killer_id: 46,
            corpse_id: 42,
            bind_zone_id: 0,
            killing_blow: None,
            corpse_name: None,
        }),
    );
    // Nothing else stands in the planned area.
    for second in 40..60 {
        assert_eq!(party.retry(second), Phase::Hold, "{second}");
        assert_eq!(party.pull.stage(), "waiting");
    }
}

#[test]
fn stalled_walk_unanswered_tag_and_an_early_add_all_turn_back() {
    let mut party = Party::outbound();
    party.walk_to(1, 20., 40.);
    assert!(matches!(party.tick(1), Phase::WalkOut(_)));
    assert_eq!(party.tick(6), Phase::Return);
    party.tick(7);
    assert_eq!(
        party.pull.tracks[0].withdrawals,
        ["slot 1 withdrew pull target=42 stage=out reason=no progress"]
    );
    let mut party = Party::near_patrol();
    assert_eq!(party.tick(12), Phase::Return);
    assert_eq!(
        party.pull.tracks[0].withdrawals,
        ["slot 1 withdrew pull target=42 stage=tag reason=tag timeout"]
    );
    let mut party = Party::outbound();
    party.walk_to(1, 20., 40.);
    party.incoming(1, 45);
    assert_eq!(party.tick(1), Phase::Return);
    assert_eq!(party.pull.stage(), "home");
    assert_eq!(party.pull.tracks[0].withdrawals, [""; 0]);
}

#[test]
fn stun_time_does_not_spend_the_walk_home_allowance() {
    let mut party = Party::outbound();
    party.walk_to(1, 20., 40.);
    party.incoming(1, 45);
    assert_eq!(party.tick(1), Phase::Return);
    let stun = |revision, state| {
        WorldEvent::ControlAnswer(Admitted {
            session_id: 7,
            event: ControlAnswer::Stun { revision, state },
        })
    };
    party.event(0, 3, stun(1, StunState::Stunned));
    assert_eq!(party.tick(3), Phase::Return);
    party.incoming(7, 45);
    assert_eq!(party.tick(7), Phase::Return);
    party.event(0, 9, stun(2, StunState::Clear));
    assert_eq!(party.tick(9), Phase::Return);
    // Two mobile seconds before the stun, three after it.
    party.incoming(11, 45);
    assert_eq!(party.tick(11), Phase::Return);
    assert_eq!(party.tick(12), Phase::Hold);
    assert_eq!(
        party.pull.tracks[0].withdrawals,
        ["slot 1 withdrew pull target=42 stage=home reason=no progress"]
    );
}

#[test]
fn the_first_tag_announces_the_display_name_once_in_group() {
    use eq_network_game::chat::{ChatCommand, OutboundChat};
    let mut party = Party::near_patrol();
    party.swing(0, 3, 9, 42);
    assert_eq!(party.tick(3), Phase::Return);
    let now = party.start + Duration::from_secs(3);
    let host = &mut party.slots[0].host;
    assert!(host.group_line(now, true));
    assert!(!host.group_line(now + Duration::from_secs(11), true));
    assert!(party.sent[0].try_iter().any(|command| matches!(command,
        ClientCommand::Chat(stamped) if matches!(&stamped.command,
            ChatCommand::InAdmission {message:OutboundChat::Group(line),..} if line=="inc a patrol"))));
}
