use super::{Bridge, Value, json};
use std::time::Duration;

pub(super) fn paged() -> Bridge {
    let mut bridge = Bridge::new();
    let agent = &mut bridge.client.status["agent"];
    let actor = |id: u16| {
        let mut item = agent["nearby"][0].clone();
        item["spawn_id"] = id.into();
        item["distance"] = id.into();
        item
    };
    let first: Vec<_> = (1..=12).map(actor).collect();
    let second = json!([actor(13), actor(14)]);
    agent["nearby"] = first.into();
    agent["nearby_more"] = second;
    agent["nearby_truncated"] = false.into();
    agent["player_active"] = false.into();
    agent["player_input_revision"] = 1.into();
    bridge.client.publish();
    bridge
}

#[test]
fn target_requires_a_delivered_page_and_uses_the_original_heartbeat() {
    let mut b = paged();
    let view = b.observe();
    assert_eq!(view["nearby_next"], 9);
    assert_eq!(view["nearby"].as_array().unwrap().len(), 12);
    assert!(view.get("nearby_more").is_none());
    let target = json!({"spawn_id":13,"revision":41});
    b.refused("target", &target, "actor_changed");
    assert!(!b.client.inbox().exists());
    let cursor = json!({"revision":9});
    b.refused("nearby_page", &json!({"revision":10}), "page_changed");
    let page = b.call("nearby_page", &cursor).unwrap();
    assert_eq!(page["nearby"].as_array().unwrap().len(), 2);
    assert_eq!(page["nearby"][0]["spawn_id"], 13);
    assert_eq!(page["truncated"], false);
    assert_eq!(b.call("nearby_page", &cursor).unwrap(), page);
    b.call("target", &target).unwrap();
    let sent = b.client.request();
    assert_eq!(sent["observed_revision"], 9);
    assert_eq!(sent["action"]["spawn_id"], 13);
    b.refused("nearby_page", &cursor, "observe_first");
}

#[test]
fn movement_cannot_splice_pages_or_grant_a_replacement() {
    let mut b = paged();
    b.observe();
    let doc = &mut b.client.status;
    let first = doc["agent"]["nearby"][0].take();
    doc["agent"]["nearby"][0] = doc["agent"]["nearby_more"][0].take();
    doc["agent"]["nearby"][0]["distance"] = json!(0);
    doc["agent"]["nearby_more"][0] = first;
    doc["revision"] = json!(10);
    b.client.publish();
    let cursor = json!({"revision":9});
    let page = b.call("nearby_page", &cursor).unwrap();
    assert_eq!(page["nearby"][0]["spawn_id"], 13);
    assert_eq!(page["nearby"][0]["distance"], 13);
    b.client.status["agent"]["nearby_more"][1]["revision"] = json!(42);
    b.client.status["revision"] = json!(11);
    b.client.publish();
    b.refused("nearby_page", &cursor, "actor_changed");
    for revision in [41, 42] {
        b.refused(
            "target",
            &json!({"spawn_id":14,"revision":revision}),
            "actor_changed",
        );
    }
    assert!(!b.client.inbox().exists());
    let fresh = b.observe();
    b.refused("nearby_page", &cursor, "page_changed");
    let page = b
        .call("nearby_page", &json!({"revision":fresh["nearby_next"]}))
        .unwrap();
    assert_eq!(page["nearby"][1]["revision"], 42);
}

#[test]
fn a_page_never_renews_the_lease_or_outlives_manual_control_or_admission() {
    let mut b = paged();
    b.observe();
    let args = json!({"revision":9});
    for ms in [2_000, 2_001] {
        let result = b.control.call(
            "nearby_page",
            &args,
            &mut super::super::Tick {
                now: &|| Duration::from_millis(ms),
                pause: &mut |_| panic!("no wait for a read"),
            },
        );
        if ms == 2_000 {
            result.unwrap();
        } else {
            assert_eq!(result.unwrap_err(), "observation_expired");
        }
    }
    for (field, reason) in [
        ("player_input_revision", "player_takeover"),
        ("connection_revision", "world_changed"),
    ] {
        let mut b = paged();
        b.observe();
        b.client.status["agent"][field] = json!(7);
        b.client.status["agent"]["player_active"] = json!(false);
        b.client.publish();
        b.refused("nearby_page", &args, reason);
        assert!(!b.client.inbox().exists());
    }
}

#[test]
fn malformed_extensions_fail_closed_and_older_hosts_remain_usable() {
    let mut b = Bridge::new();
    assert!(b.observe().get("nearby_next").is_none());
    b.refused("nearby_page", &json!({"revision":9}), "page_unavailable");
    for (key, value) in [
        ("/nearby_more/1/spawn_id", json!(1)),
        ("/nearby_more/1/name", json!("bad\nvalue")),
        ("/nearby_truncated", json!(true)),
        ("/nearby_more", json!(null)),
        ("/nearby_more", json!(vec![Value::Null; 13])),
    ] {
        let mut b = paged();
        *b.client.status["agent"].pointer_mut(key).unwrap() = value;
        b.client.publish();
        b.refused("observe", &json!({}), "invalid_status");
        assert!(!b.client.inbox().exists());
    }
}

#[test]
fn rereading_a_stalled_revision_cannot_renew_its_second_page() {
    let mut b = paged();
    b.observe();
    let mut tick = super::super::Tick {
        now: &|| Duration::from_millis(2_001),
        pause: &mut |_| panic!("no wait for a read"),
    };
    let view = b.control.call("observe", &json!({}), &mut tick).unwrap();
    assert_eq!(view["revision"], 9);
    let result = b
        .control
        .call("nearby_page", &json!({"revision":9}), &mut tick);
    assert_eq!(result.unwrap_err(), "observation_expired");
    b.client.status["revision"] = 10.into();
    b.client.publish();
    b.control.call("observe", &json!({}), &mut tick).unwrap();
    let page = b
        .control
        .call("nearby_page", &json!({"revision":10}), &mut tick)
        .unwrap();
    assert_eq!(page["revision"], 10);
    assert!(!b.client.inbox().exists());
}
