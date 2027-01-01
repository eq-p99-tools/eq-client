use super::*;

pub(super) fn party() -> Party {
    with_puller(1)
}

pub(super) fn with_puller(class: u8) -> Party {
    let mut args = planned();
    let mut plan: serde_json::Value =
        serde_json::from_str(include_str!("../../../examples/camp.json")).unwrap();
    plan["roles"] = serde_json::json!(["puller", "melee-dps", "melee-dps"]);
    plan["players"] = serde_json::json!(["Guest"]);
    plan["essential_players"] = plan["players"].clone();
    plan["tank_player"] = serde_json::json!("guest");
    args.camp_plan = Some(serde_json::from_value(plan).unwrap());
    let mut party = Party::with_plan(Some(&mut camp_floor()), args, &[1, 2, 3], class);
    for slot in 0..3 {
        party.slots[slot].host.until = Some(party.start + Duration::from_secs(1000));
        party.event(
            slot,
            0,
            WorldEvent::Group(eq_client_core::group::GroupUpdate::Members {
                leader: "Rin".into(),
                members: ["Rin", "Tarin", "Tavi", "Guest"].map(String::from).to_vec(),
            }),
        );
        let mut person = attacker();
        person.name = "Guest".into();
        person.spawn_id = 91;
        person.kind = SpawnKind::Player;
        party.event(slot, 0, WorldEvent::Spawns(vec![person]));
        party.event(
            slot,
            0,
            WorldEvent::HealthPercent {
                spawn_id: 91,
                percent: 100,
            },
        );
    }
    party
}

fn say(party: &mut Party, second: u64) -> Vec<String> {
    party.slots[0].host.plan_line(
        &party.plan,
        party.start + Duration::from_secs(second),
        false,
    );
    roles::lines(party, 0)
}

#[test]
fn only_a_person_can_ask_for_readiness_and_spacing_delays_the_answer() {
    let mut p = party();
    let reply = |p: &mut Party, seconds| {
        p.slots[0]
            .host
            .group_line(p.start + Duration::from_secs(seconds), false);
        roles::lines(p, 0)
    };
    for from in ["Tavi", "Nobody"] {
        retreat::line(&mut p, 0, from, "ready?");
        assert_eq!(reply(&mut p, 1), Vec::<String>::new());
    }
    retreat::line(&mut p, 0, "Guest", " Ready?! ");
    assert_eq!(reply(&mut p, 1), ["ready"]);
    retreat::line_at(&mut p, 0, "Guest", "ready?", 2);
    assert_eq!(reply(&mut p, 10), Vec::<String>::new());
    p.swing(0, 11, 42, 9);
    assert_eq!(reply(&mut p, 11), ["not ready"]);
    assert_eq!(reply(&mut p, 21), Vec::<String>::new());
}

#[test]
fn a_caster_needs_known_mana_before_answering_ready() {
    let mut p = with_puller(2);
    for (at, percent, answer) in [
        (1, None, "not ready"),
        (11, Some(10), "low mana, hold pulls"),
        (21, Some(100), "ready"),
    ] {
        retreat::line_at(&mut p, 0, "Guest", "ready?", at);
        let host = &mut p.slots[0].host;
        host.mana.percent = percent;
        let now = p.start + Duration::from_secs(at);
        host.group_line(now, false);
        host.log_rest(now);
        assert_eq!(host.signals.rest_log.current().is_some(), at == 11);
        if at == 11 {
            host.controller.as_mut().unwrap().set_healer(true);
            host.log_rest(now);
            assert_eq!(
                host.signals.rest_log.current(),
                Some(crate::host::Wait::new("healer_busy"))
            );
            host.controller.as_mut().unwrap().set_healer(false);
        }
        assert_eq!(roles::lines(&p, 0), [answer]);
    }
}

fn sample_cleric(p: &mut Party, second: u64) -> Option<u8> {
    let host = &mut p.slots[0].host;
    host.mana.sample_with(
        host.slot,
        &host.world,
        p.start + Duration::from_secs(second),
        || {
            Some(eq_client_movement::attributes::Maxima {
                mana: 631,
                endurance: 0,
                known: true,
            })
        },
    );
    host.mana.percent
}

#[test]
fn ready_requires_full_recovery_instead_of_a_flat_standing_mana_bar() {
    use eq_client_core::PostureState::{Sitting, Standing};
    for (mana, pose, seconds, percent, answer) in [
        (227, Standing, 60, 35, "low mana, hold pulls"),
        (631, Standing, 1, 100, "ready"),
        (631, Sitting, 30, 100, "ready"),
        (334, Sitting, 30, 100, "ready"),
    ] {
        let mut p = with_puller(2);
        p.event(
            0,
            0,
            WorldEvent::Posture {
                spawn_id: 9,
                posture: pose,
            },
        );
        p.event(0, 0, WorldEvent::Mana(mana));
        assert_eq!(
            sample_cleric(&mut p, 0),
            Some(u8::try_from(mana * 100 / 631).unwrap())
        );
        retreat::line_at(&mut p, 0, "Guest", "ready?", seconds);
        assert_eq!(sample_cleric(&mut p, seconds), Some(percent));
        p.slots[0]
            .host
            .group_line(p.start + Duration::from_secs(seconds), false);
        assert_eq!(roles::lines(&p, 0), [answer]);
    }
}

#[test]
fn a_brief_stand_or_cast_between_samples_restarts_the_seated_window() {
    use eq_client_core::{
        PostureState::{Sitting, Standing},
        SpellUpdate,
    };
    for casting in [false, true] {
        let mut p = with_puller(2);
        let pose = |posture| WorldEvent::Posture {
            spawn_id: 9,
            posture,
        };
        p.event(0, 0, pose(Sitting));
        p.event(0, 0, WorldEvent::Mana(334));
        assert_eq!(sample_cleric(&mut p, 0), Some(52));
        if casting {
            p.event(
                0,
                25,
                WorldEvent::Spell(SpellUpdate::Began {
                    caster_id: 9,
                    spell_id: 73,
                    duration_ms: 1000,
                }),
            );
            p.event(
                0,
                26,
                WorldEvent::Spell(SpellUpdate::Interrupted {
                    caster_id: 9,
                    message_id: 439,
                    caster_name: None,
                }),
            );
        } else {
            p.event(0, 25, pose(Standing));
            p.event(0, 26, pose(Sitting));
        }
        assert_eq!(sample_cleric(&mut p, 30), Some(52));
        assert_eq!(sample_cleric(&mut p, 59), Some(52));
        assert_eq!(sample_cleric(&mut p, 60), Some(100));
    }
}

#[test]
fn a_helper_is_not_ready_while_a_creature_follows_the_puller_home() {
    let mut p = party();
    let answer = |p: &mut Party, seconds| {
        retreat::line_at(p, 1, "Guest", "ready?", seconds);
        p.slots[1]
            .host
            .group_line(p.start + Duration::from_secs(seconds), false);
        roles::lines(p, 1)
    };
    assert!(matches!(p.tick(0), Phase::WalkOut(_)));
    assert_eq!(answer(&mut p, 1), ["ready"]);
    p.swing(1, 11, 42, 43);
    p.step(11);
    assert_eq!(answer(&mut p, 12), ["not ready"]);
    p.event(1, 13, WorldEvent::Despawn(42));
    assert_eq!(answer(&mut p, 23), ["ready"]);
}

#[test]
fn only_a_current_known_healthy_tank_can_start_a_pull() {
    for hp in [None, Some(0), Some(10), Some(95)] {
        let mut party = party();
        party.event(0, 0, WorldEvent::Despawn(91));
        let mut fresh = attacker();
        fresh.name = "Guest".into();
        fresh.spawn_id = 91;
        fresh.kind = SpawnKind::Player;
        fresh.hp_percent = None;
        party.event(0, 1, WorldEvent::Spawns(vec![fresh]));
        if let Some(percent) = hp {
            party.event(
                0,
                1,
                WorldEvent::HealthPercent {
                    spawn_id: 91,
                    percent,
                },
            );
        }
        assert_eq!(matches!(party.retry(1), Phase::WalkOut(_)), hp == Some(95));
    }
}

#[test]
fn a_local_miss_starts_assist_and_only_the_observer_losing_the_tank_stops() {
    let mut party = party();
    party.arrive(1, 42);
    party.incoming(1, 42);
    for slot in [0, 2] {
        party.swing(slot, 1, 91, 42);
    }
    assert!(matches!(party.tick(1), Phase::Assist(91, _)));
    party.event(0, 2, WorldEvent::Despawn(91));
    assert_eq!(party.tick(2), Phase::Hold);
    assert!(matches!(
        handover::decision(&mut party, 2, 2).obs.goal,
        GoalDirective::AssistMember {
            member_spawn_id: 91,
            ..
        }
    ));
}

#[test]
fn a_reused_player_id_does_not_inherit_the_previous_tanks_swing() {
    let mut party = party();
    party.arrive(1, 42);
    party.swing(0, 1, 91, 42);
    party.event(0, 1, WorldEvent::Despawn(91));
    let mut replacement = attacker();
    replacement.spawn_id = 91;
    replacement.name = "Guest".into();
    replacement.kind = SpawnKind::Player;
    party.event(0, 1, WorldEvent::Spawns(vec![replacement]));
    assert!(!matches!(party.tick(1), Phase::Assist(..)));
    party.swing(0, 2, 91, 42);
    assert!(matches!(party.tick(2), Phase::Assist(91, _)));
}

#[test]
fn idle_tank_must_answer_and_questions_are_spaced() {
    let mut party = party();
    party.event(
        0,
        0,
        WorldEvent::HealthPercent {
            spawn_id: 91,
            percent: 10,
        },
    );
    assert_eq!(party.tick(0), Phase::Hold);
    assert_eq!(say(&mut party, 0), ["pulling"]);
    party.event(
        0,
        180,
        WorldEvent::HealthPercent {
            spawn_id: 91,
            percent: 100,
        },
    );
    for second in [180, 359, 360] {
        assert_eq!(party.retry(second), Phase::Hold);
        let lines = say(&mut party, second);
        if second == 359 {
            assert_eq!(lines, Vec::<String>::new());
        } else {
            assert_eq!(lines, ["ready?"]);
        }
        retreat::line(&mut party, 0, "Tavi", "ready");
        retreat::line(&mut party, 0, "Guest", "ready?");
    }
    retreat::line(&mut party, 0, "Guest", "ready");
    assert!(matches!(party.retry(361), Phase::WalkOut(_)));
}

#[test]
fn another_essential_person_can_hold_but_an_optional_one_cannot() {
    for essential in [false, true] {
        let mut party = party();
        party.event(
            0,
            1,
            WorldEvent::Group(eq_client_core::group::GroupUpdate::Members {
                leader: "Rin".into(),
                members: ["Rin", "Tarin", "Tavi", "Guest", "Visitor"]
                    .map(String::from)
                    .to_vec(),
            }),
        );
        let mut visitor = attacker();
        visitor.name = "Visitor".into();
        visitor.kind = SpawnKind::Player;
        visitor.spawn_id = 92;
        party.event(0, 1, WorldEvent::Spawns(vec![visitor]));
        party.plan.players.push("Visitor".into());
        if essential {
            party.plan.essential_players.push("Visitor".into());
        }
        retreat::line(&mut party, 0, "Guest", "afk later");
        retreat::line(&mut party, 0, "Visitor", "brb");
        assert_eq!(matches!(party.retry(1), Phase::WalkOut(_)), !essential);
        if essential {
            for (second, posture) in [(20, PostureState::Sitting), (60, PostureState::Standing)] {
                party.event(
                    0,
                    second,
                    WorldEvent::Posture {
                        spawn_id: 92,
                        posture,
                    },
                );
                assert_eq!(
                    matches!(party.retry(second), Phase::WalkOut(_)),
                    posture == PostureState::Standing
                );
            }
        }
    }
}

#[test]
fn each_person_must_release_their_own_hold() {
    let mut p = party();
    p.event(
        0,
        0,
        WorldEvent::Group(eq_client_core::group::GroupUpdate::Members {
            leader: "Rin".into(),
            members: ["Rin", "Tarin", "Tavi", "Guest", "Visitor"]
                .map(String::from)
                .to_vec(),
        }),
    );
    let mut visitor = attacker();
    visitor.name = "Visitor".into();
    visitor.kind = SpawnKind::Player;
    visitor.spawn_id = 92;
    p.event(0, 0, WorldEvent::Spawns(vec![visitor]));
    for name in ["Guest", "Visitor"] {
        retreat::line(&mut p, 0, name, "wait");
    }
    retreat::line(&mut p, 0, "Guest", "ready");
    assert_eq!(p.retry(1), Phase::Hold);
    retreat::line_at(&mut p, 0, "Visitor", "go", 2);
    assert!(matches!(p.retry(2), Phase::WalkOut(_)));
}

#[test]
fn quiet_but_active_tank_gets_no_question() {
    let mut party = party();
    party.event(
        0,
        0,
        WorldEvent::HealthPercent {
            spawn_id: 91,
            percent: 10,
        },
    );
    party.tick(0);
    say(&mut party, 0);
    party.arrive(179, 91);
    party.event(
        0,
        181,
        WorldEvent::HealthPercent {
            spawn_id: 91,
            percent: 100,
        },
    );
    assert!(matches!(party.retry(181), Phase::WalkOut(_)));
    assert_eq!(say(&mut party, 181), Vec::<String>::new());
}

#[test]
fn explicit_holds_override_ready_until_the_same_person_releases() {
    for (stop, resume) in [
        (" Hold! ", "ready"),
        ("hold up", "rdy"),
        ("hold pulls", "go"),
        ("wait", "back"),
        ("not ready", "ok pull"),
        ("one sec", "Ready."),
        ("hold on", "go"),
        ("1 sec", "ready"),
        ("sec", "back"),
    ] {
        let mut p = party();
        retreat::line_at(&mut p, 0, "Guest", "ready", 0);
        retreat::line_at(&mut p, 0, "Guest", stop, 0);
        assert_eq!(p.tick(0), Phase::Hold, "{stop}");
        assert_eq!(say(&mut p, 0), ["pulling"]);
        retreat::line(&mut p, 0, "Tavi", "ready");
        retreat::line(&mut p, 0, "Guest", "ready?");
        p.arrive(15, 91);
        for t in [89, 90, 269, 270, 400] {
            assert_eq!(p.retry(t), Phase::Hold);
            assert_eq!(
                say(&mut p, t).contains(&"ready?".into()),
                matches!(t, 90 | 270)
            );
        }
        retreat::line_at(&mut p, 0, "Guest", resume, 401);
        assert!(matches!(p.retry(401), Phase::WalkOut(_)), "{resume}");
    }
}

#[test]
fn yes_before_the_pullers_hold_question_does_not_release() {
    for answer in ["yes", "yep", "y"] {
        let mut p = party();
        retreat::line_at(&mut p, 0, "Guest", "hold", 0);
        assert_eq!(p.tick(0), Phase::Hold);
        assert_eq!(say(&mut p, 0), ["pulling"]);
        assert_eq!(p.retry(90), Phase::Hold);
        retreat::line_at(&mut p, 0, "Guest", answer, 90);
        assert_eq!(p.retry(91), Phase::Hold, "{answer}");
        assert_eq!(say(&mut p, 91), ["ready?"]);
    }
}

#[test]
fn yes_releases_only_the_callers_hold_after_the_question() {
    for answer in ["Yes!", "yep", "y"] {
        let mut p = party();
        retreat::line_at(&mut p, 0, "Guest", "hold", 0);
        assert_eq!(p.tick(0), Phase::Hold);
        assert_eq!(say(&mut p, 0), ["pulling"]);
        assert_eq!(p.retry(90), Phase::Hold);
        assert_eq!(say(&mut p, 90), ["ready?"]);
        retreat::line_at(&mut p, 0, "Tavi", answer, 91);
        assert_eq!(p.retry(91), Phase::Hold);
        retreat::line_at(&mut p, 0, "Guest", answer, 92);
        assert!(matches!(p.retry(92), Phase::WalkOut(_)), "{answer}");
    }
}

#[test]
fn not_ready_as_an_answer_needs_a_new_question_before_yes_counts() {
    let mut p = party();
    retreat::line_at(&mut p, 0, "Guest", "hold", 0);
    assert_eq!(p.tick(0), Phase::Hold);
    assert_eq!(say(&mut p, 0), ["pulling"]);
    p.retry(90);
    assert_eq!(say(&mut p, 90), ["ready?"]);
    retreat::line_at(&mut p, 0, "Guest", "not ready", 91);
    retreat::line_at(&mut p, 0, "Guest", "yes", 95);
    assert_eq!(p.retry(95), Phase::Hold);
    p.retry(181);
    assert_eq!(say(&mut p, 181), ["ready?"]);
    retreat::line_at(&mut p, 0, "Guest", "yes", 182);
    assert!(matches!(p.retry(182), Phase::WalkOut(_)));
}

#[test]
fn only_a_whole_order_from_a_person_holds_a_new_pull() {
    let mut p = party();
    for (from, words) in [
        ("Tavi", "hold"),
        ("Tarin", "not ready"),
        ("Guest", "hold?"),
        ("Guest", "wait for me"),
        ("Stranger", "wait"),
    ] {
        retreat::line(&mut p, 0, from, words);
    }
    assert!(matches!(p.tick(0), Phase::WalkOut(_)));
    retreat::line_at(&mut p, 0, "Guest", "hold", 1);
    assert_eq!(p.tick(1), Phase::Hold);
    assert!(!p.pull.in_flight(1));
}

#[test]
fn a_hold_before_contact_turns_back_without_marking_the_creature_unreachable() {
    for near in [false, true] {
        let mut p = party();
        assert!(matches!(p.tick(0), Phase::WalkOut(_)));
        if near {
            p.walk_to(1, 27., 55.);
            assert!(matches!(p.tick(1), Phase::Tag(42, _)));
        } else {
            p.walk_to(1, 20., 40.);
            assert!(matches!(p.tick(1), Phase::WalkOut(_)));
        }
        retreat::line_at(&mut p, 0, "Guest", "hold", 2);
        assert_eq!(p.tick(2), Phase::Return);
        assert!(!p.pull.in_flight(1));
        assert!(!p.slots[0].host.signals.has_incoming());
        assert_eq!(p.pull.skipped_targets(), 0);
        p.walk_to(3, 1., 2.);
        assert_eq!(p.retry(13), Phase::Hold);
        retreat::line_at(&mut p, 0, "Guest", "ready", 14);
        assert!(matches!(p.retry(14), Phase::WalkOut(_)));
    }
}

#[test]
fn a_hold_preserves_the_return_after_contact_even_between_swings() {
    for (source, target, when) in [(9, 42, 2), (42, 9, 2), (42, 9, 1), (45, 9, 2)] {
        let mut p = party();
        assert!(matches!(p.tick(0), Phase::WalkOut(_)));
        p.walk_to(1, 27., 55.);
        if when == 1 {
            p.swing(0, 1, source, target);
        }
        assert!(matches!(p.tick(1), Phase::Tag(42, _)));
        if when == 2 {
            p.swing(0, 2, source, target);
        }
        retreat::line_at(&mut p, 0, "Guest", "hold", 2);
        assert_eq!(p.tick(2), Phase::Return);
        assert_eq!(p.pull.stage(), "home");
        assert!(p.slots[0].host.signals.has_incoming());
        p.walk_to(3, 1., 2.);
        p.arrive(3, if source == 45 { 45 } else { 42 });
        p.tick(3);
        // The tank takes over, and no new pull starts afterwards.
        for second in 4..20 {
            assert!(!matches!(p.retry(second), Phase::WalkOut(_)));
        }
        assert_eq!(p.retry(20), Phase::Hold);
    }
}

#[test]
fn away_is_a_whole_line_and_does_not_expire() {
    for (hold, release) in [("AFK", "back"), ("brb", "ready"), ("brb", "move")] {
        let mut party = party();
        retreat::line(&mut party, 0, "Guest", hold);
        assert_eq!(party.retry(1), Phase::Hold);
        retreat::line(&mut party, 0, "Guest", "not ready yet");
        retreat::line(&mut party, 0, "Tavi", "back");
        assert_eq!(party.retry(400), Phase::Hold);
        if release == "move" {
            party.arrive(401, 91);
        } else {
            retreat::line(&mut party, 0, "Guest", release);
        }
        assert!(matches!(party.retry(401), Phase::WalkOut(_)));
    }
}

#[test]
fn leaving_still_takes_a_few_swings_and_steps_before_the_person_is_away() {
    let mut party = party();
    party.arrive(1, 45);
    party.swing(0, 1, 91, 45);
    retreat::line(&mut party, 0, "Guest", "brb");
    party.tick(1);
    for second in [4, 7] {
        party.swing(0, second, 91, 45);
        party.tick(second);
    }
    party.event(0, 8, WorldEvent::Despawn(45));
    party.arrive(9, 91);
    for second in [9, 18, 170] {
        assert_eq!(party.retry(second), Phase::Hold, "second {second}");
    }
    party.event(
        0,
        171,
        WorldEvent::Posture {
            spawn_id: 91,
            posture: PostureState::Sitting,
        },
    );
    assert_eq!(party.retry(171), Phase::Hold);
    party.event(
        0,
        175,
        WorldEvent::Posture {
            spawn_id: 91,
            posture: PostureState::Standing,
        },
    );
    assert!(matches!(party.retry(175), Phase::WalkOut(_)));
}

#[test]
fn silent_fight_asks_once_and_a_fresh_swing_releases_the_hold() {
    let mut party = after_quiet_fight();
    assert_eq!(party.retry(30), Phase::Hold);
    assert_eq!(say(&mut party, 30), Vec::<String>::new());
    party.swing(0, 31, 91, 42);
    // A blow also marks that target as engaged for ten seconds.
    party.tick(31);
    assert!(matches!(party.retry(42), Phase::WalkOut(_)));
}

#[test]
fn tank_loss_cancels_before_the_tag_but_a_simultaneous_tag_returns_home() {
    for tagged in [false, true] {
        let mut party = party();
        assert!(matches!(party.tick(0), Phase::WalkOut(_)));
        if tagged {
            party.walk_to(2, 27., 55.);
            assert!(matches!(party.tick(2), Phase::Tag(42, _)));
            party.swing(0, 3, 9, 42);
        }
        party.event(0, 3, WorldEvent::Despawn(91));
        let phase = party.tick(3);
        assert_eq!(party.pull.in_flight(1), tagged);
        assert_eq!(phase, if tagged { Phase::Return } else { Phase::Hold });
    }
}

#[test]
fn leaving_the_roster_clears_brb_but_losing_sight_preserves_it() {
    for leave in [false, true] {
        let mut party = party();
        retreat::line(&mut party, 0, "Guest", "brb");
        assert_eq!(party.retry(1), Phase::Hold);
        let group = |members: &[&str]| {
            WorldEvent::Group(eq_client_core::group::GroupUpdate::Members {
                leader: "Rin".into(),
                members: members.iter().map(|s| (*s).to_owned()).collect(),
            })
        };
        if leave {
            party.event(0, 2, group(&["Rin", "Tarin", "Tavi"]));
        } else {
            party.event(0, 2, WorldEvent::Despawn(91));
        }
        assert_eq!(party.retry(2), Phase::Hold);
        if leave {
            party.event(0, 3, group(&["Rin", "Tarin", "Tavi", "Guest"]));
        } else {
            let mut guest = attacker();
            guest.name = "Guest".into();
            guest.kind = SpawnKind::Player;
            guest.spawn_id = 91;
            party.event(0, 3, WorldEvent::Spawns(vec![guest]));
        }
        party.event(
            0,
            3,
            WorldEvent::HealthPercent {
                spawn_id: 91,
                percent: 100,
            },
        );
        assert_eq!(matches!(party.retry(3), Phase::WalkOut(_)), leave);
    }
}

fn after_quiet_fight() -> Party {
    let mut party = party();
    party.arrive(1, 45);
    party.swing(0, 1, 45, 44);
    party.tick(1);
    say(&mut party, 1);
    party.event(0, 2, WorldEvent::Despawn(45));
    assert_eq!(party.retry(12), Phase::Hold);
    assert_eq!(say(&mut party, 12), ["ready?"]);
    party
}

#[test]
fn a_new_quiet_fight_prompts_immediately_after_an_answer_or_action() {
    for reply in [true, false] {
        let mut party = after_quiet_fight();
        if reply {
            retreat::line(&mut party, 0, "Guest", "ready");
        } else {
            party.arrive(13, 91);
        }
        assert!(matches!(party.retry(13), Phase::WalkOut(_)));
        party.arrive(14, 42);
        party.swing(0, 14, 42, 44);
        party.tick(14);
        party.event(0, 15, WorldEvent::Despawn(42));
        party.tick(26);
        assert_eq!(say(&mut party, 26), ["ready?"]);
    }
}

#[test]
fn only_whole_tank_replies_answer_an_open_question() {
    for word in ["yes", "YEP", "y", "rdy"] {
        let mut party = after_quiet_fight();
        retreat::line(&mut party, 0, "Tavi", word);
        retreat::line(&mut party, 0, "Guest", "yes later");
        assert_eq!(party.retry(13), Phase::Hold);
        retreat::line(&mut party, 0, "Guest", word);
        assert!(matches!(party.retry(14), Phase::WalkOut(_)), "{word}");
    }
    let mut party = party();
    retreat::line(&mut party, 0, "Guest", "brb");
    assert_eq!(party.retry(1), Phase::Hold);
    retreat::line(&mut party, 0, "Guest", "yes");
    assert_eq!(party.retry(2), Phase::Hold);
}
