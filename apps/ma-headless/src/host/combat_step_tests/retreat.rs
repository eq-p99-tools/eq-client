use super::*;
use handover::{decision, put};

#[path = "bind.rs"]
mod bind;

const ESCAPE: Phase = Phase::Escape([8., -25., 4.]);

fn losing_fight(party: &mut Party, slot: usize) {
    for id in [9, 43, 44, 90] {
        if id != [43, 44, 90][slot] {
            party.event(
                slot,
                1,
                WorldEvent::HealthPercent {
                    spawn_id: id,
                    percent: 25,
                },
            );
        }
    }
    for id in 50..56 {
        let mut npc = attacker();
        npc.spawn_id = id;
        party.event(slot, 1, WorldEvent::Spawns(vec![npc]));
        party.swing(slot, 1, id, 9);
    }
}

fn enemy(party: &mut Party, id: u16, level: u8) {
    let mut npc = attacker();
    npc.spawn_id = id;
    npc.level = level;
    party.event(0, 1, WorldEvent::Spawns(vec![npc]));
    party.swing(0, 1, id, 9);
}

#[test]
fn two_deaths_send_the_survivor_to_safety() {
    let mut party = Party::setup(Some(&mut camp_floor()));
    for slot in [1, 2] {
        die(&mut party, slot, 1);
        assert_eq!(party.tick(1) == ESCAPE, slot == 2);
    }
}

#[test]
fn nobody_runs_once_the_last_attacker_is_gone() {
    let mut party = Party::setup(Some(&mut camp_floor()));
    die(&mut party, 1, 1);
    die(&mut party, 2, 1);
    party.event(0, 1, WorldEvent::Despawn(42));
    assert_ne!(party.tick(1), ESCAPE);
    assert!(!party.slots[0].host.retreat.called());
}

#[test]
fn six_distinct_attackers_need_low_group_health_too() {
    let mut party = Party::setup(Some(&mut camp_floor()));
    party.incoming(1, 42);
    party.incoming(1, 45);
    for id in 46..50 {
        enemy(&mut party, id, 36);
    }
    assert_ne!(party.tick(1), ESCAPE);
    health(&mut party, 0, 29);
    for id in [44, 90] {
        party.event(
            0,
            1,
            WorldEvent::HealthPercent {
                spawn_id: id,
                percent: 29,
            },
        );
    }
    assert_eq!(party.tick(1), ESCAPE);
}

#[test]
fn a_strong_opponent_by_itself_does_not_trigger_escape() {
    let mut party = Party::setup(Some(&mut camp_floor()));
    enemy(&mut party, 46, 36);
    assert_ne!(party.tick(1), ESCAPE);
}

fn hit(party: &mut Party, slot: usize, now: Instant) {
    party.slots[slot].host.receive(
        ClientEvent::World(WorldEvent::Damage(Damage {
            source_id: 42,
            target_id: 9,
            kind: 4,
            spell_id: None,
            outcome: DamageOutcome::Hit(1),
            push: None,
        })),
        now,
        &mut party.output,
    );
}

#[test]
fn only_the_stalled_member_can_fight_and_a_push_does_not_restore_the_veto() {
    let mut party = Party::setup(Some(&mut camp_floor()));
    line(&mut party, 0, "Tarin", "run");
    for slot in [1, 2] {
        line(&mut party, slot, "Rin", "run");
    }
    put(&mut party, 1, 42, 5., 0.);
    assert_eq!(party.tick(1), ESCAPE);
    for second in [5, 6, 7] {
        let now = party.start + Duration::from_secs(second);
        party.walk_to(second, 1., if second == 5 { -2. } else { -6. });
        if second == 7 {
            party.event(
                1,
                second,
                motion(MotionAnswer::Sent {
                    created: now,
                    position: WorldPosition {
                        x: 1.,
                        y: 0.,
                        z: 4.,
                        heading: 0.,
                    },
                    refused: None,
                }),
            );
        }
        hit(&mut party, 0, now);
        hit(&mut party, 1, now);
        assert_eq!(party.tick(second), ESCAPE);
        for slot in [0, 1] {
            let step = decision(&mut party, slot, second);
            let combat = &step.obs.target.as_ref().unwrap().combat;
            let defend = slot == 1 && second >= 6;
            assert!(combat.is_hitting_me);
            assert_eq!(combat.goal_authorized, defend);
            let intent = HeuristicMeleePolicy::default().decide(&step);
            assert_eq!(
                matches!(
                    intent.locomotion,
                    LocomotionIntent::StickTarget { spawn_id: 42, .. }
                ),
                defend
            );
        }
    }
}

#[test]
fn all_three_reach_the_escape_point_while_being_hit() {
    let mut cache = camp_floor();
    let mut party = Party::setup(Some(&mut cache));
    line(&mut party, 0, "Tarin", "run");
    for slot in [1, 2] {
        line(&mut party, slot, "Rin", "run");
    }
    put(&mut party, 1, 42, 5., 0.);
    let mut policies: [HeuristicMeleePolicy; 3] = Default::default();
    let mut escaped = [false; 3];
    for frame in 20..220 {
        let now = party.start + Duration::from_millis(frame * 50);
        if frame % 10 == 0 {
            for slot in 0..3 {
                hit(&mut party, slot, now);
            }
        }
        let orders = party
            .pull
            .coordinate(&party.plan, &mut party.slots, now)
            .unwrap();
        for (index, session) in party.slots.iter_mut().enumerate() {
            if escaped[index] {
                continue;
            }
            let host = &mut session.host;
            host.motion.test_clock(now);
            host.prepare_ordered(
                Some(&mut cache),
                now,
                &mut party.output,
                false,
                Some(&orders),
            );
            if frame % 2 == 1 {
                let step = host.decide(now, None, &mut party.output).unwrap();
                let [x, y, _] = step.obs.self_state.pos;
                if (x - 8.).hypot(y + 25.) <= 3. {
                    escaped[index] = true;
                    continue;
                }
                let target = &step.obs.target.as_ref().unwrap().combat;
                assert!(target.is_hitting_me && !target.goal_authorized);
                let intent = policies[index].decide(&step);
                assert!(matches!(
                    intent.locomotion,
                    LocomotionIntent::NavigateTo { .. }
                ));
                let reply = AgentActionReply {
                    agent_id: step.agent_id,
                    session_id: step.session_id,
                    control_epoch: step.control_epoch,
                    tick_id: step.tick_id,
                    policy_version: 1,
                    intent,
                };
                assert!(host.apply_reply(now, reply, &mut party.output));
            }
            host.advance(now);
            while let Ok(command) = party.sent[index].try_recv() {
                if let ClientCommand::Step(step) = command
                    && let StepCommand::Ground { request, .. } | StepCommand::Move(request) =
                        step.command
                {
                    host.receive(
                        ClientEvent::World(motion(MotionAnswer::Sent {
                            created: step.stamp.created,
                            position: request.position,
                            refused: None,
                        })),
                        now,
                        &mut party.output,
                    );
                }
            }
        }
        if escaped.iter().all(|&arrived| arrived) {
            return;
        }
    }
    panic!("members at escape point: {escaped:?}");
}

fn die(party: &mut Party, slot: usize, second: u64) {
    // The killer goes for the survivor next.
    party.swing(0, second, 42, 9);
    // Party::event already relays the tank's death. The survivor needs
    // its own packet for the helper too.
    if slot == 2 {
        party.event(
            0,
            second,
            WorldEvent::Death(eq_client_core::Death {
                spawn_id: 90,
                killer_id: 42,
                corpse_id: 90,
                bind_zone_id: 0,
                killing_blow: None,
                corpse_name: None,
            }),
        );
    }
    party.event(
        slot,
        second,
        WorldEvent::Death(eq_client_core::Death {
            spawn_id: 9,
            killer_id: 42,
            corpse_id: 9,
            bind_zone_id: 0,
            killing_blow: None,
            corpse_name: None,
        }),
    );
}

// Back in the camp's zone, alive, at the bind point.
fn respawn(party: &mut Party, slot: usize, second: u64, y: f32) {
    let now = party.start + Duration::from_secs(second);
    // The survivor sees the new spawn, not the other client's bind.
    let name = ["Rin", "Tarin", "Tavi"][slot];
    let mut member = attacker();
    member.spawn_id = 91;
    member.kind = SpawnKind::Player;
    member.name = name.into();
    member.position.y = y;
    party.event(0, second, WorldEvent::Spawns(vec![member]));
    let earlier = party.slots[slot].host.world.session_id().unwrap();
    let mut event = entered(earlier + 1);
    if let ClientEvent::World(WorldEvent::Entered {
        player,
        capabilities,
        ..
    }) = &mut event
    {
        capabilities.push(Capability::Talking);
        player.name = name.into();
        player.position = WorldPosition {
            x: 1.,
            y,
            z: 4.,
            heading: 0.,
        };
    }
    for event in [
        ClientEvent::Progress(ConnectionStage::ConnectingZone),
        event,
        ClientEvent::Progress(ConnectionStage::Ready),
    ] {
        party.slots[slot]
            .host
            .receive(event, now, &mut party.output);
    }
    assert!(party.slots[slot].host.pull_world(now).is_some());
}

#[test]
fn two_deaths_some_time_apart_count_until_the_group_is_whole_and_quiet_at_camp() {
    for (y, regrouped) in [(-300., false), (2., true)] {
        let mut party = Party::setup(Some(&mut camp_floor()));
        die(&mut party, 1, 1);
        assert_ne!(party.tick(1), ESCAPE);
        respawn(&mut party, 1, 20, y);
        for second in 20..23 {
            assert_ne!(party.tick(second), ESCAPE);
        }
        die(&mut party, 2, 60);
        assert_eq!(party.tick(60) == ESCAPE, !regrouped);
    }
}

#[test]
fn a_member_who_respawned_far_away_does_not_count_as_healthy() {
    let mut party = Party::setup(Some(&mut camp_floor()));
    die(&mut party, 1, 1);
    party.tick(1);
    respawn(&mut party, 1, 2, -300.);
    party.incoming(2, 42);
    party.incoming(2, 45);
    party.event(
        0,
        2,
        WorldEvent::HealthPercent {
            spawn_id: 9,
            percent: 20,
        },
    );
    party.event(
        0,
        2,
        WorldEvent::HealthPercent {
            spawn_id: 90,
            percent: 20,
        },
    );
    enemy(&mut party, 46, 1);
    assert_ne!(party.tick(2), ESCAPE);
    enemy(&mut party, 47, 1);
    assert_eq!(party.tick(2), ESCAPE);
}

fn health(party: &mut Party, slot: usize, percent: u8) {
    party.event(
        slot,
        1,
        WorldEvent::HealthPercent {
            spawn_id: 9,
            percent,
        },
    );
}

#[test]
fn no_escape_keeps_the_tank_at_camp_with_taunt() {
    let mut party = Party::setup(Some(&mut camp_floor()));
    let mut plan: serde_json::Value =
        serde_json::from_str(include_str!("../../../examples/camp.json")).unwrap();
    plan.as_object_mut().unwrap().remove("escape");
    party.plan = serde_json::from_value(plan).unwrap();
    put(&mut party, 1, 42, 5., 0.);
    party.incoming(1, 42);
    line(&mut party, 1, "Rin", "RUN!");
    party.tick(1);
    let tank = decision(&mut party, 1, 1);
    assert!(matches!(tank.obs.goal, GoalDirective::HoldCamp { .. }));
    assert_eq!(
        HeuristicMeleePolicy::default().decide(&tank).combat.ability,
        Some(eq_client_agent::Ability::Taunt)
    );
}

pub(super) fn line(party: &mut Party, slot: usize, from: &str, text: &str) {
    line_at(party, slot, from, text, 1);
}

pub(super) fn line_at(party: &mut Party, slot: usize, from: &str, text: &str, second: u64) {
    use eq_client_core::chat::{ChannelName, ChatLine, Message, Source};
    let update = WorldUpdate::Chat(ChatLine {
        channel: ChannelName::Group,
        sender: Some(from.into()),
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
    party.slots[slot]
        .host
        .apply(&update, now, &mut party.output);
}

#[test]
fn only_the_witness_runs_until_the_group_hears_the_call() {
    use eq_network_game::chat::{ChatCommand, OutboundChat};
    let mut party = Party::setup(Some(&mut camp_floor()));
    losing_fight(&mut party, 0);
    assert_eq!(party.tick(1), ESCAPE);
    let now = party.start + Duration::from_secs(1);
    assert!(party.slots[0].host.group_line(now, false));
    let call = party.sent[0]
        .try_iter()
        .find_map(|command| {
            if let ClientCommand::Chat(stamped) = command
                && let ChatCommand::InAdmission {
                    message: OutboundChat::Group(text),
                    ..
                } = &stamped.command
            {
                return Some(text.clone());
            }
            None
        })
        .unwrap();
    assert_eq!(call, "run");
    for slot in [1, 2] {
        assert_ne!(party.slots[slot].host.camp_phase, Some(ESCAPE));
        line(&mut party, slot, "Rin", &call);
    }
    party.tick(2);
    for session in &mut party.slots {
        assert_eq!(session.host.camp_phase, Some(ESCAPE));
        assert!(
            !session
                .host
                .group_line(now + Duration::from_secs(11), false)
        );
    }
}

#[test]
fn a_lost_call_leaves_each_member_to_act_on_its_own_evidence() {
    let mut party = Party::setup(Some(&mut camp_floor()));
    losing_fight(&mut party, 0);
    assert_eq!(party.tick(1), ESCAPE);
    for slot in [1, 2] {
        assert_ne!(party.slots[slot].host.camp_phase, Some(ESCAPE));
        losing_fight(&mut party, slot);
        party.tick(2);
        assert_eq!(party.slots[slot].host.camp_phase, Some(ESCAPE));
    }
}

#[test]
fn run_requires_a_whole_line_from_a_member_and_interrupts_a_pull() {
    let mut party = Party::setup(Some(&mut camp_floor()));
    assert!(matches!(party.tick(0), Phase::WalkOut(_)));
    line(&mut party, 0, "Stranger", "run");
    line(&mut party, 0, "Tavi", "run to camp");
    assert_ne!(party.tick(1), ESCAPE);
    line(&mut party, 0, "Tavi", "RUN!");
    assert_eq!(party.tick(1), ESCAPE);
    assert!(matches!(party.retry(15), Phase::Defend(_)));
}

#[test]
fn a_distant_post_is_out_of_reach_even_after_two_deaths() {
    let mut party = Party::setup(Some(&mut camp_floor()));
    let mut plan: serde_json::Value =
        serde_json::from_str(include_str!("../../../examples/camp.json")).unwrap();
    plan["escape"]["point"] = serde_json::json!([0, 400, 4]);
    party.plan = serde_json::from_value(plan).unwrap();
    die(&mut party, 1, 1);
    die(&mut party, 2, 1);
    assert!(!matches!(party.tick(1), Phase::Escape(_)));
}

#[test]
fn a_run_call_can_follow_an_incoming_call_immediately() {
    let mut party = Party::setup(Some(&mut camp_floor()));
    let now = party.start;
    let host = &mut party.slots[0].host;
    host.announce_pull(42, now);
    assert!(host.group_line(now, true));
    losing_fight(&mut party, 0);
    assert_eq!(party.tick(1), ESCAPE);
    let host = &mut party.slots[0].host;
    assert!(host.group_line(now + Duration::from_secs(1), false));
    host.announce_run(now + Duration::from_secs(9));
    assert!(!host.group_line(now + Duration::from_secs(9), false));
    assert!(host.group_line(now + Duration::from_secs(11), false));
    assert!(!host.group_line(now + Duration::from_secs(20), false));
}

#[test]
fn a_call_before_the_speakers_death_still_takes_effect() {
    let mut party = Party::setup(Some(&mut camp_floor()));
    line(&mut party, 0, "Tarin", "run");
    die(&mut party, 1, 1);
    assert_eq!(party.tick(1), ESCAPE);
}

#[test]
fn a_far_puller_counts_and_a_member_in_another_zone_does_not() {
    let mut party = Party::setup(Some(&mut camp_floor()));
    // The tank's own client. The puller is 300 units from camp.
    party.relay(1, || WorldEvent::Position {
        spawn_id: 43,
        position: WorldPosition {
            x: 1.,
            y: -300.,
            z: 4.,
            heading: 0.,
        },
        velocity: [0.; 3],
        forward: 0.,
        turn: 0.,
    });
    health(&mut party, 1, 25);
    party.event(
        1,
        1,
        WorldEvent::HealthPercent {
            spawn_id: 90,
            percent: 25,
        },
    );
    for id in [46, 47, 48, 49] {
        let mut npc = attacker();
        npc.spawn_id = id;
        party.event(1, 1, WorldEvent::Spawns(vec![npc]));
        party.swing(1, 1, id, 9);
    }
    party.tick(1);
    assert_ne!(party.slots[1].host.camp_phase, Some(ESCAPE));
    party.event(1, 2, WorldEvent::Despawn(43));
    party.tick(2);
    assert_eq!(party.slots[1].host.camp_phase, Some(ESCAPE));
}

#[test]
fn a_death_is_forgotten_even_if_someone_else_is_in_another_zone() {
    for (away, runs) in [(90, false), (91, true)] {
        let mut party = Party::setup(Some(&mut camp_floor()));
        die(&mut party, 1, 1);
        party.tick(1);
        respawn(&mut party, 1, 20, 2.);
        party.event(0, 20, WorldEvent::Despawn(away));
        party.tick(20);
        // The puller's own death would be the second one.
        party.event(
            0,
            60,
            WorldEvent::Spawns(vec![{
                let mut helper = attacker();
                helper.spawn_id = 90;
                helper.kind = SpawnKind::Player;
                helper.name = "Tavi".into();
                helper
            }]),
        );
        die(&mut party, 2, 60);
        assert_eq!(party.tick(60) == ESCAPE, runs, "{away}");
    }
}

#[test]
fn at_the_post_the_tank_taunts_and_the_fight_has_a_local_center() {
    let mut party = Party::setup(Some(&mut camp_floor()));
    line(&mut party, 1, "Rin", "Run!");
    party.tick(1);
    let now = party.start + Duration::from_secs(2);
    party.event(
        1,
        2,
        motion(MotionAnswer::Sent {
            created: now,
            position: WorldPosition {
                x: 8.,
                y: -25.,
                z: 4.,
                heading: 0.,
            },
            refused: None,
        }),
    );
    party.event(
        1,
        2,
        WorldEvent::Position {
            spawn_id: 42,
            position: WorldPosition {
                x: 8.,
                y: -22.,
                z: 3.75,
                heading: 0.,
            },
            velocity: [0.; 3],
            forward: 0.,
            turn: 0.,
        },
    );
    party.swing(1, 2, 42, 43);
    party.tick(2);
    let tank = decision(&mut party, 1, 2);
    assert!(
        matches!(tank.obs.goal, GoalDirective::HoldCamp { x, y, .. } if (x - 8.).abs() < 0.1 && (y + 25.).abs() < 0.1)
    );
    assert_eq!(
        HeuristicMeleePolicy::default().decide(&tank).combat.ability,
        Some(eq_client_agent::Ability::Taunt)
    );
}

#[test]
fn a_quiet_group_rests_then_returns_and_can_pull_again() {
    let mut party = Party::setup(Some(&mut camp_floor()));
    // A small camp makes the post lie outside its return boundary.
    let mut file: serde_json::Value =
        serde_json::from_str(include_str!("../../../examples/camp.json")).unwrap();
    file["radius"] = 10.into();
    party.plan = serde_json::from_value(file).unwrap();
    line(&mut party, 0, "Tarin", "run");
    assert_eq!(party.tick(1), ESCAPE);
    party.walk_to(2, 8., -25.);
    // The helper is a managed agent. Its visible rest still delays the return.
    let seen = |party: &mut Party, second, percent, posture| {
        for event in [
            WorldEvent::HealthPercent {
                spawn_id: 90,
                percent,
            },
            WorldEvent::Posture {
                spawn_id: 90,
                posture,
            },
        ] {
            party.event(0, second, event);
        }
    };
    seen(&mut party, 2, 10, PostureState::Standing);
    assert!(matches!(party.tick(2), Phase::Defend(_)));
    party.tick(3);
    assert!(matches!(party.tick(9), Phase::Defend(_)));
    seen(&mut party, 9, 80, PostureState::Sitting);
    assert!(matches!(party.tick(9), Phase::Defend(_)));
    seen(&mut party, 10, 90, PostureState::Standing);
    // Its own rest for mana keeps it here too.
    for posture in [PostureState::Sitting, PostureState::Standing] {
        party.event(
            0,
            10,
            WorldEvent::Posture {
                spawn_id: 9,
                posture,
            },
        );
        if posture == PostureState::Sitting {
            assert!(matches!(party.tick(10), Phase::Defend(_)));
        }
    }
    assert_eq!(party.tick(10), Phase::Return);
    party.walk_to(11, 1., 2.);
    assert_eq!(party.tick(11), Phase::Hold);
    assert!(matches!(party.retry(12), Phase::WalkOut(_)));
    // Another call is a new retreat, and whoever follows it never repeats it.
    line(&mut party, 0, "Tarin", "run");
    assert_eq!(party.tick(24), ESCAPE);
    let now = party.start + Duration::from_secs(24);
    assert!(!party.slots[0].host.group_line(now, false));
}

#[test]
fn a_hurt_member_sits_at_the_post_before_returning() {
    let mut party = Party::setup(Some(&mut camp_floor()));
    line(&mut party, 0, "Tarin", "run");
    health(&mut party, 0, 14);
    assert_eq!(party.tick(1), ESCAPE);
    party.walk_to(2, 8., -25.);
    let post = Phase::Defend([8., -25., 4.]);
    assert_eq!(party.tick(2), post);
    party.tick(3);
    assert_eq!(party.tick(9), post);
    let step = decision(&mut party, 0, 9);
    assert_eq!(step.obs.goal, GoalDirective::Rest { target_hp_pct: 85 });
    let intent = HeuristicMeleePolicy::default().decide(&step);
    assert_eq!(intent.combat.posture, Some(PostureChoice::Sit));
    assert_eq!(intent.locomotion, LocomotionIntent::Idle);
}

fn zone_line_party() -> Party {
    let mut party = Party::setup(Some(&mut camp_floor()));
    let mut plan: serde_json::Value =
        serde_json::from_str(include_str!("../../../examples/camp.json")).unwrap();
    plan["escape"] =
        serde_json::json!({"kind":"zone-line","point":[8,-25,4],"zone":"qeynos","gather":[1,2,4]});
    party.plan = serde_json::from_value(plan).unwrap();
    party
}

pub(super) fn enter_destination(party: &mut Party, slot: usize, now: Instant) {
    let host = &mut party.slots[slot].host;
    host.receive(
        ClientEvent::Progress(ConnectionStage::ConnectingZone),
        now,
        &mut party.output,
    );
    let mut event = entered(8);
    if let ClientEvent::World(WorldEvent::Entered {
        zone,
        zone_id,
        player,
        capabilities,
        ..
    }) = &mut event
    {
        capabilities.push(Capability::Talking);
        *zone = "qeynos".into();
        *zone_id = 1;
        player.name = ["Rin", "Tarin", "Tavi"][slot].into();
        player.position = WorldPosition {
            x: 1.,
            y: 2.,
            z: 4.,
            heading: 0.,
        };
    }
    host.receive(event, now, &mut party.output);
    host.receive(
        ClientEvent::Progress(ConnectionStage::Ready),
        now,
        &mut party.output,
    );
}

fn roster(party: &mut Party, slot: usize, second: u64) {
    party.event(
        slot,
        second,
        WorldEvent::Group(eq_client_core::group::GroupUpdate::Members {
            leader: "Rin".into(),
            members: ["Rin", "Tarin", "Tavi"].map(String::from).to_vec(),
        }),
    );
}

fn wait_for_gather(party: &mut Party, now: Instant) {
    let end = now + Duration::from_secs(15);
    party
        .pull
        .coordinate(&party.plan, &mut party.slots, end)
        .unwrap();
}

#[test]
fn only_a_local_roster_and_visible_arrivals_can_shorten_the_wait() {
    use eq_network_game::chat::{ChatCommand, OutboundChat};
    let mut party = zone_line_party();
    for slot in 0..3 {
        line(
            &mut party,
            slot,
            if slot == 0 { "Tarin" } else { "Rin" },
            "run",
        );
    }
    assert_eq!(party.tick(1), ESCAPE);
    let at = |s| Duration::from_secs(s);
    for slot in 0..3 {
        let now = party.start + at(2);
        enter_destination(&mut party, slot, now);
    }
    // The other sessions have arrived, but this player has no roster yet.
    party.step(2);
    assert!(
        party
            .slots
            .iter()
            .all(|s| s.host.retreat.gathered() && !s.host.camp_due(party.start + at(2)))
    );
    roster(&mut party, 0, 4);
    let now = party.start + at(4);
    assert!(party.slots[0].host.group_line(now, false));
    assert!(!party.slots[0].host.group_line(now, false));
    assert!(party.sent[0].try_iter().any(|c| matches!(c, ClientCommand::Chat(stamped)
        if matches!(&stamped.command,ChatCommand::InAdmission { message: OutboundChat::Group(text), .. } if text == "zoned"))));
    party.step(4);
    assert!(!party.slots[0].host.camp_due(now));
    for (id, name) in [(44, "Tarin"), (90, "Tavi")] {
        let mut friend = attacker();
        friend.kind = SpawnKind::Player;
        friend.spawn_id = id;
        friend.name = name.into();
        friend.position = WorldPosition {
            x: 1.,
            y: 2.,
            z: 4.,
            heading: 0.,
        };
        party.event(0, 5, WorldEvent::Spawns(vec![friend]));
    }
    party.step(5);
    assert!(party.slots[0].host.camp_due(party.start + at(5)));
    party.step(16);
    assert!(!party.slots[1].host.camp_due(party.start + at(16)));
    party.step(17);
    assert!(
        party
            .slots
            .iter()
            .all(|s| s.host.camp_due(party.start + at(17)))
    );
}

#[test]
fn a_living_member_left_behind_cannot_extend_the_gathering_deadline() {
    let mut party = zone_line_party();
    line(&mut party, 0, "Tarin", "run");
    party.step(1);
    let arrival = party.start + Duration::from_secs(2);
    enter_destination(&mut party, 0, arrival);
    roster(&mut party, 0, 2);
    party.step(2);
    assert!(party.slots[0].host.group_line(arrival, false));
    // The group still lists the others. Neither has crossed or died.
    roster(&mut party, 0, 16);
    party.step(16);
    assert!(
        !party.slots[0]
            .host
            .camp_due(arrival + Duration::from_secs(14))
    );
    party.step(17);
    let now = arrival + Duration::from_secs(15);
    assert!(
        party.slots[1..]
            .iter()
            .all(|s| s.host.pull_world(now).is_some())
    );
    party.slots[0].host.prepare(None, now, &mut party.output);
    assert!(party.sent[0].try_iter().any(|command| matches!(command,
        ClientCommand::Leave(leave) if leave.stamp.session_id == 8)));
}

#[test]
fn a_helper_that_missed_run_only_follows_a_roster_members_crossing_report() {
    for words in ["zoned", "ACROSS!", "im in."] {
        let mut party = zone_line_party();
        line(&mut party, 0, "Tarin", "run");
        party.step(1);
        let now = party.start + Duration::from_secs(2);
        enter_destination(&mut party, 0, now);
        party.event(2, 2, WorldEvent::Despawn(43));
        party.event(
            2,
            2,
            WorldEvent::Group(eq_client_core::group::GroupUpdate::Members {
                leader: "Rin".into(),
                members: ["Rin", "Tarin", "Tavi", "Guest"].map(String::from).to_vec(),
            }),
        );
        line(&mut party, 2, "Stranger", "zoned");
        line(&mut party, 2, "Guest", "zoned?");
        line(&mut party, 2, "Guest", "run");
        party.step(2);
        assert!(!party.slots[2].host.retreat.called());
        line(&mut party, 2, "Rin", words);
        party.step(3);
        assert_eq!(party.slots[2].host.camp_phase, Some(ESCAPE), "{words}");
        assert!(!party.slots[1].host.retreat.called());
    }
}

#[test]
fn a_persons_crossing_requires_a_run_call_a_sighting_and_a_disappearance() {
    for words in ["im in", "across", "zoned"] {
        let mut party = zone_line_party();
        party.event(
            2,
            1,
            WorldEvent::Group(eq_client_core::group::GroupUpdate::Members {
                leader: "Rin".into(),
                members: ["Rin", "Tarin", "Tavi", "Guest"].map(String::from).to_vec(),
            }),
        );
        // No sighting. Even a run call does not make that enough.
        line(&mut party, 2, "Rin", "run");
        line(&mut party, 2, "Guest", words);
        assert!(!party.slots[2].host.heard_zoned());
        let mut guest = attacker();
        guest.kind = SpawnKind::Player;
        guest.spawn_id = 96;
        guest.name = "Guest".into();
        party.event(2, 1, WorldEvent::Spawns(vec![guest]));
        line(&mut party, 2, "Guest", words);
        assert!(!party.slots[2].host.heard_zoned());
        party.slots[2].host.clear_run();
        party.event(2, 1, WorldEvent::Despawn(96));
        line(&mut party, 2, "Guest", words);
        party.step(2);
        assert!(!party.slots[2].host.retreat.called());
        line(&mut party, 2, "Rin", "run");
        line(&mut party, 2, "Guest", words);
        assert!(party.slots[2].host.heard_zoned());
        party.slots[2].host.clear_run();
        assert!(!party.slots[2].host.heard_zoned());
    }
}

#[test]
fn a_visible_agent_or_a_line_before_the_run_cannot_send_the_group_away() {
    let mut party = zone_line_party();
    line(&mut party, 2, "Rin", "im in");
    party.step(1);
    assert!(!party.slots[2].host.retreat.called());
    party.slots[2].host.queue.group_managed = false;
    party.event(2, 2, WorldEvent::Despawn(43));
    line(&mut party, 2, "Rin", "zoned");
    party.slots[2]
        .host
        .start_group_run(party.start, &mut party.output);
    party.step(3);
    assert!(!party.slots[2].host.retreat.called());
}

#[test]
fn a_crossing_report_cannot_start_a_guard_retreat() {
    let mut party = Party::setup(Some(&mut camp_floor()));
    party.event(0, 2, WorldEvent::Despawn(44));
    line(&mut party, 0, "Tarin", "zoned");
    party.step(1);
    assert!(!party.slots[0].host.retreat.called());
}

#[test]
fn a_stranded_defender_recovers_and_follows_the_others_across() {
    let mut party = zone_line_party();
    line(&mut party, 0, "Tarin", "run");
    for slot in [1, 2] {
        line(&mut party, slot, "Rin", "run");
    }
    assert_eq!(party.tick(1), ESCAPE);
    let crossing = party.start + Duration::from_secs(2);
    for slot in [1, 2] {
        enter_destination(&mut party, slot, crossing);
    }
    party.event(0, 2, WorldEvent::Despawn(44));
    line(&mut party, 0, "Tarin", "zoned");
    assert_eq!(party.tick(2), ESCAPE);
    party.swing(0, 6, 42, 9);
    assert!(matches!(party.tick(6), Phase::Defend(_)));
    party.event(0, 7, WorldEvent::Despawn(42));
    party.event(
        0,
        7,
        WorldEvent::HealthPercent {
            spawn_id: 9,
            percent: 14,
        },
    );
    assert!(matches!(party.tick(7), Phase::Defend(_)));
    assert!(matches!(party.tick(13), Phase::Defend(_)));
    party.event(
        0,
        14,
        WorldEvent::HealthPercent {
            spawn_id: 9,
            percent: 100,
        },
    );
    assert_eq!(party.tick(14), ESCAPE);
    // A fresh progress window keeps the old stall from cancelling the retry.
    assert_eq!(party.tick(15), ESCAPE);
    let now = party.start + Duration::from_secs(16);
    assert!(party.slots.iter().all(|s| !s.host.camp_due(now)));
    enter_destination(&mut party, 0, now);
    party
        .pull
        .coordinate(&party.plan, &mut party.slots, now)
        .unwrap();
    wait_for_gather(&mut party, now);
    let now = now + Duration::from_secs(15);
    assert!(
        party
            .slots
            .iter()
            .all(|s| s.host.retreat.gathered() && s.host.camp_due(now))
    );
}

fn distant_zone_line_party() -> Party {
    let mut party = Party::setup(Some(&mut camp_floor()));
    let mut plan: serde_json::Value =
        serde_json::from_str(include_str!("../../../examples/camp.json")).unwrap();
    plan["escape"] = serde_json::json!({"kind":"zone-line","point":[8,-25,4],"zone":"qeynos",
        "gather":[1,2,4],"max_distance":20});
    party.plan = serde_json::from_value(plan).unwrap();
    party
}

fn join_guest(party: &mut Party) {
    party.event(
        0,
        1,
        WorldEvent::Group(eq_client_core::group::GroupUpdate::Members {
            leader: "Rin".into(),
            members: ["Rin", "Tarin", "Tavi", "Guest"].map(String::from).to_vec(),
        }),
    );
    let mut guest = attacker();
    guest.kind = SpawnKind::Player;
    guest.spawn_id = 96;
    guest.name = "Guest".into();
    guest.position.y = 2.;
    party.event(0, 1, WorldEvent::Spawns(vec![guest]));
}

fn late_crossing(mut party: Party) {
    for second in 2..=81 {
        party.swing(0, second, 42, 9);
        party.step(second);
    }
    assert!(matches!(party.tick(81), Phase::Defend(_)));
    party.event(0, 81, WorldEvent::Despawn(96));
    line_at(&mut party, 0, "Guest", "im in", 81);
    assert!(party.slots[0].host.heard_zoned());
    party.event(0, 82, WorldEvent::Despawn(42));
    party.step(82);
    assert_eq!(party.tick(87), ESCAPE);
}

#[test]
fn late_crossing_during_defense_after_hearing_run() {
    let mut party = distant_zone_line_party();
    join_guest(&mut party);
    line_at(&mut party, 0, "Guest", "run", 1);
    assert!(matches!(party.tick(1), Phase::Defend(_)));
    late_crossing(party);
}

#[test]
fn late_crossing_during_defense_after_sending_run() {
    let mut party = zone_line_party();
    join_guest(&mut party);
    die(&mut party, 1, 1);
    die(&mut party, 2, 1);
    assert_eq!(party.tick(1), ESCAPE);
    assert!(
        party.slots[0]
            .host
            .group_line(party.start + Duration::from_secs(1), false)
    );
    late_crossing(party);
}

#[test]
fn a_person_can_report_crossing_after_camp_resumes() {
    for (delay, left, follow) in [
        (6, true, true),
        (30, true, true),
        (59, true, true),
        (60, true, false),
        (30, false, false),
    ] {
        let mut party = distant_zone_line_party();
        join_guest(&mut party);
        line(&mut party, 0, "Guest", "run");
        assert_eq!(party.tick(1), Phase::Defend([1., 2., 4.]));
        party.step(2);
        party.step(7);
        assert!(!party.slots[0].host.retreat.called());
        let second = 1 + delay;
        if left {
            party.event(0, second, WorldEvent::Despawn(96));
        }
        line_at(&mut party, 0, "Guest", "im in", second);
        assert_eq!(
            party.tick(second) == ESCAPE,
            follow,
            "{delay}s, left={left}"
        );
    }
}

#[test]
fn a_dead_persons_line_from_elsewhere_is_no_crossing() {
    for resumed in [true, false] {
        let mut party = distant_zone_line_party();
        join_guest(&mut party);
        line(&mut party, 0, "Guest", "run");
        assert_eq!(party.tick(1), Phase::Defend([1., 2., 4.]));
        party.event(
            0,
            2,
            WorldEvent::Death(eq_client_core::Death {
                spawn_id: 96,
                killer_id: 42,
                corpse_id: 96,
                bind_zone_id: 0,
                killing_blow: None,
                corpse_name: None,
            }),
        );
        party.step(2);
        if resumed {
            party.step(7);
            assert!(!party.slots[0].host.retreat.called());
        }
        // They woke at their bind point and pass other zones on the way back.
        let second = if resumed { 40 } else { 3 };
        line_at(&mut party, 0, "Guest", "zoned", second);
        assert!(!party.slots[0].host.heard_zoned(), "resumed={resumed}");
        assert_ne!(party.tick(second), ESCAPE, "resumed={resumed}");
    }
}

#[test]
fn a_person_can_answer_the_listeners_own_run_call() {
    let mut party = zone_line_party();
    join_guest(&mut party);
    die(&mut party, 1, 1);
    die(&mut party, 2, 1);
    assert_eq!(party.tick(1), ESCAPE);
    assert!(
        party.slots[0]
            .host
            .group_line(party.start + Duration::from_secs(1), false)
    );
    party.event(0, 31, WorldEvent::Despawn(96));
    line_at(&mut party, 0, "Guest", "across", 31);
    assert!(party.slots[0].host.heard_zoned());
}

#[test]
fn a_run_heard_while_bound_cannot_authorize_a_crossing_after_reunion() {
    let mut party = zone_line_party();
    join_guest(&mut party);
    let host = &mut party.slots[0].host;
    host.retreat.own_death(&host.world, party.start);
    line(&mut party, 0, "Tarin", "run");
    assert!(party.slots[0].host.heard_run());
    party.step(2);
    assert!(!party.slots[0].host.retreat.bound());
    party.event(0, 7, WorldEvent::Despawn(96));
    line_at(&mut party, 0, "Guest", "zoned", 7);
    assert_ne!(party.tick(7), ESCAPE);
}

#[test]
fn a_member_beyond_the_limit_follows_once_the_others_have_crossed() {
    let mut party = distant_zone_line_party();
    for slot in [1, 2] {
        let now = party.start + Duration::from_secs(1);
        party.event(
            slot,
            1,
            motion(MotionAnswer::Sent {
                created: now,
                position: WorldPosition {
                    x: 8.,
                    y: -10.,
                    z: 4.,
                    heading: 0.,
                },
                refused: None,
            }),
        );
        line(&mut party, slot, "Rin", "run");
    }
    line(&mut party, 0, "Tarin", "run");
    let anchor = [1., 2., 4.];
    assert_eq!(party.tick(1), Phase::Defend(anchor));
    assert_eq!(party.slots[1].host.camp_phase, Some(ESCAPE));
    let crossing = party.start + Duration::from_secs(3);
    for slot in [1, 2] {
        enter_destination(&mut party, slot, crossing);
    }
    party.event(0, 3, WorldEvent::Despawn(44));
    line(&mut party, 0, "Tarin", "across");
    // It still finishes its own fight first.
    party.swing(0, 3, 42, 9);
    assert_eq!(party.tick(3), Phase::Defend(anchor));
    party.event(0, 4, WorldEvent::Despawn(42));
    party.tick(4);
    assert_eq!(party.tick(10), ESCAPE);
    let now = party.start + Duration::from_secs(11);
    enter_destination(&mut party, 0, now);
    party
        .pull
        .coordinate(&party.plan, &mut party.slots, now)
        .unwrap();
    wait_for_gather(&mut party, now);
    assert!(
        party
            .slots
            .iter()
            .all(|s| s.host.camp_due(now + Duration::from_secs(15)))
    );
}

#[test]
fn a_departed_member_does_not_delay_the_other_two() {
    let mut party = zone_line_party();
    line(&mut party, 0, "Tarin", "run");
    line(&mut party, 1, "Rin", "run");
    assert_eq!(party.tick(1), ESCAPE);
    let now = party.start + Duration::from_secs(2);
    // The helper zones without having received the retreat call.
    enter_destination(&mut party, 2, now);
    enter_destination(&mut party, 0, now);
    party
        .pull
        .coordinate(&party.plan, &mut party.slots, now)
        .unwrap();
    assert!(!party.slots[2].host.in_run(now));
    assert!(!party.slots[0].host.camp_due(now));
    let later = now + Duration::from_secs(1);
    enter_destination(&mut party, 1, later);
    party
        .pull
        .coordinate(&party.plan, &mut party.slots, later)
        .unwrap();
    wait_for_gather(&mut party, later);
    let later = later + Duration::from_secs(15);
    for s in &party.slots[..2] {
        assert!(s.host.retreat.gathered() && s.host.camp_due(later));
    }
}

#[test]
fn the_survivor_crosses_sits_and_camps_after_two_deaths() {
    let mut party = zone_line_party();
    die(&mut party, 1, 1);
    die(&mut party, 2, 1);
    assert_eq!(party.tick(1), ESCAPE);

    let now = party.start + Duration::from_secs(2);
    // The tank binds in the destination. The helper is still dead.
    enter_destination(&mut party, 1, now);
    enter_destination(&mut party, 0, now);
    party
        .pull
        .coordinate(&party.plan, &mut party.slots, now)
        .unwrap();
    assert!(!party.slots[1].host.in_run(now));
    assert!(!party.slots[1].host.retreat.gathered());
    assert!(!party.slots[2].host.camp_due(now));

    wait_for_gather(&mut party, now);
    let now = now + Duration::from_secs(15);
    let survivor = &mut party.slots[0].host;
    assert!(survivor.camp_due(now));
    survivor.prepare(None, now, &mut party.output);
    let mut commands = party.sent[0].try_iter();
    assert!(matches!(commands.next(), Some(ClientCommand::Posture(sit))
        if matches!(sit.command, PostureCommand::Set { posture: Posture::Sitting, .. })));
    assert!(matches!(commands.next(), Some(ClientCommand::Leave(leave))
        if matches!(leave.command, LeaveCommand::Camp)));
    for status in [
        CampStatus::Preparing,
        CampStatus::LoggingOut,
        CampStatus::Camped,
    ] {
        survivor.receive(
            ClientEvent::World(WorldEvent::Camp(status)),
            now,
            &mut party.output,
        );
    }
    assert!(survivor.retreat.gathered());
    assert_eq!(survivor.outcome(), Ok(()));
}

#[test]
fn a_camp_zone_bind_does_not_restart_the_escape() {
    let mut party = zone_line_party();
    line(&mut party, 0, "Tarin", "run");
    line(&mut party, 2, "Rin", "run");
    assert_eq!(party.tick(1), ESCAPE);
    assert_eq!(party.slots[2].host.camp_phase, Some(ESCAPE));
    die(&mut party, 1, 2);
    // The helper learns of its own death from the bind before the death packet.
    party.event(
        2,
        2,
        WorldEvent::ZoningAnswer(Admitted {
            session_id: 7,
            event: eq_client_core::ZoningAnswer::DeathBind,
        }),
    );
    respawn(&mut party, 2, 3, -50.);
    party.tick(3);
    assert!(!party.slots[2].host.retreat.called());

    let now = party.start + Duration::from_secs(4);
    enter_destination(&mut party, 0, now);
    party
        .pull
        .coordinate(&party.plan, &mut party.slots, now)
        .unwrap();
    assert!(!party.slots[0].host.camp_due(now));
    roster(&mut party, 2, 4);
    line(&mut party, 2, "Rin", "zoned");
    party.step(4);
    let helper = &mut party.slots[2].host;
    assert!(!helper.in_run(now));
    assert!(!helper.retreat.gathered());
    helper.prepare(None, now, &mut party.output);
    check_camp_in(&party.sent[2], 8);
    for status in [
        CampStatus::Preparing,
        CampStatus::LoggingOut,
        CampStatus::Camped,
    ] {
        helper.receive(
            ClientEvent::World(WorldEvent::Camp(status)),
            now,
            &mut party.output,
        );
    }
    assert_eq!(helper.outcome(), Ok(()));
}

#[test]
fn a_bound_tank_alone_at_camp_only_fights_after_a_hit() {
    let mut party = handover::standing();
    party.tick(2);
    assert_eq!(handover::choices(&mut party, 2)[1], [42, 45]);
    let tank = &mut party.slots[1].host;
    tank.retreat.own_death(&tank.world, party.start);
    for id in [43, 90] {
        party.event(1, 3, WorldEvent::Despawn(id));
    }
    party.tick(3);
    assert_eq!(handover::choices(&mut party, 3)[1], Vec::<u16>::new());
    party.swing(1, 4, 42, 9);
    party.tick(4);
    assert_eq!(handover::choices(&mut party, 4)[1], [42]);
}

// Wake up in the camp's zone. Everyone already awake there sees the
// newcomer, and the newcomer sees them, each under its own spawn id.
fn wake(party: &mut Party, slot: usize, second: u64, awake: &[usize]) {
    let friend = |slot: usize| {
        let mut friend = attacker();
        friend.spawn_id = [91, 92, 93][slot];
        friend.kind = SpawnKind::Player;
        friend.name = ["Rin", "Tarin", "Tavi"][slot].into();
        friend.position.y = 2.;
        friend
    };
    let now = party.start + Duration::from_secs(second);
    let mut event = entered(8);
    if let ClientEvent::World(WorldEvent::Entered { player, .. }) = &mut event {
        player.name = friend(slot).name;
        player.position = friend(slot).position;
    }
    for event in [
        ClientEvent::Progress(ConnectionStage::ConnectingZone),
        event,
        ClientEvent::Progress(ConnectionStage::Ready),
    ] {
        party.slots[slot]
            .host
            .receive(event, now, &mut party.output);
    }
    party.event(
        slot,
        second,
        WorldEvent::Group(eq_client_core::group::GroupUpdate::Members {
            leader: "Rin".into(),
            members: ["Rin", "Tarin", "Tavi"].map(String::from).to_vec(),
        }),
    );
    for &other in awake {
        party.event(slot, second, WorldEvent::Spawns(vec![friend(other)]));
        party.event(other, second, WorldEvent::Spawns(vec![friend(slot)]));
    }
}

#[test]
fn a_group_that_died_to_the_last_meets_at_camp_before_anyone_runs_or_pulls() {
    let mut party = zone_line_party();
    let falls = |id| {
        WorldEvent::Death(eq_client_core::Death {
            spawn_id: id,
            killer_id: 42,
            corpse_id: id,
            bind_zone_id: 0,
            killing_blow: None,
            corpse_name: None,
        })
    };
    die(&mut party, 1, 1);
    party.event(1, 1, falls(90));
    die(&mut party, 2, 1);
    assert_eq!(party.tick(1), ESCAPE);
    wake(&mut party, 2, 5, &[0]);
    party.step(5);
    // The last one standing calls and falls before the others' next look.
    line(&mut party, 2, "Rin", "run");
    party.event(2, 6, falls(91));
    party.event(1, 6, falls(43));
    die(&mut party, 0, 6);
    for (second, slot, awake) in [
        (6, 2, None),
        (20, 1, Some(&[2][..])),
        (30, 0, Some(&[1, 2])),
    ] {
        if let Some(awake) = awake {
            wake(&mut party, slot, second, awake);
        }
        for second in second..second + 3 {
            party.step(second);
            let now = party.start + Duration::from_secs(second);
            for s in &party.slots {
                let host = &s.host;
                assert!(host.in_run(now) && !host.camp_due(now), "{second}");
                assert!(!host.retreat.called(), "slot {} at {second}", host.slot);
                assert_eq!(host.retreat.bound(), second < 30, "{second}");
            }
            assert_eq!(party.pull.stage(), "waiting", "{second}");
        }
    }
}

#[test]
fn a_late_bind_under_attack_defends_before_one_separate_camp() {
    let mut party = zone_line_party();
    die(&mut party, 1, 1);
    die(&mut party, 2, 1);
    assert_eq!(party.tick(1), ESCAPE);
    let crossed = party.start + Duration::from_secs(2);
    enter_destination(&mut party, 0, crossed);
    party
        .pull
        .coordinate(&party.plan, &mut party.slots, crossed)
        .unwrap();
    assert!(!party.slots[2].host.camp_due(crossed));
    respawn(&mut party, 2, 3, 2.);
    roster(&mut party, 2, 3);
    line(&mut party, 2, "Rin", "zoned");
    let now = party.start + Duration::from_secs(3);
    party.event(2, 3, WorldEvent::Spawns(vec![attacker()]));
    hit(&mut party, 2, now);
    party
        .pull
        .coordinate(&party.plan, &mut party.slots, now)
        .unwrap();
    let helper = &mut party.slots[2].host;
    assert!(helper.camp_due(now));
    helper.prepare(None, now, &mut party.output);
    assert!(helper.defending());
    assert_eq!(helper.camps, 0);
    let limit = helper.camp_deadline.unwrap();
    helper.prepare(None, now + Duration::from_secs(6), &mut party.output);
    assert_eq!(helper.camps, 1);
    assert_eq!(helper.camp_deadline, Some(limit));
    check_camp_in(&party.sent[2], 8);
}

#[test]
fn a_failed_crossing_restores_taunt_on_the_spot() {
    let mut party = zone_line_party();
    line(&mut party, 1, "Rin", "run");
    party.tick(1);
    assert_eq!(party.slots[1].host.camp_phase, Some(ESCAPE));
    put(&mut party, 6, 42, 5., 0.);
    party.swing(1, 6, 42, 43);
    party.tick(6);
    let tank = decision(&mut party, 1, 6);
    assert_eq!(
        HeuristicMeleePolicy::default().decide(&tank).combat.ability,
        Some(eq_client_agent::Ability::Taunt)
    );
    assert!(!party.slots[1].host.retreat.across());
}

#[test]
fn a_crossing_known_before_a_death_ends_the_plan_after_the_bind() {
    // Heard on the way, heard while dead, or this member's own crossing.
    for known in ["alive", "dead", "own"] {
        let mut party = zone_line_party();
        line(&mut party, 0, "Tarin", "run");
        line(&mut party, 1, "Rin", "run");
        assert_eq!(party.tick(1), ESCAPE);
        let now = party.start + Duration::from_secs(2);
        enter_destination(&mut party, 0, now);
        roster(&mut party, 0, 2);
        party.event(1, 2, WorldEvent::Despawn(43));
        party.step(2);
        assert!(party.slots[0].host.group_line(now, false));
        let slot = usize::from(known != "own");
        if known == "alive" {
            line(&mut party, 1, "Rin", "zoned");
        }
        party.event(
            slot,
            3,
            WorldEvent::ZoningAnswer(Admitted {
                session_id: if slot == 0 { 8 } else { 7 },
                event: eq_client_core::ZoningAnswer::DeathBind,
            }),
        );
        if known == "dead" {
            line(&mut party, 1, "Rin", "zoned");
        }
        party.step(3);
        respawn(&mut party, slot, 4, 2.);
        party.step(5);
        let now = party.start + Duration::from_secs(5);
        let host = &mut party.slots[slot].host;
        assert!(host.retreat.bound() && !host.in_run(now), "{known}");
        assert!(host.camp_due(now), "{known}");
    }
}

#[test]
fn only_the_dead_are_not_waited_for_at_the_gathering_point() {
    // A planned member missing from the group window is still waited for.
    for dead in [true, false] {
        let mut party = zone_line_party();
        line(&mut party, 0, "Tarin", "run");
        if dead {
            die(&mut party, 2, 1);
        }
        assert_eq!(party.tick(1), ESCAPE);
        let now = party.start + Duration::from_secs(2);
        enter_destination(&mut party, 0, now);
        party.event(
            0,
            2,
            WorldEvent::Group(eq_client_core::group::GroupUpdate::Members {
                leader: "Rin".into(),
                members: vec!["Rin".into(), "Tarin".into()],
            }),
        );
        let mut friend = attacker();
        friend.kind = SpawnKind::Player;
        friend.spawn_id = 44;
        friend.name = "Tarin".into();
        friend.position = WorldPosition {
            x: 1.,
            y: 2.,
            z: 4.,
            heading: 0.,
        };
        party.event(0, 2, WorldEvent::Spawns(vec![friend]));
        party.step(2);
        assert!(party.slots[0].host.group_line(now, false));
        party.step(3);
        let now = party.start + Duration::from_secs(3);
        assert_eq!(party.slots[0].host.camp_due(now), dead);
    }
}

#[test]
fn recovery_after_both_deaths_holds_the_pull_until_the_healer_is_ready() {
    let mut party = Party::setup(Some(&mut camp_floor()));
    let mut plan: serde_json::Value =
        serde_json::from_str(include_str!("../../../examples/camp.json")).unwrap();
    plan["roles"] = serde_json::json!(["puller", "main-tank", "healer"]);
    plan["essential_roles"] = serde_json::json!(["main-tank", "healer"]);
    party.plan = serde_json::from_value(plan).unwrap();
    party.event(0, 1, roles::death(90));
    party.event(0, 2, roles::death(9));
    respawn(&mut party, 0, 3, 2.);
    roster(&mut party, 0, 3);
    party.event(
        0,
        3,
        WorldEvent::HealthPercent {
            spawn_id: 9,
            percent: 100,
        },
    );
    for (id, name) in [(44, "Tarin"), (91, "Tavi")] {
        let mut member = attacker();
        member.spawn_id = id;
        member.kind = SpawnKind::Player;
        member.name = name.into();
        party.event(0, 3, WorldEvent::Spawns(vec![member]));
    }
    let mut patrol = attacker();
    patrol.name = "a_patrol001".into();
    patrol.position.x = 30.;
    patrol.position.y = 60.;
    party.event(0, 3, WorldEvent::Spawns(vec![patrol]));
    assert!(!party.slots[0].host.waiting_for_spells("Rin"));
    party.step(3);
    let host = &party.slots[0].host;
    let obs = party.sighting.as_mut().unwrap();
    obs.admission_id = host.world.session_id().unwrap();
    for actor in obs.nearby.iter_mut().chain(&mut obs.target) {
        if actor.spawn_id == 42 {
            actor.revision = host.world.spawn(42).unwrap().revision;
        }
    }
    assert!(host.ready_to_pull(party.start + Duration::from_secs(4)));
    assert_eq!(party.retry(4), Phase::Hold);
    line_at(&mut party, 0, "Tavi", "ready", 5);
    assert!(matches!(party.retry(5), Phase::WalkOut(_)));
}

fn fallen_healer() -> Party {
    let mut party = Party::setup(Some(&mut camp_floor()));
    let mut plan: serde_json::Value =
        serde_json::from_str(include_str!("../../../examples/camp.json")).unwrap();
    plan["roles"] = serde_json::json!(["puller", "main-tank", "healer"]);
    plan["essential_roles"] = serde_json::json!(["main-tank", "healer"]);
    party.plan = serde_json::from_value(plan).unwrap();
    party.slots[0].host.until = Some(party.start + Duration::from_mins(15));
    party.event(0, 1, roles::death(90));
    assert!(party.slots[0].host.waiting_for_spells("Tavi"));
    party
}

fn ask(party: &mut Party, second: u64) -> bool {
    let now = party.start + Duration::from_secs(second);
    party.slots[0].host.plan_line(&party.plan, now, false);
    roles::lines(party, 0).contains(&"mana check".to_owned())
}

fn healer_returns(party: &mut Party, second: u64) {
    let mut healer = attacker();
    healer.spawn_id = 91;
    healer.kind = SpawnKind::Player;
    healer.name = "Tavi".into();
    party.event(0, second, WorldEvent::Spawns(vec![healer]));
}

#[test]
fn the_puller_asks_a_fallen_healer_only_in_sight_and_not_while_low() {
    let mut party = fallen_healer();
    assert!(!(2..=300).any(|second| ask(&mut party, second)));
    healer_returns(&mut party, 301);
    assert!(ask(&mut party, 301));
    line_at(&mut party, 0, "Tavi", "low mana", 302);
    assert!(!(302..=360).any(|second| ask(&mut party, second)));
    assert!(party.slots[0].host.waiting_for_spells("Tavi"));
    line_at(&mut party, 0, "Tavi", "ready", 361);
    assert!(!party.slots[0].host.waiting_for_spells("Tavi"));
}

#[test]
fn the_puller_waits_for_the_tanks_fight_to_end_and_accepts_ready_during_it() {
    for ready in [false, true] {
        let mut party = fallen_healer();
        assert!(!ask(&mut party, 2)); // Announce the puller first.
        party.swing(0, 12, 42, 44);
        healer_returns(&mut party, 12);
        assert!(!ask(&mut party, 12));
        if ready {
            line_at(&mut party, 0, "Tavi", "ready", 13);
        }
        assert_eq!(party.slots[0].host.waiting_for_spells("Tavi"), !ready);
        party.event(0, 14, WorldEvent::Despawn(42));
        assert_eq!(ask(&mut party, 15), !ready);
    }
}

#[test]
fn a_fight_during_chat_spacing_cancels_a_pending_healer_question() {
    let mut party = fallen_healer();
    assert!(!ask(&mut party, 2));
    healer_returns(&mut party, 3);
    assert!(!ask(&mut party, 3));
    party.swing(0, 11, 42, 9);
    line_at(&mut party, 0, "Tavi", "ready", 11);
    assert!(!ask(&mut party, 12));
    party.event(0, 13, WorldEvent::Despawn(42));
    assert!(!ask(&mut party, 23));
}

#[test]
fn regroup_still_hears_a_first_crossing_after_a_long_fight() {
    for (after, follow) in [(1, true), (9, true), (10, false)] {
        let mut party = distant_zone_line_party();
        join_guest(&mut party);
        line_at(&mut party, 0, "Guest", "run", 1);
        assert!(matches!(party.tick(1), Phase::Defend(_)));
        for t in 2..=70 {
            party.swing(0, t, 42, 9);
            party.step(t);
        }
        party.event(0, 71, WorldEvent::Despawn(42));
        party.step(71);
        party.step(76);
        assert!(!party.slots[0].host.retreat.called());
        let at = 76 + after;
        party.event(0, at, WorldEvent::Despawn(96));
        line_at(&mut party, 0, "Guest", "im in", at);
        assert_eq!(party.tick(at) == ESCAPE, follow);
    }
}

#[test]
fn regroup_retreat_only_charges_time_free_to_move() {
    let mut party = Party::setup(Some(&mut camp_floor()));
    line(&mut party, 0, "Tarin", "run");
    assert_eq!(party.tick(1), ESCAPE);
    let stun = |revision, state| {
        WorldEvent::ControlAnswer(Admitted {
            session_id: 7,
            event: ControlAnswer::Stun { revision, state },
        })
    };
    party.event(0, 3, stun(1, StunState::Stunned));
    assert_eq!(party.tick(3), ESCAPE);
    assert_eq!(party.tick(8), ESCAPE);
    party.event(0, 9, stun(2, StunState::Clear));
    assert_eq!(party.tick(9), ESCAPE);
    assert_eq!(party.tick(11), ESCAPE);
    assert!(matches!(party.tick(12), Phase::Defend(_)));
}
