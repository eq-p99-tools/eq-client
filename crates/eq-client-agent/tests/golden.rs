//! The JSON mirrors let another implementation audit every map key and nil.
//! Never learn the expected bytes from the encoder under test.

use eq_client_agent::{
    Ability, ActionBatch, AgentIntent, AgentObservation, Frame, MELEE_ABILITIES, TickBatch,
    TrajectoryFileHeader, TrajectoryFrame, decode_frame, encode_frame,
};
use std::{fmt::Debug, fs, path::Path};

#[test]
fn wrapped_half_turns_choose_the_same_direction() {
    for delta in [256., -256., 768., -768.] {
        assert!((eq_client_agent::rightward_heading_delta(delta) - 256.).abs() < f32::EPSILON);
    }
}

#[test]
fn recorded_turns_replay_in_the_same_direction_across_north() {
    // At 240 heading units/s, one 100 ms decision covers up to 24 units.
    for (start, end, expected) in [
        (10.0, 500.0, 22.0),
        (500.0, 10.0, -22.0),
        (30.0, 12.0, 18.0),
        (12.0, 30.0, -18.0),
    ] {
        let change = eq_client_agent::rightward_heading_delta(end - start);
        assert!((change - expected).abs() < f32::EPSILON);
        let turn = (change / 24.0).clamp(-1.0, 1.0);
        let replayed = (start - turn * 24.0).rem_euclid(512.0);
        assert!((replayed - end).abs() < 1e-5);
    }
}

fn fixture<T: Frame + PartialEq + Debug>(name: &str) -> Vec<T> {
    let root = Path::new(env!("CARGO_MANIFEST_DIR")).join("fixtures/v1");
    let json = fs::read(root.join(format!("{name}.json"))).unwrap();
    let mirror: serde_json::Value = serde_json::from_slice(&json).unwrap();

    let bytes = if mirror.get("header").is_some() {
        fs::read(root.join(format!("{name}.eqtraj"))).unwrap()
    } else {
        // The trainer consumes a raw map. Exercise the TCP decoder by
        // prepending exactly the payload length the transport would send.
        let payload = fs::read(root.join(format!("{name}.msgpack"))).unwrap();
        let mut frame = u32::try_from(payload.len()).unwrap().to_be_bytes().to_vec();
        frame.extend(payload);
        frame
    };
    let mut remaining = bytes.as_slice();
    let values = if let Some(header) = mirror.get("header") {
        let (actual, rest) = TrajectoryFileHeader::decode_prefix(remaining).unwrap();
        assert_eq!(&serde_json::to_value(&actual).unwrap(), header);
        assert_eq!(
            actual.encode_prefix().unwrap(),
            &bytes[..bytes.len() - rest.len()]
        );
        remaining = rest;
        &mirror["frames"]
    } else {
        &mirror
    };
    let records = values
        .as_array()
        .map_or_else(|| std::slice::from_ref(values), Vec::as_slice);
    let mut decoded = Vec::new();
    for record in records {
        let (value, rest) = decode_frame::<T>(remaining).unwrap();
        let expected: T = serde_json::from_value(record.clone()).unwrap();
        assert_eq!(value, expected, "{name}");
        let wire = &remaining[..remaining.len() - rest.len()];
        assert_eq!(encode_frame(&expected).unwrap(), wire, "{name}");
        let raw: serde_json::Value = rmp_serde::from_slice(&wire[4..]).unwrap();
        assert_eq!(&raw, record, "{name}");
        decoded.push(value);
        remaining = rest;
    }
    assert!(remaining.is_empty(), "unexpected extra records in {name}");
    decoded
}

#[test]
fn named_observations_cover_the_canonical_skill_slots() {
    for name in ["observation_solo", "observation_group"] {
        let obs = fixture::<AgentObservation>(name).pop().unwrap();
        let slots: Vec<_> = obs.self_state.abilities.iter().map(|s| s.ability).collect();
        assert_eq!(slots, MELEE_ABILITIES);
    }
}

#[test]
fn replies_echo_the_full_input_identity() {
    let batch = fixture::<TickBatch>("ipc_tick_batch").pop().unwrap();
    let replies = fixture::<ActionBatch>("ipc_action_batch").pop().unwrap();
    assert_eq!(batch.batch_tick_id, replies.batch_tick_id);
    assert_eq!(batch.steps.len(), replies.actions.len());
    for step in batch.steps {
        let matches = replies
            .actions
            .iter()
            .filter(|reply| {
                (
                    reply.agent_id,
                    reply.session_id,
                    reply.control_epoch,
                    reply.tick_id,
                ) == (
                    step.agent_id,
                    step.session_id,
                    step.control_epoch,
                    step.tick_id,
                )
            })
            .count();
        assert_eq!(matches, 1);
    }
}

#[test]
fn concurrent_intents_and_takeover_stream() {
    for name in [
        "intent_concurrent",
        "intent_steer",
        "intent_stick",
        "intent_navigate",
        "intent_face",
        "intent_clear",
    ] {
        assert_eq!(fixture::<AgentIntent>(name).len(), 1);
    }
    let frames = fixture::<TrajectoryFrame>("trajectory_human_takeover");
    let [model, human, handback, missed] = frames.as_slice() else {
        panic!("incomplete takeover")
    };
    assert_eq!(model.episode_id, handback.episode_id);
    assert!(
        model.control_epoch < human.control_epoch && human.control_epoch < handback.control_epoch
    );
    assert_eq!(
        human.extra_human_actions,
        [eq_client_agent::CombatOverflowAction::Ability(
            Ability::Bash
        )]
    );
    assert!(handback.recurrent_reset && !handback.episode_reset);
    assert!(missed.fallback_tick);
    assert_eq!(missed.intent, AgentIntent::default());
}
