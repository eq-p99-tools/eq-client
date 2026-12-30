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
    opponent(obs, current_role(obs).unwrap(), None)
        .unwrap()
        .spawn_id
}

fn swing(id: u16) -> crate::AgentEvent {
    crate::AgentEvent::CombatHit {
        attacker_id: Some(8),
        defender_id: Some(id),
        damage: 0,
        is_melee: true,
    }
}

#[test]
fn present_target_wins_exactly_through_both_inclusive_limits() {
    for (distance, health, expected) in [
        (6., 79, 92),
        (6.01, 79, 91),
        (6., 80, 91),
        (6., 69, 92),
        (6., 68, 91),
    ] {
        let (mut obs, mut current) = scene();
        obs.nearby.push(current.clone());
        obs.events.push(swing(91));
        current.spawn_id = 92;
        current.hp_pct = Some(health);
        current.distance = distance;
        obs.target = Some(current);
        assert_eq!(choice(&obs), expected, "{distance}, {health}");
    }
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
fn health_then_distance_then_spawn_id_break_the_remaining_ties() {
    let (mut obs, mut npc) = scene();
    obs.nearby.push(npc.clone());
    npc.spawn_id = 90;
    npc.distance = 5.;
    npc.hp_pct = Some(73);
    obs.nearby.push(npc);
    assert_eq!(choice(&obs), 90);
    obs.nearby[1].hp_pct = Some(74);
    assert_eq!(choice(&obs), 91);
    obs.nearby[1].distance = 4.;
    assert_eq!(choice(&obs), 90);
    obs.nearby.reverse();
    assert_eq!(choice(&obs), 90);
}

#[test]
fn ties_do_not_chain_or_cross_ranks() {
    let (mut obs, mut npc) = scene();
    obs.nearby.push(npc.clone());
    npc.spawn_id = 92;
    npc.distance = 5.5;
    npc.hp_pct = Some(71);
    obs.nearby.push(npc.clone());
    npc.spawn_id = 93;
    npc.distance = 7.;
    npc.hp_pct = Some(68);
    obs.target = Some(npc);
    assert_eq!(choice(&obs), 92);
    obs.nearby.reverse();
    assert_eq!(choice(&obs), 92);
    obs.nearby[1].combat.hitting_group_member = Some(8);
    obs.nearby[1].combat.is_hitting_me = false;
    assert_eq!(opponent(&obs, Role::MainTank, None).unwrap().spawn_id, 91);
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
fn unknown_health_is_only_tied_with_unknown_health() {
    let (mut obs, mut npc) = scene();
    obs.nearby.push(npc.clone());
    npc.hp_pct = None;
    npc.spawn_id = 92;
    npc.distance = 5.;
    obs.target = Some(npc);
    assert_eq!(choice(&obs), 91);
    obs.nearby[0].hp_pct = None;
    assert_eq!(choice(&obs), 92);
}

#[test]
fn equally_near_references_use_the_lowest_id_whichever_is_listed_first() {
    let (mut obs, mut npc) = scene();
    obs.nearby.push(npc.clone());
    npc.spawn_id = 92;
    npc.hp_pct = Some(90);
    obs.nearby.push(npc.clone());
    npc.distance = 5.;
    npc.spawn_id = 93;
    obs.target = Some(npc);
    for _ in 0..2 {
        assert_eq!(choice(&obs), 91);
        obs.nearby.reverse();
    }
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
    let chosen = opponent(&obs, Role::MeleeDps, Some(assist)).unwrap();
    assert_eq!(chosen.spawn_id, 92);
}
