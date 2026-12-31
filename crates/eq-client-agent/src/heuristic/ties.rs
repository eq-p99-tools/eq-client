//! Target priority is independent of the order of nearby actors.
use super::*;

fn scene() -> (Obs, ActorObs) {
    let mut obs = tests::input().obs;
    let mut npc = obs.target.take().unwrap();
    npc.combat.hitting_group_member = None;
    npc.combat.is_hitting_me = true;
    obs.nearby.clear();
    obs.events.clear();
    (obs, npc)
}

fn choice(obs: &Obs) -> u16 {
    ranked(obs, current_role(obs).unwrap())
}

fn ranked(obs: &Obs, role: Role) -> u16 {
    opponent(obs, role, None, &HeuristicMeleePolicy::default())
        .unwrap()
        .spawn_id
}

fn swing(id: u16) -> crate::AgentEvent {
    crate::AgentEvent::CombatHit {
        attacker_id: Some(8),
        defender_id: Some(id),
        damage: 0,
        is_melee: true,
        is_damage_shield: false,
    }
}

fn wounded_target(role: Role) {
    let (mut obs, mut fresh) = scene();
    let mut wounded = fresh.clone();
    wounded.hp_pct = Some(40);
    obs.target = Some(wounded);
    fresh.spawn_id = 92;
    fresh.hp_pct = Some(100);
    obs.nearby.push(fresh);
    for distance in [3.9, 1.] {
        obs.nearby[0].distance = distance;
        assert_eq!(ranked(&obs, role), 91);
    }
    obs.target.as_mut().unwrap().combat.goal_authorized = false;
    assert_eq!(ranked(&obs, role), 92);
}

#[test]
fn tank_keeps_a_wounded_opponent_over_a_closer_fresh_attacker() {
    wounded_target(Role::MainTank);
}

#[test]
fn helper_keeps_a_wounded_opponent_without_an_assist_answer() {
    wounded_target(Role::MeleeDps);
}

#[test]
fn tank_leaves_a_wounded_opponent_to_protect_a_group_member() {
    let (mut obs, mut add) = scene();
    let mut wounded = add.clone();
    wounded.hp_pct = Some(40);
    obs.target = Some(wounded);
    add.spawn_id = 92;
    add.distance = 9.;
    add.combat.is_hitting_me = false;
    add.combat.hitting_group_member = Some(8);
    obs.nearby.push(add);
    assert_eq!(ranked(&obs, Role::MainTank), 92);
}

#[test]
fn a_helper_keeps_its_target_when_the_tank_switches_at_the_same_rank() {
    let mut step = tests::input();
    let (mut obs, mut npc) = scene();
    obs.target = Some(npc.clone());
    npc.spawn_id = 92;
    obs.nearby.push(npc);
    obs.events.extend([swing(91), swing(92)]);
    step.obs = obs;
    let intent = HeuristicMeleePolicy::default().decide(&step);
    assert_eq!(intent.combat.target, None);
    assert!(matches!(
        intent.locomotion,
        Motion::StickTarget { spawn_id: 91, .. }
    ));
}

#[test]
fn a_new_choice_uses_both_inclusive_limits_before_spawn_id() {
    for (distance, health, expected) in [
        (6., 79, 90),
        (6.01, 79, 91),
        (6., 80, 91),
        (6., 69, 90),
        (30., 68, 90),
    ] {
        let (mut obs, mut npc) = scene();
        npc.combat.in_melee_range = false;
        obs.nearby.push(npc.clone());
        npc.spawn_id = 90;
        npc.hp_pct = Some(health);
        npc.distance = distance;
        obs.nearby.push(npc);
        assert_eq!(choice(&obs), expected, "{distance}, {health}");
        obs.nearby.reverse();
        assert_eq!(choice(&obs), expected, "{distance}, {health}");
    }
}

#[test]
fn reach_beats_lower_health_but_the_tanks_opponent_beats_reach() {
    let (mut obs, mut npc) = scene();
    npc.combat.in_melee_range = true;
    obs.nearby.push(npc.clone());
    npc.spawn_id = 92;
    npc.hp_pct = Some(35);
    npc.distance = 34.;
    npc.combat.in_melee_range = false;
    obs.nearby.push(npc);
    assert_eq!(choice(&obs), 91);
    obs.events.push(swing(92));
    assert_eq!(choice(&obs), 92);
}

#[test]
fn the_last_visible_tank_swing_beats_a_victim_and_the_victim_beats_health() {
    let (mut obs, mut npc) = scene();
    obs.nearby.push(npc.clone());
    npc.spawn_id = 92;
    npc.distance = 5.;
    npc.hp_pct = Some(77);
    npc.combat.is_hitting_me = false;
    npc.combat.hitting_group_member = Some(8);
    obs.nearby.push(npc.clone());
    npc.spawn_id = 93;
    npc.distance = 6.;
    npc.hp_pct = Some(79);
    npc.combat.hitting_group_member = None;
    obs.nearby.push(npc);
    assert_eq!(choice(&obs), 92);
    obs.events.extend([swing(91), swing(93)]);
    assert_eq!(choice(&obs), 93);
    obs.nearby.reverse();
    assert_eq!(choice(&obs), 93);
    obs.nearby[0].combat.goal_authorized = false;
    assert_ne!(choice(&obs), 93);
}

#[test]
fn health_and_distance_limits_do_not_chain_or_cross_ranks() {
    let (mut obs, mut npc) = scene();
    npc.combat.in_melee_range = false;
    for (id, hp, distance) in [(91, 60, 9.), (90, 65, 10.5), (89, 70, 1.), (88, 64, 12.)] {
        npc.spawn_id = id;
        npc.hp_pct = Some(hp);
        npc.distance = distance;
        obs.nearby.push(npc.clone());
    }
    // Health excludes 89 before distance is measured. 88 is close to
    // 90 but too far from 91, the nearest remaining opponent.
    assert_eq!(choice(&obs), 90);
    obs.nearby.reverse();
    assert_eq!(choice(&obs), 90);
    obs.nearby[1].combat.hitting_group_member = Some(8);
    obs.nearby[1].combat.is_hitting_me = false;
    assert_eq!(ranked(&obs, Role::MainTank), 89);
}

#[test]
fn the_current_target_stays_selected_while_equal_opponents_move() {
    let (mut obs, mut npc) = scene();
    obs.target = Some(npc.clone());
    npc.spawn_id = 92;
    obs.nearby.push(npc);
    for d in [3.9, 4.1, 2., 6., 3.99] {
        obs.nearby[0].distance = d;
        obs.events.push(swing(92));
        assert_eq!(choice(&obs), 91);
    }
}

#[test]
fn unknown_health_only_competes_when_all_remaining_health_is_unknown() {
    let (mut obs, mut npc) = scene();
    obs.nearby.push(npc.clone());
    npc.hp_pct = None;
    npc.spawn_id = 90;
    npc.distance = 3.;
    obs.nearby.push(npc);
    assert_eq!(choice(&obs), 91);
    obs.nearby[0].hp_pct = None;
    assert_eq!(choice(&obs), 90);
    obs.nearby[0].distance = 0.5;
    assert_eq!(choice(&obs), 91);
}

#[test]
fn losing_the_assist_binding_removes_the_tank_preference() {
    let (mut obs, mut npc) = scene();
    obs.nearby.push(npc.clone());
    npc.spawn_id = 92;
    npc.distance = 5.;
    obs.nearby.push(npc);
    obs.events.push(swing(92));
    assert_eq!(choice(&obs), 92);
    obs.group.clear();
    assert_eq!(tank_choice(&obs), None);
}

#[test]
fn a_runner_outranks_a_confirmed_assist() {
    let (mut obs, mut npc) = scene();
    let assist = AssistSelection {
        member: (8, 3),
        target: key(&npc),
    };
    obs.target = Some(npc.clone());
    npc.spawn_id = 92;
    npc.combat.is_hitting_me = false;
    npc.hp_pct = Some(25);
    npc.pos = [0., 4., 0.];
    npc.vel = [0., 2., 0.];
    obs.nearby.push(npc);
    let chosen = opponent(
        &obs,
        Role::MeleeDps,
        Some(assist),
        &HeuristicMeleePolicy::default(),
    )
    .unwrap();
    assert_eq!(chosen.spawn_id, 92);
}

#[test]
fn a_quiet_root_only_changes_the_builtin_choice_during_another_fight() {
    let (mut obs, mut other) = scene();
    let caught = key(&other);
    obs.target = Some(other.clone());
    other.spawn_id = 92;
    obs.nearby.push(other);
    let mut policy = HeuristicMeleePolicy::default();
    policy.roots.insert(caught);
    let choose = |policy: &HeuristicMeleePolicy, obs: &Obs| {
        opponent(obs, Role::MeleeDps, None, policy)
            .unwrap()
            .spawn_id
    };
    assert_eq!(choose(&policy, &obs), 92);
    assert!(eligible(&obs, obs.target.as_ref().unwrap()));
    assert!(matches!(
        policy.pick(&obs, &obs.nearby[0]),
        Target::Select { spawn_id: 92, .. }
    ));
    obs.nearby[0].combat.is_hitting_me = false;
    assert_eq!(choose(&policy, &obs), 91);
    obs.nearby.clear();
    assert_eq!(choose(&policy, &obs), 91);
}

#[test]
fn a_runner_caught_by_root_is_still_finished_before_the_other_attacker() {
    let (mut obs, mut runner) = scene();
    obs.target = Some(runner.clone());
    runner.spawn_id = 92;
    runner.combat.is_hitting_me = false;
    runner.vel = [0.; 3];
    let mut policy = HeuristicMeleePolicy::default();
    policy.roots.insert(key(&runner));
    obs.nearby.push(runner);
    // It was healthy when the root landed, and can't show that it would run.
    for (hp, chosen) in [(26, 91), (25, 92)] {
        obs.nearby[0].hp_pct = Some(hp);
        assert_eq!(
            opponent(&obs, Role::MeleeDps, None, &policy)
                .unwrap()
                .spawn_id,
            chosen
        );
    }
}
