//! Exercise the real command queue with a synthetic installed spell table.
use super::{Rig, attack::selected, camp, entered, target::spawn};
use eq_client_core::{
    Capability, CastAnswer, CastCommand, CastProducerKey, CastProducerOutcome, ClientCommand,
    SpawnKind, SpellUpdate, WorldEvent, stamp::Admitted,
};
use eq_network::client::{ClientEvent, ConnectionStage};
use serde_json::{Value, json};
use std::{fs, time::Duration};

fn heal() -> String {
    let mut fields = ["0"; 203];
    fields[0] = "42";
    fields[1] = "Fixture Heal";
    fields[13] = "3000";
    fields[14] = "1500";
    fields[15] = "6000";
    fields[20] = "30";
    fields[83] = "1";
    fields[98] = "5";
    fields[105] = "1";
    fields.join("^")
}

fn game(rig: &mut Rig, event: WorldEvent) {
    rig.host.receive(ClientEvent::World(event), rig.now);
}

fn ready(table: Option<&str>, casting: bool) -> Rig {
    let mut rig = Rig::new();
    if let Some(data) = table {
        fs::write(rig.root.path().join("spells_us.txt"), data).unwrap();
    }
    rig.host.load_spells(rig.root.path());
    let mut event = entered(7);
    if let ClientEvent::World(WorldEvent::Entered {
        capabilities,
        player,
        ..
    }) = &mut event
    {
        capabilities.extend([Capability::Talking, Capability::Targeting]);
        if casting {
            capabilities.extend([Capability::Casting, Capability::StoppingCasts]);
        }
        player.class = Some(2);
        player.mana = 100;
        player.memorized_spells[0] = Some(42);
    }
    rig.host.receive(event, rig.now);
    rig.host
        .receive(ClientEvent::Progress(ConnectionStage::Ready), rig.now);
    let mut actor = spawn(5);
    actor.kind = SpawnKind::Player;
    actor.name = "Rin".into();
    game(&mut rig, WorldEvent::Spawns(vec![actor]));
    selected(&mut rig, Some(5), 1);
    rig
}

fn offered(status: &Value, tool: &str) -> bool {
    status["session"]["capabilities"]
        .as_array()
        .unwrap()
        .iter()
        .any(|name| name == tool)
}

fn cast(view: &Value, id: u64) -> Value {
    let mut doc = camp(view, id);
    let target = &view["agent"]["target"];
    doc["action"] =
        json!({"kind":"cast","gem":1,"spell_id":42,"spawn_id":5,"revision":target["revision"]});
    doc
}

fn stop(view: &Value, id: u64) -> Value {
    let mut doc = camp(view, id);
    doc["action"] = json!({"kind":"interrupt","spell_id":42,"cast_revision":view["agent"]["combat"]["active"]["cast_revision"]});
    doc
}

fn begin(rig: &mut Rig) {
    game(
        rig,
        WorldEvent::Spell(SpellUpdate::Began {
            caster_id: 9,
            spell_id: 42,
            duration_ms: 3000,
        }),
    );
}

fn interrupted(rig: &mut Rig) {
    game(
        rig,
        WorldEvent::Spell(SpellUpdate::Interrupted {
            caster_id: 9,
            message_id: 7,
            caster_name: None,
        }),
    );
}

fn settle(rig: &mut Rig, request_id: u64, outcome: CastProducerOutcome) {
    game(
        rig,
        WorldEvent::CastAnswer(Admitted {
            session_id: 7,
            event: CastAnswer::ProducerSettled {
                producer: CastProducerKey::Gem { request_id },
                outcome,
            },
        }),
    );
}

fn sent(rig: &Rig) -> u64 {
    let ClientCommand::Casting(command) = rig.sent.try_recv().unwrap() else {
        panic!("expected gem press")
    };
    assert_eq!(command.stamp.session_id, 7);
    assert_eq!(command.stamp.created, rig.now);
    let CastCommand::Spell {
        request_id,
        gem: 0,
        spell_id: 42,
        target_id: 5,
    } = command.command
    else {
        panic!("wrong target or gem")
    };
    request_id
}

#[test]
fn a_heal_targets_the_observed_player_and_only_its_own_worker_can_retire_it() {
    let mut rig = ready(Some(&heal()), true);
    let start = rig.poll();
    assert!(offered(&start, "cast"));
    assert!(!offered(&start, "interrupt"));
    assert_eq!(start["agent"]["combat"]["gems"][0]["wait_ms"], 0);
    assert!(!start.to_string().contains("spells_us.txt"));
    let queued = rig.request(&cast(&start, 1));
    let producer = sent(&rig);
    assert_eq!(queued["last_request"]["outcome"], "accepted");
    assert_eq!(queued["run"]["evidence"], "local_queue");
    assert_eq!(queued["agent"]["combat"]["cast_held"], true);
    assert!(queued["agent"]["combat"]["last_landing"].is_null());
    assert!(!offered(&queued, "cast"));
    settle(&mut rig, producer + 1, CastProducerOutcome::StatePublished);
    let busy = rig.request(&cast(&start, 2));
    assert_eq!(busy["last_request"]["code"], "cast_busy");
    assert!(rig.sent.try_recv().is_err());
    settle(
        &mut rig,
        producer,
        CastProducerOutcome::Refused {
            reason: "PRIVATE".into(),
        },
    );
    let refused = rig.poll();
    assert_eq!(refused["run"]["phase"], "failed");
    assert_eq!(refused["run"]["evidence"], "worker_refusal");
    assert!(!refused.to_string().contains("PRIVATE"));
    assert!(offered(&refused, "cast"));
    assert!(rig.sent.try_recv().is_err());
}

#[test]
fn worker_submission_and_a_received_begin_are_distinct_from_a_heal_landing() {
    let mut rig = ready(Some(&heal()), true);
    let view = rig.poll();
    rig.request(&cast(&view, 1));
    let producer = sent(&rig);
    game(
        &mut rig,
        WorldEvent::CastAnswer(Admitted {
            session_id: 7,
            event: CastAnswer::Pending {
                spell_id: Some(42),
                gem: Some(0),
            },
        }),
    );
    let pending = rig.poll();
    assert_eq!(pending["agent"]["combat"]["pending_spell"], 42);
    assert!(pending["agent"]["combat"]["active"].is_null());
    assert!(!offered(&pending, "cast"));
    assert!(!offered(&pending, "interrupt"));
    begin(&mut rig);
    settle(&mut rig, producer, CastProducerOutcome::StatePublished);
    let active = rig.poll();
    assert!(offered(&active, "interrupt"));
    assert_eq!(active["agent"]["combat"]["active"]["spell_id"], 42);
    assert!(active["agent"]["combat"]["last_landing"].is_null());
    assert!(rig.sent.try_recv().is_err());
}

#[test]
fn unknown_spells_missing_data_or_unsupported_sessions_never_enable_a_press() {
    let data = heal();
    for (table, allowed) in [
        (None, true),
        (Some("42^No timing"), true),
        (Some(data.as_str()), false),
    ] {
        let mut rig = ready(table, allowed);
        let start = rig.poll();
        assert!(!offered(&start, "cast"));
        assert_eq!(start["agent"]["combat"]["can_cast"], false);
        let reply = rig.request(&cast(&start, 1));
        assert_eq!(reply["last_request"]["outcome"], "rejected");
        assert!(reply["run"].is_null());
        begin(&mut rig);
        let active = rig.poll();
        assert!(!offered(&active, "interrupt"));
        assert_eq!(
            rig.request(&stop(&active, 2))["last_request"]["outcome"],
            "rejected"
        );
        assert!(rig.sent.try_recv().is_err());
    }
}

#[test]
fn a_changed_gem_selection_or_reused_actor_cannot_inherit_the_heal() {
    for case in ["gem", "selection", "replacement", "forged", "old"] {
        let mut rig = ready(Some(&heal()), true);
        let mut request = cast(&rig.poll(), 1);
        match case {
            "gem" => game(
                &mut rig,
                WorldEvent::Spell(SpellUpdate::Slot {
                    slot: 0,
                    spell_id: 43,
                    mode: 1,
                }),
            ),
            "selection" => {
                selected(&mut rig, None, 2);
                selected(&mut rig, Some(5), 3);
            }
            "replacement" => {
                game(&mut rig, WorldEvent::Despawn(5));
                game(&mut rig, WorldEvent::Spawns(vec![spawn(5)]));
                selected(&mut rig, Some(5), 2);
            }
            "forged" => request["action"]["revision"] = json!(u64::MAX),
            _ => rig.now += Duration::from_millis(2001),
        }
        let refused = rig.request(&request);
        assert_eq!(refused["last_request"]["outcome"], "rejected", "{case}");
        assert!(refused["run"].is_null());
        assert!(rig.sent.try_recv().is_err());
    }
}

#[test]
fn gem_recovery_withdraws_a_previously_available_cast_and_requires_a_new_observation() {
    let mut rig = ready(Some(&heal()), true);
    let old = rig.poll();
    game(
        &mut rig,
        WorldEvent::Spell(SpellUpdate::Slot {
            slot: 0,
            spell_id: 42,
            mode: 1,
        }),
    );
    assert!(rig.host.tick(rig.now).is_none());
    let waiting = rig.request(&cast(&old, 1));
    assert_eq!(waiting["last_request"]["code"], "gem_recovering");
    assert!(!offered(&waiting, "cast"));
    assert_eq!(waiting["agent"]["combat"]["gems"][0]["wait_ms"], 7000);
    assert!(rig.sent.try_recv().is_err());
    rig.now += Duration::from_millis(7001);
    let fresh = rig.poll();
    assert!(offered(&fresh, "cast"));
    rig.request(&cast(&fresh, 2));
    sent(&rig);
}

#[test]
fn an_interrupt_cannot_stop_a_later_cast_of_the_same_spell_or_repeat_a_stop() {
    let mut rig = ready(Some(&heal()), true);
    let idle = rig.poll();
    begin(&mut rig);
    let first = rig.poll();
    assert!(offered(&first, "interrupt"));
    let mut guessed = stop(&first, 1);
    guessed["observed_revision"] = idle["revision"].clone();
    assert_eq!(
        rig.request(&guessed)["last_request"]["code"],
        "cast_changed"
    );
    interrupted(&mut rig);
    assert!(rig.poll()["agent"]["combat"]["interruption_revision"].is_u64());
    begin(&mut rig);
    let second = rig.poll();
    assert_ne!(
        first["agent"]["combat"]["active"],
        second["agent"]["combat"]["active"]
    );
    assert_eq!(
        rig.request(&stop(&first, 2))["last_request"]["code"],
        "cast_changed"
    );
    assert!(rig.sent.try_recv().is_err());
    let submitted = rig.request(&stop(&second, 3));
    assert_eq!(submitted["run"]["evidence"], "local_queue");
    let ClientCommand::Casting(command) = rig.sent.try_recv().unwrap() else {
        panic!("expected stop")
    };
    assert!(matches!(command.command, CastCommand::Stop));
    assert!(!offered(&submitted, "interrupt"));
    assert!(submitted["agent"]["combat"]["active"].is_object());
    assert_eq!(
        rig.request(&stop(&second, 4))["last_request"]["code"],
        "cast_changed"
    );
    interrupted(&mut rig);
    assert!(rig.poll()["agent"]["combat"]["active"].is_null());
    assert!(rig.sent.try_recv().is_err());
}

#[test]
fn a_full_queue_leaves_no_cast_hold_or_delayed_send() {
    for stopping in [false, true] {
        let mut rig = ready(Some(&heal()), true);
        if stopping {
            begin(&mut rig);
        }
        let start = rig.poll();
        for id in 1..=8 {
            let mut doc = camp(&start, id);
            doc["action"] = json!({"kind":"say","text":"Hail"});
            assert_eq!(rig.request(&doc)["last_request"]["outcome"], "accepted");
        }
        let doc = if stopping {
            stop(&start, 9)
        } else {
            cast(&start, 9)
        };
        let status = rig.request(&doc);
        assert_eq!(status["last_request"]["code"], "command_unavailable");
        assert_eq!(status["run"]["id"], 8);
        for _ in 0..8 {
            assert!(matches!(rig.sent.try_recv(), Ok(ClientCommand::Chat(_))));
        }
        assert!(rig.host.tick(rig.now).is_none());
        assert!(offered(
            &rig.poll(),
            if stopping { "interrupt" } else { "cast" }
        ));
        assert!(rig.sent.try_recv().is_err());
    }
}
