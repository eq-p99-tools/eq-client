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
fn a_guest_away_after_bind_only_blocks_the_next_pull_on_request() {
    for wait in [false, true] {
        let mut p = group(false, false);
        p.plan.healer_player = None;
        p.plan.essential_players.clear();
        put(&mut p, 0, 91, 80., 0.);
        let puller = &mut p.slots[0].host;
        puller.retreat.own_death(&puller.world, p.start);
        if wait {
            line_at(&mut p, 0, "Guest", "wait", 1);
            assert_eq!(p.retry(1), Phase::Hold);
            assert!(!p.slots[0].host.retreat.bound());
            assert_eq!(p.retry(30), Phase::Hold);
            line_at(&mut p, 0, "Guest", "go", 31);
        }
        // The guest has never moved back to camp.
        assert!(matches!(p.retry(31), Phase::WalkOut(_)));
        assert!(!p.slots[0].host.retreat.bound());
    }
}

#[test]
fn a_visible_agent_or_essential_guest_must_still_return_after_bind() {
    for away in [90, 91] {
        let mut p = group(false, false);
        p.plan.healer_player = None;
        p.plan.essential_players = vec!["gUeSt".into()];
        put(&mut p, 0, away, 80., 0.);
        let puller = &mut p.slots[0].host;
        puller.retreat.own_death(&puller.world, p.start);
        assert_eq!(p.retry(1), Phase::Hold);
        assert!(p.slots[0].host.retreat.bound());
        put(&mut p, 2, away, 2., 0.);
        assert!(matches!(p.retry(2), Phase::WalkOut(_)));
        assert!(!p.slots[0].host.retreat.bound());
    }
}

#[test]
fn optional_members_hold_until_departure_even_when_out_of_sight() {
    let mut p = group(false, false);
    p.plan.healer_player = None;
    p.plan.essential_players.clear();
    line_at(&mut p, 0, "Guest", "hold", 0);
    assert_eq!(p.tick(0), Phase::Hold);
    let holder = p.slots[0].host.member_wait("hold", "Guest");
    assert_eq!(p.pull.wait_reason(), Some(holder));
    p.event(0, 1, WorldEvent::Despawn(91));
    assert!(p.slots[0].host.pulls_held(p.start, false));
    assert_eq!(p.retry(1), Phase::Hold);
    assert_eq!(p.pull.wait_reason(), Some(holder));
    roster(&mut p, 0, 2, false);
    assert!(matches!(p.retry(2), Phase::WalkOut(_)));
    assert_ne!(p.pull.wait_reason(), Some(holder));
}

#[test]
fn a_hold_survives_the_gap_before_the_pullers_roster_returns() {
    let mut p = group(false, false);
    line_at(&mut p, 0, "Guest", "hold", 0);
    let arrival = p.start + Duration::from_secs(1);
    retreat::enter_destination(&mut p, 0, arrival);
    assert!(p.slots[0].host.world.group().is_none());
    roster(&mut p, 0, 2, true);
    let now = p.start + Duration::from_secs(2);
    assert!(p.slots[0].host.pulls_held(now, false));
}

#[test]
fn another_member_leaving_before_the_roster_returns_keeps_the_hold() {
    check_hold_on_entry(&eq_client_core::group::GroupUpdate::Left {
        member: "Visitor".into(),
    });
}

#[test]
fn a_disband_on_entry_before_the_roster_returns_keeps_the_hold() {
    check_hold_on_entry(&eq_client_core::group::GroupUpdate::Disbanded);
}

#[test]
fn an_empty_list_on_entry_before_the_roster_returns_keeps_the_hold() {
    check_hold_on_entry(&eq_client_core::group::GroupUpdate::Members {
        leader: String::new(),
        members: vec![],
    });
}

fn check_hold_on_entry(update: &eq_client_core::group::GroupUpdate) {
    for present in [true, false] {
        let mut p = group(false, false);
        line_at(&mut p, 0, "Guest", "hold", 0);
        let arrival = p.start + Duration::from_secs(1);
        retreat::enter_destination(&mut p, 0, arrival);
        p.event(0, 2, WorldEvent::Group(update.clone()));
        assert!(p.slots[0].host.world.group().is_none());
        roster(&mut p, 0, 3, present);
        let now = p.start + Duration::from_secs(3);
        assert_eq!(p.slots[0].host.pulls_held(now, false), present);
    }
}

#[test]
fn disbanding_clears_holds_even_if_the_same_people_regroup() {
    use eq_client_core::group::GroupUpdate;
    for end in [
        GroupUpdate::Disbanded,
        GroupUpdate::Left {
            member: "Rin".into(),
        },
        GroupUpdate::Members {
            leader: String::new(),
            members: vec![],
        },
    ] {
        let mut p = group(false, false);
        line_at(&mut p, 0, "Guest", "hold", 0);
        p.event(0, 1, WorldEvent::Group(end));
        roster(&mut p, 0, 2, true);
        let now = p.start + Duration::from_secs(2);
        assert!(!p.slots[0].host.pulls_held(now, false));
    }
}

#[test]
fn a_person_out_of_sight_can_hold_and_release_pulls() {
    let mut p = group(false, false);
    p.plan.healer_player = None;
    p.plan.essential_players.clear();
    p.event(0, 1, WorldEvent::Despawn(91));
    line_at(&mut p, 0, "guest", "hold", 2);
    let now = p.start + Duration::from_secs(2);
    assert!(p.slots[0].host.pulls_held(now, false));
    assert_eq!(p.retry(2), Phase::Hold);
    line_at(&mut p, 0, "Guest", "go", 3);
    assert!(matches!(p.retry(3), Phase::WalkOut(_)));
}

#[test]
fn death_cancels_an_explicit_hold() {
    let mut p = group(false, false);
    line_at(&mut p, 0, "Guest", "wait", 0);
    assert!(p.slots[0].host.pulls_held(p.start, false));
    p.event(0, 1, roles::death(91));
    assert!(!p.slots[0].host.pulls_held(p.start, false));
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
fn yes_answers_the_readiness_question_but_nothing_before_it() {
    for low in [true, false] {
        let mut p = group(false, !low);
        if low {
            line_at(&mut p, 0, "Guest", "lom", 0);
        }
        assert_eq!(p.tick(0), Phase::Hold);
        say(&mut p, 0);
        line_at(&mut p, 0, "Guest", "yes", 80);
        assert_eq!(p.retry(80), Phase::Hold);
        assert_eq!(p.retry(90), Phase::Hold);
        assert!(say(&mut p, 90).contains(&"ready?".into()));
        line_at(&mut p, 0, "Guest", "yep!", 95);
        assert!(matches!(p.retry(95), Phase::WalkOut(_)));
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
    for t in [2, 61, 95, 96] {
        p.tick(t);
        let step = decision(&mut p, 1, t);
        assert_eq!(matches!(step.obs.goal, GoalDirective::Rest { .. }), t == 96);
        assert!(!step.obs.goal_has_live_target);
    }
}

#[test]
fn a_seated_healer_can_recover_after_retreat_without_standing() {
    let mut p = retreat_with_seated_healer();
    hp(&mut p, 0, 8, 91, 49);
    assert!(matches!(p.tick(8), Phase::Defend(_)));
    hp(&mut p, 0, 9, 91, 50);
    assert_eq!(p.tick(9), Phase::Return);
    p.walk_to(10, 1., 2.);
    assert_eq!(p.tick(10), Phase::Hold);
    assert!(matches!(p.retry(11), Phase::WalkOut(_)));
}

#[test]
fn a_seated_healers_wait_survives_retreat_until_they_say_ready() {
    let mut p = retreat_with_seated_healer();
    line_at(&mut p, 0, "Guest", "wait", 7);
    assert_eq!(p.tick(8), Phase::Return);
    p.walk_to(9, 1., 2.);
    assert_eq!(p.tick(9), Phase::Hold);
    assert_eq!(p.retry(10), Phase::Hold);
    line_at(&mut p, 0, "Guest", "ready", 11);
    assert!(matches!(p.retry(11), Phase::WalkOut(_)));
}

#[test]
fn only_an_essential_person_low_on_health_delays_the_return() {
    for essential in [true, false] {
        let mut p = retreat_with_seated_healer();
        if !essential {
            p.plan.healer_player = None;
            p.plan.essential_players.clear();
        }
        // Away from the keyboard, they never recover.
        for second in [8, 60, 600] {
            hp(&mut p, 0, second, 91, 10);
            let phase = p.tick(second);
            if !essential {
                assert_eq!(phase, Phase::Return);
                break;
            }
            assert!(matches!(phase, Phase::Defend(_)));
        }
    }
}

fn retreat_with_seated_healer() -> Party {
    let mut p = group(false, false);
    line_at(&mut p, 0, "Tarin", "run", 1);
    assert!(matches!(p.tick(1), Phase::Escape(_)));
    // Stop within three units of the guards but outside the camp circle.
    p.walk_to(2, 8., -28.);
    p.event(
        0,
        2,
        WorldEvent::Posture {
            spawn_id: 91,
            posture: PostureState::Sitting,
        },
    );
    for second in [2, 3, 7] {
        assert!(matches!(p.tick(second), Phase::Defend(_)));
    }
    p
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

fn reach_puller(arrival: u64) -> Party {
    // No blow is visible from the anchor. Only the call starts the walk.
    let mut p = group(true, false);
    put(&mut p, 0, 91, 282., 0.);
    put(&mut p, 0, 42, 282., 0.);
    for i in 0..3 {
        line_at(&mut p, i, "Guest", "help", 1);
    }
    assert!(matches!(p.tick(1), Phase::WalkOut(_)));
    p.walk_to(12, 1., 210.);
    assert!(matches!(p.tick(12), Phase::WalkOut(_)));
    for i in 0..3 {
        p.walk_slot_to(i, arrival, 1., 279.);
    }
    p
}

#[test]
fn distant_help_survives_the_walk_and_releases_late_blows() {
    for first_blow in [14, 16] {
        let mut p = reach_puller(14);
        for t in 14..first_blow {
            p.step(t);
            for s in &p.slots {
                assert!(matches!(s.host.camp_phase, Some(Phase::WalkOut(_))));
            }
        }
        for i in 0..3 {
            p.swing(i, first_blow, 42, 91);
        }
        assert_eq!(p.tick(first_blow), Phase::Hold);
        let now = p.start + Duration::from_secs(first_blow);
        for s in &p.slots {
            assert!(s.host.camp_member(now).unwrap().fighting);
        }
        for i in 0..3 {
            p.event(i, first_blow + 1, WorldEvent::Despawn(42));
        }
        assert_eq!(p.tick(first_blow + 2), Phase::Return);
    }
}

#[test]
fn an_agent_healer_stays_with_a_distant_fight_until_it_ends() {
    let mut p = reach_puller(14);
    let mut plan: serde_json::Value =
        serde_json::from_str(include_str!("../../../examples/camp.json")).unwrap();
    plan["roles"] = serde_json::json!(["melee-dps", "main-tank", "healer"]);
    plan["players"] = serde_json::json!(["Guest"]);
    plan["essential_players"] = plan["players"].clone();
    plan["puller_player"] = "Guest".into();
    p.plan = serde_json::from_value(plan).unwrap();
    put(&mut p, 14, 44, 280., 0.);
    // The tank takes over from the puller at second 18.
    for t in 14..=22 {
        let victim = |slot| match (t < 18, slot) {
            (true, _) => 91,
            (false, 1) => 9,
            _ => 44,
        };
        for i in 0..3 {
            p.swing(i, t, 42, victim(i));
        }
        p.step(t);
        assert_eq!(p.slots[0].host.camp_phase, Some(Phase::Hold), "{t}");
        assert!(
            matches!(p.slots[2].host.camp_phase, Some(Phase::WalkOut(_))),
            "left the fight at second {t}"
        );
    }
    p.event(2, 23, WorldEvent::Despawn(42));
    p.step(24);
    assert_eq!(p.slots[2].host.camp_phase, Some(Phase::Return));
}

#[test]
fn without_a_blow_help_ends_ten_seconds_after_arrival_or_sixty_after_the_call() {
    for (arrival, end) in [(14, 24), (57, 61)] {
        let mut p = reach_puller(arrival);
        assert!(matches!(p.tick(arrival), Phase::WalkOut(_)));
        assert!(matches!(p.tick(end - 1), Phase::WalkOut(_)));
        assert_eq!(p.tick(end), Phase::Return);
    }
}

#[test]
fn rescue_point_survives_small_movements_and_the_call_expires() {
    let mut p = far(280., 100);
    line_at(&mut p, 0, "Guest", "help", 1);
    let first = p.tick(1);
    assert!(matches!(first, Phase::WalkOut(_)));
    put(&mut p, 2, 91, 287., 0.);
    assert_eq!(p.tick(2), first);
    put(&mut p, 3, 91, 288., 0.);
    assert_ne!(p.tick(3), first);
    assert!(matches!(p.tick(60), Phase::WalkOut(_)));
    assert_eq!(p.tick(61), Phase::Hold);
}

#[test]
fn help_ends_on_return_or_loss_of_the_caller() {
    for end in 0..3 {
        let mut p = far(280., 100);
        line_at(&mut p, 0, "Guest", "help", 1);
        assert!(matches!(p.tick(1), Phase::WalkOut(_)));
        match end {
            0 => p.arrive(2, 91),
            1 => p.event(0, 2, roles::death(91)),
            _ => roster(&mut p, 0, 2, false),
        }
        assert_eq!(p.tick(2), Phase::Hold);
        if end == 0 {
            put(&mut p, 3, 91, 280., 0.);
            assert_eq!(p.tick(3), Phase::Hold);
        }
    }
}

#[test]
fn tank_takes_an_attacker_just_outside_once_it_hits_inside() {
    let mut p = far(40., 100);
    assert_eq!(p.snapshot(0), [false; 3]);
    put(&mut p, 1, 91, 30., 0.);
    put(&mut p, 1, 42, 37., 0.);
    assert!(!p.snapshot(1)[1]);
    p.swing(1, 2, 42, 91);
    assert!(p.snapshot(2)[1]);
    let step = decision(&mut p, 1, 2);
    assert!(
        step.obs
            .target
            .is_some_and(|a| a.spawn_id == 42 && a.combat.goal_authorized)
    );
}

#[test]
fn a_finished_arrival_allows_rest_before_the_watch_timeout() {
    let mut p = far(40., 100);
    hp(&mut p, 1, 1, 9, 20);
    line_at(&mut p, 1, "Guest", "inc", 1);
    p.tick(1);
    assert!(!matches!(
        decision(&mut p, 1, 1).obs.goal,
        GoalDirective::Rest { .. }
    ));
    p.arrive(2, 91);
    p.arrive(2, 42);
    p.swing(1, 2, 42, 91);
    p.tick(2);
    assert!(!matches!(
        decision(&mut p, 1, 2).obs.goal,
        GoalDirective::Rest { .. }
    ));
    p.event(1, 3, WorldEvent::Despawn(42));
    p.tick(10);
    assert!(matches!(
        decision(&mut p, 1, 10).obs.goal,
        GoalDirective::Rest { .. }
    ));
}

#[test]
fn losing_an_agent_healer_also_raises_the_limit_but_no_planned_healer_does_not() {
    for planned_healer in [false, true] {
        let mut p = Party::setup(Some(&mut camp_floor()));
        if planned_healer {
            let mut plan: serde_json::Value =
                serde_json::from_str(include_str!("../../../examples/camp.json")).unwrap();
            plan["roles"][2] = "healer".into();
            p.plan = serde_json::from_value(plan).unwrap();
        }
        for id in [9, 44] {
            hp(&mut p, 0, 1, id, 40);
        }
        for id in 50..54 {
            let mut npc = attacker();
            npc.spawn_id = id;
            p.event(0, 1, WorldEvent::Spawns(vec![npc]));
            p.swing(0, 1, id, 9);
        }
        assert!(!matches!(p.tick(1), Phase::Escape(_)));
        p.event(0, 2, roles::death(90));
        assert_eq!(matches!(p.tick(2), Phase::Escape(_)), planned_healer);
    }
}

#[test]
fn regroup_asks_again_for_a_wanted_hard_pull_after_an_answer_expires() {
    let mut p = group(false, true);
    p.tick(0);
    say(&mut p, 0);
    p.retry(10);
    assert_eq!(say(&mut p, 10), ["ready?"]);
    line_at(&mut p, 0, "Guest", "ready", 11);
    // No candidate yet. The clock alone does not start a question.
    p.tick(11);
    p.tick(132);
    assert_eq!(say(&mut p, 132), Vec::<String>::new());
    assert_eq!(p.retry(133), Phase::Hold);
    assert_eq!(say(&mut p, 133), ["ready?"]);
    p.retry(145);
    assert_eq!(say(&mut p, 145), Vec::<String>::new());
    line_at(&mut p, 0, "Guest", "yep", 146);
    assert!(matches!(p.retry(146), Phase::WalkOut(_)));
}

#[test]
fn regroup_stays_with_a_rescued_puller_until_sixty_percent() {
    let mut p = far(100., 30);
    for (t, percent, help) in [
        (0, 30, false),
        (1, 29, true),
        (2, 37, true),
        (3, 59, true),
        (4, 60, false),
        (5, 37, false),
    ] {
        hp(&mut p, 0, t, 91, percent);
        assert_eq!(matches!(p.tick(t), Phase::WalkOut(_)), help, "hp {percent}");
    }
}

#[test]
fn partial_rescue_ends_on_the_pullers_word_or_after_a_minute_and_can_restart() {
    for answer in [Some("inc"), Some("ready"), None] {
        let mut p = far(100., 25);
        let helping = |p: &mut Party, t| matches!(p.tick(t), Phase::WalkOut(_));
        assert!(helping(&mut p, 0));
        hp(&mut p, 0, 2, 91, 37);
        assert!(helping(&mut p, 2));
        let end = if let Some(words) = answer {
            line_at(&mut p, 0, "Tarin", words, 3);
            assert!(helping(&mut p, 3));
            line_at(&mut p, 0, "Guest", words, 4);
            4
        } else {
            hp(&mut p, 0, 61, 91, 52);
            assert!(helping(&mut p, 61));
            62
        };
        assert!(!helping(&mut p, end));
        hp(&mut p, 0, end + 1, 91, 30);
        assert!(!helping(&mut p, end + 1));
        hp(&mut p, 0, end + 2, 91, 29);
        assert!(helping(&mut p, end + 2));
        line_at(&mut p, 0, "Guest", "ready", end + 3);
        assert!(helping(&mut p, end + 3));
        hp(&mut p, 0, end + 4, 91, 37);
        assert!(helping(&mut p, end + 4));
    }
}
