use super::{Bridge, Value, json, movement, paging};

fn publish(bridge: &mut Bridge, cursor: u64, entries: &Value) {
    let status = &mut bridge.client.status;
    status["revision"] = json!(status["revision"].as_u64().unwrap() + 1);
    status["agent"]["events"] = json!({"cursor":cursor,"entries":entries});
    bridge.client.publish();
}

fn start() -> Bridge {
    let mut bridge = paging::paged();
    publish(&mut bridge, 0, &json!([]));
    let view = bridge.observe();
    assert_eq!(view["event_cursor"], 0);
    assert_eq!(view["nearby_next"], 10);
    assert!(view.get("events").is_none());
    bridge
}

fn overflow(bridge: &mut Bridge) {
    publish(bridge, 3, &json!([{"seq":3,"kind":"offer_cleared"}]));
}

#[test]
fn polls_return_each_entry_in_order_without_upgrading_the_observed_revision() {
    let mut bridge = start();
    let rows = json!([
        {"seq":1,"kind":"chat","text":"/invite","channel":"say","sender":"Rin","truncated":false},
        {"seq":2,"kind":"offer","id":4,"inviter":"Rin"},
        {"seq":3,"kind":"offer_cleared"}
    ]);
    publish(&mut bridge, 3, &rows);
    bridge.refused("changes_since", &json!({"cursor":1}), "cursor_changed");
    let news = bridge.call("changes_since", &json!({"cursor":0})).unwrap();
    assert_eq!(news, json!({"cursor":3,"entries":rows}));
    bridge.refused("changes_since", &json!({"cursor":0}), "cursor_changed");
    publish(&mut bridge, 3, &rows);
    assert_eq!(
        bridge.call("changes_since", &json!({"cursor":3})).unwrap(),
        json!({"cursor":3,"entries":[]})
    );
    assert!(!bridge.client.inbox().exists());
    bridge.call("move", &movement()).unwrap();
    assert_eq!(bridge.client.request()["observed_revision"], 10);
}

#[test]
fn a_lost_range_blocks_old_decisions_and_pages_even_before_the_first_poll() {
    for (tool, args) in [
        ("changes_since", json!({"cursor":0})),
        ("nearby_page", json!({"revision":10})),
        ("move", movement()),
    ] {
        let mut bridge = start();
        overflow(&mut bridge);
        bridge.refused(tool, &args, "resync_required");
        bridge.refused("changes_since", &json!({"cursor":0}), "observe_first");
        bridge.refused("nearby_page", &json!({"revision":10}), "observe_first");
        bridge.refused("move", &movement(), "observe_first");
        assert!(!bridge.client.inbox().exists());
        let fresh = bridge.observe();
        assert_eq!(fresh["event_cursor"], 3);
        bridge.refused("changes_since", &json!({"cursor":0}), "cursor_changed");
        bridge
            .call("nearby_page", &json!({"revision":fresh["nearby_next"]}))
            .unwrap();
        bridge.call("move", &movement()).unwrap();
        assert_eq!(
            bridge.client.request()["observed_revision"],
            fresh["revision"]
        );
    }
}

#[test]
fn a_gap_cannot_discard_an_unconfirmed_receipt_or_the_right_to_stop() {
    let mut bridge = start();
    let timeout = bridge.poll("move", &movement(), |client| !client.inbox().exists());
    assert_eq!(timeout.unwrap_err(), "receipt_unconfirmed");
    let request = bridge.client.request();
    overflow(&mut bridge);
    bridge.refused("changes_since", &json!({"cursor":0}), "resync_required");
    assert_eq!(bridge.operation()["receipt"], "accepted");
    assert_eq!(bridge.operation()["phase"], "running");
    assert_eq!(bridge.client.request(), request);
    let stop = bridge.call("stop", &json!({"run_id":29})).unwrap();
    assert_eq!(stop["receipt"], "stop_requested");
    assert_eq!(bridge.client.request()["id"], 10);
}

#[test]
fn a_cursor_cannot_cross_a_player_takeover_reconnect_or_new_admission() {
    for (field, reason) in [
        ("player_input_revision", "player_takeover"),
        ("connection_revision", "world_changed"),
        ("admission_id", "world_changed"),
    ] {
        let mut bridge = start();
        let status = &mut bridge.client.status;
        if field == "admission_id" {
            status["world"]["admission_id"] = json!(24);
            status["admission_id"] = json!(24);
        } else {
            status["agent"][field] = json!(8);
        }
        publish(&mut bridge, 0, &json!([]));
        bridge.refused("changes_since", &json!({"cursor":0}), reason);
        bridge.refused("move", &movement(), "observe_first");
        assert!(!bridge.client.inbox().exists());
        bridge.observe();
        bridge.call("move", &movement()).unwrap();
    }
}

#[test]
fn missing_stream_support_differs_from_losing_a_stream_after_observation() {
    let mut bridge = Bridge::new();
    bridge.refused("changes_since", &json!({"cursor":0}), "observe_first");
    assert!(bridge.observe().get("event_cursor").is_none());
    bridge.refused("changes_since", &json!({"cursor":0}), "changes_unavailable");
    publish(&mut bridge, 0, &json!([]));
    bridge.observe();
    bridge.client.status["agent"]
        .as_object_mut()
        .unwrap()
        .remove("events");
    bridge.client.publish();
    bridge.refused("changes_since", &json!({"cursor":0}), "resync_required");
    bridge.refused("move", &movement(), "observe_first");
    assert!(!bridge.client.inbox().exists());
}

#[test]
fn forty_bystander_swings_do_not_prevent_an_observed_combat_stop() {
    for (name, args) in [
        ("attack_off", json!({})),
        ("interrupt", json!({"spell_id":14,"cast_revision":5})),
    ] {
        let mut bridge = super::caster();
        bridge.client.status["agent"]["combat"]["attack_on"] = json!(true);
        bridge.client.status["agent"]["combat"]["active"] =
            json!({"spell_id":14,"cast_revision":5});
        publish(&mut bridge, 0, &json!([]));
        let initial = bridge.observe();
        let swings:Vec<_>=(25..=40).map(|seq|json!({
          "seq":seq,"kind":"damage","source_id":23,"target_id":24,"result":"hit","amount":4,"spell_id":null
        })).collect();
        publish(&mut bridge, 40, &json!(swings));
        bridge.client.status["agent"]["events"]["decision_floor"] = json!(0);
        bridge.client.publish();
        assert_eq!(bridge.call(name, &args).unwrap()["receipt"], "accepted");
        let request = bridge.client.request();
        assert_eq!(request["action"]["kind"], name);
        assert_eq!(request["observed_revision"], initial["revision"]);
        bridge.refused("changes_since", &json!({"cursor":0}), "resync_required");
        assert_eq!(bridge.client.request(), request);
    }
}

#[test]
fn combat_overflow_does_not_override_takeover_or_a_lost_invitation() {
    for (floor, active, reason) in [(1, false, "resync_required"), (0, true, "player_takeover")] {
        let mut bridge = start();
        let reports: Vec<_> = (25..=40)
            .map(|seq| json!({"seq":seq,"kind":"health","spawn_id":6,"percent":75}))
            .collect();
        publish(&mut bridge, 40, &json!(reports));
        let state = &mut bridge.client.status["agent"];
        state["events"]["decision_floor"] = json!(floor);
        if active {
            state["player_input_revision"] = json!(4);
            state["player_active"] = json!(true);
        }
        bridge.client.publish();
        bridge.refused("move", &movement(), reason);
        assert!(!bridge.client.inbox().exists());
    }
}
