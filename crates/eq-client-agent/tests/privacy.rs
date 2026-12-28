//! Verify recording privacy on the actual serialized bytes.

use eq_client_agent::{
    AgentEvent, CampFilter, ChatChannel, CombatRole, ConColor, FrameError, GoalDirective, HostKind,
    PendingInviteObs, SocialAction, TrajectoryFileHeader, TrajectoryFrame, decode_frame,
    encode_frame,
};

#[test]
fn recording_filters_incoming_and_outgoing_text_before_encoding() {
    let source = include_bytes!("../fixtures/v1/trajectory_human_takeover.eqtraj");
    let (mut header, frames) = TrajectoryFileHeader::decode_prefix(source).unwrap();
    assert!(!header.debug_text_included);
    let (_, rest) = decode_frame::<TrajectoryFrame>(frames).unwrap();
    let (mut frame, _) = decode_frame::<TrajectoryFrame>(rest).unwrap();
    let [
        actor,
        target,
        member,
        inviter,
        sender,
        incoming,
        recipient,
        outgoing,
    ] = [
        "actor-name",
        "target-name",
        "group-name",
        "inviter-name",
        "sender-name",
        "incoming-text",
        "recipient-name",
        "outgoing-text",
    ];
    frame.obs.nearby[0].name = actor.into();
    frame.obs.target.as_mut().unwrap().name = target.into();
    frame.obs.group[0].name = member.into();
    frame.obs.pending_invite = Some(PendingInviteObs {
        invitation_id: 17,
        inviter: inviter.into(),
    });
    frame.obs.events.push(AgentEvent::Chat {
        channel: ChatChannel::Tell,
        sender: sender.into(),
        text: incoming.into(),
    });
    frame.intent.social.push(SocialAction::Chat {
        channel: ChatChannel::Tell,
        target: Some(recipient.into()),
        text: outgoing.into(),
    });
    let mut data = header.encode_prefix().unwrap();
    let record = header.encode_record(frame.clone()).unwrap();
    assert_eq!(record, encode_frame(&frame).unwrap());
    data.extend(record);
    header.debug_text_included = true;
    let debug = header.encode_record(frame).unwrap();
    for text in [
        actor, target, member, inviter, sender, incoming, recipient, outgoing,
    ] {
        assert!(
            debug
                .windows(text.len())
                .any(|window| window == text.as_bytes())
        );
        assert!(
            !data
                .windows(text.len())
                .any(|window| window == text.as_bytes())
        );
    }
}

#[test]
fn only_debug_recordings_keep_camp_filter_names() {
    let source = include_bytes!("../fixtures/v1/trajectory_human_takeover.eqtraj");
    let (header, frames) = TrajectoryFileHeader::decode_prefix(source).unwrap();
    let (mut frame, _) = decode_frame::<TrajectoryFrame>(frames).unwrap();
    let camp = |allowed_names, excluded_names| GoalDirective::HoldCamp {
        x: 1.0,
        y: 2.0,
        z: 3.0,
        radius: 40.0,
        role: CombatRole::MainTank,
        filter: CampFilter {
            allow_neutral: true,
            max_con_color: Some(ConColor::Blue),
            allowed_names,
            excluded_names,
        },
    };
    let redacted = camp(vec![], vec![]);
    let mut debug = header.clone();
    debug.debug_text_included = true;
    for (allowed, excluded) in [
        (vec!["camp-allow".into()], vec![]),
        (vec![], vec!["camp-exclude".into()]),
        (vec!["camp-allow".into()], vec!["camp-exclude".into()]),
    ] {
        frame.obs.goal = camp(allowed, excluded);
        let record = header.encode_record(frame.clone()).unwrap();
        assert_eq!(record, encode_frame(&frame).unwrap());
        let (saved, _) = decode_frame::<TrajectoryFrame>(&record).unwrap();
        assert_eq!(saved.obs.goal, redacted);
        let bytes = debug.encode_record(frame.clone()).unwrap();
        let (saved, _) = decode_frame::<TrajectoryFrame>(&bytes).unwrap();
        assert_eq!(saved.obs.goal, frame.obs.goal);
    }
}

#[test]
fn file_requires_magic_and_a_compatible_header() {
    let mut header = TrajectoryFileHeader::new(HostKind::Headless, 123);
    let mut bytes = header.encode_prefix().unwrap();
    assert_eq!(&bytes[..8], b"EQTRJ001");
    assert!(matches!(
        TrajectoryFileHeader::decode_prefix(&bytes[..7]),
        Err(FrameError::Incomplete)
    ));
    bytes[7] = b'2';
    assert!(matches!(
        TrajectoryFileHeader::decode_prefix(&bytes),
        Err(FrameError::Magic)
    ));
    header.schema_version += 1;
    assert!(matches!(header.encode_prefix(), Err(FrameError::Version)));
}
