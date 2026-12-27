use super::observation;
use serde_json::{Value, json};

fn status() -> Value {
    let position = json!({"x": 1, "y": -1.25, "z": 0, "extra": "private"});
    json!({
        "instance": "private",
        "runbook": {"notes": "private"},
        "revision": 9,
        "admission_id": 23,
        "world": {"zone": "example", "admission_id": 23, "extra": "private"},
        "agent": {
            "version": 1,
            "connection_revision": 2,
            "player": {
                "heading": 31.25, "position": position, "hp_percent": null, "name": "private"
            },
            "target": {"spawn_id": 3, "revision": 41, "hp_percent": 50, "extra": "private"},
            "nearby": [{
                "spawn_id": 3, "revision": 41, "name": "Example", "kind": "npc",
                "distance": 12, "position": position, "extra": "private", "hp_percent": 50
            }],
            "raw": "private"
        }
    })
}

#[test]
fn perception_is_optional_scoped_to_this_roster_and_projected_without_diagnostics() {
    let mut doc = status();
    assert!(observation(&doc).unwrap().get("perception").is_none());
    doc["agent"]["group"] = json!({"members":["Rin"],"truncated":false,"leader":null});
    doc["agent"]["perception"] = json!({
        "admission_id":23,"mana":25,"endurance":null,"selection_revision":null,
        "group_hp_percent":[30],"buffs":null,"buffs_truncated":false,
        "ground":[{"drop_id":7,"revision":5,"distance":3.0,"position":{"x":3.0,"y":0.0,"z":0.0},
            "internal":"private"}],"ground_truncated":false,"notes":"private"
    });
    let view = observation(&doc).unwrap();
    assert!(!view.to_string().contains("private"));
    let perception = &view["perception"];
    assert_eq!(perception["mana"], 25);
    assert_eq!(perception["group_hp_percent"], json!([30]));
    assert_eq!(perception["buffs"], Value::Null);
    assert_eq!(perception["ground"][0]["revision"], 5);
    for (path, value) in [
        ("/admission_id", json!(24)),
        ("/group_hp_percent", json!([])),
        ("/group_hp_percent/0", json!(101)),
        ("/ground/0/revision", json!(0)),
        ("/mana", json!(-1)),
    ] {
        let mut invalid = doc.clone();
        *invalid["agent"]["perception"].pointer_mut(path).unwrap() = value;
        assert_eq!(observation(&invalid), Err("invalid_status"), "{path}");
    }
}

#[test]
fn observation_includes_only_the_public_fields_at_each_level() {
    let position = json!({"x": 1, "y": -1.25, "z": 0});
    assert_eq!(
        observation(&status()).unwrap(),
        json!({
            "revision": 9,
            "connection_revision": 2,
            "world": {"zone": "example", "admission_id": 23},
            "player": {"position": position, "heading": 31.25, "hp_percent": null},
            "target": {"spawn_id": 3, "revision": 41, "hp_percent": 50},
            "nearby": [{
                "spawn_id": 3, "revision": 41, "name": "Example", "kind": "npc",
                "distance": 12, "position": position
            }]
        })
    );
}

#[test]
fn group_observations_distinguish_unsupported_solo_and_unknown_leadership() {
    let mut doc = status();
    assert!(observation(&doc).unwrap().get("group").is_none());
    doc["agent"]["group"] = Value::Null;
    assert_eq!(observation(&doc).unwrap().get("group"), Some(&Value::Null));
    for leader in [
        Value::Null,
        json!({"kind":"self"}),
        json!({"kind":"other","name":"Rin"}),
    ] {
        let group = json!({"members":["Rin","Ivy"], "leader":leader, "truncated":false});
        doc["agent"]["group"] = group.clone();
        doc["agent"]["group"]["extra"] = json!("private");
        if !leader.is_null() {
            doc["agent"]["group"]["leader"]["extra"] = json!("private");
        }
        assert_eq!(observation(&doc).unwrap()["group"], group);
    }
    let full = json!({"members":["A","B","C","D","E"], "leader":null, "truncated":true});
    doc["agent"]["group"] = full.clone();
    assert_eq!(observation(&doc).unwrap()["group"], full);
}

#[test]
fn group_observations_reject_unbounded_or_malformed_rosters() {
    for bad in [
        json!([]),
        json!({"members":[], "truncated":false}),
        json!({"leader":null, "members":[]}),
        json!({"leader":null,"members":["A","B","C","D","E","F"],"truncated":true}),
        json!({"leader":null,"members":["A\nB"],"truncated":false}),
        json!({"leader":null,"members":[""],"truncated":false}),
        json!({"leader":{"kind":"other","name":"x".repeat(129)},"members":[],"truncated":false}),
        json!({"leader":{"kind":"other"},"members":[],"truncated":false}),
        json!({"leader":{"kind":"unknown"},"members":[],"truncated":false}),
    ] {
        let mut doc = status();
        doc["agent"]["group"] = bad;
        assert_eq!(observation(&doc), Err("invalid_status"));
    }
}

#[test]
fn absent_world_or_unsupported_agent_has_no_observation() {
    for (path, value) in [
        ("/world", Value::Null),
        ("/agent", Value::Null),
        ("/agent/version", json!(2)),
        ("/agent/version", json!(true)),
        ("/agent/version", json!(1.0)),
    ] {
        let mut doc = status();
        *doc.pointer_mut(path).unwrap() = value;
        assert_eq!(observation(&doc), Err("agent_unavailable"), "{path}");
    }
    let mut doc = status();
    doc["world"]["zone"] = json!("");
    doc["agent"] = Value::Null;
    assert_eq!(observation(&doc), Err("invalid_status"));
}

#[test]
fn a_missing_target_and_unknown_health_stay_unknown() {
    let mut doc = status();
    doc["agent"]["target"] = Value::Null;
    doc["agent"]["nearby"] = json!([]);
    doc["agent"]["player"]
        .as_object_mut()
        .unwrap()
        .remove("hp_percent");
    let view = observation(&doc).unwrap();
    assert_eq!(view["nearby"], json!([]));
    assert_eq!(view.get("target"), Some(&Value::Null));
    assert_eq!(view["player"].get("hp_percent"), Some(&Value::Null));
}

#[test]
fn length_counts_characters_and_twelve_candidates_keep_their_order_and_exact_ids() {
    let mut doc = status();
    doc["revision"] = json!(0);
    doc["agent"]["connection_revision"] = json!(0);
    doc["world"]["zone"] = json!("é".repeat(128));
    doc["agent"]["player"]["hp_percent"] = json!(0);
    doc["agent"]["target"]["hp_percent"] = json!(100);
    let mut candidate = doc["agent"]["nearby"][0].clone();
    candidate["name"] = json!("\u{301}Écho's \"mark\" \\");
    candidate["revision"] = json!(u64::MAX);
    let mut actors = vec![candidate; 12];
    for (index, actor) in actors.iter_mut().enumerate() {
        actor["spawn_id"] = json!(usize::from(u16::MAX) - index);
    }
    doc["agent"]["nearby"] = json!(actors);
    let view = observation(&doc).unwrap();
    assert_eq!(view["connection_revision"], 0);
    assert_eq!(view["player"]["hp_percent"], 0);
    assert_eq!(view["target"]["hp_percent"], 100);
    assert_eq!(view["nearby"].as_array().unwrap().len(), 12);
    for (index, actor) in actors.iter().enumerate() {
        let row = &view["nearby"][index];
        assert_eq!(row["spawn_id"], actor["spawn_id"]);
        assert_eq!(row["revision"], u64::MAX);
        assert_eq!(row["name"], actor["name"]);
    }
    actors.push(actors[0].clone());
    doc["agent"]["nearby"] = json!(actors);
    assert_eq!(observation(&doc), Err("invalid_status"));
}

#[test]
fn a_malformed_nested_field_refuses_the_entire_observation() {
    for (path, value) in [
        ("/revision", json!(-1)),
        ("/admission_id", json!(24)),
        ("/admission_id", json!(23.0)),
        ("/world/admission_id", json!(0)),
        ("/world/zone", json!("")),
        ("/world/zone", json!("é".repeat(129))),
        ("/world/zone", json!("bad\nzone")),
        ("/agent/connection_revision", json!(true)),
        ("/agent/player", json!([])),
        ("/agent/player/position/z", json!(1e40)),
        ("/agent/player/heading", json!(false)),
        ("/agent/player/hp_percent", json!(1.0)),
        ("/agent/target", json!([])),
        ("/agent/target/hp_percent", json!(101)),
        ("/agent/target/revision", json!(0)),
        ("/agent/target/spawn_id", json!(65536)),
        ("/agent/nearby", json!({})),
        ("/agent/nearby/0/name", json!("a\u{200b}b")),
        ("/agent/nearby/0/kind", json!("x".repeat(129))),
        ("/agent/nearby/0/distance", json!(-1e40)),
        ("/agent/nearby/0/position/x", json!("1")),
        ("/agent/nearby/0/spawn_id", json!(0)),
        ("/agent/nearby/0/revision", json!(true)),
    ] {
        let mut doc = status();
        *doc.pointer_mut(path).unwrap() = value;
        assert_eq!(observation(&doc), Err("invalid_status"), "{path}");
    }
}

#[test]
fn inventory_is_scoped_and_bounded_and_does_not_copy_extra_fields() {
    let mut doc = status();
    assert!(observation(&doc).unwrap().get("inventory").is_none());
    let mut inventory = json!({
        "admission_id":23, "worker_revision":4, "received":true, "stale":false,
        "ground_drop_projected":false,"correction_pending":false,"bandage_stock_pending":false,
        "predicted":true, "moves_pending":true, "inventory_capability":false,
        "cursor_coins":null,
        "contents":{
            "cursor_item":false, "cursor_queue":true,
            "packs":vec![json!({"item":null,"cells":[],"partial":false});8]
        }
    });
    let item = json!({"id":37,"name":"Fixture","stack_count":1,"bag_slots":0});
    inventory["contents"]["packs"][0] = json!({
        "item":{"id":3,"name":"Bag","stack_count":null,"bag_slots":2},
        "cells":[null,item],"partial":false
    });
    doc["agent"]["inventory"] = inventory.clone();
    doc["agent"]["inventory"]["contents"]["packs"][0]["cells"][1]["extra"] = json!("private");
    doc["agent"]["inventory"]["other"] = json!("private");
    assert_eq!(observation(&doc).unwrap()["inventory"], inventory);
    for (ptr, bad) in [
        ("/admission_id", json!(24)),
        ("/correction_pending", json!(true)),
        ("/received", json!(false)),
        ("/stale", json!(true)),
        ("/moves_pending", Value::Null),
        ("/contents/packs", json!([])),
        ("/contents/packs/0/cells", json!([null])),
        ("/contents/packs/0/cells/1/name", json!("a\nb")),
        ("/contents/packs/0/cells/1/name", json!("é".repeat(25))),
        ("/contents/packs/0/cells/1/stack_count", json!(-1)),
    ] {
        let mut malformed = doc.clone();
        *malformed["agent"]["inventory"].pointer_mut(ptr).unwrap() = bad;
        assert_eq!(observation(&malformed), Err("invalid_status"), "{ptr}");
    }
}
