use super::{Perception, json};
use serde_json::Value;

fn facts() -> Value {
    json!({
        "admission_id":7, "mana":25, "endurance":null,
        "group_hp_percent":[null, 0, 100], "selection_revision":901,
        "buffs":[{"slot":0,"spell_id":42},{"slot":4,"spell_id":43}], "buffs_truncated":false,
        "ground":[
            {"drop_id":7,"revision":1,"distance":1.0,"position":{"x":1.0,"y":0.0,"z":0.0}},
            {"drop_id":8,"revision":2,"distance":1.0,"position":{"x":0.0,"y":1.0,"z":0.0}}
        ],"ground_truncated":false
    })
}

#[test]
fn projection_discards_unrelated_data_and_preserves_unknowns() {
    let mut value = facts();
    value["debug"] = json!("private");
    value["buffs"][0]["caster"] = json!("private");
    value["ground"][0]["model"] = json!("private");
    value["ground"][0]["position"]["heading"] = json!("private");
    assert_eq!(Perception::read(&value, 7, 3).unwrap().json(), facts());
    assert!(Perception::read(&value, 8, 3).is_none());
    assert!(Perception::read(&value, 7, 2).is_none());
    value["buffs"] = Value::Null;
    value["selection_revision"] = Value::Null;
    let clean = Perception::read(&value, 7, 3).unwrap().json();
    assert!(clean["buffs"].is_null());
    assert!(clean["selection_revision"].is_null());
    value.as_object_mut().unwrap().remove("buffs");
    assert!(Perception::read(&value, 7, 3).is_none());
}

#[test]
fn invalid_facts_do_not_produce_a_partial_observation() {
    for (path, bad) in [
        ("/mana", json!(-1)),
        ("/endurance", json!(u64::MAX)),
        ("/group_hp_percent/0", json!(101)),
        ("/selection_revision", json!("901")),
        ("/buffs/1/slot", json!(0)),
        ("/buffs/1/spell_id", json!(0)),
        ("/buffs_truncated", json!(true)),
        ("/ground/0/revision", json!(0)),
        ("/ground/1/drop_id", json!(6)),
        ("/ground/1/drop_id", json!(7)),
        ("/ground/1/distance", json!(0.5)),
        ("/ground/1/distance", json!(1e30)),
        ("/ground/0/position/y", json!(1e50)),
        ("/ground_truncated", json!(true)),
    ] {
        let mut value = facts();
        *value.pointer_mut(path).unwrap() = bad;
        assert!(Perception::read(&value, 7, 3).is_none(), "{path}");
    }
}

#[test]
fn reader_enforces_limits_even_for_ordered_records() {
    let mut value = facts();
    value["buffs"] = Value::Array(
        (0..33)
            .map(|slot| json!({"slot":slot,"spell_id":42}))
            .collect(),
    );
    assert!(Perception::read(&value, 7, 3).is_none());
    value["buffs"].as_array_mut().unwrap().pop();
    value["buffs_truncated"] = json!(true);
    let mut row = value["ground"][0].clone();
    value["ground"] = Value::Array(
        (1..=13)
            .map(|id| {
                row["drop_id"] = json!(id);
                row.clone()
            })
            .collect(),
    );
    assert!(Perception::read(&value, 7, 3).is_none());
    value["ground"].as_array_mut().unwrap().pop();
    value["ground_truncated"] = json!(true);
    assert_eq!(Perception::read(&value, 7, 3).unwrap().json(), value);
}
