//! Ordered game records take the same path as a policy observation.
use super::*;
use eq_client_agent::{AgentEvent, ChatChannel};
use eq_client_core::{
    control::{ControlAnswer, StunState},
    stamp::Admitted,
};
use eq_network::client::{DecodeError, Record, RecordEvent};

fn record(id: u64, event: RecordEvent) -> ClientEvent {
    ClientEvent::Record(Box::new(Record::new(
        "synthetic",
        "Test",
        "qeytoqrg",
        "fixture",
        id,
        event,
    )))
}

// A synthetic Titanium say with the speaker, channel and language skill.
fn speech(skill: u8, words: &str) -> RecordEvent {
    let mut body = vec![0; 148];
    body[64..67].copy_from_slice(b"Rin");
    body[132] = 8;
    body[144] = skill;
    body.extend_from_slice(words.as_bytes());
    body.push(0);
    RecordEvent::Chat(
        eq_network_game::chat::parse(0x1004, &body, false)
            .unwrap()
            .unwrap(),
    )
}

#[test]
fn heard_speech_keeps_order_and_a_decode_gap_revokes_the_observation() {
    let mut rig = Rig::new(
        2,
        &["--policy", "ipc://127.0.0.1:5000", "--eq-dir", "fixture"],
    );
    rig.host.connected();
    for update in zone::cache::tests::entry() {
        rig.host.apply(&update, rig.now, &mut rig.output);
    }
    rig.receive(ClientEvent::World(WorldEvent::HealthPercent {
        spawn_id: 9,
        percent: 84,
    }));
    rig.receive(ClientEvent::World(WorldEvent::ControlAnswer(Admitted {
        session_id: 7,
        event: ControlAnswer::Stun {
            revision: 0,
            state: StunState::Clear,
        },
    })));
    let mut cache = zone::cache::tests::ready_zone();
    rig.host.prepare(Some(&mut cache), rig.now, &mut rig.output);
    rig.receive(record(1, speech(100, "hello")));
    rig.receive(record(2, speech(1, "unintelligible")));
    rig.receive(record(3, speech(100, "ab\u{ad}cd")));
    rig.now += Duration::from_millis(50);
    rig.host.prepare(Some(&mut cache), rig.now, &mut rig.output);
    let step = rig.host.decide(rig.now, None, &mut rig.output).unwrap();
    let heard: Vec<_> = step
        .obs
        .events
        .iter()
        .filter_map(|event| match event {
            AgentEvent::Chat {
                channel: ChatChannel::Say,
                sender,
                text,
            } if sender == "Rin" => Some(text.as_str()),
            _ => None,
        })
        .collect();
    assert_eq!(heard.len(), 3);
    assert_eq!(heard[0], "hello");
    assert_ne!(heard[1], "unintelligible");
    assert!(heard[2].ends_with("cd"));
    rig.receive(record(
        4,
        RecordEvent::DecodeError(DecodeError::new(0x1004, "ff", "unreadable")),
    ));
    assert_eq!(rig.host.gap, Some(ObservationGap::Events(1)));
    assert!(rig.sent.try_recv().is_err());
}
