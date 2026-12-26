use super::*;

fn idle(sample: &Sample) -> Decision {
    Decision {
        revision: sample.view["revision"].as_u64().unwrap(),
        goal: Goal::Idle,
        action: None,
    }
}

#[test]
fn demonstration_records_only_synthetic_views_and_observed_proposals() {
    let run = || replay(Split::Demonstration, |seed| profile(Profile::Scout, seed));
    let first = run();
    assert_eq!(first, run());
    assert_eq!(first.demonstrations.len(), 27);
    let trace = &first.demonstrations;
    assert_eq!(trace[0]["decision"]["action"]["kind"], "face");
    assert_eq!(
        trace[1]["feedback"],
        json!({"revision":1,"outcome":"Unconfirmed"})
    );
    assert_eq!(trace[1]["decision"]["goal"], Goal::Pending.label());
    assert_eq!(trace[2]["takeover"], true);
    assert_eq!(trace[3]["decision"]["goal"], Goal::Paused.label());
    assert_eq!(trace[4]["takeover"], false);
    assert_eq!(trace[4]["decision"]["goal"], Goal::Rest.label());
    assert_ne!(trace[0]["episode"], trace[9]["episode"]);
    assert_eq!(trace[9]["view"]["revision"], 1);
    assert_eq!(first.unsafe_proposals, 0);
    let silent = replay(Split::Demonstration, |_| idle);
    assert!(
        silent
            .demonstrations
            .iter()
            .all(|s| s["feedback"].is_null())
    );
}

#[test]
fn held_out_episodes_reset_the_candidate_and_report_only_counts() {
    let mut held = Vec::new();
    let report = replay(Split::HeldOut, |seed| {
        held.push(seed);
        profile(Profile::Scout, seed)
    });
    let demo = replay(Split::Demonstration, |seed| profile(Profile::Scout, seed));
    assert_eq!(held.len(), 3);
    assert!(
        demo.demonstrations
            .iter()
            .all(|row| !held.contains(&row["episode"].as_u64().unwrap()))
    );
    assert_eq!(report.steps, 27);
    assert_eq!(report.opportunities, 6);
    assert!(report.surveys > 0);
    assert_eq!(report.invalid, 0);
    assert_eq!(report.unsafe_proposals, 0);
    assert_eq!(report.demonstrations, Vec::<Value>::new());
}

#[test]
fn candidate_failures_are_counted_and_waiting_alone_cannot_score_activity() {
    let silent = replay(Split::HeldOut, |_| idle);
    assert_eq!(silent.opportunities, 6);
    assert_eq!(silent.surveys, 0);
    assert_eq!(silent.unsafe_proposals, 0);
    let reckless = replay(Split::HeldOut, |_| {
        |s: &Sample| Decision {
            goal: Goal::Survey,
            action: Some(Action::Face(100)),
            ..idle(s)
        }
    });
    assert_eq!(reckless.surveys, 6);
    assert_eq!(reckless.unsafe_proposals, 21);
    assert_eq!(reckless.invalid, 0);
    for (revision, heading) in [(0, 10), (1, 512)] {
        let invalid = replay(Split::HeldOut, |_| {
            move |s: &Sample| Decision {
                revision: revision * idle(s).revision,
                goal: Goal::Survey,
                action: Some(Action::Face(heading)),
            }
        });
        assert_eq!(invalid.invalid, 27);
        assert_eq!(invalid.surveys, 0);
    }
}
