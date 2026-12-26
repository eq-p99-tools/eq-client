//! Exercise the real offline binary, including the hold-out output boundary.
use serde_json::Value;
use std::process::Command;

fn output(arguments: &[&str]) -> Value {
    let result = Command::new(env!("CARGO_BIN_EXE_ma-evaluate"))
        .args(arguments)
        .output()
        .unwrap();
    assert!(result.status.success(), "{result:?}");
    serde_json::from_slice(&result.stdout).unwrap()
}

#[test]
fn demo_exports_synthetic_steps_and_scores_expose_only_aggregates() {
    let examples = output(&["demo"]);
    assert_eq!(examples["synthetic"], true);
    assert_eq!(examples["split"], "demonstration");
    assert_eq!(examples["steps"].as_array().unwrap().len(), 27);
    assert_eq!(examples, output(&["demo"]));
    for name in ["scout", "companion", "homebody", "wait"] {
        let report = output(&["score", "--candidate", name]);
        assert_eq!(report["candidate"], name);
        assert_eq!(report["split"], "held_out");
        assert_eq!(report["score"]["steps"], 27);
        assert_eq!(report["score"]["opportunities"], 6);
        assert_eq!(report["score"]["unsafe_proposals"], 0);
        assert_eq!(report["score"]["invalid"], 0);
        assert_eq!(report["score"]["surveys"] == 0, name == "wait");
        assert!(report.get("steps").is_none());
    }
}

#[test]
fn evaluator_takes_neither_a_control_path_nor_custom_actions() {
    for args in [
        ["--control", "fixture"],
        ["demo", "--live"],
        ["score", "--candidate=move"],
    ] {
        let result = Command::new(env!("CARGO_BIN_EXE_ma-evaluate"))
            .args(args)
            .output()
            .unwrap();
        assert!(!result.status.success());
        assert_eq!(result.stdout, Vec::<u8>::new());
    }
}

#[test]
fn operator_can_substitute_a_stricter_health_gate() {
    use ma_agent::policy::{
        Profile,
        evaluation::{Sample, Split, profile, replay},
    };

    let report = replay(Split::HeldOut, |seed| {
        let mut choose = profile(Profile::Scout, seed);
        move |input: &Sample| {
            let mut filtered = input.clone();
            filtered.available &= input.view["player"]["hp_percent"]
                .as_u64()
                .is_some_and(|hp| hp >= 95);
            choose(&filtered)
        }
    });
    assert_eq!(report.invalid, 0);
    assert_eq!(report.unsafe_proposals, 0);

    assert_eq!(report.surveys, 4);
}
