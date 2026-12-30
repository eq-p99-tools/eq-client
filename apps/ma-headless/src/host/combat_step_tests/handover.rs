//! Exercise each client's observation and the ordinary melee policy.
use super::*;
use eq_client_agent::Ability;

fn arrival() -> Party {
    let mut party = Party::setup(Some(&mut camp_floor()));
    // Everyone sees it far from camp first.
    party.snapshot(0);
    for i in 0..3 {
        party.event(
            i,
            1,
            WorldEvent::Position {
                spawn_id: 42,
                position: WorldPosition {
                    x: 1.,
                    y: 5.,
                    z: 3.75,
                    heading: 0.,
                },
                velocity: [0.; 3],
                forward: 0.,
                turn: 0.,
            },
        );
    }
    party.pull.tracks[0].tag = Some((42, party.slots[0].host.world.spawn(42).unwrap().revision));
    party.incoming(1, 42);
    assert_eq!(party.tick(1), Phase::Hold);
    party
}

pub(super) fn decision(party: &mut Party, slot: usize, second: u64) -> AgentStepInput {
    let now = party.start + Duration::from_secs(second);
    let host = &mut party.slots[slot].host;
    host.motion.test_clock(now);
    host.decide(now, None, &mut party.output).unwrap()
}

fn wait_for_tank(mut step: AgentStepInput) {
    assert!(!step.obs.target.as_ref().unwrap().combat.goal_authorized);
    // Even if the preceding tag's attack is still on, the policy stops it.
    step.obs.self_state.auto_attack_on = true;
    let intent = HeuristicMeleePolicy::default().decide(&step);
    assert_eq!(intent.combat.auto_attack, Some(false));
    assert_eq!(intent.combat.ability, None);
    assert!(!matches!(
        intent.locomotion,
        LocomotionIntent::StickTarget { .. }
    ));
}

#[test]
fn tank_taunts_and_the_others_wait_for_its_swing_even_when_it_misses() {
    let mut party = arrival();
    wait_for_tank(decision(&mut party, 0, 1));
    wait_for_tank(decision(&mut party, 2, 1));
    let tank = decision(&mut party, 1, 1);
    let combat = &tank.obs.target.as_ref().unwrap().combat;
    assert!(combat.goal_authorized && combat.in_melee_range);
    assert_eq!(combat.hitting_group_member, Some(43));
    let intent = HeuristicMeleePolicy::default().decide(&tank);
    assert_eq!(intent.combat.ability, Some(Ability::Taunt));
    assert_eq!(intent.combat.auto_attack, Some(true));
    let reply = AgentActionReply {
        agent_id: tank.agent_id,
        session_id: tank.session_id,
        control_epoch: tank.control_epoch,
        tick_id: tank.tick_id,
        policy_version: 1,
        intent,
    };
    assert!(party.slots[1].host.apply_reply(
        party.start + Duration::from_secs(1),
        reply,
        &mut party.output
    ));
    assert!(party.sent[1].try_iter().any(|c| matches!(c,
        ClientCommand::Skill(request) if matches!(request.command,eq_client_core::abilities::SkillCommand::Use {
            ability:Ability::Taunt,target:Some(TargetState{spawn_id:Some(42),..}),..
        }))));

    // The target's own swing against the tank is not the release signal.
    party.swing(1, 2, 42, 9);
    party.tick(2);
    wait_for_tank(decision(&mut party, 0, 2));
    wait_for_tank(decision(&mut party, 2, 2));

    party.swing(1, 3, 9, 42);
    party.tick(3);
    for i in [0, 2] {
        let step = decision(&mut party, i, 3);
        let revision = party.slots[i].host.world.spawn(44).unwrap().revision;
        assert_eq!(
            step.obs.goal,
            GoalDirective::AssistMember {
                member_spawn_id: 44,
                member_revision: revision,
                role: CombatRole::MeleeDps,
            }
        );
        assert!(step.obs.target.as_ref().unwrap().combat.goal_authorized);
        assert_eq!(
            HeuristicMeleePolicy::default()
                .decide(&step)
                .combat
                .auto_attack,
            Some(true)
        );
    }
    party.event(0, 4, WorldEvent::Despawn(42));
    assert_eq!(party.tick(4), Phase::Hold);
}

#[test]
fn only_local_evidence_ends_each_helpers_assist() {
    let mut party = arrival();
    party.swing(1, 2, 9, 42);
    assert!(matches!(party.tick(2), Phase::Assist(44, _)));
    // Only the puller loses sight of the tank.
    party.event(0, 3, WorldEvent::Despawn(44));
    assert_eq!(party.tick(3), Phase::Hold);
    assert!(matches!(
        decision(&mut party, 2, 3).obs.goal,
        GoalDirective::AssistMember {
            member_spawn_id: 44,
            ..
        }
    ));
    party.event(
        1,
        4,
        WorldEvent::TargetAnswer(Admitted {
            session_id: 7,
            event: TargetAnswer::Changed {
                request_id: 0,
                state: TargetState {
                    revision: 2,
                    spawn_id: Some(45),
                    available: true,
                },
            },
        }),
    );
    party.tick(4);
    assert!(matches!(
        decision(&mut party, 2, 4).obs.goal,
        GoalDirective::AssistMember { .. }
    ));
    party.event(2, 5, WorldEvent::Despawn(42));
    party.tick(5);
    assert!(matches!(
        decision(&mut party, 2, 5).obs.goal,
        GoalDirective::HoldCamp { .. }
    ));
}

#[test]
fn a_helper_that_missed_the_swing_asks_after_seeing_the_tank_under_attack() {
    let mut party = standing();
    // Only one helper sees the tank swing. The other sees an attacker.
    party.swing(0, 2, 44, 42);
    party.swing(2, 2, 42, 44);
    assert!(matches!(party.tick(2), Phase::Assist(44, _)));
    let late = decision(&mut party, 2, 2);
    assert!(matches!(
        late.obs.goal,
        GoalDirective::AssistMember {
            member_spawn_id: 44,
            ..
        }
    ));
    let intent = HeuristicMeleePolicy::default().decide(&late);
    assert!(
        matches!(
            intent.combat.target,
            Some(eq_client_agent::TargetAction::Assist {
                member_spawn_id: 44,
                ..
            })
        ),
        "{intent:?}"
    );
}

#[test]
fn a_helper_asks_after_four_seconds_without_a_tank_swing() {
    let mut party = arrival();
    party.incoming(4, 42);
    party.tick(4);
    wait_for_tank(decision(&mut party, 0, 4));
    wait_for_tank(decision(&mut party, 2, 4));
    assert!(matches!(party.tick(5), Phase::Assist(44, _)));
    for i in [0, 2] {
        let step = decision(&mut party, i, 5);
        assert!(matches!(step.obs.goal, GoalDirective::AssistMember { .. }));
        assert!(step.obs.target.unwrap().combat.goal_authorized);
    }
}

#[test]
fn a_dead_tank_releases_both_members_on_the_next_snapshot() {
    let mut party = arrival();
    for i in [0, 2] {
        party.event(i, 2, WorldEvent::Despawn(44));
    }
    party.event(
        1,
        2,
        WorldEvent::Death(eq_client_core::Death {
            spawn_id: 9,
            killer_id: 42,
            corpse_id: 9,
            bind_zone_id: 0,
            killing_blow: None,
            corpse_name: None,
        }),
    );
    assert_eq!(party.tick(2), Phase::Hold);
    for i in [0, 2] {
        let step = decision(&mut party, i, 2);
        assert!(matches!(step.obs.goal, GoalDirective::HoldCamp { .. }));
        assert!(step.obs.target.unwrap().combat.goal_authorized);
    }
}

pub(super) fn put(party: &mut Party, second: u64, id: u16, y: f32, speed: f32) {
    for i in 0..3 {
        party.event(
            i,
            second,
            WorldEvent::Position {
                spawn_id: id,
                position: WorldPosition {
                    x: 1.,
                    y,
                    z: 3.75,
                    heading: 0.,
                },
                velocity: [0., speed, 0.],
                forward: 0.,
                turn: 0.,
            },
        );
    }
}

fn aim(party: &mut Party, slot: usize, second: u64, id: u16, revision: u64) {
    party.event(
        slot,
        second,
        WorldEvent::TargetAnswer(Admitted {
            session_id: 7,
            event: TargetAnswer::Changed {
                request_id: 0,
                state: TargetState {
                    revision,
                    spawn_id: Some(id),
                    available: true,
                },
            },
        }),
    );
}

fn on_tank(party: &mut Party, second: u64, id: u16) {
    for (slot, tank) in [44, 9, 44].into_iter().enumerate() {
        party.swing(slot, second, id, tank);
    }
}

// Follow the goal of both helpers and what each of them does next.
fn helpers(party: &mut Party, second: u64) -> [(bool, u64, AgentIntent); 2] {
    [0, 2].map(|slot| {
        let step = decision(party, slot, second);
        (
            matches!(step.obs.goal, GoalDirective::AssistMember { .. }),
            step.episode_id,
            HeuristicMeleePolicy::default().decide(&step),
        )
    })
}

fn fights(intent: &AgentIntent, id: u16) -> bool {
    intent.combat.target.is_none()
        && matches!(intent.locomotion, LocomotionIntent::StickTarget { spawn_id, .. } if spawn_id == id)
}

#[test]
fn a_tank_that_switches_between_two_attackers_keeps_its_helpers() {
    let mut party = arrival();
    party.swing(1, 2, 9, 42);
    party.tick(2);
    let [(_, episode, _), _] = helpers(&mut party, 2);
    // The second attacker hits a helper, then the tank takes it, then returns.
    put(&mut party, 3, 45, 0., 0.);
    party.swing(2, 3, 45, 9);
    for (second, target, revision) in [(4, 45, 2), (5, 42, 3), (6, 45, 4)] {
        aim(&mut party, 1, second, target, revision);
        on_tank(&mut party, second, 42);
        // The first beat after a switch comes before the tank's swing.
        party.tick(second);
        for (assists, now, intent) in helpers(&mut party, second) {
            assert!(assists && now == episode, "{second}");
            // Even the helper being hit finishes the first opponent.
            assert!(fights(&intent, 42), "{second} {intent:?}");
        }
    }
}

#[test]
fn free_helpers_ask_for_the_tanks_opponent_instead_of_taking_the_nearest() {
    let mut party = arrival();
    party.swing(1, 2, 9, 42);
    party.tick(2);
    let mut third = attacker();
    third.spawn_id = 46;
    for i in 0..3 {
        party.event(i, 2, WorldEvent::Spawns(vec![third.clone()]));
    }
    put(&mut party, 3, 45, 9., 0.);
    put(&mut party, 3, 46, 0., 0.);
    aim(&mut party, 1, 3, 45, 2);
    on_tank(&mut party, 3, 45);
    on_tank(&mut party, 3, 46);
    for i in [0, 2] {
        party.event(i, 3, WorldEvent::Despawn(42));
    }
    party.tick(3);
    for (assists, _, intent) in helpers(&mut party, 3) {
        assert!(assists);
        assert!(matches!(
            intent.combat.target,
            Some(eq_client_agent::TargetAction::Assist {
                member_spawn_id: 44,
                ..
            })
        ));
    }
}

#[test]
fn a_fight_at_the_edge_of_the_circle_does_not_restart_the_assist() {
    let mut party = arrival();
    party.swing(1, 2, 9, 42);
    party.tick(2);
    let [(_, episode, _), _] = helpers(&mut party, 2);
    for second in 3..12_u16 {
        // The camp has a radius of 30.
        let y = if second % 2 == 0 { 28. } else { 34. };
        put(&mut party, second.into(), 42, y, 0.);
        party.walk_to(second.into(), 1., y);
        on_tank(&mut party, second.into(), 42);
        party.swing(1, second.into(), 9, 42);
        party.tick(second.into());
        for (assists, now, _) in helpers(&mut party, second.into()) {
            assert!(assists && now == episode, "{second}");
        }
    }
    put(&mut party, 12, 42, 46., 0.);
    party.swing(1, 12, 9, 42);
    party.tick(12);
    assert!(helpers(&mut party, 12).iter().all(|(assists, ..)| !assists));
}

#[test]
fn helpers_finish_a_runner_while_the_tank_holds_the_other_attacker() {
    let mut party = arrival();
    party.swing(1, 2, 9, 42);
    party.tick(2);
    put(&mut party, 3, 45, 0., 0.);
    aim(&mut party, 1, 3, 45, 2);
    for i in 0..3 {
        party.event(
            i,
            3,
            WorldEvent::HealthPercent {
                spawn_id: 42,
                percent: 20,
            },
        );
    }
    let mut chased = 0;
    for second in 3..12_u16 {
        put(&mut party, second.into(), 42, f32::from(second) * 6., 6.);
        on_tank(&mut party, second.into(), 45);
        party.tick(second.into());
        for (assists, _, intent) in helpers(&mut party, second.into()) {
            assert!(assists);
            // The last blow on the group counts as an attack for 5 s.
            if second > 6 {
                assert!(fights(&intent, 42), "{second} {intent:?}");
                chased += 1;
            }
        }
    }
    assert_eq!(chased, 10);
}

// Two creatures stand in the circle, one beside each helper, and every
// member knows that they are hostile. Nobody has touched them.
pub(super) fn standing() -> Party {
    use eq_client_core::combat::{CombatAnswer, CombatRequest, CombatRequestStatus, Consideration};
    let mut party = Party::setup(Some(&mut camp_floor()));
    for (second, id, y) in [(0, 42, 9.), (1, 45, -5.)] {
        put(&mut party, second, id, y, 0.);
        for slot in 0..3 {
            let step = decision(&mut party, slot, second);
            let revision = party.slots[slot].host.world.spawn(id).unwrap().revision;
            let mut intent = AgentIntent::default();
            intent.combat.target = Some(eq_client_agent::TargetAction::Consider {
                spawn_id: id,
                revision,
            });
            let reply = AgentActionReply {
                agent_id: step.agent_id,
                session_id: step.session_id,
                control_epoch: step.control_epoch,
                tick_id: step.tick_id,
                policy_version: 1,
                intent,
            };
            let now = party.start + Duration::from_secs(second);
            let host = &mut party.slots[slot].host;
            assert!(host.apply_reply(now, reply, &mut party.output));
            party.event(
                slot,
                second,
                WorldEvent::CombatAnswer(Admitted {
                    session_id: 7,
                    event: CombatAnswer::Request {
                        request: CombatRequest::Consider { target_id: id },
                        status: CombatRequestStatus::Sent,
                    },
                }),
            );
            party.event(
                slot,
                second,
                WorldEvent::Consideration(Consideration {
                    target_id: id,
                    faction: 7,
                    color: eq_client_agent::ConColor::Blue,
                    hit_points: None,
                }),
            );
        }
    }
    party
}

pub(super) fn choices(party: &mut Party, second: u64) -> [Vec<u16>; 3] {
    [0, 1, 2].map(|slot| {
        let step = decision(party, slot, second);
        let nearby = step.obs.nearby.iter();
        let mut open: Vec<_> = nearby
            .filter(|a| a.combat.goal_authorized)
            .map(|a| a.spawn_id)
            .collect();
        open.sort_unstable();
        open
    })
}

#[test]
fn only_the_tank_opens_a_fight_with_creatures_standing_in_camp() {
    let mut party = standing();
    party.tick(2);
    assert_eq!(choices(&mut party, 2), [vec![], vec![42, 45], vec![]]);
    // A creature that hits a helper is fair game for all of them at once.
    party.incoming(3, 45);
    party.tick(3);
    assert_eq!(
        choices(&mut party, 3),
        [vec![45], vec![42, 45], vec![45]],
        "the other one stays the tank's"
    );
    // A long fight must not close while a helper keeps hitting.
    for second in 4..20 {
        let blow = Damage {
            source_id: 9,
            target_id: 45,
            kind: 4,
            spell_id: None,
            outcome: DamageOutcome::Hit(1),
            push: None,
        };
        party.event(2, second, WorldEvent::Damage(blow));
        party.tick(second);
        assert_eq!(choices(&mut party, second)[2], [45], "{second}");
    }
}

#[test]
fn the_group_still_fights_when_its_tank_is_dead() {
    let mut party = standing();
    party.tick(2);
    assert_eq!(choices(&mut party, 2)[2], Vec::<u16>::new());
    party.event(
        1,
        3,
        WorldEvent::Death(eq_client_core::Death {
            spawn_id: 9,
            killer_id: 42,
            corpse_id: 9,
            bind_zone_id: 0,
            killing_blow: None,
            corpse_name: None,
        }),
    );
    party.tick(3);
    for slot in [0, 2] {
        let step = decision(&mut party, slot, 3);
        let nearby = step.obs.nearby.iter();
        assert_eq!(nearby.filter(|a| a.combat.goal_authorized).count(), 2);
        assert!(fights(&HeuristicMeleePolicy::default().decide(&step), 42));
    }
}

#[test]
fn a_helper_hit_before_the_first_swing_can_defend_immediately() {
    let mut party = arrival();
    party.swing(2, 2, 42, 9);
    assert_eq!(party.tick(2), Phase::Hold);
    let helper = decision(&mut party, 2, 2);
    assert!(matches!(
        helper.obs.goal,
        GoalDirective::AssistMember {
            member_spawn_id: 44,
            ..
        }
    ));
    assert!(helper.obs.target.as_ref().unwrap().combat.goal_authorized);
}

#[test]
fn a_late_helper_times_the_fight_from_its_own_first_sighting() {
    let mut party = standing();
    party.swing(2, 3, 42, 43);
    party.tick(3);
    party.tick(6);
    assert!(matches!(
        decision(&mut party, 2, 6).obs.goal,
        GoalDirective::HoldCamp { .. }
    ));
    party.tick(7);
    assert!(matches!(
        decision(&mut party, 2, 7).obs.goal,
        GoalDirective::AssistMember { .. }
    ));
    assert!(matches!(
        decision(&mut party, 0, 7).obs.goal,
        GoalDirective::HoldCamp { .. }
    ));
}

// The tank is stunned or left behind after its first swing. The second
// helper keeps hitting, and the first only sees the creature.
fn alone(party: &mut Party, second: u64) -> [(bool, u64, AgentIntent); 2] {
    party.event(
        2,
        second,
        WorldEvent::Damage(Damage {
            source_id: 9,
            target_id: 42,
            kind: 4,
            spell_id: None,
            outcome: DamageOutcome::Hit(1),
            push: None,
        }),
    );
    party.tick(second);
    helpers(party, second)
}

#[test]
fn a_helper_finishes_its_fight_when_the_tank_stops_swinging() {
    let mut party = arrival();
    party.swing(1, 2, 9, 42);
    party.tick(2);
    for second in 3..20 {
        let [_, (assists, _, intent)] = alone(&mut party, second);
        assert!(assists && fights(&intent, 42), "{second} {intent:?}");
    }
    // Once nobody fights any more, the assist ends although the creature
    // still stands in the circle.
    party.tick(40);
    assert!(helpers(&mut party, 40).iter().all(|(assists, ..)| !assists));
}

#[test]
fn helpers_finish_a_lone_runner_that_the_tank_cannot_reach() {
    let mut party = arrival();
    party.swing(1, 2, 9, 42);
    party.tick(2);
    for i in 0..3 {
        party.event(
            i,
            3,
            WorldEvent::HealthPercent {
                spawn_id: 42,
                percent: 15,
            },
        );
    }
    for second in 3..14_u16 {
        put(
            &mut party,
            second.into(),
            42,
            2. + f32::from(second) * 2.5,
            2.5,
        );
        for (assists, _, intent) in alone(&mut party, second.into()) {
            assert!(assists && fights(&intent, 42), "{second} {intent:?}");
        }
    }
}

#[test]
fn a_blow_on_the_tank_hands_over_a_pulled_creature_before_its_first_swing() {
    let mut party = arrival();
    on_tank(&mut party, 2, 42);
    party.tick(2);
    party.tick(3);
    for (assists, _, intent) in helpers(&mut party, 3) {
        assert!(assists && fights(&intent, 42), "{intent:?}");
    }
}

#[test]
fn a_healer_never_takes_up_the_tanks_opponent() {
    let mut party = arrival();
    let mut plan: serde_json::Value =
        serde_json::from_str(include_str!("../../../examples/camp.json")).unwrap();
    plan["roles"][2] = "healer".into();
    party.plan = serde_json::from_value(plan).unwrap();
    party.swing(1, 2, 9, 42);
    party.tick(2);
    let [(puller, ..), (healer, ..)] = helpers(&mut party, 2);
    assert!(puller && !healer);
}

#[test]
fn helpers_stay_at_camp_when_the_tank_fights_outside() {
    let mut party = standing();
    // The creature stands in the circle, the tank swings from outside.
    put(&mut party, 2, 44, 46., 0.);
    party.swing(1, 2, 9, 42);
    party.tick(2);
    assert!(helpers(&mut party, 2).iter().all(|(assists, ..)| !assists));
}

fn wide_camp() -> Party {
    let mut args = planned();
    let mut plan: serde_json::Value =
        serde_json::from_str(include_str!("../../../examples/camp.json")).unwrap();
    plan["radius"] = serde_json::json!(60);
    args.camp_plan = Some(serde_json::from_value(plan).unwrap());
    Party::with_plan(Some(&mut camp_floor()), args, &[2], 1)
}

#[test]
fn a_group_health_drop_without_visible_blows_prompts_only_the_observer_after_four_seconds() {
    let mut party = wide_camp();
    // Both are in camp, but fifty-four units apart. No damage events arrive.
    put(&mut party, 1, 44, 56., 0.);
    for (second, percent) in [(2, 90), (3, 95), (7, 95), (8, 92), (11, 87), (12, 87)] {
        party.event(
            2,
            second,
            WorldEvent::HealthPercent {
                spawn_id: 44,
                percent,
            },
        );
        party.tick(second);
        assert!(!matches!(
            party.slots[0].host.camp_phase,
            Some(Phase::Assist(..))
        ));
        let step = decision(&mut party, 2, second);
        let asks = matches!(step.obs.goal, GoalDirective::AssistMember { .. });
        assert_eq!(asks, second == 12, "second {second}");
        if asks {
            let intent = HeuristicMeleePolicy::default().decide(&step);
            assert!(matches!(
                intent.combat.target,
                Some(eq_client_agent::TargetAction::Assist {
                    member_spawn_id: 44,
                    ..
                })
            ));
        }
    }
    party.tick(18);
    assert!(!matches!(
        decision(&mut party, 2, 18).obs.goal,
        GoalDirective::AssistMember { .. }
    ));
}

#[test]
fn leaving_the_circle_cancels_a_group_health_watch() {
    let mut party = wide_camp();
    for (second, percent) in [(2, 100), (3, 90), (4, 80), (5, 80), (10, 80)] {
        put(
            &mut party,
            second,
            44,
            if second == 4 { 70. } else { 56. },
            0.,
        );
        party.event(
            2,
            second,
            WorldEvent::HealthPercent {
                spawn_id: 44,
                percent,
            },
        );
        party.tick(second);
        assert!(!matches!(
            decision(&mut party, 2, second).obs.goal,
            GoalDirective::AssistMember { .. }
        ));
    }
}

#[test]
fn nearby_poison_ticks_without_blows_do_not_start_an_assist() {
    let mut party = standing();
    put(&mut party, 2, 44, 12., 0.);
    for (second, percent) in [(2, 100), (5, 95), (9, 90), (12, 85), (18, 80)] {
        for slot in [0, 2] {
            party.event(
                slot,
                second,
                WorldEvent::HealthPercent {
                    spawn_id: 44,
                    percent,
                },
            );
        }
        party.tick(second);
        assert!(helpers(&mut party, second).iter().all(|(asks, ..)| !asks));
    }
}

#[test]
fn a_helper_that_comes_closer_keeps_its_request_until_it_can_see_a_blow() {
    let mut party = wide_camp();
    for (second, percent) in [(2, 100), (3, 90), (7, 90), (8, 80), (13, 80)] {
        put(
            &mut party,
            second,
            44,
            if second < 8 { 56. } else { 40. },
            0.,
        );
        party.event(
            2,
            second,
            WorldEvent::HealthPercent {
                spawn_id: 44,
                percent,
            },
        );
        party.tick(second);
        let asks = matches!(
            decision(&mut party, 2, second).obs.goal,
            GoalDirective::AssistMember { .. }
        );
        // The drop up close starts no second request.
        assert_eq!(asks, matches!(second, 7 | 8), "second {second}");
    }
}
