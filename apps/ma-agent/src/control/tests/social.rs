use super::*;

#[test]
fn changed_offer_roster_and_assist_target_require_new_observations() {
    let mut bridge = observing_group();
    let ask = json!({"invitation_id":41});
    let offer = json!({"inviter":"Rin","id":41});
    bridge.client.status["agent"]["group_invitation"] = offer;
    bridge.refused("group_decline", &ask, "invitation_changed");
    bridge.observe();
    bridge.call("group_decline", &ask).unwrap();

    let mut bridge = observing_group();
    bridge.client.status["agent"]["group"] =
        json!({"leader":{"kind":"other","name":"Rin"},"members":["Rin"],"truncated":false});
    for name in ["group_leave", "group_disband", "group_chat"] {
        let args = if name == "group_chat" {
            json!({"text":"Hail"})
        } else {
            json!({})
        };
        bridge.refused(name, &args, "group_changed");
    }
    bridge.observe();
    bridge.call("group_leave", &json!({})).unwrap();

    let mut bridge = observing_group();
    let actor = json!({"spawn_id":3,"revision":41});
    bridge.client.status["agent"]["target"]["revision"] = json!(42);
    bridge.refused("assist", &actor, "target_changed");
    bridge.observe();
    bridge
        .call("assist", &json!({"spawn_id":3,"revision":42}))
        .unwrap();
}
