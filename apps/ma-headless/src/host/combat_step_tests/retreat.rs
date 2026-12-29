use super::*;
use handover::{decision, put};

const ESCAPE: Phase = Phase::Escape([8., -25., 4.]);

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
fn count_distinct_opponents_even_when_held_or_seen_by_multiple_members() {
    let mut party = Party::setup(Some(&mut camp_floor()));
    health(&mut party, 0, 49);
    party.pull.tag = Some((42, party.slots[0].host.world.spawn(42).unwrap().revision));
    party.incoming(1, 42);
    party.incoming(1, 45);
    enemy(&mut party, 46, 1);
    assert_ne!(party.tick(1), ESCAPE);
    enemy(&mut party, 47, 1);
    assert_eq!(party.tick(1), ESCAPE);
    // The victim records have expired. Pulling must not resume.
    assert_eq!(party.tick(8), ESCAPE);
}

#[test]
fn ten_levels_above_the_strongest_survivor_triggers_escape() {
    let mut party = Party::setup(Some(&mut camp_floor()));
    enemy(&mut party, 46, 10);
    assert_ne!(party.tick(1), ESCAPE);
    enemy(&mut party, 47, 11);
    assert_eq!(party.tick(1), ESCAPE);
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
    enemy(&mut party, 46, 36);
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
    enemy(&mut party, 46, 36);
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
    // The survivor sees the tank's new spawn, not the other client's bind.
    let mut tank = attacker();
    tank.spawn_id = 91;
    tank.kind = SpawnKind::Player;
    tank.name = "Tarin".into();
    tank.position.y = y;
    party.event(0, second, WorldEvent::Spawns(vec![tank]));
    let mut event = entered(8);
    if let ClientEvent::World(WorldEvent::Entered { player, .. }) = &mut event {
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
fn a_member_who_respawned_far_away_does_not_help_against_the_attackers() {
    let mut party = Party::setup(Some(&mut camp_floor()));
    die(&mut party, 1, 1);
    assert_ne!(party.tick(1), ESCAPE);
    respawn(&mut party, 1, 2, -300.);
    party.incoming(2, 42);
    party.incoming(2, 45);
    enemy(&mut party, 46, 1);
    health(&mut party, 0, 49);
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
fn a_healthy_group_fights_four_and_leaves_once_someone_under_attack_is_low() {
    let mut party = Party::setup(Some(&mut camp_floor()));
    party.incoming(1, 42);
    party.incoming(1, 45);
    enemy(&mut party, 46, 1);
    enemy(&mut party, 47, 1);
    assert_ne!(party.tick(1), ESCAPE);
    // Low from the last fight, but nobody attacks this one.
    health(&mut party, 2, 40);
    party.event(
        0,
        1,
        WorldEvent::HealthPercent {
            spawn_id: 90,
            percent: 40,
        },
    );
    assert_ne!(party.tick(1), ESCAPE);
    health(&mut party, 0, 50);
    assert_ne!(party.tick(1), ESCAPE);
    health(&mut party, 0, 49);
    assert_eq!(party.tick(1), ESCAPE);
}

fn line(party: &mut Party, slot: usize, from: &str, text: &str) {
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
    let now = party.start + Duration::from_secs(1);
    party.slots[slot]
        .host
        .apply(&update, now, &mut party.output);
}

#[test]
fn only_the_witness_runs_until_the_group_hears_the_call() {
    use eq_network_game::chat::{ChatCommand, OutboundChat};
    let mut party = Party::setup(Some(&mut camp_floor()));
    enemy(&mut party, 46, 36);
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
    enemy(&mut party, 46, 36);
    assert_eq!(party.tick(1), ESCAPE);
    for slot in [1, 2] {
        assert_ne!(party.slots[slot].host.camp_phase, Some(ESCAPE));
        let mut npc = attacker();
        npc.spawn_id = 46;
        npc.level = 36;
        party.event(slot, 2, WorldEvent::Spawns(vec![npc]));
        party.swing(slot, 2, 46, 9);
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
    line(&mut party, 0, "Tavi", "RUN");
    assert_eq!(party.tick(1), ESCAPE);
    assert_eq!(party.retry(15), ESCAPE);
}

#[test]
fn a_low_groupmate_must_be_the_current_victim() {
    let mut party = Party::setup(Some(&mut camp_floor()));
    party.event(
        0,
        1,
        WorldEvent::HealthPercent {
            spawn_id: 90,
            percent: 40,
        },
    );
    party.incoming(1, 42);
    party.incoming(1, 45);
    enemy(&mut party, 46, 1);
    enemy(&mut party, 47, 1);
    assert_ne!(party.tick(1), ESCAPE);
    party.swing(0, 2, 47, 90);
    assert_eq!(party.tick(2), ESCAPE);
}

#[test]
fn recent_chat_delays_the_call_but_not_the_escape() {
    let mut party = Party::setup(Some(&mut camp_floor()));
    let now = party.start;
    let host = &mut party.slots[0].host;
    host.announce_pull(42, now);
    assert!(host.group_line(now, true));
    enemy(&mut party, 46, 36);
    assert_eq!(party.tick(1), ESCAPE);
    let host = &mut party.slots[0].host;
    assert!(!host.group_line(now + Duration::from_secs(9), false));
    assert!(host.group_line(now + Duration::from_secs(10), false));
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
    health(&mut party, 1, 49);
    for id in [46, 47, 48] {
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
