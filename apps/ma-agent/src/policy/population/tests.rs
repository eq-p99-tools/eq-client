use super::*;
use serde_json::json;

fn plan(id: u64) -> Plan {
    Plan {
        id,
        seed: 7,
        profile: Profile::Scout,
        interest: Interest::Scenery,
        routine: Routine {
            start: 0,
            length: 3600,
            drift: 0,
            actions: 3,
        },
    }
}

#[test]
fn drift_is_bounded_and_repeatable_per_day_and_resident() {
    let mut first = plan(1);
    first.routine.drift = 600;
    let second = Plan { id: 2, ..first };
    let window = first.window(2).unwrap();
    assert_eq!(window, first.window(2).unwrap());
    assert_ne!(window, second.window(2).unwrap());
    assert_ne!(window, first.window(3).unwrap());
    assert!((1..=600).contains(&window.start));
    let at = |t| first.due(Duration::from_secs(2 * DAY + t));
    assert!(!at(window.start - 1));
    assert!(at(window.start));
    assert!(at(window.end - 1));
    assert!(!at(window.end));
    first.routine.start = 84_000;
    assert_eq!(first.window(0), None);
}

#[test]
fn interests_distinguish_a_group_from_a_crowd() {
    let mut doc = json!({"group":{"members":["Fixture"],"truncated":false},"nearby":[]});
    assert_eq!(Interest::Scenery.preference(&doc), None);
    assert_eq!(Interest::Company.preference(&doc), Some(Goal::Social));
    assert_eq!(Interest::Quiet.preference(&doc), None);
    doc["group"]["truncated"] = json!(true);
    doc["nearby"] = json!(vec![json!({"kind":"npc"}); 6]);
    assert_eq!(Interest::Company.preference(&doc), None);
    assert_eq!(Interest::Quiet.preference(&doc), Some(Goal::Idle));
}
