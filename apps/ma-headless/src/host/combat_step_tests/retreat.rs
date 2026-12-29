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
        party.event(
            slot,
            1,
            WorldEvent::Death(eq_client_core::Death {
                spawn_id: 9,
                killer_id: 42,
                corpse_id: 9,
                bind_zone_id: 0,
                killing_blow: None,
                corpse_name: None,
            }),
        );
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
    assert_ne!(party.tick(1), ESCAPE);
    health(&mut party, 0, 50);
    assert_ne!(party.tick(1), ESCAPE);
    health(&mut party, 0, 49);
    assert_eq!(party.tick(1), ESCAPE);
}
