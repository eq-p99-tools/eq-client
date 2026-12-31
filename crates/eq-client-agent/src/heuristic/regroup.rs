//! Replay the tank's decisions, including the target change receipts.
use super::*;
use crate::{ActionOutcome, AgentEvent};

fn pair() -> AgentStepInput {
    let mut step = tests::input();
    let obs = &mut step.obs;
    obs.goal = Goal::HoldCamp {
        x: 0.,
        y: 0.,
        z: 0.,
        radius: 50.,
        role: Role::MainTank,
        filter: crate::CampFilter::default(),
    };
    obs.events.clear();
    let current = obs.target.as_mut().unwrap();
    current.combat.hitting_group_member = None;
    current.combat.is_hitting_me = true;
    current.hp_pct = Some(80);
    let mut other = current.clone();
    other.spawn_id = 92;
    other.hp_pct = Some(40);
    obs.nearby = vec![other];
    step
}

fn hit(from: u16, to: u16) -> AgentEvent {
    AgentEvent::CombatHit {
        attacker_id: Some(from),
        defender_id: Some(to),
        damage: 1,
        is_melee: true,
        is_damage_shield: false,
    }
}

fn advance(step: &mut AgentStepInput, ms: u64) {
    step.tick_id += 1;
    step.episode_reset = false;
    step.recurrent_reset = false;
    step.obs.tick_ms += ms;
    step.obs.events.clear();
    step.obs.action_outcomes.clear();
}

fn confirm(step: &mut AgentStepInput) {
    let origin_tick_id = step.tick_id;
    advance(step, 100);
    std::mem::swap(step.obs.target.as_mut().unwrap(), &mut step.obs.nearby[0]);
    step.obs.action_outcomes.push(ActionOutcome {
        origin_tick_id,
        head: ActionHead::Target,
        stage: Stage::Confirmed(ConfirmationKind::TargetChanged),
    });
}

fn select(id: u16) -> Target {
    Target::Select {
        spawn_id: id,
        revision: 12,
    }
}

#[test]
fn tank_taunts_the_add_and_rejoins_the_helpers_once_after_each_attack() {
    let mut step = pair();
    let mut tank = HeuristicMeleePolicy::default();
    std::mem::swap(step.obs.target.as_mut().unwrap(), &mut step.obs.nearby[0]);
    for _ in 0..2 {
        let add = &mut step.obs.nearby[0];
        add.combat.is_hitting_me = false;
        add.combat.hitting_group_member = Some(8);
        step.obs.events.extend([hit(91, 8), hit(7, 92)]);
        assert_eq!(tank.decide(&step).combat.target, Some(select(91)));
        confirm(&mut step);
        assert_eq!(tank.decide(&step).combat.ability, Some(Ability::Taunt));

        // Even after two seconds the add is still attacking the helper.
        advance(&mut step, 2_100);
        assert_eq!(tank.decide(&step).combat.target, None);
        // A last hit on the helper and a switch to the tank in one beat.
        advance(&mut step, 100);
        let add = step.obs.target.as_mut().unwrap();
        add.combat.is_hitting_me = true;
        add.combat.hitting_group_member = None;
        step.obs.events.extend([hit(91, 8), hit(91, 20)]);
        assert_eq!(tank.decide(&step).combat.target, None);
        advance(&mut step, 1_999);
        assert_eq!(tank.decide(&step).combat.target, None);
        advance(&mut step, 1);
        assert_eq!(tank.decide(&step).combat.target, Some(select(92)));
        confirm(&mut step);
        assert_eq!(tank.decide(&step).combat.target, None);
        advance(&mut step, 100);
    }
}

#[test]
fn shield_damage_does_not_postpone_rejoining_but_a_new_attack_does() {
    let shield: AgentEvent = serde_json::from_value(serde_json::json!({
        "CombatHit": {"attacker_id": 92, "defender_id": 8, "damage": 3,
                      "is_melee": false, "is_damage_shield": true}
    }))
    .unwrap();
    let spell: AgentEvent = serde_json::from_value(serde_json::json!({
        "CombatHit": {"attacker_id": 92, "defender_id": 8, "damage": 3, "is_melee": false}
    }))
    .unwrap();
    for attack in [None, Some(hit(92, 8)), Some(spell)] {
        let mut step = pair();
        let mut tank = HeuristicMeleePolicy::default();
        step.obs
            .events
            .extend([hit(91, 8), hit(8, 92), shield.clone()]);
        assert_eq!(tank.decide(&step).combat.target, None);
        advance(&mut step, 1_999);
        step.obs.events.extend([hit(8, 92), shield.clone()]);
        let restarted = attack.is_some();
        step.obs.events.extend(attack);
        assert_eq!(tank.decide(&step).combat.target, None);
        advance(&mut step, 1);
        if restarted {
            assert_eq!(tank.decide(&step).combat.target, None);
            advance(&mut step, 1_998);
            assert_eq!(tank.decide(&step).combat.target, None);
            advance(&mut step, 1);
        }
        step.obs.events.extend([hit(8, 92), shield.clone()]);
        assert_eq!(tank.decide(&step).combat.target, Some(select(92)));
    }
}

#[test]
fn a_helper_on_the_current_target_keeps_the_tank_there_for_five_seconds() {
    let mut step = pair();
    let mut tank = HeuristicMeleePolicy::default();
    step.obs.events.push(hit(8, 91));
    assert_eq!(tank.decide(&step).combat.target, None);
    advance(&mut step, 4_999);
    step.obs.events.push(hit(7, 92));
    assert_eq!(tank.decide(&step).combat.target, None);
    advance(&mut step, 1);
    assert_eq!(tank.decide(&step).combat.target, Some(select(92)));
}

#[test]
fn split_helpers_use_health_then_distance_then_id_and_the_tank_stays() {
    for (hp, distance, expected) in [(46, 1., 92), (45, 1.9, 93), (45, 2., 92)] {
        let mut step = pair();
        let mut third = step.obs.nearby[0].clone();
        third.spawn_id = 93;
        third.hp_pct = Some(hp);
        third.distance = distance;
        step.obs.nearby.push(third);
        step.obs.events.extend([hit(8, 92), hit(7, 93)]);
        let mut tank = HeuristicMeleePolicy::default();
        assert_eq!(tank.decide(&step).combat.target, Some(select(expected)));
        if expected == 93 {
            step.obs.nearby.swap(0, 1);
        }
        confirm(&mut step);
        // The other helper's opponent becomes much weaker.
        step.obs.nearby[1].hp_pct = Some(10);
        for swing in [hit(7, 93), hit(8, 92), hit(7, 93)] {
            step.obs.events.push(swing);
            assert_eq!(tank.decide(&step).combat.target, None);
            advance(&mut step, 500);
        }
    }
}

#[test]
fn a_switch_needs_known_health_more_than_five_points_lower() {
    for (current, other, expected) in [
        (Some(80), Some(74), Some(select(92))),
        (Some(80), Some(75), None),
        (Some(80), Some(90), None),
        (Some(80), None, None),
        (None, Some(40), None),
    ] {
        let mut step = pair();
        step.obs.target.as_mut().unwrap().hp_pct = current;
        step.obs.nearby[0].hp_pct = other;
        step.obs.events.push(hit(8, 92));
        let intent = HeuristicMeleePolicy::default().decide(&step);
        assert_eq!(intent.combat.target, expected);
    }
}

#[test]
fn one_opponent_needs_no_switch_and_a_swing_cannot_grant_permission() {
    let mut step = pair();
    let mut tank = HeuristicMeleePolicy::default();
    let mut other = step.obs.nearby.pop().unwrap();
    step.obs.events.push(hit(8, 91));
    let action = tank.decide(&step);
    assert_eq!(action.combat.target, None);
    assert!(matches!(
        action.locomotion,
        Motion::StickTarget { spawn_id: 91, .. }
    ));
    advance(&mut step, 100);
    other.combat.goal_authorized = false;
    step.obs.nearby.push(other);
    step.obs.events.push(hit(8, 92));
    assert_eq!(tank.decide(&step).combat.target, None);
}

#[test]
fn only_each_helpers_latest_swing_counts_even_if_it_misses() {
    let mut step = pair();
    let miss = AgentEvent::CombatHit {
        attacker_id: Some(8),
        defender_id: Some(92),
        damage: 0,
        is_melee: true,
        is_damage_shield: false,
    };
    step.obs.events.extend([hit(8, 91), miss]);
    let intent = HeuristicMeleePolicy::default().decide(&step);
    assert_eq!(intent.combat.target, Some(select(92)));
}

#[test]
fn a_departed_attacker_no_longer_delays_the_return() {
    let mut step = pair();
    let mut third = step.obs.nearby[0].clone();
    third.spawn_id = 93;
    step.obs.nearby.push(third);
    let mut tank = HeuristicMeleePolicy::default();
    step.obs.events.extend([hit(8, 92), hit(93, 7)]);
    assert_eq!(tank.decide(&step).combat.target, None);
    advance(&mut step, 100);
    step.obs.nearby.pop();
    assert_eq!(tank.decide(&step).combat.target, Some(select(92)));
}

#[test]
fn a_new_session_or_reused_spawn_cannot_inherit_a_swing() {
    for reset in 0..4 {
        let mut step = pair();
        let mut tank = HeuristicMeleePolicy::default();
        step.obs.events.extend([hit(8, 92), hit(91, 7)]);
        assert_eq!(tank.decide(&step).combat.target, None);
        advance(&mut step, 2_000);
        match reset {
            0 => step.session_id += 1,
            1 => step.obs.nearby[0].revision += 1,
            2 => step.obs.group[0].revision = Some(4),
            _ => step.obs.nearby[0].posture = PostureKind::Dead,
        }
        assert_eq!(tank.decide(&step).combat.target, None);
    }
}
