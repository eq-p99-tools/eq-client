//! The same status history and typed requests as a running local controller.
#[path = "party_evidence.rs"]
mod evidence;
use super::{Rig, attack::selected, camp, entered, target::spawn};
use eq_client_core::{
    Capability, ClientCommand, SpawnKind, WorldEvent,
    group::{GroupCommand, GroupUpdate, InvitationId, InvitationKind},
};
use eq_network::client::{ClientEvent, ConnectionStage};
use serde_json::{Value, json};
use std::time::Duration;

fn receive(rig: &mut Rig, event: WorldEvent) {
    rig.host.receive(ClientEvent::World(event), rig.now);
}

fn group(rig: &mut Rig, update: GroupUpdate) {
    receive(rig, WorldEvent::Group(update));
}

fn ready(supported: bool) -> Rig {
    let mut rig = Rig::new();
    let mut event = entered(7);
    if let ClientEvent::World(WorldEvent::Entered {
        capabilities,
        far_clip,
        ..
    }) = &mut event
    {
        *far_clip = Some(40.0);
        capabilities.extend([Capability::Targeting, Capability::Talking]);
        if supported {
            capabilities.push(Capability::Grouping);
        }
    }
    rig.host.receive(event, rig.now);
    rig.host
        .receive(ClientEvent::Progress(ConnectionStage::Ready), rig.now);
    rig
}

fn player(rig: &mut Rig, id: u16) {
    let mut actor = spawn(id);
    actor.name = "Rin".into();
    actor.kind = SpawnKind::Player;
    receive(rig, WorldEvent::Spawns(vec![actor]));
}

fn offer(rig: &mut Rig, id: u64) {
    group(
        rig,
        GroupUpdate::Invited {
            inviter: "Rin".into(),
            player: "Example".into(),
            kind: InvitationKind::Existing,
            id: InvitationId::new(id),
        },
    );
}

fn invite(status: &Value, id: u64) -> Value {
    let target = &status["agent"]["target"];
    assert!(target["revision"].as_u64().is_some_and(|n| n > 0));
    let mut doc = camp(status, id);
    doc["action"] =
        json!({"kind":"group_invite","spawn_id":target["spawn_id"],"revision":target["revision"]});
    doc
}

fn queued(rig: &Rig, status: &Value, command: &GroupCommand) {
    assert_eq!(status["last_request"]["outcome"], "accepted");
    assert_eq!(status["last_request"]["code"], "start_queued");
    assert_eq!(status["run"]["phase"], "completed");
    assert_eq!(status["run"]["evidence"], "local_queue");
    let ClientCommand::Group(actual) = rig.sent.try_recv().unwrap() else {
        panic!("expected a group command");
    };
    assert_eq!(actual.stamp.session_id, 7);
    assert_eq!(actual.stamp.created, rig.now);
    assert_eq!(&actual.command, command);
    assert!(rig.sent.try_recv().is_err());
}

#[test]
fn invite_targets_one_observed_player_and_only_news_forms_the_group() {
    let mut rig = ready(true);
    player(&mut rig, 5);
    selected(&mut rig, Some(5), 1);
    let status = rig.poll();
    let doc = invite(&status, 1);
    rig.now += Duration::from_millis(70);
    let result = rig.request(&doc);
    queued(&rig, &result, &GroupCommand::Invite { name: "Rin".into() });
    assert_eq!(result["agent"].get("group"), Some(&Value::Null));
    rig.request(&doc);
    assert!(rig.sent.try_recv().is_err());
    group(
        &mut rig,
        GroupUpdate::Formed {
            leader: "Example".into(),
        },
    );
    group(
        &mut rig,
        GroupUpdate::Joined {
            member: "Rin".into(),
        },
    );
    assert_eq!(
        rig.poll()["agent"]["group"],
        json!({"leader":{"kind":"self"},"members":["Rin"],"truncated":false})
    );
    group(&mut rig, GroupUpdate::Disbanded);
    assert_eq!(rig.poll()["agent"].get("group"), Some(&Value::Null));
}

#[test]
fn joining_clears_the_offer_on_following_and_waits_for_a_received_roster() {
    let mut rig = ready(true);
    offer(&mut rig, 4);
    let status = rig.poll();
    assert_eq!(
        status["agent"]["group_invitation"],
        json!({"id":4,"inviter":"Rin"})
    );
    let mut doc = camp(&status, 1);
    doc["action"] = json!({"kind":"group_accept","invitation_id":4});
    let result = rig.request(&doc);
    queued(
        &rig,
        &result,
        &GroupCommand::Follow {
            inviter: "Rin".into(),
            invitation_id: InvitationId::new(4),
        },
    );
    assert_eq!(
        result["agent"]["group_invitation"],
        status["agent"]["group_invitation"]
    );
    assert_eq!(result["agent"].get("group"), Some(&Value::Null));
    group(
        &mut rig,
        GroupUpdate::Following {
            inviter: "Rin".into(),
        },
    );
    let following = rig.poll();
    assert_eq!(
        following["agent"].get("group_invitation"),
        Some(&Value::Null)
    );
    assert!(following["agent"]["group"].is_null());
    group(
        &mut rig,
        GroupUpdate::Members {
            leader: String::new(),
            members: vec!["Example".into(), "Rin".into()],
        },
    );
    let joined = rig.poll();
    assert_eq!(
        joined["agent"]["group"],
        json!({"leader":null,"members":["Rin"],"truncated":false})
    );
    group(&mut rig, GroupUpdate::Leader { name: "Rin".into() });
    assert_eq!(
        rig.poll()["agent"]["group"]["leader"],
        json!({"kind":"other","name":"Rin"})
    );
    assert!(rig.sent.try_recv().is_err());
}

#[test]
fn discovery_requires_a_fresh_player_or_offer_and_expires_with_the_visit() {
    let mut rig = ready(true);
    player(&mut rig, 5);
    let initial = rig.poll();
    let offered = |status: &Value, name: &str| {
        status["session"]["capabilities"]
            .as_array()
            .unwrap()
            .iter()
            .any(|v| v == name)
    };
    assert!(!offered(&initial, "group_invite"));
    assert!(!offered(&initial, "group_accept"));
    assert!(!offered(&initial, "target"));
    super::target::empty_cursor(&mut rig);
    selected(&mut rig, Some(5), 1);
    let selected_player = rig.poll();
    assert!(offered(&selected_player, "group_invite"));
    assert!(!offered(&selected_player, "group_accept"));
    player(&mut rig, 5);
    let replaced = rig.poll();
    assert!(!offered(&replaced, "group_invite"));
    assert!(offered(&replaced, "target"));
    offer(&mut rig, 4);
    assert!(offered(&rig.poll(), "group_accept"));
    rig.now += Duration::from_secs(20);
    let expired = rig.poll();
    assert_eq!(expired["session"]["capabilities"], json!([]));
    assert_eq!(
        expired["session"]["supported"],
        initial["session"]["supported"]
    );
    assert!(rig.sent.try_recv().is_err());
}

#[test]
fn party_support_follows_the_admitted_capability_and_stands_down_during_camp() {
    for supported in [false, true] {
        let mut rig = ready(supported);
        offer(&mut rig, 4);
        let observed = rig.poll();
        assert_eq!(observed["session"]["target_method"], "nearest_name");
        let implemented = observed["session"]["supported"].as_array().unwrap();
        assert!(implemented.contains(&json!("group_accept")));
        assert!(implemented.contains(&json!("cast")));
        let actions = observed["session"]["capabilities"].as_array().unwrap();
        assert_eq!(actions.contains(&json!("group_accept")), supported);
        assert!(!actions.contains(&json!("cast")));
        assert!(!actions.contains(&json!("group_invite")));
        if !supported {
            let mut doc = camp(&observed, 1);
            doc["action"] = json!({"kind":"group_accept","invitation_id":4});
            assert_eq!(
                rig.request(&doc)["last_request"]["code"],
                "command_unavailable"
            );
            assert!(rig.sent.try_recv().is_err());
        }
        let pending = rig.request(&camp(&observed, 2));
        assert_eq!(pending["session"]["capabilities"], json!([]));
        super::check_camp(&rig.sent);
    }
}

#[test]
fn an_outgoing_invite_checks_the_observed_and_current_selection_and_offer() {
    for change in [
        "player_reused",
        "cleared",
        "other",
        "npc",
        "self",
        "offer",
        "old_selection",
        "old_offer",
    ] {
        let mut rig = ready(true);
        let id = if change == "self" { 9 } else { 5 };
        if change == "npc" {
            receive(&mut rig, WorldEvent::Spawns(vec![spawn(id)]));
        } else {
            player(&mut rig, id);
        }
        let before = rig.poll();
        selected(&mut rig, Some(id), 1);
        if change == "old_offer" {
            offer(&mut rig, 3);
        }
        let mut doc = invite(&rig.poll(), 1);
        let mut reason = "target_changed";
        match change {
            "player_reused" => player(&mut rig, id),
            "cleared" => selected(&mut rig, None, 2),
            "other" => {
                player(&mut rig, 6);
                selected(&mut rig, Some(6), 2);
            }
            "npc" | "self" => {}
            "offer" => {
                offer(&mut rig, 4);
                reason = "invitation_changed";
            }
            "old_selection" => doc["observed_revision"] = before["revision"].clone(),
            "old_offer" => {
                group(
                    &mut rig,
                    GroupUpdate::Declining {
                        inviter: "Rin".into(),
                    },
                );
                reason = "invitation_changed";
            }
            _ => unreachable!(),
        }
        let status = rig.request(&doc);
        assert_eq!(status["last_request"]["outcome"], "rejected", "{change}");
        assert_eq!(status["last_request"]["code"], reason, "{change}");
        assert!(rig.sent.try_recv().is_err());
    }
}

#[test]
fn invites_cannot_cross_a_new_admission_or_expired_observation() {
    for scenario in ["admission", "world", "elapsed"] {
        let mut rig = ready(true);
        player(&mut rig, 5);
        selected(&mut rig, Some(5), 1);
        let mut doc = invite(&rig.poll(), 1);
        let reason = match scenario {
            "admission" => {
                rig.host.receive(entered(8), rig.now);
                "character_unavailable"
            }
            "world" => {
                doc["expected_world"]["admission_id"] = json!(8);
                "world_changed"
            }
            "elapsed" => {
                rig.now += Duration::from_millis(2001);
                "observation_expired"
            }
            _ => unreachable!(),
        };
        let result = rig.request(&doc);
        assert_eq!(result["last_request"]["code"], reason, "{scenario}");
        assert!(rig.sent.try_recv().is_err());
    }
}

#[test]
fn a_full_queue_refuses_either_request_without_a_delayed_send() {
    for accept in [false, true] {
        let mut rig = ready(true);
        player(&mut rig, 5);
        selected(&mut rig, Some(5), 1);
        if accept {
            offer(&mut rig, 4);
        }
        for id in 1..=8 {
            let mut speech = camp(&rig.poll(), id);
            speech["action"] = json!({"kind":"say","text":"Hello"});
            assert_eq!(rig.request(&speech)["last_request"]["outcome"], "accepted");
        }
        let mut doc = invite(&rig.poll(), 9);
        if accept {
            doc["action"] = json!({"kind":"group_accept","invitation_id":4});
        }
        let refused = rig.request(&doc);
        assert_eq!(refused["last_request"]["code"], "command_unavailable");
        assert_eq!(refused["run"]["id"], 8);
        for _ in 0..8 {
            assert!(matches!(rig.sent.try_recv(), Ok(ClientCommand::Chat(_))));
        }
        rig.now += Duration::from_millis(100);
        assert!(rig.host.tick(rig.now).is_none());
        let replay = rig.request(&doc);
        assert!(rig.sent.try_recv().is_err());
        doc["id"] = json!(10);
        doc["observed_revision"] = replay["revision"].clone();
        let retried = rig.request(&doc);
        let expected = if accept {
            GroupCommand::Follow {
                inviter: "Rin".into(),
                invitation_id: InvitationId::new(4),
            }
        } else {
            GroupCommand::Invite { name: "Rin".into() }
        };
        queued(&rig, &retried, &expected);
    }
}

#[test]
fn stopping_and_restarting_cannot_replay_an_issued_offer() {
    let mut rig = ready(true);
    player(&mut rig, 5);
    selected(&mut rig, Some(5), 1);
    let view = rig.poll();
    let doc = invite(&view, 1);
    let submitted = rig.request(&doc);
    queued(
        &rig,
        &submitted,
        &GroupCommand::Invite { name: "Rin".into() },
    );
    let stop = json!({"version":1,"op":"stop","instance":view["instance"],"id":2,"run_id":1});
    let stopped = rig.request(&stop);
    assert_eq!(stopped["last_request"]["code"], "not_running");
    assert_eq!(
        stopped["agent"]["group_operation"],
        json!({"run_id":1,"outcome":"submitted"})
    );
    assert!(rig.sent.try_recv().is_err());

    // A new client can reuse every admission, spawn and request number.
    // Only its own instance can drive it, even with an identical observation.
    drop(rig);
    let mut restarted = ready(true);
    player(&mut restarted, 5);
    selected(&mut restarted, Some(5), 1);
    let fresh = restarted.poll();
    assert_ne!(fresh["instance"], view["instance"]);
    assert_eq!(fresh["revision"], view["revision"]);
    assert_eq!(fresh["agent"]["target"], view["agent"]["target"]);
    let ignored = restarted.request(&doc);
    assert!(ignored["run"].is_null());
    assert!(ignored["agent"]["group_operation"].is_null());
    assert!(restarted.sent.try_recv().is_err());
}

#[test]
fn incoming_party_requests_match_the_shared_host_cases() {
    let cases = eq_client_script::control::party::testing::cases("Example");
    assert!(!cases.is_empty());
    for mut case in cases {
        let mut rig = ready(true);
        for event in case.before.drain(..) {
            receive(&mut rig, event);
        }
        let view = rig.poll();
        let mut doc = camp(&view, 1);
        case.prepare(&mut doc, &view["agent"]);
        rig.now += case.age;
        for event in case.after {
            receive(&mut rig, event);
        }
        let result = rig.request(&doc);
        let submitted = case.expected.is_ok();
        match case.expected {
            Ok(command) => {
                assert_eq!(
                    result["last_request"]["outcome"], "accepted",
                    "{}",
                    case.name
                );
                queued(&rig, &result, &command);
            }
            Err(code) => {
                assert_eq!(
                    result["last_request"]["outcome"], "rejected",
                    "{}",
                    case.name
                );
                assert_eq!(result["last_request"]["code"], code, "{}", case.name);
                assert!(result["run"].is_null());
            }
        }
        assert_eq!(result["agent"].get("group"), Some(&Value::Null));
        assert_eq!(rig.request(&doc)["last_request"], result["last_request"]);
        if submitted {
            doc["id"] = json!(2);
            let blocked = rig.request(&doc);
            assert_eq!(
                blocked["last_request"]["code"], "group_pending",
                "{}",
                case.name
            );
            assert_eq!(blocked["run"]["id"], 1);
        }
        assert!(rig.sent.try_recv().is_err(), "{}", case.name);
    }
}

#[test]
fn a_pending_target_keeps_its_run_and_blocks_a_party_request() {
    let mut rig = ready(true);
    player(&mut rig, 5);
    offer(&mut rig, 4);
    let mut join = camp(&rig.poll(), 1);
    join["action"] = json!({"kind":"group_accept","invitation_id":4});
    join["require_empty_cursor"] = json!(true);
    assert_eq!(
        rig.request(&join)["last_request"]["code"],
        "cursor_inventory_unknown"
    );
    assert!(rig.sent.try_recv().is_err());

    super::target::empty_cursor(&mut rig);
    let select = super::target::ask(&rig.poll(), 2);
    let pending = rig.request(&select);
    assert_eq!(pending["last_request"]["outcome"], "accepted");
    assert!(matches!(rig.sent.try_recv(), Ok(ClientCommand::Target(_))));
    assert_eq!(pending["session"]["capabilities"], json!([]));
    join["id"] = json!(3);
    let blocked = rig.request(&join);
    assert_eq!(blocked["last_request"]["code"], "target_pending");
    assert_eq!(blocked["run"]["id"], 2);
    assert_eq!(blocked["run"]["phase"], "running");
    assert!(rig.sent.try_recv().is_err());
}

#[test]
fn even_a_correct_guess_cannot_invite_a_hidden_player() {
    let mut rig = ready(true);
    let mut actor = spawn(5);
    actor.kind = SpawnKind::Player;
    actor.name = "Rin".into();
    actor.invisible = true;
    // Bracket the hidden spawn with two visible ones in the same update.
    // A caller who knows the missing identity still did not observe it.
    receive(
        &mut rig,
        WorldEvent::Spawns(vec![spawn(4), actor, spawn(6)]),
    );
    selected(&mut rig, Some(5), 1);
    let view = rig.poll();
    assert!(view["agent"]["target"].is_null());
    let nearby = view["agent"]["nearby"].as_array().unwrap();
    assert_eq!(nearby.len(), 2);
    let known = |id: u16| {
        nearby.iter().find(|actor| actor["spawn_id"] == id).unwrap()["revision"]
            .as_u64()
            .unwrap()
    };
    assert_eq!(known(4) + 2, known(6));
    let mut doc = camp(&view, 1);
    doc["action"] = json!({"kind":"group_invite","spawn_id":5,"revision":known(4)+1});
    assert_eq!(rig.request(&doc)["last_request"]["code"], "target_changed");
    assert!(rig.sent.try_recv().is_err());
}
