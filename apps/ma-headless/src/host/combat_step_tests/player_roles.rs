use super::*;
use handover::{decision, put};
use retreat::line_at;

fn group(puller: bool, hard: bool) -> Party {
    let mut args = planned();
    let mut plan: serde_json::Value =
        serde_json::from_str(include_str!("../../../examples/camp.json")).unwrap();
    plan["players"] = serde_json::json!(["Guest"]);
    plan["essential_players"] = plan["players"].clone();
    plan["spawns"][0]["hard"] = hard.into();
    if puller {
        plan["roles"][0] = "melee-dps".into();
        plan["puller_player"] = "guest".into();
    } else {
        plan["healer_player"] = "guest".into();
    }
    args.camp_plan = Some(serde_json::from_value(plan).unwrap());
    let mut p = Party::with_plan(Some(&mut camp_floor()), args, &[2], 1);
    for i in 0..3 {
        p.slots[i].host.until = Some(p.start + Duration::from_secs(1000));
        roster(&mut p, i, 0, true);
        let mut guest = attacker();
        guest.name = "Guest".into();
        guest.spawn_id = 91;
        guest.class = Some(2);
        guest.kind = SpawnKind::Player;
        p.event(i, 0, WorldEvent::Spawns(vec![guest]));
        hp(&mut p, i, 0, 91, 100);
    }
    p
}

fn roster(p: &mut Party, i: usize, t: u64, present: bool) {
    let mut members = ["Rin", "Tarin", "Tavi"].map(String::from).to_vec();
    if present {
        members.push("Guest".into());
    }
    p.event(
        i,
        t,
        WorldEvent::Group(eq_client_core::group::GroupUpdate::Members {
            leader: "Rin".into(),
            members,
        }),
    );
}

fn hp(p: &mut Party, i: usize, t: u64, spawn_id: u16, percent: u8) {
    p.event(i, t, WorldEvent::HealthPercent { spawn_id, percent });
}

fn say(p: &mut Party, t: u64) -> Vec<String> {
    p.slots[0]
        .host
        .plan_line(&p.plan, p.start + Duration::from_secs(t), false);
    roles::lines(p, 0)
}

#[test]
fn only_ready_ends_low_mana_and_only_the_puller_prompts() {
    let mut p = group(false, false);
    for i in 0..3 {
        line_at(&mut p, i, "Guest", "lom", 0);
    }
    assert_eq!(p.tick(0), Phase::Hold);
    assert_eq!(say(&mut p, 0), ["pulling"]);
    for t in [89, 90, 269, 270] {
        assert_eq!(p.retry(t), Phase::Hold);
        let lines = say(&mut p, t);
        assert_eq!(lines.contains(&"ready?".into()), t == 90 || t == 270);
        p.slots[2]
            .host
            .plan_line(&p.plan, p.start + Duration::from_secs(t), false);
        assert_eq!(roles::lines(&p, 2), Vec::<String>::new());
    }
    line_at(&mut p, 0, "Guest", "back", 271);
    assert_eq!(p.retry(271), Phase::Hold);
    line_at(&mut p, 0, "Guest", "ready", 272);
    assert!(matches!(p.retry(272), Phase::WalkOut(_)));
}

#[test]
fn hard_or_crowded_requires_a_recent_answer() {
    for hard in [true, false] {
        let mut p = group(false, hard);
        if !hard {
            for id in [61, 62] {
                let mut add = attacker();
                add.spawn_id = id;
                add.position.x = 30.;
                add.position.y = 75.;
                p.event(0, 0, WorldEvent::Spawns(vec![add]));
            }
        }
        assert_eq!(p.tick(0), Phase::Hold);
        say(&mut p, 0);
        assert_eq!(p.retry(10), Phase::Hold);
        assert_eq!(say(&mut p, 10), ["ready?"]);
        assert_eq!(p.retry(30), Phase::Hold);
        assert_eq!(say(&mut p, 30), Vec::<String>::new());
        line_at(&mut p, 0, "Guest", "ready", 31);
        assert!(matches!(p.retry(131), Phase::WalkOut(_)));
    }
}

#[test]
fn rejoined_healer_must_answer_even_for_an_easy_pull() {
    let mut p = group(false, false);
    assert!(matches!(p.tick(0), Phase::WalkOut(_)));
    roster(&mut p, 0, 1, false);
    assert_eq!(p.tick(1), Phase::Hold);
    roster(&mut p, 0, 2, true);
    assert_eq!(p.retry(20), Phase::Hold);
    line_at(&mut p, 0, "Guest", "ready", 21);
    assert!(matches!(p.retry(21), Phase::WalkOut(_)));
}

#[test]
fn missing_healer_raises_only_the_health_threshold() {
    for died in [true, false] {
        let mut p = group(false, false);
        for id in [9, 44, 90] {
            hp(&mut p, 0, 1, id, 50);
        }
        for id in 50..56 {
            let mut npc = attacker();
            npc.spawn_id = id;
            p.event(0, 1, WorldEvent::Spawns(vec![npc]));
            p.swing(0, 1, id, 9);
        }
        if died {
            p.event(0, 1, roles::death(91));
        } else {
            roster(&mut p, 0, 1, false);
        }
        let escape = Phase::Escape([8., -25., 4.]);
        assert_ne!(p.tick(1), escape);
        hp(&mut p, 0, 2, 44, 49);
        assert_eq!(p.tick(2), escape);
    }
}

fn far(distance: f32, percent: u8) -> Party {
    let mut p = group(true, false);
    put(&mut p, 0, 91, 2. + distance, 0.);
    put(&mut p, 0, 42, 2. + distance, 0.);
    for i in 0..3 {
        hp(&mut p, i, 0, 91, percent);
        p.swing(i, 0, 42, 91);
    }
    p
}

#[test]
fn no_agent_takes_over_or_runs_to_a_stationary_person() {
    let mut p = far(100., 100);
    for i in 0..3 {
        line_at(&mut p, i, "Guest", "inc a patrol", 0);
    }
    for t in [0, 5, 20, 61] {
        for i in 0..3 {
            p.swing(i, t, 42, 91);
        }
        assert_eq!(p.snapshot(t), [false; 3]);
        assert_eq!(p.tick(t), Phase::Hold);
    }
}

#[test]
fn help_must_come_from_the_puller() {
    let mut p = far(100., 100);
    assert_eq!(p.snapshot(0), [false; 3]);
    line_at(&mut p, 1, "Guest", "help?", 1);
    line_at(&mut p, 2, "Tarin", "help", 1);
    assert_eq!(p.snapshot(1), [false; 3]);
    p.step(1);
    assert!(
        p.slots
            .iter()
            .all(|s| s.host.camp_phase == Some(Phase::Hold))
    );
    for i in 0..3 {
        line_at(&mut p, i, "Guest", "help!", 2);
    }
    p.step(2);
    for s in &p.slots {
        assert!(matches!(s.host.camp_phase, Some(Phase::WalkOut(_))));
    }
}

#[test]
fn rescue_requires_both_low_health_and_proximity() {
    for (distance, percent, help) in [(100., 25, true), (300., 25, false), (100., 30, false)] {
        let mut p = far(distance, percent);
        p.step(0);
        for s in &p.slots {
            assert_eq!(matches!(s.host.camp_phase, Some(Phase::WalkOut(_))), help);
        }
    }
}

#[test]
fn a_mana_hold_allows_defense_and_survives_it() {
    let mut p = group(false, false);
    line_at(&mut p, 0, "Guest", "lom", 0);
    assert_eq!(p.tick(0), Phase::Hold);
    p.arrive(1, 45);
    p.swing(0, 1, 45, 9);
    assert!(matches!(p.tick(1), Phase::Assist(44, _) | Phase::Hold));
    let step = decision(&mut p, 0, 1);
    assert!(
        step.obs
            .nearby
            .iter()
            .chain(&step.obs.target)
            .any(|a| a.spawn_id == 45 && a.combat.goal_authorized)
    );
    p.event(0, 2, WorldEvent::Despawn(45));
    p.tick(99);
    assert_eq!(p.retry(100), Phase::Hold);
}

#[test]
fn a_visible_pull_stays_held_until_arrival_or_help() {
    for help in [false, true] {
        let mut p = far(40., 100);
        for t in [0, 5, 20, 61] {
            for i in 0..3 {
                p.swing(i, t, 42, 91);
            }
            assert!(
                p.slots[1]
                    .host
                    .camp_threats(p.start + Duration::from_secs(t))
                    .any(|x| x == (42, 91))
            );
            assert_eq!(p.snapshot(t), [false; 3]);
        }
        if help {
            line_at(&mut p, 1, "Guest", "help", 62);
        } else {
            p.arrive(62, 42);
        }
        assert!(p.snapshot(62)[1]);
    }
}

#[test]
fn watch_expires_without_sending_the_tank_out() {
    let mut p = far(100., 100);
    hp(&mut p, 1, 1, 9, 20);
    line_at(&mut p, 1, "Guest", "inc", 1);
    for t in [2, 60, 61] {
        p.tick(t);
        let step = decision(&mut p, 1, t);
        assert_eq!(matches!(step.obs.goal, GoalDirective::Rest { .. }), t == 61);
        assert!(!step.obs.goal_has_live_target);
    }
}

#[test]
fn a_low_or_absent_healer_prevents_departure_but_sitting_does_not() {
    let mut p = group(false, false);
    hp(&mut p, 0, 0, 91, 10);
    assert_eq!(p.tick(0), Phase::Hold);
    hp(&mut p, 0, 1, 91, 100);
    p.event(
        0,
        1,
        WorldEvent::Posture {
            spawn_id: 91,
            posture: PostureState::Sitting,
        },
    );
    assert!(matches!(p.retry(1), Phase::WalkOut(_)));
    line_at(&mut p, 0, "Guest", "oom", 2);
    assert_eq!(p.tick(2), Phase::Hold);
}

#[test]
fn hard_check_expires_at_two_minutes_and_questions_wait_five() {
    let mut p = group(false, true);
    line_at(&mut p, 0, "Guest", "ready", 0);
    assert_eq!(p.retry(121), Phase::Hold);
    assert_eq!(say(&mut p, 121), ["pulling"]);
    for t in [131, 311, 430, 431] {
        assert_eq!(p.retry(t), Phase::Hold);
        assert_eq!(
            say(&mut p, t).contains(&"ready?".into()),
            t == 131 || t == 431
        );
    }
}

#[test]
fn a_dead_healer_counts_toward_two_deaths() {
    let mut p = group(false, false);
    p.swing(0, 1, 42, 9);
    p.event(0, 1, roles::death(91));
    assert!(!matches!(p.tick(1), Phase::Escape(_)));
    p.event(0, 2, roles::death(90));
    assert!(matches!(p.tick(2), Phase::Escape(_)));
}
