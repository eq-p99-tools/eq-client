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

const LIMITS: Limits = Limits {
    active: 1,
    gap_seconds: 5,
};
fn at(s: u64) -> Duration {
    Duration::from_secs(s)
}

#[test]
fn duplicate_ids_over_budget_and_bad_checkpoint_never_bootstrap() {
    let temp = tempfile::tempdir().unwrap();
    let path = temp.path().join("registry");
    for plans in [
        vec![plan(1), plan(1)],
        vec![plan(0)],
        (1..=101).map(plan).collect(),
    ] {
        assert!(Population::create(&path, plans, LIMITS).is_err());
    }
    let members = vec![plan(1), plan(2)];
    assert!(
        Population::create(
            &path,
            members.clone(),
            Limits {
                active: 1,
                gap_seconds: 0
            }
        )
        .is_err()
    );
    let population = Population::create(&path, members.clone(), LIMITS).unwrap();
    assert!(Population::open(&path).is_err());
    drop(population);
    std::fs::write(path.join("residents.json"), b"{}").unwrap();
    assert!(Population::open(&path).is_err());
    assert!(Population::create(&path, members, LIMITS).is_err());
}

#[test]
fn an_interrupted_start_occupies_capacity_until_reconciled_and_never_repeats() {
    let temp = tempfile::tempdir().unwrap();
    let path = temp.path().join("registry");
    let mut pop = Population::create(&path, vec![plan(1), plan(2)], LIMITS).unwrap();
    let first = pop.tick(at(10)).unwrap().unwrap();
    drop(pop);
    let mut pop = Population::open(&path).unwrap();
    assert_eq!(pop.plans().collect::<Vec<_>>(), vec![plan(1), plan(2)]);
    assert_eq!(pop.status(first.id).unwrap().phase, Phase::Interrupted);
    assert!(pop.confirm_start(first).is_err());
    assert!(pop.tick(at(9)).is_err());
    assert!(pop.tick(at(20)).unwrap().is_none());
    pop.finish(first).unwrap();
    assert!(pop.finish(first).is_err());
    let second = pop.tick(at(20)).unwrap().unwrap();
    assert_ne!(second.id, first.id);
    pop.confirm_start(second).unwrap();
    assert!(pop.finish(second).is_err());
    assert!(pop.tick(at(3600)).unwrap().is_none());
    assert_eq!(pop.status(second.id).unwrap().phase, Phase::Stopping);
    pop.finish(second).unwrap();
    let next = pop.tick(at(DAY)).unwrap().unwrap();
    assert!(
        pop.stop(Ticket {
            id: next.id,
            day: 0
        })
        .is_err()
    );
    pop.stop(next).unwrap();
    pop.finish(next).unwrap();
}

#[test]
fn pacing_and_once_per_day_hold_across_release_and_restart() {
    let temp = tempfile::tempdir().unwrap();
    let path = temp.path().join("registry");
    let mut pop = Population::create(
        &path,
        vec![plan(1), plan(2)],
        Limits {
            active: 2,
            ..LIMITS
        },
    )
    .unwrap();
    let first = pop.tick(at(0)).unwrap().unwrap();
    assert!(pop.tick(at(0)).unwrap().is_none());
    pop.stop(first).unwrap();
    pop.finish(first).unwrap();
    drop(pop);
    let mut pop = Population::open(&path).unwrap();
    assert!(pop.tick(at(4)).unwrap().is_none());
    let second = pop.tick(at(5)).unwrap().unwrap();
    assert_ne!(first.id, second.id);
    assert!(pop.tick(at(10)).unwrap().is_none());
}
