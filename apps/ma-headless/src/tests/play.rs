//! Shared script-control scenarios through the windowless host's inbox.
use super::{Host, Rig, camp, player, target::spawn};
use eq_client_script::control::play::testing::{self, Case, cases};
use eq_network::client::{ClientEvent, ConnectionStage, Wake};
use serde_json::json;
use std::{sync::mpsc, time::Duration};

#[test]
fn windowless_speech_and_attack_match_the_shared_command_cases() {
    for case in cases() {
        let mut rig = Rig::new();
        if case.saturated() {
            let (tx, rx) = mpsc::sync_channel(0);
            rig.host = Host::new(Duration::from_secs(20), tx, Wake::new());
            rig.sent = rx;
        }
        rig.host
            .receive(ClientEvent::World(case.entry(player(9))), rig.now);
        rig.host
            .receive(ClientEvent::Progress(ConnectionStage::Ready), rig.now);
        for event in Case::selection(spawn(42)) {
            rig.host.receive(ClientEvent::World(event), rig.now);
        }
        let view = rig.poll();
        let mut doc = camp(&view, 1);
        doc["action"] = case.action(&view["agent"]);
        rig.now += case.age();
        if let Some(event) = case.change() {
            rig.host.receive(ClientEvent::World(event), rig.now);
        }
        let result = rig.request(&doc);
        case.check(&result, &rig.sent, rig.now);
        assert_eq!(rig.request(&doc)["last_request"], result["last_request"]);
        assert!(rig.host.tick(rig.now).is_none());
        assert!(rig.sent.try_recv().is_err(), "{case:?}");

        if let Some((event, stop)) = case.stop() {
            rig.host.receive(ClientEvent::World(event), rig.now);
            let cleared = rig.poll();
            assert!(cleared["agent"]["target"].is_null());
            let mut off = camp(&cleared, 2);
            off["action"] = json!({"kind":"attack_off"});
            let result = rig.request(&off);
            stop.check(&result, &rig.sent, rig.now);
        }
    }
}

fn admitted() -> Rig {
    let mut rig = Rig::new();
    rig.host
        .receive(ClientEvent::World(testing::entry(player(9), true)), rig.now);
    rig.host
        .receive(ClientEvent::Progress(ConnectionStage::Ready), rig.now);
    rig
}

#[test]
fn windowless_target_checks_the_shared_identity_before_name_selection() {
    use eq_client_core::{
        ClientCommand, WorldEvent,
        stamp::Admitted,
        targets::{TargetAnswer, TargetCommand, TargetState},
    };
    let mut rig = admitted();
    for event in testing::cursor() {
        rig.host.receive(ClientEvent::World(event), rig.now);
    }
    let previous = rig.poll()["revision"].as_u64().unwrap();
    rig.host
        .receive(ClientEvent::World(testing::actor(spawn(42))), rig.now);
    let fresh = rig.poll();
    assert_eq!(fresh["session"]["target_method"], "nearest_name");
    let current = fresh["revision"].as_u64().unwrap();
    for (id, (revision, action, code)) in
        (1..).zip(testing::targets(&fresh["agent"], previous, current))
    {
        let mut doc = camp(&fresh, id);
        doc["observed_revision"] = json!(revision);
        doc["action"] = action;
        let result = rig.request(&doc);
        assert_eq!(result["last_request"]["code"], code);
        if code == "start_queued" {
            assert_eq!(result["run"]["phase"], "running");
            assert!(result["agent"]["target"].is_null());
        } else {
            assert!(rig.sent.try_recv().is_err());
        }
    }
    let Ok(ClientCommand::Target(sent)) = rig.sent.try_recv() else {
        panic!("missing target submission");
    };
    assert_eq!(sent.stamp.session_id, 7);
    assert_eq!(sent.stamp.created, rig.now);
    let TargetCommand::Select {
        request_id,
        spawn_id: Some(42),
        expected_pet: None,
    } = sent.command
    else {
        panic!("expected selected NPC");
    };
    assert!(request_id > 0);
    let answer = WorldEvent::TargetAnswer(Admitted {
        session_id: 7,
        event: TargetAnswer::Sent {
            request_id,
            state: TargetState {
                spawn_id: Some(42),
                revision: 1,
                available: true,
            },
        },
    });
    rig.host.receive(ClientEvent::World(answer), rig.now);
    let done = rig.poll();
    assert_eq!(done["run"]["phase"], "completed");
    assert_eq!(done["run"]["evidence"], "transport_submission");
    assert_eq!(done["agent"]["target"]["spawn_id"], 42);
    assert!(rig.sent.try_recv().is_err());
}

#[test]
fn windowless_camp_matches_the_shared_departure_cases() {
    use eq_client_core::CampStatus;
    for (event, evidence) in testing::departures() {
        let mut rig = admitted();
        let doc = camp(&rig.poll(), 1);
        let submitted = rig.request(&doc);
        assert_eq!(submitted["last_request"]["code"], "start_queued");
        testing::check_camp(&rig.sent, rig.now);
        rig.event(CampStatus::Preparing);
        let preparing = rig.request(&doc);
        assert!(preparing["session"]["camp"].is_null());
        assert_eq!(preparing["run"]["phase"], "running");
        rig.event(event);
        rig.host.close(&rig.files).unwrap();
        let closed = rig.read();
        assert_eq!(
            closed["session"]["camp"],
            json!({"admission_id":7,"destination":"desktop","evidence":evidence})
        );
        assert_eq!(
            closed["run"]["phase"],
            if evidence == "logout_reply" {
                "completed"
            } else {
                "failed"
            }
        );
        assert!(rig.sent.try_recv().is_err());
    }
}
