use super::{
    Rig,
    attack::selected,
    camp, entered,
    target::{empty_cursor, spawn},
};
use eq_client_core::{
    Capability, ClientCommand, SpawnKind, WorldEvent,
    socials::{Assisted, SocialCommand},
    targets::TargetCommand,
};
use eq_network::client::{ClientEvent, ConnectionStage};
use serde_json::{Value, json};
use std::time::Duration;

fn ready() -> Rig {
    let mut rig = Rig::new();
    let mut admission = entered(7);
    if let ClientEvent::World(WorldEvent::Entered { capabilities, .. }) = &mut admission {
        capabilities.extend([Capability::Assisting, Capability::Targeting]);
    }
    rig.host.receive(admission, rig.now);
    rig.host
        .receive(ClientEvent::Progress(ConnectionStage::Ready), rig.now);
    let mut peer = spawn(5);
    peer.kind = SpawnKind::Player;
    peer.name = "Rin".into();
    rig.host.receive(
        ClientEvent::World(WorldEvent::Spawns(vec![peer, spawn(6)])),
        rig.now,
    );
    empty_cursor(&mut rig);
    selected(&mut rig, Some(5), 1);
    rig
}

fn request(status: &Value, id: u64) -> Value {
    let mut request = camp(status, id);
    request["action"] = json!({
        "kind":"assist", "spawn_id":5, "revision":status["agent"]["target"]["revision"]
    });
    request
}

fn send(rig: &mut Rig) {
    let request = request(&rig.poll(), 1);
    let status = rig.request(&request);
    assert_eq!(status["last_request"]["outcome"], "accepted");
    assert_eq!(status["run"]["evidence"], "local_queue");
    let ClientCommand::Social(sent) = rig.sent.try_recv().unwrap() else {
        panic!("expected assist");
    };
    assert_eq!(sent.stamp.session_id, 7);
    assert!(matches!(
        sent.command,
        SocialCommand::Assist { spawn_id: 5 }
    ));
    assert!(rig.sent.try_recv().is_err());
}

fn answer(rig: &mut Rig, target: Option<u16>) {
    rig.host.receive(
        ClientEvent::World(WorldEvent::Assisted(Assisted { target })),
        rig.now,
    );
}

#[test]
fn only_one_pending_assist_can_select_a_known_target() {
    let mut rig = ready();
    answer(&mut rig, Some(6));
    assert!(rig.sent.try_recv().is_err());
    send(&mut rig);
    let duplicate = request(&rig.poll(), 2);
    assert_eq!(
        rig.request(&duplicate)["last_request"]["outcome"],
        "rejected"
    );
    answer(&mut rig, Some(6));
    let ClientCommand::Target(sent) = rig.sent.try_recv().unwrap() else {
        panic!("expected target only");
    };
    assert_eq!(sent.stamp.session_id, 7);
    assert!(matches!(
        sent.command,
        TargetCommand::Select {
            spawn_id: Some(6),
            ..
        }
    ));
    answer(&mut rig, Some(5));
    assert!(rig.sent.try_recv().is_err());
}

#[test]
fn no_retarget_after_reselection_timeout_unknown_actor_or_empty_answer() {
    for case in ["reselected", "timeout", "unseen", "empty"] {
        let mut rig = ready();
        send(&mut rig);
        let target = match case {
            "reselected" => {
                selected(&mut rig, Some(6), 2);
                selected(&mut rig, Some(5), 3);
                Some(6)
            }
            "timeout" => {
                rig.now += Duration::from_secs(8);
                assert!(rig.host.tick(rig.now).is_none());
                let duplicate = request(&rig.poll(), 2);
                assert_eq!(
                    rig.request(&duplicate)["last_request"]["outcome"],
                    "rejected"
                );
                Some(6)
            }
            "unseen" => Some(99),
            _ => None,
        };
        answer(&mut rig, target);
        assert!(rig.sent.try_recv().is_err(), "{case}");
    }
}

#[test]
fn a_stale_assist_is_rejected_before_it_reaches_the_queue() {
    let mut rig = ready();
    let doc = request(&rig.poll(), 1);
    selected(&mut rig, Some(6), 2);
    selected(&mut rig, Some(5), 3);
    assert_eq!(rig.request(&doc)["last_request"]["outcome"], "rejected");
    assert!(rig.sent.try_recv().is_err());
}
