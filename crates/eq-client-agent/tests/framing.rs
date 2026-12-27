//! Boundary checks for both the trajectory reader and the batched transport.

use eq_client_agent::{
    ActionBatch, AgentIntent, ChatChannel, FrameError, MAX_FRAME_BYTES, SocialAction, TickBatch,
    decode_frame, encode_frame,
};

#[test]
fn truncated_or_oversized_input_cannot_consume_the_next_record() {
    let bytes = encode_frame(&AgentIntent::default()).unwrap();
    for end in 0..bytes.len() {
        assert!(matches!(
            decode_frame::<AgentIntent>(&bytes[..end]),
            Err(FrameError::Incomplete)
        ));
    }
    let mut double = bytes.clone();
    double.extend_from_slice(&bytes);
    let (_, rest) = decode_frame::<AgentIntent>(&double).unwrap();
    assert_eq!(rest, bytes);
    let invalid = u32::try_from(MAX_FRAME_BYTES + 1).unwrap().to_be_bytes();
    assert!(matches!(
        decode_frame::<AgentIntent>(&invalid),
        Err(FrameError::TooLarge)
    ));
    let payload = u32::try_from(double.len() - 4).unwrap();
    double[..4].copy_from_slice(&payload.to_be_bytes());
    assert!(matches!(
        decode_frame::<AgentIntent>(&double),
        Err(FrameError::Trailing)
    ));
    assert!(matches!(
        decode_frame::<AgentIntent>(&[0, 0, 0, 1, 0xc1]),
        Err(FrameError::Decode(_))
    ));
}

#[test]
fn limit_excludes_the_prefix() {
    let message = |size| AgentIntent {
        social: vec![SocialAction::Chat {
            channel: ChatChannel::Group,
            target: None,
            text: "x".repeat(size),
        }],
        ..AgentIntent::default()
    };
    // Use the same str32 length marker as the boundary case.
    let overhead = encode_frame(&message(65536)).unwrap().len() - 65536 - 4;
    let full = message(MAX_FRAME_BYTES - overhead);
    let bytes = encode_frame(&full).unwrap();
    assert_eq!(decode_frame::<AgentIntent>(&bytes).unwrap().0, full);
    assert!(matches!(
        encode_frame(&message(MAX_FRAME_BYTES - overhead + 1)),
        Err(FrameError::TooLarge)
    ));
}

#[test]
fn version_checks_include_the_nested_observations() {
    let mut batch: TickBatch =
        serde_json::from_str(include_str!("../fixtures/v1/ipc_tick_batch.json")).unwrap();
    batch.steps[1].obs.schema_version += 1;
    assert!(matches!(encode_frame(&batch), Err(FrameError::Version)));
    let mut reply: ActionBatch =
        serde_json::from_str(include_str!("../fixtures/v1/ipc_action_batch.json")).unwrap();
    reply.protocol_version += 1;
    let payload = rmp_serde::to_vec_named(&reply).unwrap();
    let mut bytes = u32::try_from(payload.len()).unwrap().to_be_bytes().to_vec();
    bytes.extend_from_slice(&payload);
    assert!(matches!(
        decode_frame::<ActionBatch>(&bytes),
        Err(FrameError::Version)
    ));
}
