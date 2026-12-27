//! A received selection is distinct from a nearby actor or a successful hit.
use super::{Rig, camp, entered, target::spawn};
use eq_client_core::{
    Capability, ClientCommand, Death, PostureState, WorldEvent,
    combat::CombatCommand,
    stamp::Admitted,
    targets::{TargetAnswer, TargetState},
};
use eq_network::client::{ClientEvent, ConnectionStage};
use serde_json::{Value, json};
use std::time::Duration;

fn game(rig: &mut Rig, event: WorldEvent) {
    rig.host.receive(ClientEvent::World(event), rig.now);
}

pub(super) fn selected(rig: &mut Rig, spawn_id: Option<u16>, revision: u64) {
    game(
        rig,
        WorldEvent::TargetAnswer(Admitted {
            session_id: 7,
            event: TargetAnswer::Changed {
                request_id: 0,
                state: TargetState {
                    spawn_id,
                    revision,
                    available: true,
                },
            },
        }),
    );
}

fn ready(combat: bool) -> Rig {
    let mut rig = Rig::new();
    let mut event = entered(7);
    if let ClientEvent::World(WorldEvent::Entered { capabilities, .. }) = &mut event {
        capabilities.extend([Capability::Talking, Capability::Targeting]);
        if combat {
            capabilities.push(Capability::Combat);
        }
    }
    rig.host.receive(event, rig.now);
    rig.host
        .receive(ClientEvent::Progress(ConnectionStage::Ready), rig.now);
    game(&mut rig, WorldEvent::Spawns(vec![spawn(5), spawn(6)]));
    selected(&mut rig, Some(5), 1);
    rig
}

pub(super) fn attack(status: &Value, id: u64, on: bool) -> Value {
    let mut doc = camp(status, id);
    doc["action"] = if on {
        let actor = &status["agent"]["target"];
        assert_eq!(actor["spawn_id"], 5);
        json!({"kind":"attack_on","spawn_id":5,"revision":actor["revision"]})
    } else {
        json!({"kind":"attack_off"})
    };
    doc
}

pub(super) fn sent(rig: &Rig, enabled: bool) {
    let ClientCommand::Combat(attack) = rig.sent.try_recv().unwrap() else {
        panic!("expected attack")
    };
    assert_eq!(attack.stamp.session_id, 7);
    assert_eq!(attack.stamp.created, rig.now);
    assert_eq!(attack.command, CombatCommand::AutoAttack { enabled });
}

#[test]
fn explicit_attack_queues_once_and_the_player_can_stop_after_target_clear() {
    let mut rig = ready(true);
    let start = rig.poll();
    assert_eq!(
        start["session"]["capabilities"],
        json!(["camp", "say", "tell", "attack_on"])
    );
    let on = attack(&start, 1, true);
    let reply = rig.request(&on);
    assert_eq!(reply["last_request"]["outcome"], "accepted");
    assert_eq!(reply["run"]["phase"], "completed");
    assert_eq!(reply["run"]["evidence"], "local_queue");
    let state = &reply["agent"]["combat"];
    assert_eq!(state["can_attack"], true);
    assert_eq!(state["attack_on"], true);
    assert_eq!(state["can_cast"], false);
    assert_eq!(state["can_interrupt"], false);
    assert_eq!(
        reply["session"]["capabilities"],
        json!(["camp", "say", "tell", "attack_off"])
    );
    sent(&rig, true);
    rig.request(&on);
    let again = rig.request(&attack(&reply, 2, true));
    assert_eq!(again["last_request"]["code"], "attack_unchanged");
    selected(&mut rig, None, 2);
    assert!(rig.host.tick(rig.now).is_none());
    let cleared = rig.poll();
    assert!(cleared["agent"]["target"].is_null());
    assert_eq!(cleared["agent"]["combat"]["attack_on"], true);
    assert!(rig.sent.try_recv().is_err());
    let off = rig.request(&attack(&cleared, 3, false));
    assert_eq!(off["run"]["evidence"], "local_queue");
    assert_eq!(off["agent"]["combat"]["attack_on"], false);
    sent(&rig, false);
    assert!(rig.sent.try_recv().is_err());
}

#[test]
fn attack_requires_a_current_visible_selection_at_observation_and_dispatch() {
    for case in [
        "absent",
        "later",
        "changed",
        "replacement",
        "revision",
        "seated",
        "old",
        "world",
    ] {
        let mut rig = ready(case != "absent");
        let first = rig.poll();
        let mut doc = attack(&first, 1, true);
        let code = match case {
            "absent" => "capability_unavailable",
            "later" => {
                selected(&mut rig, None, 2);
                doc["observed_revision"] = rig.poll()["revision"].clone();
                selected(&mut rig, Some(5), 3);
                assert_eq!(rig.poll()["agent"]["target"]["spawn_id"], 5);
                "target_changed"
            }
            "changed" => {
                selected(&mut rig, Some(6), 2);
                "target_changed"
            }
            "replacement" => {
                game(&mut rig, WorldEvent::Spawns(vec![spawn(5)]));
                selected(&mut rig, Some(5), 2);
                "target_changed"
            }
            "revision" => {
                doc["action"]["revision"] = json!(5000);
                "target_changed"
            }
            "seated" => {
                game(
                    &mut rig,
                    WorldEvent::Posture {
                        spawn_id: 9,
                        posture: PostureState::Sitting,
                    },
                );
                "not_standing"
            }
            "old" => {
                rig.now += Duration::from_secs(3);
                "observation_expired"
            }
            _ => {
                doc["expected_world"]["admission_id"] = json!(8);
                "world_changed"
            }
        };
        let refused = rig.request(&doc);
        assert_eq!(refused["last_request"]["code"], code, "{case}");
        assert!(refused["run"].is_null());
        assert_eq!(refused["agent"]["combat"]["attack_on"], false);
        assert!(rig.sent.try_recv().is_err());
    }
}

#[test]
fn death_and_unchanged_off_withdraw_the_corresponding_attack_request() {
    let mut rig = ready(true);
    let start = rig.poll();
    let off = attack(&start, 1, false);
    let refused = rig.request(&off);
    assert_eq!(refused["last_request"]["code"], "attack_unchanged");
    let on = attack(&start, 2, true);
    game(
        &mut rig,
        WorldEvent::Death(Death {
            spawn_id: 9,
            killer_id: 5,
            corpse_id: 9,
            bind_zone_id: 0,
            killing_blow: None,
            corpse_name: None,
        }),
    );
    let dead = rig.request(&on);
    assert_eq!(dead["session"]["capabilities"], json!([]));
    assert_eq!(dead["last_request"]["code"], "character_unavailable");
    assert!(rig.sent.try_recv().is_err());
}

#[test]
fn only_selected_death_or_removal_automatically_queues_one_stop() {
    for end in [
        WorldEvent::Despawn(5),
        WorldEvent::Death(Death {
            spawn_id: 5,
            killer_id: 9,
            corpse_id: 5,
            bind_zone_id: 0,
            killing_blow: None,
            corpse_name: None,
        }),
    ] {
        let mut rig = ready(true);
        let on = attack(&rig.poll(), 1, true);
        rig.request(&on);
        sent(&rig, true);
        game(&mut rig, WorldEvent::Despawn(6));
        assert!(rig.host.tick(rig.now).is_none());
        assert!(rig.sent.try_recv().is_err());
        game(&mut rig, end);
        assert_eq!(rig.poll()["agent"]["combat"]["off_pending"], true);
        rig.now += Duration::from_millis(50);
        assert!(rig.host.tick(rig.now).is_none());
        sent(&rig, false);
        assert!(rig.host.tick(rig.now).is_none());
        let state = &rig.poll()["agent"]["combat"];
        assert_eq!(state["off_pending"], false);
        assert_eq!(state["attack_on"], false);
        assert!(rig.sent.try_recv().is_err());
    }
}

fn fill(rig: &mut Rig) {
    let start = rig.poll();
    for id in 2..=9 {
        let mut say = camp(&start, id);
        say["action"] = json!({"kind":"say","text":"Hail"});
        assert_eq!(rig.request(&say)["last_request"]["outcome"], "accepted");
    }
}

#[test]
fn only_the_automatic_stop_waits_for_room_in_a_full_queue() {
    for automatic in [false, true] {
        let mut rig = ready(true);
        if automatic {
            let on = attack(&rig.poll(), 1, true);
            rig.request(&on);
            sent(&rig, true);
        }
        fill(&mut rig);
        if automatic {
            game(&mut rig, WorldEvent::Despawn(5));
            for id in 10..=11 {
                assert!(rig.host.tick(rig.now).is_none());
                let status = rig.poll();
                assert_eq!(status["agent"]["combat"]["off_pending"], true);
                assert_eq!(status["agent"]["combat"]["can_attack"], false);
                assert_eq!(
                    rig.request(&attack(&status, id, false))["last_request"]["code"],
                    "attack_off_pending"
                );
            }
        } else {
            let on = attack(&rig.poll(), 10, true);
            let refused = rig.request(&on);
            assert_eq!(refused["last_request"]["code"], "command_unavailable");
            assert_eq!(refused["agent"]["combat"]["attack_on"], false);
            assert_eq!(refused["run"]["id"], 9);
        }
        for _ in 0..8 {
            assert!(matches!(rig.sent.try_recv(), Ok(ClientCommand::Chat(_))));
        }
        rig.now += Duration::from_millis(250);
        assert!(rig.host.tick(rig.now).is_none());
        if automatic {
            sent(&rig, false);
        }
        assert!(rig.host.tick(rig.now).is_none());
        assert!(rig.sent.try_recv().is_err());
    }
}

#[test]
fn even_the_visible_player_cannot_be_their_own_attack_target() {
    let mut rig = ready(true);
    let mut player = spawn(9);
    player.kind = eq_client_core::SpawnKind::Player;
    game(&mut rig, WorldEvent::Spawns(vec![player]));
    selected(&mut rig, Some(9), 2);
    let observed = rig.poll();
    let actor = &observed["agent"]["target"];
    assert_eq!(actor["spawn_id"], 9);
    assert!(
        !observed["session"]["capabilities"]
            .as_array()
            .unwrap()
            .contains(&json!("attack_on"))
    );
    let mut doc = camp(&observed, 1);
    doc["action"] = json!({"kind":"attack_on","spawn_id":9,"revision":actor["revision"]});
    assert_eq!(rig.request(&doc)["last_request"]["code"], "self_attack");
    assert!(rig.sent.try_recv().is_err());
}

#[test]
fn a_closed_queue_neither_accepts_the_toggle_nor_leaves_a_retry() {
    for active in [false, true] {
        let mut rig = ready(true);
        let on = attack(&rig.poll(), 1, true);
        if active {
            rig.request(&on);
            sent(&rig, true);
            game(&mut rig, WorldEvent::Despawn(5));
            assert_eq!(rig.poll()["agent"]["combat"]["off_pending"], true);
        }
        let (_, replacement) = std::sync::mpsc::sync_channel(1);
        rig.sent = replacement;
        if !active {
            let reply = rig.request(&on);
            assert_eq!(reply["last_request"]["code"], "command_unavailable");
            assert!(reply["run"].is_null());
        }
        assert!(rig.host.tick(rig.now).is_none());
        let state = &rig.poll()["agent"]["combat"];
        assert_eq!(state["off_pending"], false);
        assert_eq!(state["attack_on"], false);
    }
}

#[test]
fn a_refused_manual_stop_keeps_the_previous_latch_and_never_retries() {
    let mut rig = ready(true);
    let on = attack(&rig.poll(), 1, true);
    rig.request(&on);
    sent(&rig, true);
    fill(&mut rig);
    let off = attack(&rig.poll(), 10, false);
    let refused = rig.request(&off);
    assert_eq!(refused["last_request"]["code"], "command_unavailable");
    assert_eq!(refused["agent"]["combat"]["attack_on"], true);
    assert_eq!(refused["agent"]["combat"]["off_pending"], false);
    for _ in 0..8 {
        assert!(matches!(rig.sent.try_recv(), Ok(ClientCommand::Chat(_))));
    }
    assert!(rig.host.tick(rig.now).is_none());
    assert!(rig.sent.try_recv().is_err());
    let retry = attack(&rig.poll(), 11, false);
    assert_eq!(rig.request(&retry)["last_request"]["outcome"], "accepted");
    sent(&rig, false);
}
