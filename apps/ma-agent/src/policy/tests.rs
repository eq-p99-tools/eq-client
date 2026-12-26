use super::*;

const NOW: Duration = Duration::from_secs(10);

fn view(revision: u64) -> Value {
    json!({
        "revision":revision,"connection_revision":0,
        "world":{"zone":"qeynos","admission_id":1},
        "player":{"hp_percent":90,"position":{"x":0,"y":0,"z":0},"heading":0},
        "target":{"spawn_id":7,"revision":2,"hp_percent":100},
        "nearby":[{"spawn_id":7,"revision":2,"name":"Guide","kind":"npc",
            "distance":18,"position":{"x":18,"y":0,"z":0}}],
        "group":null, "group_invitation":null
    })
}

fn scout() -> Resident {
    Resident::new(Profile::Scout, 1)
}

#[test]
fn profiles_have_distinct_priorities_and_recovery_needs_an_observed_margin() {
    assert_eq!("scout".parse(), Ok(Profile::Scout));
    assert_eq!("companion".parse(), Ok(Profile::Companion));
    assert_eq!("homebody".parse(), Ok(Profile::Homebody));
    assert!("unknown".parse::<Profile>().is_err());
    let mut doc = view(1);
    doc["player"]["hp_percent"] = json!(60);
    doc["group"] = json!({"members":["Ally"],"leader":{"kind":"self"},"truncated":false});
    let mut ally = Resident::new(Profile::Companion, 1);
    let mut home = Resident::new(Profile::Homebody, 1);
    let survey = scout().decide(&doc, NOW, NOW, true);
    assert_eq!(survey.goal, Goal::Survey);
    assert_eq!(survey.revision, 1);
    assert_eq!(survey.action.unwrap().call().0, "face");
    let social = ally.decide(&doc, NOW, NOW, true);
    assert_eq!(social.goal, Goal::Social);
    assert!(social.action.is_none());
    for (revision, hp) in [(1, 60), (2, 70), (3, 84)] {
        doc["revision"] = json!(revision);
        doc["player"]["hp_percent"] = json!(hp);
        let rest = home.decide(&doc, NOW, NOW, true);
        assert_eq!(rest.goal, Goal::Rest);
        assert!(rest.action.is_none());
    }
    doc["revision"] = json!(4);
    doc["player"]["hp_percent"] = json!(85);
    assert_ne!(home.decide(&doc, NOW, NOW, true).goal, Goal::Rest);
}

#[test]
fn reproducible_decisions_depend_on_resident_seed_and_observe_cadence() {
    let run = |seed| {
        let mut resident = Resident::new(Profile::Scout, seed);
        (1..=90)
            .map(|tick| {
                let now = Duration::from_secs(tick);
                let choice = resident.decide(&view(tick), now, now, true);
                if let Some(action) = &choice.action {
                    let (name, args) = action.call();
                    assert_eq!(name, "face");
                    assert!(args["heading"].as_u64().unwrap() < 512);
                    assert!(resident.settle(choice.revision, Outcome::Completed, now));
                }
                choice
            })
            .collect::<Vec<_>>()
    };
    let choices = run(1);
    assert_eq!(choices, run(1));
    assert_ne!(choices, run(2));
    assert!(choices.iter().any(|d| d.goal == Goal::Idle));
    assert!(choices.iter().any(|d| d.goal == Goal::Survey));
    for span in choices.windows(3) {
        assert!(span.iter().filter(|d| d.action.is_some()).count() <= 1);
    }
}

#[test]
fn old_future_busy_and_unknown_views_cannot_emit_or_replay() {
    let mut resident = scout();
    let mut unknown = view(4);
    unknown["player"]["hp_percent"] = Value::Null;
    for (doc, seen, ready) in [
        (view(1), Duration::ZERO, true),
        (view(2), NOW + Duration::from_secs(1), true),
        (view(3), NOW, false),
        (unknown, NOW, true),
        (view(4), NOW, true),
        (view(1), NOW, true),
        (Value::Null, NOW, true),
    ] {
        let decision = resident.decide(&doc, seen, NOW, ready);
        assert_eq!(decision.goal, Goal::Unavailable);
        assert!(decision.action.is_none());
    }
    assert!(resident.decide(&view(5), NOW, NOW, true).action.is_some());
}

#[test]
fn only_the_exact_terminal_result_unlocks_and_refusal_backs_off() {
    for stop in [Outcome::Refused, Outcome::Stopped] {
        let mut resident = scout();
        assert!(resident.decide(&view(1), NOW, NOW, true).action.is_some());
        let late = NOW + Duration::from_secs(60);
        assert!(!resident.settle(2, Outcome::Completed, late));
        assert!(resident.settle(1, Outcome::Unconfirmed, late));
        assert_eq!(
            resident.decide(&view(2), late, late, true).goal,
            Goal::Pending
        );
        assert!(resident.settle(1, stop, late));
        assert!(!resident.settle(1, Outcome::Completed, late));
        assert_eq!(
            resident.decide(&view(3), late, late, true).goal,
            Goal::Waiting
        );
        let ready = late + Duration::from_secs(15);
        assert_ne!(
            resident.decide(&view(4), ready, ready, true).goal,
            Goal::Waiting
        );
    }
}

#[test]
fn takeover_and_settlement_do_not_implicitly_resume_each_other() {
    let mut resident = scout();
    assert!(resident.allow_approach(&view(1)));
    resident.takeover();
    assert!(!resident.allow_approach(&view(1)));
    assert_eq!(resident.decide(&view(1), NOW, NOW, true).goal, Goal::Paused);
    resident.resume();
    assert_eq!(
        resident.decide(&view(1), NOW, NOW, true).goal,
        Goal::Unavailable
    );
    assert_eq!(resident.decide(&view(2), NOW, NOW, true).goal, Goal::Survey);
    resident.takeover();
    let late = NOW + Duration::from_secs(60);
    assert_eq!(
        resident.decide(&view(3), late, late, true).goal,
        Goal::Paused
    );
    resident.resume();
    assert_eq!(
        resident.decide(&view(4), late, late, true).goal,
        Goal::Pending
    );
    assert!(resident.settle(2, Outcome::PlayerTakeover, late));
    assert_eq!(
        resident.decide(&view(5), late, late, true).goal,
        Goal::Paused
    );
}

#[test]
fn only_one_operator_checked_guide_step_and_no_assumption_of_arrival() {
    let mut resident = scout();
    assert!(resident.allow_approach(&view(1)));
    let first = resident.decide(&view(1), NOW, NOW, true);
    assert_eq!(first.goal, Goal::Travel);
    assert_eq!(
        first.action.unwrap().call(),
        ("approach", json!({"distance":10,"duration_ms":300}))
    );
    assert!(!resident.allow_approach(&view(2)));
    assert!(resident.settle(1, Outcome::Completed, NOW));
    let late = NOW + Duration::from_secs(60);
    assert_ne!(
        resident.decide(&view(2), late, late, true).goal,
        Goal::Travel
    );
}

#[test]
fn changed_world_identity_or_geometry_cannot_reuse_an_approval() {
    for (pointer, value) in [
        ("/revision", json!(2)),
        ("/connection_revision", json!(1)),
        ("/world/admission_id", json!(2)),
        ("/world/zone", json!("other")),
        ("/target/revision", json!(3)),
        ("/nearby/0/kind", json!("player")),
        ("/nearby/0/distance", json!(90)),
        ("/nearby/0/position/z", json!(-3)),
        ("/nearby/0/position/x", json!(17)),
        ("/player/position/x", json!(1)),
    ] {
        let mut resident = scout();
        let mut doc = view(1);
        assert!(resident.allow_approach(&doc));
        *doc.pointer_mut(pointer).unwrap() = value;
        assert_ne!(
            resident.decide(&doc, NOW, NOW, true).goal,
            Goal::Travel,
            "{pointer}"
        );
    }
    let mut duplicate = view(1);
    let actor = duplicate["nearby"][0].clone();
    duplicate["nearby"].as_array_mut().unwrap().push(actor);
    assert!(!scout().allow_approach(&duplicate));
}

#[test]
fn surveying_changes_heading_and_mismatched_guides_cancel_the_turn() {
    let mut doc = view(1);
    let first = scout().decide(&doc, NOW, NOW, true).action.unwrap();
    doc["player"]["heading"] = first.call().1["heading"].clone();
    assert_ne!(scout().decide(&doc, NOW, NOW, true).action, Some(first));
    let mut observer = scout();
    assert!(observer.allow_approach(&doc));
    doc["target"] = Value::Null;
    assert!(observer.decide(&doc, NOW, NOW, true).action.is_none());
}
