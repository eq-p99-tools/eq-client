//! Exercise each client's observation and the ordinary melee policy.
use super::*;
use eq_client_agent::Ability;

fn arrival() -> Party {
    let mut party = Party::setup(Some(&mut camp_floor()));
    for i in [0, 2] {
        let mut tank = attacker();
        tank.spawn_id = 44;
        tank.kind = SpawnKind::Player;
        tank.name = "Tarin".into();
        party.event(
            i,
            1,
            WorldEvent::Group(eq_client_core::group::GroupUpdate::Members {
                leader: "Tarin".into(),
                members: vec!["Rin".into(), "Tarin".into()],
            }),
        );
        party.event(i, 1, WorldEvent::Spawns(vec![tank]));
    }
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
    party.pull.tag = Some((42, party.slots[0].host.world.spawn(42).unwrap().revision));
    party.incoming(1, 42);
    assert_eq!(party.tick(1), Phase::Hold);
    party
}

fn decision(party: &mut Party, slot: usize, second: u64) -> AgentStepInput {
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
    party.event(1, 4, WorldEvent::Despawn(42));
    assert_eq!(party.tick(4), Phase::Hold);
}

#[test]
fn a_lost_roster_binding_or_a_different_tank_target_ends_the_assist() {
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
        GoalDirective::HoldCamp { .. }
    ));
}

#[test]
fn a_tank_that_cannot_swing_releases_at_four_seconds_without_an_assist() {
    let mut party = arrival();
    party.incoming(4, 42);
    party.tick(4);
    wait_for_tank(decision(&mut party, 0, 4));
    wait_for_tank(decision(&mut party, 2, 4));
    assert_eq!(party.tick(5), Phase::Hold);
    for i in [0, 2] {
        let step = decision(&mut party, i, 5);
        assert!(matches!(step.obs.goal, GoalDirective::HoldCamp { .. }));
        assert!(step.obs.target.unwrap().combat.goal_authorized);
    }
}

#[test]
fn a_dead_tank_releases_both_members_on_the_next_snapshot() {
    let mut party = arrival();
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
