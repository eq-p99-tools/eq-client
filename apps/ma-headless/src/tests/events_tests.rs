use super::*;
use eq_client_script::control::events;
use eq_network::client::{DecodeError, Record, RecordEvent};

#[test]
fn status_publishes_the_world_and_its_event_cursor_together() {
    let mut rig = Rig::new();
    let initial = rig.ready();
    let before = initial["agent"]["events"]["cursor"].as_u64().unwrap();
    for percent in 84 - u8::try_from(events::LIMIT).unwrap()..=84 {
        rig.host.receive(
            ClientEvent::World(WorldEvent::HealthPercent {
                spawn_id: 9,
                percent,
            }),
            rig.now,
        );
    }
    let status = rig.poll();
    let journal = &status["agent"]["events"];
    let cursor = before + u64::try_from(events::LIMIT).unwrap() + 1;
    assert_eq!(status["agent"]["player"]["hp_percent"], 84);
    assert_eq!(journal["cursor"], cursor);
    assert_eq!(journal["entries"].as_array().unwrap().len(), events::LIMIT);
    assert_eq!(events::read(journal, Some(before)), Err("resync_required"));
    assert_eq!(
        events::read(journal, None).unwrap(),
        json!({"cursor":cursor,"entries":[]})
    );
    assert_eq!(
        events::read(journal, Some(cursor - 1)).unwrap()["entries"],
        json!([{"seq":cursor,"kind":"health","spawn_id":9,"percent":84}])
    );
    assert_eq!(&rig.poll()["agent"]["events"], journal);
}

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
fn chat_records_keep_speech_private_when_not_understood_and_flag_decode_loss() {
    let mut rig = Rig::new();
    let before = rig.ready()["agent"]["events"]["cursor"].as_u64().unwrap();
    rig.host.receive(record(1, speech(100, "hello")), rig.now);
    rig.host.receive(record(2, speech(1, "unknown")), rig.now);
    let cursor = before + 1;
    assert_eq!(
        events::read(&rig.poll()["agent"]["events"], Some(before)).unwrap(),
        json!({"cursor":cursor,"entries":[
            {"seq":cursor,"kind":"chat","text":"hello","channel":"say","sender":"Rin","truncated":false}
        ]})
    );
    let failure = RecordEvent::DecodeError(DecodeError::new(0x1004, "ff", "unreadable"));
    rig.host.receive(record(3, failure), rig.now);
    let status = rig.poll();
    let journal = &status["agent"]["events"];
    assert_eq!(events::read(journal, Some(cursor)), Err("resync_required"));
    assert_eq!(journal, &json!({"cursor":cursor+1,"entries":[]}));
}

#[test]
fn a_soft_hyphen_in_speech_does_not_drop_the_event_history() {
    let mut rig = Rig::new();
    let cursor = rig.ready()["agent"]["events"]["cursor"].as_u64().unwrap();
    rig.host.receive(record(1, speech(100, "hello")), rig.now);
    rig.host
        .receive(record(2, speech(100, "ab\u{ad}cd")), rig.now);
    let report = events::read(&rig.poll()["agent"]["events"], Some(cursor)).unwrap();
    assert_eq!(report["entries"][0]["text"], "hello");
    assert!(
        report["entries"][1]["text"]
            .as_str()
            .unwrap()
            .ends_with(" cd")
    );
}
