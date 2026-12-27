//! Headless runs the ordinary name-selection path against received actors.
use super::{Rig, entered};
use eq_client_core::{
    Capability, ClientCommand, SpawnKind, SpawnState, WorldEvent, WorldPosition,
    inventory::InventoryUpdate,
    stamp::Admitted,
    targets::{TargetAnswer, TargetCommand, TargetState},
};
use eq_network::client::{ClientEvent, ConnectionStage};
use serde_json::{Value, json};
use std::time::Duration;

fn game(rig: &mut Rig, event: WorldEvent) {
    rig.host.receive(ClientEvent::World(event), rig.now);
}

fn ready() -> Rig {
    let mut rig = Rig::new();
    let mut event = entered(7);
    if let ClientEvent::World(WorldEvent::Entered {
        capabilities,
        far_clip,
        ..
    }) = &mut event
    {
        capabilities.push(Capability::Targeting);
        *far_clip = Some(40.0);
    }
    rig.host.receive(event, rig.now);
    rig.host
        .receive(ClientEvent::Progress(ConnectionStage::Ready), rig.now);
    game(&mut rig, WorldEvent::Spawns(vec![spawn(5)]));
    rig
}

pub(super) fn empty_cursor(rig: &mut Rig) {
    game(
        rig,
        WorldEvent::Inventory(InventoryUpdate::Snapshot(vec![])),
    );
    game(
        rig,
        WorldEvent::CoinsElsewhere {
            cursor: eq_client_core::Coins::default(),
            bank: eq_client_core::Coins::default(),
            given: eq_client_core::Coins::default(),
            offered: eq_client_core::Coins::default(),
        },
    );
}

pub(super) fn ask(start: &Value, id: u64) -> Value {
    let actor = &start["agent"]["nearby"][0];
    assert_eq!(actor["spawn_id"], 5);
    assert!(actor["revision"].as_u64().unwrap() > 0);
    let mut doc = super::camp(start, id);
    doc["action"] = json!({"kind":"target","spawn_id":5,"revision":actor["revision"]});
    doc
}

fn sent(rig: &mut Rig, session_id: u64, request_id: u64) {
    game(
        rig,
        WorldEvent::TargetAnswer(Admitted {
            session_id,
            event: TargetAnswer::Sent {
                request_id,
                state: TargetState {
                    spawn_id: Some(5),
                    revision: 1,
                    available: true,
                },
            },
        }),
    );
}

#[test]
fn a_selection_waits_for_the_matching_worker_submission_without_claiming_server_acceptance() {
    let mut rig = ready();
    empty_cursor(&mut rig);
    let start = rig.poll();
    let request = ask(&start, 1);
    let queued = rig.request(&request);
    assert_eq!(queued["last_request"]["outcome"], "accepted");
    assert_eq!(queued["run"]["phase"], "running");
    assert!(queued["agent"]["target"].is_null());
    let ClientCommand::Target(select) = rig.sent.try_recv().unwrap() else {
        panic!("missing selection");
    };
    assert_eq!(select.stamp.session_id, 7);
    let TargetCommand::Select {
        request_id,
        spawn_id: Some(5),
        expected_pet: None,
    } = select.command
    else {
        panic!("unexpected selection");
    };
    sent(&mut rig, 12, request_id);
    assert_eq!(rig.poll()["run"]["phase"], "running");
    sent(&mut rig, 7, request_id);
    let done = rig.request(&request);
    assert_eq!(done["agent"]["target"]["spawn_id"], 5);
    assert_eq!(done["run"]["phase"], "completed");
    assert_eq!(done["run"]["evidence"], "transport_submission");
    assert!(rig.sent.try_recv().is_err());
}

pub(super) fn spawn(spawn_id: u16) -> SpawnState {
    SpawnState {
        body_type: None,
        class: None,
        spawn_id,
        name: "a_rat".into(),
        kind: SpawnKind::Npc,
        race: 1,
        gender: 0,
        position: WorldPosition::default(),
        velocity: [0.0; 3],
        forward: 0.0,
        walk_speed: 0.0,
        run_speed: 0.0,
        size: 0.0,
        invisible: false,
        appearance: eq_client_core::appearance::Appearance::default(),
        level: 0,
        listing: eq_client_core::listing::Listing::default(),
        name_parts: eq_client_core::names::NameParts::default(),
        pet_owner: None,
        hp_percent: None,
        posture: None,
    }
}

#[test]
fn unknown_cursor_hidden_replaced_and_unobserved_actors_never_submit() {
    let mut rig = ready();
    let start = rig.poll();
    let request = ask(&start, 1);
    assert_eq!(
        rig.request(&request)["last_request"]["code"],
        "cursor_inventory_unknown"
    );
    empty_cursor(&mut rig);
    let mut invented = ask(&start, 2);
    invented["action"]["revision"] = json!(12345);
    assert_eq!(
        rig.request(&invented)["last_request"]["code"],
        "actor_not_observed"
    );
    game(&mut rig, WorldEvent::Spawns(vec![spawn(5)]));
    assert_eq!(
        rig.request(&ask(&start, 3))["last_request"]["code"],
        "actor_changed"
    );
    let mut far = spawn(5);
    far.position.x = 100.0;
    game(&mut rig, WorldEvent::Spawns(vec![far]));
    let beyond = rig.poll();
    assert_eq!(
        rig.request(&ask(&beyond, 4))["last_request"]["code"],
        "target_unavailable"
    );
    let mut hidden = spawn(5);
    hidden.invisible = true;
    game(&mut rig, WorldEvent::Spawns(vec![hidden]));
    assert_eq!(rig.poll()["agent"]["nearby"], json!([]));
    assert!(rig.sent.try_recv().is_err());
}

#[test]
fn stale_selection_refusal_and_timeout_cannot_upgrade_to_success() {
    for case in ["replacement", "refusal", "timeout"] {
        let mut rig = ready();
        empty_cursor(&mut rig);
        let start = rig.poll();
        let request = ask(&start, 1);
        assert_eq!(rig.request(&request)["run"]["phase"], "running");
        let ClientCommand::Target(select) = rig.sent.try_recv().unwrap() else {
            panic!("missing selection");
        };
        let TargetCommand::Select { request_id, .. } = select.command else {
            panic!("not select");
        };
        match case {
            "replacement" => game(&mut rig, WorldEvent::Spawns(vec![spawn(5)])),
            "refusal" => game(
                &mut rig,
                WorldEvent::TargetAnswer(Admitted {
                    session_id: 7,
                    event: TargetAnswer::Rejected {
                        request_id,
                        spawn_id: Some(5),
                        state: None,
                        reason: "not public".into(),
                    },
                }),
            ),
            _ => {
                rig.now += Duration::from_secs(8);
                assert!(rig.host.tick(rig.now).is_none());
            }
        }
        assert_eq!(rig.poll()["run"]["phase"], "failed");
        sent(&mut rig, 7, request_id);
        let result = rig.poll();
        assert_eq!(result["run"]["phase"], "failed");
        assert!(!result.to_string().contains("not public"));
        assert!(rig.sent.try_recv().is_err());
    }
}

#[test]
fn equal_names_require_the_ordinary_name_resolver_to_choose_the_requested_actor() {
    let mut rig = ready();
    empty_cursor(&mut rig);
    game(&mut rig, WorldEvent::Spawns(vec![spawn(4)]));
    let doc = rig.poll();
    assert_eq!(doc["session"]["capabilities"], json!(["camp", "target"]));
    let actors = doc["agent"]["nearby"].as_array().unwrap();
    let actor = actors.iter().find(|a| a["spawn_id"] == 5).unwrap();
    let mut request = super::camp(&doc, 1);
    request["action"] = json!({"kind":"target","spawn_id":5,"revision":actor["revision"]});
    assert_eq!(
        rig.request(&request)["last_request"]["code"],
        "target_name_mismatch"
    );
    assert!(rig.sent.try_recv().is_err());
}

#[test]
fn a_second_page_selection_rechecks_the_actor_before_sending() {
    for replaced in [false, true] {
        let mut rig = ready();
        empty_cursor(&mut rig);
        let mut farther = spawn(5);
        farther.position.x = 2.0;
        farther.name = "a_spider".into();
        let mut actors: Vec<_> = (10..=21).map(spawn).collect();
        actors.push(farther.clone());
        game(&mut rig, WorldEvent::Spawns(actors));
        let doc = rig.poll();
        let actor = &doc["agent"]["nearby_more"][0];
        assert_eq!(actor["spawn_id"], 5);
        let mut request = super::camp(&doc, 1);
        request["action"] = json!({"kind":"target","spawn_id":5,"revision":actor["revision"]});
        if replaced {
            game(&mut rig, WorldEvent::Spawns(vec![farther]));
            assert_eq!(
                rig.request(&request)["last_request"]["code"],
                "actor_changed"
            );
        } else {
            assert_eq!(rig.request(&request)["last_request"]["outcome"], "accepted");
            let ClientCommand::Target(select) = rig.sent.try_recv().unwrap() else {
                panic!("missing selection");
            };
            assert!(matches!(
                select.command,
                TargetCommand::Select {
                    spawn_id: Some(5),
                    ..
                }
            ));
        }
        assert!(rig.sent.try_recv().is_err());
    }
}
