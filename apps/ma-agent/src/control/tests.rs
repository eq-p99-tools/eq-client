//! A simulated client reads the real inbox and publishes a complete status
//! on each poll. Returning false expires the wait without advancing time.

mod social;
use super::Control;
use serde_json::{Value, json};
use std::{fs, path::PathBuf};
use tempfile::{TempDir, tempdir};

struct Client {
    root: TempDir,
    status: Value,
}

impl Client {
    fn new() -> Self {
        let point = json!({"x": 1, "y": -1.3, "z": 0});
        Self {
            root: tempdir().unwrap(),
            status: json!({
                "version": 1, "instance": "test", "revision": 9,
                "client_state": "open", "control_health": "ready",
                "world": {"zone": "example", "admission_id": 23}, "admission_id": 23,
                "last_processed_id": 8, "last_request": null,
                "run": null, "recent_runs": [], "runbook": {"notes": "PRIVATE"},
                "agent": {
                    "version": 1, "connection_revision": 2,
                    "player": {"heading": 31.25, "position": point, "hp_percent": null},
                    "nearby": [{"spawn_id": 3, "revision": 41, "kind": "npc", "name": "Example",
                                "distance": 12, "position": point, "extra": "PRIVATE"}],
                    "target": {"spawn_id": 3, "revision": 41, "hp_percent": 50},
                    "raw": "PRIVATE"
                }
            }),
        }
    }

    fn file(&self) -> PathBuf {
        self.root.path().join("status.json")
    }

    fn inbox(&self) -> PathBuf {
        self.root.path().join("request.json")
    }

    fn publish(&self) {
        fs::write(self.file(), serde_json::to_vec(&self.status).unwrap()).unwrap();
    }

    fn request(&self) -> Value {
        serde_json::from_slice(&fs::read(self.inbox()).unwrap()).unwrap()
    }

    fn respond(&mut self) {
        if !self.inbox().exists() {
            return;
        }
        let request = self.request();
        let id = request["id"].as_u64().unwrap();
        if id <= self.status["last_processed_id"].as_u64().unwrap() {
            return;
        }
        self.status["last_processed_id"] = json!(id);
        let (run, outcome, code) = match request["op"].as_str().unwrap() {
            "act" | "enter_world" => {
                let run = id + 20;
                self.status["run"] = json!({
                    "id": run, "origin": "agent", "phase": "running",
                    "expected_world": request["expected_world"], "message": "PRIVATE"
                });
                (run, "accepted", "start_queued")
            }
            "stop" => (
                request["run_id"].as_u64().unwrap(),
                "stop_requested",
                "stop_requested",
            ),
            other => panic!("unexpected operation {other}"),
        };
        self.status["last_request"] = json!({
            "id": id, "run_id": run, "outcome": outcome, "code": code, "message": "PRIVATE"
        });
    }
}

struct Bridge {
    control: Control,
    client: Client,
}

impl Bridge {
    fn new() -> Self {
        let client = Client::new();
        client.publish();
        Self {
            control: Control::attach(client.root.path()).unwrap(),
            client,
        }
    }

    fn poll(
        &mut self,
        tool: &str,
        args: &Value,
        mut next: impl FnMut(&mut Client) -> bool,
    ) -> Result<Value, String> {
        let client = &mut self.client;
        let mut polls = 0;
        let elapsed = std::cell::Cell::new(std::time::Duration::ZERO);
        let result = self.control.call(
            tool,
            args,
            &mut super::Tick {
                now: &|| elapsed.get(),
                pause: &mut |pause| {
                    elapsed.set(elapsed.get() + pause);
                    polls += 1;
                    assert!(polls <= 8, "{tool} failed to finish polling");
                    if !next(client) {
                        return false;
                    }
                    client.status["revision"] =
                        json!(client.status["revision"].as_u64().unwrap() + 1);
                    client.publish();
                    true
                },
            },
        );
        assert!(!format!("{result:?}").contains("PRIVATE"));
        result
    }

    fn call(&mut self, tool: &str, args: &Value) -> Result<Value, String> {
        self.poll(tool, args, |client| {
            client.respond();
            true
        })
    }

    fn observe(&mut self) -> Value {
        self.call("observe", &json!({})).unwrap()
    }

    fn operation(&mut self) -> Value {
        self.call("operation", &json!({})).unwrap()
    }

    fn refused(&mut self, tool: &str, args: &Value, reason: &str) {
        assert_eq!(self.call(tool, args).unwrap_err(), reason, "{tool}");
    }
}

fn movement() -> Value {
    json!({"direction": "forward", "duration_ms": 50})
}

fn observing_group() -> Bridge {
    let mut bridge = Bridge::new();
    let agent = &mut bridge.client.status["agent"];
    agent["group"] = Value::Null;
    agent["group_invitation"] = Value::Null;
    bridge.client.publish();
    bridge.observe();
    bridge
}

#[test]
fn wait_group_distinguishes_a_cleared_offer_from_a_later_roster_after_acceptance() {
    let mut bridge = observing_group();
    let offer = bridge
        .poll("wait_group", &json!({"wait_ms":50}), |client| {
            client.status["agent"]["group_invitation"] =
                json!({"inviter":"Rin", "id":42, "private":"PRIVATE"});
            true
        })
        .unwrap();
    assert_eq!(offer["changed"], true);
    assert_eq!(offer["group_invitation"], json!({"inviter":"Rin", "id":42}));
    let accept = json!({"invitation_id":42});
    bridge.refused("group_accept", &accept, "observe_first");
    bridge.observe();
    bridge.call("group_accept", &accept).unwrap();
    let sent = bridge.client.request();
    let cleared = bridge
        .poll("wait_group", &json!({"wait_ms":25}), |client| {
            client.status["agent"]["group_invitation"] = Value::Null;
            true
        })
        .unwrap();
    assert_eq!(cleared["changed"], true);
    assert_eq!(cleared.get("group"), Some(&Value::Null));
    assert_eq!(cleared.get("group_invitation"), Some(&Value::Null));
    let joined = bridge
        .poll("wait_group", &json!({"wait_ms":25}), |client| {
            client.status["agent"]["group"] =
                json!({"members":["Rin"],"leader":null,"truncated":false,"extra":"PRIVATE"});
            true
        })
        .unwrap();
    assert_eq!(joined["group"]["members"], json!(["Rin"]));
    assert!(joined["revision"].as_u64() > cleared["revision"].as_u64());
    bridge.refused("move", &movement(), "observe_first");
    assert_eq!(bridge.client.request(), sent);
}

#[test]
fn wait_group_ignores_unrelated_frames_and_reports_a_leader_change_only_once() {
    let mut bridge = observing_group();
    bridge.client.status["agent"]["group"] =
        json!({"members":["Rin"],"leader":null,"truncated":false});
    bridge.client.publish();
    bridge.observe();
    let mut ticks = 0;
    let timeout = bridge
        .poll("wait_group", &json!({"wait_ms":60}), |client| {
            ticks += 1;
            client.status["agent"]["player"]["heading"] = json!(ticks);
            true
        })
        .unwrap();
    assert_eq!(ticks, 3);
    assert_eq!(timeout, json!({"changed":false}));
    let leader = bridge
        .poll("wait_group", &json!({"wait_ms":50}), |client| {
            client.status["agent"]["group"]["leader"] = json!({"kind":"self"});
            true
        })
        .unwrap();
    assert_eq!(leader["group"]["leader"], json!({"kind":"self"}));
    assert_eq!(bridge.call("wait_group", &json!({})).unwrap(), timeout);
    assert!(!bridge.client.inbox().exists());
}

#[test]
fn wait_group_requires_a_known_baseline_and_the_same_admission_and_connection() {
    let mut bridge = Bridge::new();
    bridge.refused("wait_group", &json!({}), "observe_first");
    bridge.observe();
    bridge.refused("wait_group", &json!({}), "group_unavailable");
    for (field, reason) in [
        ("connection_revision", "world_changed"),
        ("world", "world_changed"),
        ("group", "group_unavailable"),
        ("group_invitation", "group_unavailable"),
    ] {
        let mut bridge = observing_group();
        let result = bridge.poll("wait_group", &json!({"wait_ms":25}), |client| {
            match field {
                "world" => client.status["world"]["zone"] = json!("elsewhere"),
                "connection_revision" => client.status["agent"][field] = json!(3),
                _ => {
                    client.status["agent"]
                        .as_object_mut()
                        .unwrap()
                        .remove(field);
                }
            }
            true
        });
        assert_eq!(result.unwrap_err(), reason, "{field}");
        bridge.refused("wait_group", &json!({}), "observe_first");
        assert!(!bridge.client.inbox().exists());
    }
}

#[test]
fn the_bridge_refuses_a_replaced_lock_file_and_non_file_inbox() {
    let mut bridge = Bridge::new();
    bridge.observe();
    fs::create_dir(bridge.client.inbox()).unwrap();
    let result = bridge.poll("move", &movement(), |_| true);
    assert_eq!(result.unwrap_err(), "unsafe_path");
    assert!(bridge.client.inbox().is_dir());
    let lock = bridge.client.root.path().join("agent.lock");
    fs::rename(&lock, lock.with_extension("old")).unwrap();
    fs::write(lock, b"").unwrap();
    bridge.refused("observe", &json!({}), "directory_changed");
}

#[test]
fn a_bad_channel_or_exhausted_counter_cannot_write() {
    let mut bridge = Bridge::new();
    bridge.observe();
    bridge.client.status["control_health"] = json!("unavailable");
    bridge.refused("move", &movement(), "control_unavailable");
    bridge.client.status["control_health"] = json!("ready");
    bridge.client.status["last_processed_id"] = json!(u64::MAX);
    bridge.client.publish();
    bridge.observe();
    bridge.refused("face", &json!({"heading":1}), "request_ids_exhausted");
    assert!(!bridge.client.inbox().exists());
}

#[test]
fn a_controller_cannot_adopt_a_run_for_a_different_world() {
    let mut bridge = Bridge::new();
    bridge.observe();
    let result = bridge.poll("move", &movement(), |client| {
        client.respond();
        if client.inbox().exists() {
            client.status["run"]["expected_world"]["admission_id"] = json!(24);
        }
        true
    });
    assert_eq!(result.unwrap_err(), "receipt_mismatch");
    assert!(bridge.control.owned.is_none());
    bridge.refused("move", &movement(), "check_pending_receipt");
    bridge.refused("wait_group", &json!({}), "check_pending_receipt");
}

fn actor() -> Value {
    json!({"spawn_id": 3, "revision": 41})
}

#[test]
fn move_consumes_one_observation_and_stop_needs_a_terminal_update() {
    let mut bridge = Bridge::new();
    bridge.refused("move", &movement(), "observe_first");
    assert!(!bridge.client.inbox().exists());
    assert!(bridge.observe()["player"]["hp_percent"].is_null());
    assert_eq!(
        bridge.call("move", &movement()).unwrap(),
        json!({"receipt": "accepted", "request_id": 9, "run_id": 29})
    );
    assert_eq!(
        bridge.client.request(),
        json!({
            "version": 1, "instance": "test", "id": 9, "op": "act", "observed_revision": 9,
            "expected_world": {"zone": "example", "admission_id": 23},
            "action": {"kind": "move", "direction": "forward", "duration_ms": 50}
        })
    );
    let running = bridge
        .poll("operation", &json!({"wait_ms": 100}), |_| false)
        .unwrap();
    assert_eq!(running["terminal"], false);
    bridge.refused("stop", &json!({"run_id": 9}), "not_active_owner");
    assert_eq!(
        bridge.call("stop", &json!({"run_id": 29})).unwrap(),
        json!({"receipt": "stop_requested", "request_id": 10, "run_id": 29})
    );
    assert_eq!(
        bridge.client.request(),
        json!({"version": 1, "instance": "test", "id": 10, "op": "stop", "run_id": 29})
    );
    assert_eq!(bridge.operation()["terminal"], false);
    bridge.client.status["run"]["phase"] = json!("stopped");
    bridge.client.publish();
    assert_eq!(
        bridge.operation(),
        json!({"run_id": 29, "phase": "stopped", "outcome":"uncertain", "terminal": true, "scope_refused": false})
    );
    bridge.refused("stop", &json!({"run_id": 29}), "not_active_owner");
    bridge.refused("face", &json!({"heading": 1}), "observe_first");
    bridge.observe();
    assert_eq!(
        bridge.call("face", &json!({"heading": 511})).unwrap()["request_id"],
        11
    );
    assert_eq!(
        bridge.client.request()["action"],
        json!({"kind": "face", "heading": 511})
    );
}

#[test]
fn malformed_invitations_cannot_be_observed_or_answered() {
    let mut bridge = Bridge::new();
    for bad in [
        json!({"id":0,"inviter":"Rin"}),
        json!({"id":4}),
        json!({"id":4,"inviter":""}),
        json!({"id":4,"inviter":"x".repeat(129)}),
        json!({"id":4,"inviter":"Rin\nIvy"}),
    ] {
        bridge.client.status["agent"]["group_invitation"] = bad;
        bridge.client.publish();
        bridge.refused("observe", &json!({}), "invalid_status");
        bridge.refused("group_accept", &json!({"invitation_id":4}), "observe_first");
    }
    assert!(!bridge.client.inbox().exists());
}

#[test]
fn accepting_an_invitation_requires_the_observed_inviter_and_same_generation() {
    let mut bridge = Bridge::new();
    let args = json!({"invitation_id":4});
    bridge.client.status["agent"]["group_invitation"] =
        json!({"id":4,"inviter":"Rin","extra":"PRIVATE"});
    bridge.client.publish();
    assert_eq!(
        bridge.observe()["group_invitation"],
        json!({"id":4,"inviter":"Rin"})
    );
    for changed in [
        Value::Null,
        json!({"id":5,"inviter":"Rin"}),
        json!({"id":4,"inviter":"Ivy"}),
    ] {
        bridge.client.status["agent"]["group_invitation"] = changed;
        bridge.refused("group_accept", &args, "invitation_changed");
    }
    assert!(!bridge.client.inbox().exists());
    bridge.client.status["agent"]["group_invitation"] = json!({"id":4,"inviter":"Rin"});
    bridge.refused(
        "group_accept",
        &json!({"invitation_id":3}),
        "invitation_changed",
    );
    bridge.call("group_accept", &args).unwrap();
    assert_eq!(
        bridge.client.request()["action"],
        json!({"kind":"group_accept","invitation_id":4})
    );
}

#[test]
fn an_invite_cannot_turn_into_an_accept_or_address_a_replacement() {
    let mut bridge = Bridge::new();
    bridge.observe();
    bridge.refused("group_invite", &actor(), "invitation_changed");
    bridge.client.status["agent"]["group_invitation"] = Value::Null;
    bridge.client.publish();
    bridge.observe();
    bridge.client.status["agent"]["group_invitation"] = json!({"id":5,"inviter":"Rin"});
    bridge.refused("group_invite", &actor(), "invitation_changed");
    bridge.client.status["agent"]["group_invitation"] = Value::Null;
    bridge.client.status["agent"]["target"]["revision"] = json!(42);
    bridge.refused("group_invite", &actor(), "target_changed");
    bridge.client.status["agent"]["target"]["revision"] = json!(41);
    bridge.refused(
        "group_invite",
        &json!({"spawn_id":4,"revision":41}),
        "target_changed",
    );
    assert!(!bridge.client.inbox().exists());
    bridge.call("group_invite", &actor()).unwrap();
    assert_eq!(
        bridge.client.request()["action"],
        json!({"kind":"group_invite","spawn_id":3,"revision":41})
    );
}

#[test]
fn target_and_approach_pin_both_actor_identifiers() {
    let mut bridge = Bridge::new();
    bridge.observe();
    bridge.refused(
        "target",
        &json!({"spawn_id": 4, "revision": 41}),
        "actor_changed",
    );
    bridge.call("target", &actor()).unwrap();
    assert_eq!(
        bridge.client.request()["action"],
        json!({"kind": "target", "spawn_id": 3, "revision": 41})
    );
    bridge.client.status["run"]["phase"] = json!("completed");
    bridge.client.publish();
    assert_eq!(bridge.operation()["terminal"], true);
    bridge.observe();
    bridge
        .call("approach", &json!({"distance": 7, "duration_ms": 1}))
        .unwrap();
    assert_eq!(
        bridge.client.request()["action"],
        json!({
            "kind": "approach", "distance": 7, "duration_ms": 1, "spawn_id": 3, "revision": 41
        })
    );
    bridge.client.status["run"]["phase"] = json!("following");
    bridge.client.publish();
    assert_eq!(bridge.operation()["terminal"], false);
}

#[test]
fn replacement_and_same_zone_readmission_invalidate_observed_actors() {
    let mut bridge = Bridge::new();
    bridge.observe();
    bridge.client.status["agent"]["nearby"][0]["revision"] = json!(42);
    bridge.client.status["agent"]["target"]["revision"] = json!(42);
    bridge.refused("target", &actor(), "actor_changed");
    bridge.refused(
        "target",
        &json!({"spawn_id": 3, "revision": 42}),
        "actor_changed",
    );
    bridge.refused(
        "approach",
        &json!({"distance": 1, "duration_ms": 500}),
        "target_changed",
    );
    bridge.client.status["admission_id"] = json!(24);
    bridge.client.status["world"]["admission_id"] = json!(24);
    bridge.refused("move", &movement(), "world_changed");
    bridge.client.status["instance"] = json!("replacement");
    bridge.client.publish();
    bridge.refused("observe", &json!({}), "instance_changed");
    assert!(!bridge.client.inbox().exists());
}

#[test]
fn reconnect_cannot_reuse_an_admission_or_actor() {
    let mut bridge = Bridge::new();
    bridge.observe();
    bridge.client.status["agent"]["connection_revision"] = json!(3);
    bridge.refused("target", &actor(), "world_changed");
    assert!(!bridge.client.inbox().exists());
}

#[test]
fn missing_target_stale_status_and_lost_opt_in_prevent_writes() {
    let mut bridge = Bridge::new();
    bridge.client.status["agent"]["target"] = Value::Null;
    bridge.client.publish();
    bridge.observe();
    bridge.refused(
        "approach",
        &json!({"distance": 1, "duration_ms": 500}),
        "target_required",
    );
    assert_eq!(
        bridge.poll("move", &movement(), |_| false).unwrap_err(),
        "stale_status"
    );
    bridge.client.status["agent"] = Value::Null;
    bridge.client.publish();
    bridge.refused("observe", &json!({}), "agent_unavailable");
    bridge.refused("move", &movement(), "observe_first");
    assert!(!bridge.client.inbox().exists());
}

#[test]
fn a_late_receipt_blocks_all_writes_until_checked_without_retry() {
    let mut bridge = Bridge::new();
    bridge.observe();
    let timeout = bridge.poll("move", &movement(), |client| !client.inbox().exists());
    assert_eq!(timeout.unwrap_err(), "receipt_unconfirmed");
    let inbox = bridge.client.inbox();
    let first = fs::read(&inbox).unwrap();
    bridge.observe();
    bridge.refused("move", &movement(), "check_pending_receipt");
    bridge.refused("stop", &json!({"run_id": 29}), "check_pending_receipt");
    assert_eq!(fs::read(&inbox).unwrap(), first);
    assert_eq!(
        bridge.operation(),
        json!({"receipt": "accepted", "request_id": 9, "run_id": 29})
    );
    assert_eq!(bridge.operation()["phase"], "running");
    assert_eq!(fs::read(&inbox).unwrap(), first);
}

#[test]
fn rejection_grants_no_run_and_a_different_receipt_cannot_claim_the_next_request() {
    let mut bridge = Bridge::new();
    bridge.observe();
    let rejected = bridge.poll("target", &actor(), |client| {
        client.respond();
        if client.inbox().exists() {
            client.status["last_request"] = json!({
                "id": 9, "outcome": "rejected", "code": "cursor_item", "run_id": null
            });
        }
        true
    });
    assert_eq!(rejected.unwrap_err(), "cursor_item");
    bridge.refused("operation", &json!({}), "no_owned_run");
    bridge.refused("stop", &json!({"run_id": 29}), "not_active_owner");
    bridge.observe();
    let wrong = bridge.poll("move", &movement(), |client| {
        client.respond();
        client.status["last_request"]["id"] = json!(9);
        true
    });
    assert_eq!(wrong.unwrap_err(), "receipt_mismatch");
    assert_eq!(bridge.client.request()["id"], 10);
    assert!(bridge.control.owned.is_none());
    bridge.refused("stop", &json!({"run_id": 30}), "check_pending_receipt");
}

#[test]
fn a_competing_writer_cannot_reuse_the_request_id_to_grant_ownership() {
    let mut bridge = Bridge::new();
    bridge.observe();
    let receipt = bridge.poll("face", &json!({"heading": 0}), |client| {
        client.respond();
        if client.inbox().exists() {
            let mut replacement = client.request();
            replacement["action"]["heading"] = json!(1);
            fs::write(client.inbox(), serde_json::to_vec(&replacement).unwrap()).unwrap();
        }
        true
    });
    assert_eq!(receipt.unwrap_err(), "receipt_mismatch");
    assert!(bridge.control.owned.is_none());
    bridge.refused("stop", &json!({"run_id": 29}), "check_pending_receipt");
}

#[test]
fn the_writer_is_exclusive_and_can_only_stop_its_own_current_run() {
    let mut bridge = Bridge::new();
    let root = bridge.client.root.path();
    assert!(matches!(Control::attach(root), Err("writer_busy")));
    bridge.observe();
    bridge.call("move", &movement()).unwrap();
    let mut previous = bridge.client.status["run"].take();
    previous["phase"] = json!("failed");
    bridge.client.status["recent_runs"] = json!([previous]);
    bridge.client.status["run"] = json!({"id": 30, "origin": "other", "phase": "running"});
    bridge.client.publish();
    for id in [30, 29] {
        bridge.refused("stop", &json!({"run_id": id}), "not_active_owner");
    }
    assert_eq!(bridge.operation()["phase"], "failed");
    assert_eq!(bridge.client.request()["id"], 9);
    drop(bridge.control);
    assert!(Control::attach(bridge.client.root.path()).is_ok());
}

#[test]
fn lost_or_regressing_status_cannot_be_used_after_attachment() {
    let mut bridge = Bridge::new();
    bridge.observe();
    fs::remove_file(bridge.client.file()).unwrap();
    bridge.refused("face", &json!({"heading": 0}), "control_unavailable");
    for (revision, last) in [(8, 8), (10, 7)] {
        bridge.client.status["revision"] = json!(revision);
        bridge.client.status["last_processed_id"] = json!(last);
        bridge.client.publish();
        bridge.refused("observe", &json!({}), "status_regressed");
    }
    assert!(!bridge.client.inbox().exists());
}

#[test]
fn busy_inbox_survives_bad_or_closed_status() {
    let mut bridge = Bridge::new();
    bridge.observe();
    let prior = json!({"id": 15, "instance": "another"});
    fs::write(bridge.client.inbox(), serde_json::to_vec(&prior).unwrap()).unwrap();
    let busy = bridge.poll("face", &json!({"heading": 0}), |_| true);
    assert_eq!(busy.unwrap_err(), "inbox_busy");
    fs::write(bridge.client.file(), vec![b'x'; 200 * 1024 + 1]).unwrap();
    bridge.refused("observe", &json!({}), "file_too_large");
    fs::write(bridge.client.file(), b"not json").unwrap();
    bridge.refused("observe", &json!({}), "invalid_file");
    bridge.client.status["client_state"] = json!("closed");
    bridge.client.publish();
    bridge.refused("observe", &json!({}), "client_unavailable");
    assert_eq!(bridge.client.request(), prior);
}

#[test]
fn a_failed_target_reports_the_clients_pick_reason_from_its_own_run() {
    let mut bridge = Bridge::new();
    bridge.observe();
    bridge.call("target", &actor()).unwrap();
    let why =
        "that spawn is covered or off screen from here: it isn't drawn, or is behind the camera";
    assert!(bridge.operation().get("reason").is_none());
    let mut run = bridge.client.status["run"].take();
    run["message"] = json!(why);
    run["phase"] = json!("failed");
    bridge.client.status["recent_runs"] = json!([run]);
    bridge.client.status["run"] =
        json!({"id":30,"origin":"other","phase":"failed","message":"PRIVATE"});
    bridge.client.publish();
    let answer = bridge.operation();
    assert_eq!(answer["phase"], "failed");
    assert_eq!(answer["reason"], why);
    assert!(answer.get("player_takeover").is_none());
}

#[test]
fn a_real_key_interrupting_a_move_is_distinct_from_a_failure_or_stop() {
    let mut bridge = Bridge::new();
    bridge.observe();
    bridge.call("move", &movement()).unwrap();
    let why = "native input reclaimed the background window";
    bridge.client.status["run"]["message"] = json!(why);
    for phase in ["running", "stopped", "completed"] {
        bridge.client.status["run"]["phase"] = json!(phase);
        bridge.client.publish();
        let answer = bridge.operation();
        assert!(answer.get("reason").is_none());
        assert!(answer.get("player_takeover").is_none());
    }
    bridge.client.status["run"]["phase"] = json!("failed");
    bridge.client.publish();
    let answer = bridge.operation();
    assert_eq!(answer["phase"], "failed");
    assert_eq!(answer["reason"], why);
    assert_eq!(answer["player_takeover"], true);
    bridge.client.status["run"]["message"] = json!("PRIVATE");
    bridge.client.publish();
    assert!(bridge.operation().get("player_takeover").is_none());
}

#[test]
fn a_target_does_not_forward_malformed_or_unbounded_diagnostics() {
    let mut bridge = Bridge::new();
    bridge.observe();
    bridge.call("target", &actor()).unwrap();
    bridge.client.status["run"]["phase"] = json!("failed");
    for message in [
        Value::Null,
        json!({"raw":"PRIVATE"}),
        json!("PRIVATE\nline"),
        json!(""),
        json!("é".repeat(513)),
    ] {
        bridge.client.status["run"]["message"] = message;
        bridge.client.publish();
        assert!(bridge.operation().get("reason").is_none());
    }
}

fn selection_bridge() -> Bridge {
    let mut bridge = Bridge::new();
    let status = &mut bridge.client.status;
    for field in ["agent", "world", "admission_id"] {
        status[field] = Value::Null;
    }
    status["session"] = json!({
        "version":1,"host":"graphical","phase":"characters","connection_revision":2,
        "capabilities":["enter_world","camp"],"camp":null,
        "selection":{"id":42,"choices":[{"slot":3,"name":"Test","extra":"PRIVATE"}]},
        "diagnostics":"PRIVATE"
    });
    bridge.client.publish();
    bridge
}

#[test]
fn entering_requires_a_listed_slot_and_fresh_unchanged_selection() {
    let args = json!({"slot":3});
    let mut bridge = selection_bridge();
    bridge.refused("enter_world", &args, "session_state_first");
    let state = bridge.call("session_state", &json!({})).unwrap();
    assert_eq!(state["selection"]["choices"][0]["name"], "Test");
    bridge.refused("move", &json!({}), "observe_first");
    bridge.refused("enter_world", &json!({"slot":1}), "selection_changed");
    assert!(!bridge.client.inbox().exists());
    bridge.call("session_state", &json!({})).unwrap();
    let receipt = bridge.call("enter_world", &args).unwrap();
    assert_eq!(receipt["receipt"], "accepted");
    assert_eq!(
        bridge.client.request(),
        json!({
            "version":1,"instance":"test","id":9,"op":"enter_world",
            "observed_revision":10,"selection_id":42,"slot":3
        })
    );
    assert_eq!(bridge.operation()["phase"], "running");
    bridge.refused("enter_world", &args, "session_state_first");

    for path in [
        "/connection_revision",
        "/selection/id",
        "/selection/choices/0/name",
    ] {
        let mut bridge = selection_bridge();
        bridge.call("session_state", &json!({})).unwrap();
        let result = bridge.poll("enter_world", &args, |client| {
            *client.status["session"].pointer_mut(path).unwrap() = if path.ends_with("name") {
                json!("Other")
            } else {
                json!(55)
            };
            true
        });
        assert_eq!(result.unwrap_err(), "selection_changed");
        assert!(!bridge.client.inbox().exists());
    }
}

#[test]
fn both_hosts_camp_only_from_an_observed_admission_and_report_separate_evidence() {
    for host in ["graphical", "headless"] {
        let mut bridge = Bridge::new();
        bridge.refused("session_state", &json!({}), "agent_unavailable");
        bridge.client.status["session"] = json!({"version":1,"phase":"world","host":host,
            "capabilities":["camp"],"connection_revision":2,"selection":null,"camp":null});
        bridge.client.publish();
        bridge.call("session_state", &json!({})).unwrap();
        bridge.call("camp", &json!({})).unwrap();
        assert_eq!(
            bridge.client.request(),
            json!({"version":1,"instance":"test","id":9,"op":"act",
            "observed_revision":9,"action":{"kind":"camp"},"expected_world":{"admission_id":23,"zone":"example"}})
        );
        bridge.client.status["session"]["phase"] = json!("camping");
        bridge.client.publish();
        bridge.call("session_state", &json!({})).unwrap();
        bridge.refused("camp", &json!({}), "character_unavailable");
        for evidence in [
            "local_deadline_without_reply",
            "server_closed_without_reply",
            "logout_reply",
        ] {
            let status = &mut bridge.client.status;
            status["session"]["phase"] = json!("disconnected");
            status["session"]["camp"] = json!({"evidence":evidence,"destination":"character_select","admission_id":23,"debug":"PRIVATE"});
            status["world"] = Value::Null;
            status["admission_id"] = Value::Null;
            bridge.client.publish();
            let view = bridge.call("session_state", &json!({})).unwrap();
            assert_eq!(view["camp"]["evidence"], evidence);
            assert_eq!(view["camp"]["admission_id"], 23);
        }
    }
}

#[test]
fn a_bound_headless_camp_can_report_its_final_receipt_after_exit_but_never_act() {
    let mut bridge = Bridge::new();
    bridge.client.status["session"] = json!({"version":1,"host":"headless","phase":"world","connection_revision":2,"capabilities":["camp"]});
    bridge.client.publish();
    bridge.call("session_state", &json!({})).unwrap();
    let result=bridge.poll("camp",&json!({}),|client|{
        if client.inbox().exists(){
            client.respond();
            client.status["client_state"] = json!("closed");
            client.status["control_health"] = json!("closed");
            client.status["session"]["phase"]=json!("disconnected");
            client.status["session"]["camp"]=json!({"destination":"character_select","admission_id":23,"evidence":"logout_reply"});
            client.status["run"]["phase"]=json!("completed");
            client.status["world"]=Value::Null;
            client.status["admission_id"]=Value::Null;
        }
        true
    });
    assert_eq!(result.unwrap()["receipt"], "accepted");
    assert_eq!(bridge.operation()["phase"], "completed");
    assert_eq!(bridge.operation()["outcome"], "observed");
    bridge.client.status["session"]["camp"]["admission_id"] = json!(22);
    bridge.client.publish();
    assert_eq!(bridge.operation()["outcome"], "uncertain");
    bridge.client.status["session"]["camp"]["admission_id"] = json!(23);
    bridge.client.publish();
    assert_eq!(
        bridge.call("session_state", &json!({})).unwrap()["camp"]["evidence"],
        "logout_reply"
    );
    bridge.refused("camp", &json!({}), "client_unavailable");
    bridge.refused("observe", &json!({}), "client_unavailable");
    assert_eq!(bridge.client.request()["id"], 9);
    assert!(Control::attach(bridge.client.root.path()).is_err());
    bridge.client.status["instance"] = json!("replacement");
    bridge.client.publish();
    bridge.refused("session_state", &json!({}), "instance_changed");
}

#[test]
fn unsupported_or_ambiguous_entry_cannot_create_an_inbox() {
    let mut bridge = selection_bridge();
    bridge.client.status["session"]["capabilities"] = json!([]);
    bridge.client.publish();
    bridge.call("session_state", &json!({})).unwrap();
    bridge.refused("enter_world", &json!({"slot":3}), "unsupported_action");
    for suspect in [
        json!({"slot":3,"name":"Another"}),
        json!({"slot":4,"name":"TEST"}),
        json!({"slot":4,"name":"line\nbreak"}),
    ] {
        bridge.client.status["session"]["selection"]["choices"] =
            json!([{"slot":3,"name":"Test"},suspect]);
        bridge.client.publish();
        bridge.refused("session_state", &json!({}), "invalid_status");
        bridge.refused("enter_world", &json!({"slot":3}), "session_state_first");
    }
    assert!(!bridge.client.inbox().exists());
}

#[test]
fn ordinary_speech_requires_a_view_and_reports_only_queue_evidence() {
    let mut bridge = Bridge::new();
    let words = json!({"text":"Hail, traveler!"});
    bridge.refused("say", &words, "observe_first");
    bridge.observe();
    let sent = bridge.call("say", &words).unwrap();
    assert_eq!(sent["receipt"], "accepted");
    assert_eq!(
        bridge.client.request()["action"],
        json!({"kind":"say","text":"Hail, traveler!"})
    );
    bridge.client.status["run"]["phase"] = json!("completed");
    bridge.client.status["run"]["evidence"] = json!("local_queue");
    bridge.client.publish();
    let op = bridge.operation();
    assert_eq!(op["evidence"], "local_queue");
    assert!(!op.to_string().contains("Hail"));
    bridge.refused("say", &words, "observe_first");
}

#[test]
fn a_player_click_between_observation_and_dispatch_prevents_a_new_run() {
    for (revision, active) in [(1, false), (0, true)] {
        let mut bridge = Bridge::new();
        bridge.client.status["agent"]["player_input_revision"] = json!(0);
        bridge.client.status["agent"]["player_active"] = json!(false);
        bridge.client.publish();
        bridge.observe();
        let result = bridge.poll("move", &movement(), |client| {
            client.status["agent"]["player_input_revision"] = json!(revision);
            client.status["agent"]["player_active"] = json!(active);
            client.respond();
            true
        });
        assert_eq!(result.unwrap_err(), "player_takeover");
        assert!(!bridge.client.inbox().exists());
    }
}

#[test]
fn watched_scout_turns_once_then_yields_to_the_player_between_poll_ticks() {
    use ma_agent::policy::Profile;
    use std::time::Duration;

    let mut bridge = Bridge::new();
    let client = &mut bridge.client;
    client.status["agent"]["player_input_revision"] = json!(0);
    client.status["agent"]["player_active"] = json!(false);
    client.status["agent"]["player"]["hp_percent"] = json!(90);
    client.status["agent"]["player"]["heading"] = json!(0);
    client.publish();
    let now = std::cell::Cell::new(Duration::ZERO);
    let mut changes = 0;
    let result = crate::play::run(
        &mut bridge.control,
        Profile::Scout,
        1,
        &mut super::Tick {
            now: &|| now.get(),
            pause: &mut |step| {
                now.set(now.get() + step);
                changes += 1;
                assert!(changes < 12, "driver must yield");
                if step == Duration::from_millis(150) {
                    client.status["agent"]["player_input_revision"] = json!(1);
                }
                if client.status["run"]["phase"] == "running" {
                    client.status["run"]["phase"] = json!("completed");
                }
                client.respond();
                client.status["revision"] = json!(9 + changes);
                client.publish();
                true
            },
        },
    );
    assert_eq!(result.unwrap_err(), "player_takeover");
    assert_eq!(client.request()["id"], 9);
    assert_eq!(
        client.request()["action"],
        json!({"kind":"face","heading":384})
    );
    assert_eq!(client.status["run"]["phase"], "completed");
}

#[test]
fn a_watcher_cannot_start_blind_or_take_over_another_run() {
    use ma_agent::policy::Profile;
    use std::time::Duration;
    for (case, error) in [
        ("old", "takeover_unavailable"),
        ("pressed", "player_takeover"),
        ("incomplete", "invalid_status"),
        ("changed", "world_changed"),
        ("busy", "control_busy"),
        ("stale", "stale_status"),
    ] {
        let mut bridge = Bridge::new();
        let client = &mut bridge.client;
        if case != "old" {
            client.status["agent"]["player_input_revision"] = json!(42);
            if case != "incomplete" {
                client.status["agent"]["player_active"] = json!(case == "pressed");
            }
        }
        client.publish();
        let mut polls = 0;
        let result = crate::play::run(
            &mut bridge.control,
            Profile::Homebody,
            2,
            &mut super::Tick {
                now: &|| Duration::ZERO,
                pause: &mut |_| {
                    polls += 1;
                    assert_eq!(polls, 1, "{case}");
                    if case == "stale" {
                        return false;
                    }
                    if case == "changed" {
                        client.status["agent"]["connection_revision"] = json!(3);
                    }
                    if case == "busy" {
                        client.status["run"] = json!({"id":2,"phase":"running"});
                    }
                    client.status["revision"] = json!(10);
                    client.publish();
                    true
                },
            },
        );
        assert_eq!(result.unwrap_err(), error, "{case}");
        assert!(!client.inbox().exists());
    }
}

fn caster() -> Bridge {
    let mut bridge = Bridge::new();
    bridge.client.status["agent"]["combat"] = json!({
        "can_attack":true,"can_cast":true,"can_interrupt":true,"cast_held":false,
        "attack_on":false,"off_pending":false,"pending_spell":null,
        "active":null,"last_landing":{"spell_id":14,"count":33,"raw":"PRIVATE"},
        "gems":[{"gem":8,"spell_id":14,"wait_ms":null,"text":"PRIVATE"}],
        "interruption_revision":null,"log":"PRIVATE",
    });
    bridge.client.publish();
    bridge
}

#[test]
fn attack_cast_and_interrupt_only_submit_the_observed_request_once() {
    for (kind, args) in [
        ("attack_on", json!({"spawn_id":3,"revision":41})),
        ("attack_off", json!({})),
        (
            "cast",
            json!({"gem":8,"spell_id":14,"spawn_id":3,"revision":41}),
        ),
        ("interrupt", json!({"spell_id":14,"cast_revision":5})),
    ] {
        let mut b = caster();
        if kind == "interrupt" {
            b.client.status["agent"]["combat"]["active"] = args.clone();
            b.client.publish();
        }
        b.refused(kind, &args, "observe_first");
        let view = b.observe();
        assert!(view["combat"]["gems"][0]["wait_ms"].is_null());
        assert_eq!(view["combat"]["last_landing"]["count"], 33);
        assert_eq!(b.call(kind, &args).unwrap()["receipt"], "accepted");
        let request = b.client.request();
        let mut action = args.clone();
        action["kind"] = json!(kind);
        assert_eq!(request["action"], action);
        assert_eq!(request["expected_world"], view["world"]);
        assert_eq!(request["observed_revision"], view["revision"]);
        b.refused(kind, &args, "observe_first");
    }
}

#[test]
fn combat_rejects_replacements_waiting_and_missing_capabilities_before_writing() {
    for (key, replacement, reason) in [
        ("/target/revision", json!(42), "target_changed"),
        ("/combat/can_cast", json!(false), "capability_unavailable"),
        ("/combat/gems/0/spell_id", json!(15), "gem_changed"),
        ("/combat/gems/0/wait_ms", json!(1), "gem_recovering"),
        ("/combat/cast_held", json!(true), "cast_busy"),
    ] {
        let mut b = caster();
        b.observe();
        let result = b.poll(
            "cast",
            &json!({"gem":8,"spell_id":14,"spawn_id":3,"revision":41}),
            |client| {
                *client.status["agent"].pointer_mut(key).unwrap() = replacement.clone();
                true
            },
        );
        assert_eq!(result.unwrap_err(), reason);
        assert!(!b.client.inbox().exists());
    }
    let mut b = caster();
    let args = json!({"spell_id":14,"cast_revision":5});
    b.client.status["agent"]["combat"]["active"] = args.clone();
    b.client.publish();
    b.observe();
    let result = b.poll("interrupt", &args, |client| {
        client.status["agent"]["combat"]["active"]["cast_revision"] = json!(6);
        true
    });
    assert_eq!(result.unwrap_err(), "cast_changed");
    assert!(!b.client.inbox().exists());
}

#[test]
fn each_graphical_action_survives_session_discovery_without_exposing_unknown_tools() {
    let mut bridge = Bridge::new();
    let known = vec![
        "camp",
        "enter_world",
        "target",
        "say",
        "move",
        "face",
        "approach",
        "group_invite",
        "group_accept",
        "attack_on",
        "attack_off",
        "cast",
        "interrupt",
    ];
    let mut offered = known.clone();
    offered.push("arbitrary_command");
    bridge.client.status["session"] = json!({
        "version":1,"host":"graphical","phase":"world","connection_revision":2,
        "capabilities":offered,"supported":offered,"target_method":"scene_click","selection":null,"camp":null
    });
    bridge.client.publish();
    let view = bridge.call("session_state", &json!({})).unwrap();
    assert_eq!(view["capabilities"], json!(known));
    assert_eq!(view["supported"], json!(known));
    assert_eq!(view["target_method"], "scene_click");
    assert!(!bridge.client.inbox().exists());
}

mod residents;

#[test]
fn party_effect_is_bound_to_the_submitted_run_and_survives_a_wait_timeout() {
    let mut bridge = observing_group();
    bridge.call("group_invite", &actor()).unwrap();
    let sent = bridge.client.request();
    assert_eq!(bridge.operation()["outcome"], "pending");
    bridge.client.status["run"]["phase"] = json!("completed");
    bridge.client.status["agent"]["group_operation"] = json!({
        "run_id":29, "outcome":"submitted", "private":"PRIVATE"
    });
    bridge.client.publish();
    assert_eq!(bridge.operation()["outcome"], "submitted");
    let submitted = bridge.call("wait_group", &json!({})).unwrap();
    assert_eq!(submitted["changed"], true);
    let timeout = bridge.call("wait_group", &json!({})).unwrap();
    assert_eq!(timeout["changed"], false);
    assert_eq!(timeout["group_operation"]["outcome"], "submitted");
    for (run, result, expected) in [
        (29, "uncertain", "uncertain"),
        (30, "observed", "uncertain"),
        (29, "observed", "observed"),
    ] {
        bridge.client.status["agent"]["group_operation"] = json!({"run_id":run,"outcome":result});
        bridge.client.publish();
        assert_eq!(bridge.operation()["outcome"], expected);
    }
    assert_eq!(bridge.client.request(), sent);
}

#[test]
fn transport_evidence_and_failure_do_not_imply_target_effect() {
    let mut bridge = Bridge::new();
    bridge.observe();
    bridge.call("target", &actor()).unwrap();
    bridge.client.status["run"]["phase"] = json!("completed");
    bridge.client.status["run"]["evidence"] = json!("transport_submission");
    bridge.client.publish();
    let result = bridge.operation();
    assert_eq!(result["outcome"], "submitted");
    assert_eq!(result["evidence"], "transport_submission");
    bridge.client.status["run"]["phase"] = json!("failed");
    bridge.client.status["run"]["message"] = json!("target refused");
    bridge.client.publish();
    assert_eq!(bridge.operation()["outcome"], "failed");
}

#[test]
fn operation_retains_a_partial_submission_even_when_the_executor_failed() {
    let mut bridge = Bridge::new();
    bridge.client.status["session"] = json!({"version":1,"host":"graphical","phase":"world","connection_revision":2,"capabilities":["camp"]});
    bridge.client.publish();
    bridge.call("session_state", &json!({})).unwrap();
    bridge.call("camp", &json!({})).unwrap();
    bridge.client.status["run"]["phase"] = json!("failed");
    bridge.client.status["run"]["evidence"] = json!("partial_submission");
    bridge.client.publish();
    let result = bridge.operation();
    assert_eq!(result["terminal"], true);
    assert_eq!(result["outcome"], "uncertain");
    assert_eq!(result["evidence"], "partial_submission");
}

#[test]
fn reading_status_before_a_late_group_receipt_preserves_the_original_connection() {
    let mut bridge = observing_group();
    let result = bridge.poll("group_invite", &actor(), |client| !client.inbox().exists());
    assert_eq!(result.unwrap_err(), "receipt_unconfirmed");
    let sent = bridge.client.request();
    bridge.observe();
    assert_eq!(bridge.operation()["receipt"], "accepted");
    bridge.client.status["run"]["phase"] = json!("completed");
    bridge.client.status["run"]["evidence"] = json!("local_queue");
    bridge.client.status["agent"]["group_operation"] = json!({"run_id":29,"outcome":"observed"});
    bridge.client.publish();
    assert_eq!(bridge.operation()["outcome"], "observed");
    bridge.client.status["agent"]["connection_revision"] = json!(3);
    bridge.client.status["run"]["phase"] = json!("failed");
    bridge.client.publish();
    let lost = bridge.operation();
    assert_eq!(lost["outcome"], "uncertain");
    assert_eq!(lost["evidence"], "local_queue");
    assert_eq!(bridge.client.request(), sent);
}

#[test]
fn a_later_manual_logout_cannot_confirm_an_unsent_or_rejected_camp() {
    let mut bridge = Bridge::new();
    bridge.client.status["session"] = json!({"version":1,"host":"graphical","phase":"world","connection_revision":2,"capabilities":["camp"]});
    bridge.client.publish();
    bridge.call("session_state", &json!({})).unwrap();
    bridge.call("camp", &json!({})).unwrap();
    bridge.client.status["run"]["phase"] = json!("failed");
    bridge.client.status["session"]["camp"] =
        json!({"admission_id":23,"destination":"character_select","evidence":"logout_reply"});
    bridge.client.publish();
    assert_eq!(bridge.operation()["outcome"], "failed");
    bridge.client.status["run"]["phase"] = json!("completed");
    bridge.client.status["run"]["evidence"] = json!("local_queue");
    bridge.client.status["run"]["camp_attempt"] = json!(1);
    bridge.client.status["session"]["camp_attempt"] = json!(2);
    bridge.client.publish();
    assert_eq!(bridge.operation()["outcome"], "uncertain");
    bridge.client.status["session"]["camp_refused"] = json!(1);
    bridge.client.publish();
    assert_eq!(bridge.operation()["outcome"], "failed");
    bridge.client.status["session"]["camp_refused"] = Value::Null;
    bridge.client.status["session"]["camp_attempt"] = json!(1);
    bridge.client.publish();
    assert_eq!(bridge.operation()["outcome"], "observed");
}

mod changes;
mod paging;
