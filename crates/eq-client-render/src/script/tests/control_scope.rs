use super::*;
use crate::controls_base::Interaction;
use crate::online::OnlineState;
use eq_client_core::{WorldEvent, ZoneOffer};
use eq_client_core::{chat::ChatCommand, stamp::Stamp, stamp::Stamped};

#[test]
fn cursor_preflight_blocks_unknown_held_and_promoted_items_without_touching_them() {
    use eq_client_core::inventory::{InventorySlot, InventoryUpdate};
    let mut app = admitted();
    app.world_mut()
        .resource_mut::<Bridge>()
        .require_empty_cursor = true;
    let source = "press(\"W\")\n";
    assert_eq!(start(&mut app, 1, source).code, "cursor_inventory_unknown");
    let mut item = crate::preview::items().remove(0);
    item.slot = InventorySlot::CURSOR;
    {
        let mut online = app.world_mut().resource_mut::<OnlineState>();
        session::inventory(&mut online, InventoryUpdate::Snapshot(vec![item.clone()]));
        session::empty_carried_coins(&mut online);
    }
    assert_eq!(start(&mut app, 2, source).code, "cursor_item");
    item.details.id += 1;
    session::inventory(
        &mut app.world_mut().resource_mut::<OnlineState>(),
        InventoryUpdate::Cursor(vec![item.clone()]),
    );
    assert_eq!(start(&mut app, 3, source).code, "cursor_queued");
    let value: Value =
        serde_json::from_slice(&app.world().resource::<Bridge>().snapshot()).unwrap();
    assert_eq!(value["cursor_setup"]["queued"], 1);
    assert_eq!(value["cursor_setup"]["required_by_default"], true);
    assert!(!app.world().contains_resource::<Script>());
    assert!(
        !app.world()
            .resource::<ButtonInput<KeyCode>>()
            .pressed(KeyCode::KeyW)
    );
    // Only received removals, never the start check, may clear the queue.
    session::inventory(
        &mut app.world_mut().resource_mut::<OnlineState>(),
        InventoryUpdate::Remove(InventorySlot::CURSOR),
    );
    assert_eq!(start(&mut app, 4, source).code, "cursor_item");
    let world = app.world().resource::<OnlineState>().world();
    assert_eq!(
        world.inventory().items().get(&InventorySlot::CURSOR),
        Some(&item)
    );
    session::inventory(
        &mut app.world_mut().resource_mut::<OnlineState>(),
        InventoryUpdate::Remove(InventorySlot::CURSOR),
    );
    assert_eq!(start(&mut app, 5, "wait(100)\n").code, "start_queued");
}

#[test]
fn cursor_preflight_requires_known_empty_money_and_allows_an_explicit_fixture() {
    use eq_client_core::{Coins, inventory::InventoryUpdate};
    let mut app = admitted();
    app.world_mut()
        .resource_mut::<Bridge>()
        .require_empty_cursor = true;
    session::inventory(
        &mut app.world_mut().resource_mut::<OnlineState>(),
        InventoryUpdate::Snapshot(vec![]),
    );
    assert_eq!(
        start(&mut app, 1, "wait(100)\n").code,
        "cursor_coins_unknown"
    );
    session::news(
        &mut app.world_mut().resource_mut::<OnlineState>(),
        [WorldEvent::CoinsElsewhere {
            cursor: Coins {
                copper: 1,
                ..default()
            },
            bank: Coins::default(),
            given: Coins::default(),
            offered: Coins::default(),
        }],
    );
    assert_eq!(start(&mut app, 2, "wait(100)\n").code, "cursor_coins");
    assert_eq!(
        request(
            &mut app,
            3,
            json!({
                "op":"start", "source":"wait(100)\n", "require_empty_cursor":false
            })
        )
        .code,
        "start_queued"
    );
}

#[test]
fn cursor_preflight_rechecks_received_inventory_before_first_input_dispatch() {
    use eq_client_core::inventory::{InventorySlot, InventoryUpdate};
    let mut app = admitted();
    {
        let mut online = app.world_mut().resource_mut::<OnlineState>();
        session::empty_carried_coins(&mut online);
        session::inventory(&mut online, InventoryUpdate::Snapshot(vec![]));
    }
    app.add_systems(
        Update,
        (|mut online: ResMut<OnlineState>| {
            let mut item = crate::preview::items().remove(0);
            item.slot = InventorySlot::CURSOR;
            session::inventory(&mut online, InventoryUpdate::Cursor(vec![item]));
        })
        .before(super::super::super::guard_scope),
    );
    assert_eq!(
        request(
            &mut app,
            1,
            json!({
                "op":"start", "source":"press(\"W\")\n", "require_empty_cursor":true
            })
        )
        .code,
        "start_queued"
    );
    assert!(!app.world().contains_resource::<Script>());
    let status = app.world().resource::<RunStatus>();
    assert_eq!(status.phase(), Phase::Failed);
    assert!(
        status
            .events()
            .back()
            .unwrap()
            .message
            .contains("cursor_item")
    );
    assert!(
        !app.world()
            .resource::<ButtonInput<KeyCode>>()
            .pressed(KeyCode::KeyW)
    );
}

mod cursor_storage {
    use super::*;
    use crate::inventory::InventoryState;
    use eq_client_core::{
        ClientCommand,
        inventory::{
            InventoryAnswer, InventoryCommand, InventoryMove, InventorySlot, InventoryUpdate,
            MoveRules,
        },
        stamp::Admitted,
    };
    use std::sync::mpsc::Receiver;

    fn setup(queued: bool, full: bool) -> (App, Receiver<ClientCommand>) {
        let mut app = admitted();
        let (tx, rx) = std::sync::mpsc::sync_channel(4);
        app.insert_resource(crate::outbox::Outbox::new(Some(tx)));
        {
            let mut bridge = app.world_mut().resource_mut::<Bridge>();
            bridge.require_empty_cursor = true;
            bridge.store_cursor_items = true;
        }
        {
            let mut online = app.world_mut().resource_mut::<OnlineState>();
            session::empty_carried_coins(&mut online);
            let mut item = crate::preview::items().remove(0);
            item.slot = InventorySlot::CURSOR;
            let mut items = vec![item.clone()];
            if full {
                for slot in 22..=29 {
                    let mut occupied = item.clone();
                    occupied.slot = InventorySlot(slot);
                    occupied.details.id += u32::try_from(slot).unwrap();
                    items.push(occupied);
                }
            }
            session::inventory(&mut online, InventoryUpdate::Snapshot(items));
            if queued {
                item.details.id += 1;
                session::inventory(&mut online, InventoryUpdate::Cursor(vec![item]));
            }
        }
        (app, rx)
    }

    fn begin(app: &mut App) {
        assert_eq!(
            start(app, 1, "press(\"W\")\nwait(1000)\n").code,
            "start_queued"
        );
        frame(app, 10);
        assert!(
            !app.world()
                .resource::<ButtonInput<KeyCode>>()
                .pressed(KeyCode::KeyW)
        );
    }

    fn movement(rx: &Receiver<ClientCommand>, destination: i32) -> InventoryMove {
        let ClientCommand::Inventory(Stamped {
            stamp,
            command: InventoryCommand::Move(command),
        }) = rx.try_recv().unwrap()
        else {
            panic!("expected inventory move")
        };
        assert_eq!(stamp.session_id, 7);
        assert_eq!(command.from, InventorySlot::CURSOR);
        assert_eq!(command.to, InventorySlot(destination));
        assert!(command.sequence.is_some());
        assert!(rx.try_recv().is_err());
        command
    }

    // The real outbox and projection were used. Deliver the corresponding
    // worker result and controller notification without a network connection.
    fn answer(app: &mut App, command: &InventoryMove, sent: bool) {
        let error = (!sent).then(|| "Move refused".to_owned());
        let data = {
            let mut online = app.world_mut().resource_mut::<OnlineState>();
            let update = sent.then(|| {
                // Plan from the worker's pre-move snapshot. Queue promotion
                // happens when the prediction is applied, not in the reply.
                let player = online.world().player().unwrap();
                let actor = eq_client_core::inventory::InventoryActor {
                    bank_access: false,
                    class: player.class,
                    deity: player.deity,
                    dual_wield: None,
                    race: player.race,
                    level: player.level,
                    trade_slots: 0,
                    trade_no_drop: true,
                    world_container: false,
                };
                online
                    .world()
                    .worker_inventory()
                    .plan_move_for(MoveRules::EqEmu, command, actor)
                    .unwrap()
            });
            session::news(
                &mut online,
                [WorldEvent::InventoryAnswer(Admitted {
                    session_id: 7,
                    event: InventoryAnswer::Action {
                        revision: command.revision,
                        sequence: command.sequence,
                        update,
                        error: error.clone(),
                    },
                })],
            );
            online.world().inventory().clone()
        };
        app.world_mut()
            .resource_mut::<InventoryState>()
            .action_result(7, command.revision, error, true, &data);
    }

    fn settle(app: &mut App) {
        session::inventory(
            &mut app.world_mut().resource_mut::<OnlineState>(),
            InventoryUpdate::Settled,
        );
    }

    fn failed(app: &App, rx: &Receiver<ClientCommand>, reason: &str) {
        assert!(rx.try_recv().is_err());
        assert!(!app.world().contains_resource::<Script>());
        let status = app.world().resource::<RunStatus>();
        assert_eq!(status.phase(), Phase::Failed);
        let message = &status.events().back().unwrap().message;
        assert!(message.contains(reason), "{message}");
        assert!(
            !app.world()
                .resource::<ButtonInput<KeyCode>>()
                .pressed(KeyCode::KeyW)
        );
    }

    #[test]
    fn stores_each_queued_item_once_and_requires_settlement_before_script_input() {
        let (mut app, rx) = setup(true, false);
        begin(&mut app);
        let first = movement(&rx, 22);
        frame(&mut app, 20);
        assert!(rx.try_recv().is_err());
        answer(&mut app, &first, true);
        frame(&mut app, 30);
        assert!(rx.try_recv().is_err());
        settle(&mut app);
        frame(&mut app, 40);
        let second = movement(&rx, 23);
        answer(&mut app, &second, true);
        frame(&mut app, 50);
        assert!(
            !app.world()
                .resource::<ButtonInput<KeyCode>>()
                .pressed(KeyCode::KeyW)
        );
        settle(&mut app);
        frame(&mut app, 60);
        let status = app.world().resource::<Script>().status();
        assert_eq!(
            status
                .events()
                .iter()
                .filter(|e| e.message == "Cursor storage settled")
                .count(),
            1
        );
        let inventory = app
            .world()
            .resource::<OnlineState>()
            .world()
            .worker_inventory();
        assert_eq!(inventory.queued().count(), 0);
        assert!(!inventory.items().contains_key(&InventorySlot::CURSOR));
        assert_eq!(inventory.items()[&InventorySlot(22)].details.id, 1);
        assert_eq!(inventory.items()[&InventorySlot(23)].details.id, 2);
        assert!(
            app.world()
                .resource::<ButtonInput<KeyCode>>()
                .pressed(KeyCode::KeyW)
        );
        assert!(rx.try_recv().is_err());
    }

    #[test]
    fn storage_requires_an_executable_start_before_moving_anything() {
        let (mut app, rx) = setup(true, false);
        for (id, source) in [(1, "# empty\n"), (2, "def later():\n    press(\"W\")\n")] {
            let receipt = start(&mut app, id, source);
            assert_eq!(receipt.code, "invalid_program", "{source}");
            assert_eq!(receipt.run_id, None);
            frame(&mut app, id * 10);
            assert!(!app.world().contains_resource::<Script>());
            assert!(rx.try_recv().is_err());
        }
        let online = app.world().resource::<OnlineState>();
        let inventory = online.world().worker_inventory();
        assert_eq!(inventory.queued().count(), 1);
        assert!(inventory.items().contains_key(&InventorySlot::CURSOR));
    }

    #[test]
    fn full_inventory_keeps_item_and_stops_before_script_input() {
        let (mut app, rx) = setup(false, true);
        begin(&mut app);
        failed(&app, &rx, "cursor_no_room");
        assert!(
            app.world()
                .resource::<OnlineState>()
                .world()
                .worker_inventory()
                .items()
                .contains_key(&InventorySlot::CURSOR)
        );
    }

    #[test]
    fn refusal_timeout_and_replacement_never_repeat_the_move() {
        for case in ["refusal", "timeout", "replacement"] {
            let (mut app, rx) = setup(false, false);
            begin(&mut app);
            let command = movement(&rx, 22);
            let expected = match case {
                "refusal" => {
                    answer(&mut app, &command, false);
                    "cursor_move_changed"
                }
                "timeout" => "cursor_timeout",
                _ => {
                    enter(
                        &mut app.world_mut().resource_mut::<OnlineState>(),
                        8,
                        "samplezone",
                    );
                    "cursor_admission_changed"
                }
            };
            frame(&mut app, if case == "timeout" { 61_000 } else { 20 });
            failed(&app, &rx, expected);
        }
    }

    #[test]
    fn partial_stack_uses_free_capacity_and_leaves_the_remainder_if_full() {
        let (mut app, rx) = setup(false, true);
        {
            let mut online = app.world_mut().resource_mut::<OnlineState>();
            let mut carried = crate::preview::items().remove(4);
            carried.slot = InventorySlot(26);
            carried.stack_count = Some(18);
            let mut cursor = carried.clone();
            cursor.slot = InventorySlot::CURSOR;
            cursor.stack_count = Some(5);
            session::inventory(&mut online, InventoryUpdate::Set(vec![carried]));
            session::inventory(&mut online, InventoryUpdate::Set(vec![cursor]));
        }
        begin(&mut app);
        let first = movement(&rx, 26);
        answer(&mut app, &first, true);
        settle(&mut app);
        frame(&mut app, 20);
        failed(&app, &rx, "cursor_no_room");
        let inventory = app
            .world()
            .resource::<OnlineState>()
            .world()
            .worker_inventory();
        assert_eq!(inventory.items()[&InventorySlot(26)].stack_count, Some(20));
        assert_eq!(
            inventory.items()[&InventorySlot::CURSOR].stack_count,
            Some(3)
        );
    }

    #[test]
    fn stop_during_storage_never_advances_to_the_next_item() {
        let (mut app, rx) = setup(true, false);
        begin(&mut app);
        let first = movement(&rx, 22);
        let stop = request(&mut app, 2, json!({"op":"stop","run_id":1}));
        assert_eq!(stop.code, "stop_requested");
        answer(&mut app, &first, true);
        settle(&mut app);
        frame(&mut app, 30);
        assert_eq!(app.world().resource::<RunStatus>().phase(), Phase::Stopped);
        assert!(rx.try_recv().is_err());
        assert!(
            app.world()
                .resource::<OnlineState>()
                .world()
                .worker_inventory()
                .items()
                .contains_key(&InventorySlot::CURSOR)
        );
    }

    #[test]
    fn a_scoped_start_cannot_store_in_the_wrong_zone() {
        let (mut app, rx) = setup(true, false);
        let receipt = request(
            &mut app,
            1,
            json!({"op":"start","source":"wait(1000)\n","expected_world":{"admission_id":7,"zone":"other"}}),
        );
        assert_eq!(receipt.code, "start_queued");
        frame(&mut app, 10);
        refused(&app);
        assert!(rx.try_recv().is_err());
    }

    #[test]
    fn empty_cursor_dispatches_the_first_step_after_the_receive_pass_in_both_modes() {
        for store in [false, true] {
            let (mut app, rx) = setup(false, false);
            app.world_mut().resource_mut::<Bridge>().store_cursor_items = store;
            session::inventory(
                &mut app.world_mut().resource_mut::<OnlineState>(),
                InventoryUpdate::Remove(InventorySlot::CURSOR),
            );
            let receipt = request(
                &mut app,
                1,
                json!({"op":"start","source":"press(\"W\")\nwait(1000)\n","require_empty_cursor":true}),
            );
            assert_eq!(receipt.code, "start_queued");
            assert!(
                !app.world()
                    .resource::<ButtonInput<KeyCode>>()
                    .pressed(KeyCode::KeyW)
            );
            frame(&mut app, 10);
            assert!(
                app.world()
                    .resource::<ButtonInput<KeyCode>>()
                    .pressed(KeyCode::KeyW)
            );
            assert!(rx.try_recv().is_err());
        }
    }

    #[test]
    fn currency_or_a_changed_cursor_never_authorizes_automatic_storage() {
        for change_item in [false, true] {
            let (mut app, rx) = setup(false, false);
            assert_eq!(
                start(&mut app, 1, "press(\"W\")\nwait(1000)\n").code,
                "start_queued"
            );
            let reason = if change_item {
                session::inventory(
                    &mut app.world_mut().resource_mut::<OnlineState>(),
                    InventoryUpdate::Remove(InventorySlot::CURSOR),
                );
                "cursor_inventory_changed"
            } else {
                session::news(
                    &mut app.world_mut().resource_mut::<OnlineState>(),
                    [WorldEvent::CoinsElsewhere {
                        cursor: eq_client_core::Coins {
                            gold: 1,
                            ..default()
                        },
                        bank: default(),
                        given: default(),
                        offered: default(),
                    }],
                );
                "cursor_coins"
            };
            frame(&mut app, 10);
            failed(&app, &rx, reason);
        }
    }

    #[test]
    fn intentional_preloaded_start_never_moves_an_item() {
        let (mut app, rx) = setup(true, false);
        assert_eq!(
            request(
                &mut app,
                1,
                json!({"op":"start","source":"wait(1000)\n","require_empty_cursor":false})
            )
            .code,
            "start_queued"
        );
        frame(&mut app, 10);
        assert!(rx.try_recv().is_err());
        assert!(app.world().contains_resource::<Script>());
    }
}

fn admitted() -> App {
    let mut app = app();
    app.world_mut()
        .resource_mut::<crate::ViewerSettings>()
        .0
        .local_session = true;
    {
        let mut online = app.world_mut().resource_mut::<OnlineState>();
        online.enabled = true;
        enter(&mut online, 7, "samplezone");
    }
    app.add_systems(
        Update,
        (
            crate::chat::commands::withdraw_stale,
            super::super::super::guard_scope,
            observe,
        )
            .chain(),
    );
    app
}

fn enter(online: &mut OnlineState, id: u64, zone: &str) {
    session::admit(online, id, session::player(9));
    session::news(
        online,
        [WorldEvent::Entered {
            capabilities: eq_client_core::Capability::ALL.to_vec(),
            choices: Vec::new(),
            session_id: id,
            zone: zone.into(),
            player: Box::new(session::player(9)),
            far_clip: None,
            server: eq_client_core::server_rules::Server::EqEmu,
            zone_id: 0,
        }],
    );
}

fn direct(action: Value) -> Value {
    json!({"op":"act","expected_world":{"admission_id":7,"zone":"samplezone"},
        "observed_revision":3,"action":action})
}

fn forward() -> Value {
    direct(json!({"kind":"move","direction":"forward","duration_ms":5000}))
}

fn observe_agent(app: &mut App) -> Instant {
    let now = app.world().resource::<Time<Real>>().startup();
    app.insert_resource(crate::real_clock::TestNow(now));
    let mut view = agent::Observations::default();
    view.record(app.world().resource::<OnlineState>(), 3, now, None, None);
    let mut bridge = app.world_mut().resource_mut::<Bridge>();
    bridge.agent = Some(view);
    let snapshot: Value = serde_json::from_slice(&bridge.snapshot()).unwrap();
    assert_eq!(snapshot["agent"]["version"], 1);
    now
}

#[test]
fn the_players_movement_key_retires_a_direct_move_and_preserves_the_key() {
    let (mut app, window) = background_app();
    app.world_mut().get_mut::<Window>(window).unwrap().focused = true;
    app.world_mut()
        .resource_mut::<crate::ViewerSettings>()
        .0
        .local_session = true;
    enter(
        &mut app.world_mut().resource_mut::<OnlineState>(),
        7,
        "samplezone",
    );
    app.init_resource::<crate::navigation::NavigationKeys>();
    app.add_systems(
        Update,
        (
            crate::navigation::update,
            crate::script::interrupt_walk,
            observe,
        )
            .chain(),
    );
    crate::keys::testing::bind(
        &mut app,
        crate::keys::Act::Forward,
        crate::keys::Chord::key(KeyCode::KeyW),
    );
    observe_agent(&mut app);
    assert_eq!(request(&mut app, 1, forward()).code, "start_queued");
    frame(&mut app, 10);
    assert_eq!(
        app.world().resource::<Script>().acts(),
        [crate::keys::Act::Forward]
    );
    assert!(
        !app.world()
            .resource::<ButtonInput<KeyCode>>()
            .pressed(KeyCode::KeyW)
    );
    app.world_mut()
        .write_message(bevy::input::keyboard::KeyboardInput {
            key_code: KeyCode::KeyW,
            logical_key: bevy::input::keyboard::Key::Character("w".into()),
            state: bevy::input::ButtonState::Pressed,
            text: Some("w".into()),
            repeat: false,
            window,
        });
    frame(&mut app, 20);
    assert!(!app.world().contains_resource::<Script>());
    assert!(
        app.world()
            .resource::<ButtonInput<KeyCode>>()
            .pressed(KeyCode::KeyW)
    );
    let status = app.world().resource::<RunStatus>();
    assert_eq!(status.phase(), Phase::Failed);
    assert!(status.events().iter().any(|event| {
        event
            .message
            .contains("native input reclaimed the background window")
    }));
    frame(&mut app, 30);
    let snapshot: Value =
        serde_json::from_slice(&app.world().resource::<Bridge>().snapshot()).unwrap();
    let run = &snapshot["recent_runs"][0];
    assert_eq!(snapshot["run"], *run);
    assert_eq!(run["id"], 1);
    assert_eq!(run["origin"], "agent");
    assert_eq!(run["phase"], "failed");
    assert_eq!(run["message"], eq_client_script::execution::PLAYER_TAKEOVER);
}

#[test]
fn direct_movement_uses_the_normal_input_owner_and_scoped_stop() {
    let mut app = admitted();
    assert_eq!(request(&mut app, 1, forward()).code, "agent_disabled");
    observe_agent(&mut app);
    let first = request(&mut app, 2, forward());
    assert_eq!(first.run_id, Some(1));
    assert_eq!(first.code, "start_queued");
    assert_eq!(
        app.world().resource::<Script>().acts(),
        [crate::keys::Act::Forward]
    );
    assert_eq!(request(&mut app, 2, forward()), first);
    assert_eq!(request(&mut app, 3, forward()).code, "busy");
    let status: Value =
        serde_json::from_slice(&app.world().resource::<Bridge>().snapshot()).unwrap();
    assert_eq!(status["run"]["origin"], "agent");
    let stop = request(&mut app, 4, json!({"op":"stop","run_id":1}));
    assert_eq!(stop.outcome, "stop_requested");
    assert_eq!(app.world().resource::<RunStatus>().phase(), Phase::Stopped);
    assert!(!app.world().contains_resource::<Script>());
}

#[test]
fn direct_input_rejects_an_old_observation_or_replaced_session() {
    let mut app = admitted();
    let now = observe_agent(&mut app);
    app.world_mut()
        .resource_mut::<crate::ViewerSettings>()
        .0
        .local_session = false;
    assert_eq!(request(&mut app, 1, forward()).code, "agent_disabled");
    app.world_mut()
        .resource_mut::<crate::ViewerSettings>()
        .0
        .local_session = true;
    let mut other = forward();
    other["expected_world"]["zone"] = json!("other");
    assert_eq!(request(&mut app, 2, other).code, "world_changed");
    let mut stale = forward();
    stale["observed_revision"] = json!(1);
    assert_eq!(request(&mut app, 3, stale).code, "observation_expired");
    app.insert_resource(crate::real_clock::TestNow(
        now + Duration::from_millis(2001),
    ));
    assert_eq!(request(&mut app, 4, forward()).code, "observation_expired");
    app.world_mut()
        .resource_mut::<OnlineState>()
        .connection_revision += 1;
    assert_eq!(request(&mut app, 5, forward()).code, "world_changed");
    assert!(!app.world().contains_resource::<Script>());
}

#[test]
fn direct_movement_stops_on_a_new_connection_or_an_expired_controller() {
    for reconnect in [false, true] {
        let mut app = admitted();
        let now = observe_agent(&mut app);
        app.insert_resource(crate::real_clock::TestNow(now + Duration::from_secs(2)));
        assert_eq!(request(&mut app, 1, forward()).code, "start_queued");
        if reconnect {
            app.world_mut()
                .resource_mut::<OnlineState>()
                .connection_revision += 1;
        } else {
            app.insert_resource(crate::real_clock::TestNow(now + Duration::from_secs(9)));
        }
        frame(&mut app, 1);
        assert_eq!(app.world().resource::<RunStatus>().phase(), Phase::Failed);
        assert!(!app.world().contains_resource::<Script>());
    }
}

#[test]
fn direct_targeting_never_stores_an_item_or_clicks_through_an_unknown_cursor() {
    use eq_client_core::inventory::{InventorySlot, InventoryUpdate};
    let mut app = admitted();
    observe_agent(&mut app);
    app.world_mut().resource_mut::<Bridge>().store_cursor_items = true;
    let target = direct(json!({"kind":"target","spawn_id":8,"revision":1}));
    assert_eq!(
        request(&mut app, 1, target.clone()).code,
        "cursor_inventory_unknown"
    );
    let mut item = crate::preview::items().remove(0);
    item.slot = InventorySlot::CURSOR;
    let mut online = app.world_mut().resource_mut::<OnlineState>();
    session::empty_carried_coins(&mut online);
    session::inventory(&mut online, InventoryUpdate::Snapshot(vec![item]));
    assert_eq!(request(&mut app, 2, target).code, "cursor_item");
    assert!(!app.world().contains_resource::<Script>());
    let approach = direct(
        json!({"kind":"approach","spawn_id":8,"revision":1,"distance":5,"duration_ms":1000}),
    );
    assert_eq!(request(&mut app, 3, approach).code, "start_queued");
    assert_eq!(app.world().resource::<RunStatus>().phase(), Phase::Failed);
    assert!(!app.world().contains_resource::<Script>());
}

#[test]
fn party_contract_rechecks_the_observed_invitation_in_the_graphical_host() {
    for mut case in eq_client_script::control::party::testing::cases("Example") {
        let mut app = admitted();
        let (queue, received) = std::sync::mpsc::sync_channel(4);
        app.insert_resource(crate::outbox::Outbox::new(Some(queue)));
        session::news(
            &mut app.world_mut().resource_mut::<OnlineState>(),
            case.before.drain(..),
        );
        let now = observe_agent(&mut app) + case.age;
        let view: Value =
            serde_json::from_slice(&app.world().resource::<Bridge>().snapshot()).unwrap();
        let mut doc = direct(Value::Null);
        case.prepare(&mut doc, &view["agent"]);
        app.insert_resource(crate::real_clock::TestNow(now));
        session::news_at(
            &mut app.world_mut().resource_mut::<OnlineState>(),
            case.after,
            now,
        );
        let receipt = request(&mut app, 1, doc.clone());
        let submitted = case.expected.is_ok();
        match case.expected {
            Ok(command) => {
                assert_eq!(receipt.code, "start_queued", "{}", case.name);
                let Ok(eq_client_core::ClientCommand::Group(sent)) = received.try_recv() else {
                    panic!("{} did not queue a group command", case.name);
                };
                assert_eq!(sent.stamp.session_id, 7);
                assert_eq!(sent.command, command, "{}", case.name);
            }
            Err(reason) => assert_eq!(receipt.code, reason, "{}", case.name),
        }
        frame(&mut app, 10);
        assert_eq!(request(&mut app, 1, doc.clone()), receipt);
        if submitted {
            assert_eq!(
                app.world().resource::<RunStatus>().phase(),
                Phase::Completed
            );
            assert_eq!(
                request(&mut app, 2, doc).code,
                "group_pending",
                "{}",
                case.name
            );
        }
        assert!(received.try_recv().is_err(), "{}", case.name);
        assert!(
            app.world()
                .resource::<OnlineState>()
                .world()
                .group()
                .is_none()
        );
    }
}

#[test]
fn ordinary_invite_and_direct_control_queue_the_same_commands() {
    for case in eq_client_script::control::party::testing::cases("Example") {
        let Ok(expected) = case.expected else {
            continue;
        };
        let mut app = admitted();
        let (queue, received) = std::sync::mpsc::sync_channel(1);
        app.insert_resource(crate::outbox::Outbox::new(Some(queue)));
        session::news(
            &mut app.world_mut().resource_mut::<OnlineState>(),
            case.before,
        );
        assert_eq!(scoped(&mut app, "slash(\"invite\")\n").code, "start_queued");
        let Ok(eq_client_core::ClientCommand::Group(sent)) = received.try_recv() else {
            panic!("{} did not queue a group command", case.name);
        };
        assert_eq!(sent.stamp.session_id, 7);
        assert_eq!(sent.command, expected);
        frame(&mut app, 10);
        assert!(received.try_recv().is_err());
    }
}

#[test]
fn a_saturated_group_queue_fails_without_replaying_when_space_returns() {
    for mut case in eq_client_script::control::party::testing::cases("Example") {
        if case.expected.is_err() {
            continue;
        }
        let mut app = admitted();
        let (queue, received) = std::sync::mpsc::sync_channel(0);
        app.insert_resource(crate::outbox::Outbox::new(Some(queue)));
        session::news(
            &mut app.world_mut().resource_mut::<OnlineState>(),
            case.before.drain(..),
        );
        observe_agent(&mut app);
        let view: Value =
            serde_json::from_slice(&app.world().resource::<Bridge>().snapshot()).unwrap();
        let mut doc = direct(Value::Null);
        case.prepare(&mut doc, &view["agent"]);
        let first = request(&mut app, 1, doc.clone());
        assert_eq!(first.code, "start_queued");
        frame(&mut app, 10);
        assert_eq!(app.world().resource::<RunStatus>().phase(), Phase::Failed);
        assert!(received.try_recv().is_err());
        let (queue, reopened) = std::sync::mpsc::sync_channel(1);
        app.insert_resource(crate::outbox::Outbox::new(Some(queue)));
        assert_eq!(request(&mut app, 1, doc), first);
        frame(&mut app, 20);
        assert!(reopened.try_recv().is_err());
        let now = app.world().resource::<Time<Real>>().startup() + Duration::from_millis(30);
        let fresh = party_observation(&mut app, 4, now);
        let mut retry = direct(Value::Null);
        retry["observed_revision"] = json!(4);
        case.prepare(&mut retry, &fresh["agent"]);
        assert_eq!(request(&mut app, 2, retry).code, "start_queued");
        let Ok(eq_client_core::ClientCommand::Group(sent)) = reopened.try_recv() else {
            panic!("a failed enqueue must not block a new request");
        };
        assert_eq!(sent.command, case.expected.unwrap());
        assert!(reopened.try_recv().is_err());
    }
}

fn party_observation(app: &mut App, revision: u64, now: Instant) -> Value {
    app.insert_resource(crate::real_clock::TestNow(now));
    app.world_mut()
        .resource_scope(|world, mut bridge: Mut<Bridge>| {
            bridge.agent.as_mut().unwrap().record(
                world.resource::<OnlineState>(),
                revision,
                now,
                None,
                None,
            );
            serde_json::from_slice(&bridge.snapshot()).unwrap()
        })
}

#[test]
fn submitted_party_actions_survive_takeover_stop_and_a_late_roster() {
    use eq_client_core::group::{GroupCommand, GroupUpdate};
    for mut case in eq_client_script::control::party::testing::cases("Example") {
        let worker = match &case.expected {
            Ok(GroupCommand::Invite { name }) => GroupUpdate::Inviting {
                player: name.clone(),
            },
            Ok(GroupCommand::Follow { inviter, .. }) => GroupUpdate::Following {
                inviter: inviter.clone(),
            },
            _ => continue,
        };
        let mut app = admitted();
        let (queue, received) = std::sync::mpsc::sync_channel(1);
        app.insert_resource(crate::outbox::Outbox::new(Some(queue)));
        session::news(
            &mut app.world_mut().resource_mut::<OnlineState>(),
            case.before.drain(..),
        );
        let now = observe_agent(&mut app);
        let view: Value =
            serde_json::from_slice(&app.world().resource::<Bridge>().snapshot()).unwrap();
        let mut doc = direct(Value::Null);
        case.prepare(&mut doc, &view["agent"]);
        assert_eq!(request(&mut app, 1, doc.clone()).code, "start_queued");
        let Ok(eq_client_core::ClientCommand::Group(first)) = received.try_recv() else {
            panic!("missing group submission");
        };
        assert_eq!(first.command, case.expected.unwrap());
        frame(&mut app, 10);
        assert_eq!(
            request(&mut app, 2, json!({"op":"stop","run_id":1})).code,
            "not_running"
        );
        session::news_at(
            &mut app.world_mut().resource_mut::<OnlineState>(),
            [WorldEvent::Group(worker)],
            now,
        );
        app.world_mut()
            .resource_mut::<Bridge>()
            .agent
            .as_mut()
            .unwrap()
            .input(true);
        let taken = party_observation(&mut app, 4, now);
        assert_eq!(
            taken["agent"]["group_operation"],
            json!({"run_id":1,"outcome":"submitted"})
        );
        assert!(taken["agent"]["group"].is_null());
        app.world_mut()
            .resource_mut::<Bridge>()
            .agent
            .as_mut()
            .unwrap()
            .input(false);
        assert_eq!(request(&mut app, 3, doc).code, "player_takeover");

        let late = now + Duration::from_secs(11);
        let waiting = party_observation(&mut app, 5, late);
        assert_eq!(waiting["agent"]["group_operation"]["outcome"], "uncertain");
        for (revision, member, outcome) in [(6, "Else", "uncertain"), (7, "rIN", "observed")] {
            session::news_at(
                &mut app.world_mut().resource_mut::<OnlineState>(),
                [WorldEvent::Group(GroupUpdate::Joined {
                    member: member.into(),
                })],
                late,
            );
            let next = party_observation(&mut app, revision, late);
            assert_eq!(
                next["agent"]["group_operation"],
                json!({"run_id":1,"outcome":outcome})
            );
        }
        assert!(received.try_recv().is_err());
    }
}

#[test]
fn direct_group_accept_cannot_join_a_replacement_invitation_from_the_same_player() {
    use eq_client_core::{
        ClientCommand,
        group::{GroupCommand, GroupUpdate, InvitationId, InvitationKind},
    };
    let offer = |id| {
        WorldEvent::Group(GroupUpdate::Invited {
            inviter: "Rin".into(),
            player: "Example".into(),
            kind: InvitationKind::Existing,
            id: InvitationId::new(id),
        })
    };
    for replaced in [false, true] {
        let mut app = admitted();
        let (queue, received) = std::sync::mpsc::sync_channel(4);
        app.insert_resource(crate::outbox::Outbox::new(Some(queue)));
        session::news(
            &mut app.world_mut().resource_mut::<OnlineState>(),
            [offer(4)],
        );
        observe_agent(&mut app);
        let view: Value =
            serde_json::from_slice(&app.world().resource::<Bridge>().snapshot()).unwrap();
        assert_eq!(
            view["agent"]["group_invitation"],
            json!({"inviter":"Rin","id":4})
        );
        if replaced {
            session::news(
                &mut app.world_mut().resource_mut::<OnlineState>(),
                [
                    WorldEvent::Group(GroupUpdate::Declining {
                        inviter: "Rin".into(),
                    }),
                    offer(5),
                ],
            );
        }
        let receipt = request(
            &mut app,
            1,
            direct(json!({"kind":"group_accept","invitation_id":4})),
        );
        if replaced {
            assert_eq!(receipt.code, "invitation_changed");
        } else {
            assert_eq!(receipt.code, "start_queued");
            let ClientCommand::Group(Stamped { stamp, command }) = received.try_recv().unwrap()
            else {
                panic!("expected a group command");
            };
            assert_eq!(stamp.session_id, 7);
            assert!(
                matches!(command, GroupCommand::Follow { inviter, invitation_id }
                if inviter == "Rin" && invitation_id == InvitationId::new(4))
            );
            session::news(
                &mut app.world_mut().resource_mut::<OnlineState>(),
                [WorldEvent::Group(GroupUpdate::Following {
                    inviter: "Rin".into(),
                })],
            );
        }
        frame(&mut app, 10);
        if !replaced {
            assert_eq!(
                app.world().resource::<RunStatus>().phase(),
                Phase::Completed
            );
        }
        assert!(received.try_recv().is_err());
        assert!(
            app.world()
                .resource::<OnlineState>()
                .world()
                .group()
                .is_none()
        );
    }
}

#[test]
fn direct_group_invite_pins_the_player_and_cannot_accept_an_incoming_offer() {
    use eq_client_core::{
        ClientCommand,
        group::{GroupCommand, GroupUpdate, InvitationId, InvitationKind},
        stamp::Admitted,
        targets::{TargetAnswer, TargetState},
    };
    for change in ["none", "offer", "replacement", "npc", "later"] {
        let mut app = admitted();
        let (queue, received) = std::sync::mpsc::sync_channel(4);
        app.insert_resource(crate::outbox::Outbox::new(Some(queue)));
        let mut actor = session::pet(42, 99);
        actor.pet_owner = None;
        actor.name = "Rin".into();
        if change != "npc" {
            actor.kind = eq_client_core::SpawnKind::Player;
        }
        let mut online = app.world_mut().resource_mut::<OnlineState>();
        session::spawn_entry(&mut online, 42, actor.clone());
        if change == "later" {
            observe_agent(&mut app);
        }
        let mut online = app.world_mut().resource_mut::<OnlineState>();
        session::news(
            &mut online,
            [WorldEvent::TargetAnswer(Admitted {
                session_id: 7,
                event: TargetAnswer::Changed {
                    request_id: 0,
                    state: TargetState {
                        revision: 901,
                        spawn_id: Some(42),
                        available: true,
                    },
                },
            })],
        );
        let revision = online.world().spawn(42).unwrap().revision;
        if change != "later" {
            observe_agent(&mut app);
        }
        let mut online = app.world_mut().resource_mut::<OnlineState>();
        match change {
            "offer" => session::news(
                &mut online,
                [WorldEvent::Group(GroupUpdate::Invited {
                    inviter: "Ivy".into(),
                    player: "Example".into(),
                    kind: InvitationKind::Initial,
                    id: InvitationId::new(5),
                })],
            ),
            "replacement" => session::spawns(&mut online, vec![actor]),
            _ => {}
        }
        let receipt = request(
            &mut app,
            1,
            direct(json!({"kind":"group_invite","spawn_id":42,"revision":revision})),
        );
        if change == "none" {
            assert_eq!(receipt.code, "start_queued");
            let ClientCommand::Group(Stamped { stamp, command }) = received.try_recv().unwrap()
            else {
                panic!("expected a group command");
            };
            assert_eq!(stamp.session_id, 7);
            assert!(matches!(command, GroupCommand::Invite { name } if name == "Rin"));
        } else {
            assert_eq!(
                receipt.code,
                if change == "offer" {
                    "invitation_changed"
                } else {
                    "target_changed"
                }
            );
        }
        frame(&mut app, 10);
        assert!(received.try_recv().is_err());
        assert!(
            app.world()
                .resource::<OnlineState>()
                .world()
                .group()
                .is_none()
        );
    }
}

#[test]
fn direct_movement_is_withdrawn_at_death_and_cannot_restart() {
    let mut app = admitted();
    observe_agent(&mut app);
    assert_eq!(request(&mut app, 1, forward()).code, "start_queued");
    assert!(app.world().contains_resource::<Script>());
    let mut online = app.world_mut().resource_mut::<OnlineState>();
    session::news(
        &mut online,
        [WorldEvent::Death(eq_client_core::Death {
            spawn_id: 9,
            killer_id: 0,
            corpse_id: 9,
            bind_zone_id: 0,
            killing_blow: None,
            corpse_name: None,
        })],
    );
    assert!(!online.in_world());
    frame(&mut app, 1);
    assert!(!app.world().contains_resource::<Script>());
    assert_eq!(
        request(&mut app, 2, forward()).code,
        "character_unavailable"
    );
}

fn scoped(app: &mut App, source: &str) -> Receipt {
    request(
        app,
        1,
        json!({"op":"start","source":source,
        "expected_world":{"admission_id":7,"zone":"samplezone"}}),
    )
}

fn refused(app: &App) {
    assert!(refusal_message(app).contains("World scope refused"));
}

fn transfer_refused(app: &App) {
    let text = refusal_message(app);
    assert_eq!(
        text,
        "This run was limited to samplezone. wait_zone only waits for a zone to load. \
                    To continue in another zone, start cross_zone before the transfer begins."
    );
}

fn refusal_message(app: &App) -> &str {
    assert!(!app.world().contains_resource::<Script>());
    let status = app.world().resource::<RunStatus>();
    assert_eq!(status.phase(), Phase::Failed);
    assert!(status.scope_refused);
    let keys = app.world().resource::<ButtonInput<KeyCode>>();
    assert!(!keys.pressed(KeyCode::KeyW));
    assert!(!keys.pressed(KeyCode::KeyA));
    assert!(!keys.just_pressed(KeyCode::KeyA));
    &status.events().back().unwrap().message
}

#[test]
fn a_queued_action_requires_both_exact_current_identifiers() {
    for (id, zone) in [(8, "samplezone"), (7, "otherzone"), (7, "SampleZone")] {
        let mut app = admitted();
        enter(&mut app.world_mut().resource_mut::<OnlineState>(), id, zone);
        assert_eq!(scoped(&mut app, "press(\"A\")\n").code, "start_queued");
        refused(&app);
        let value: Value =
            serde_json::from_slice(&app.world().resource::<Bridge>().snapshot()).unwrap();
        assert_eq!(
            value["run"]["expected_world"],
            json!({"admission_id":7,"zone":"samplezone"})
        );
        assert_eq!(value["run"]["scope_refused"], true);
        assert_eq!(value["world"], json!({"admission_id":id,"zone":zone}));
        // Reading status and an explicitly unscoped recovery remain possible.
        assert_eq!(request(&mut app, 2, json!({"op":"status"})).code, "status");
        assert_eq!(start(&mut app, 3, "wait(1000)\n").code, "start_queued");
        assert_eq!(
            request(&mut app, 4, json!({"op":"stop","run_id":2})).code,
            "stop_requested"
        );
    }
}

#[test]
fn waits_loops_and_paused_runs_cannot_resume_in_a_new_admission_of_the_same_zone() {
    for source in [
        "wait(1000)\npress(\"A\")\n",
        "for _ in range(2):\n    wait(1000)\n    press(\"A\")\n",
    ] {
        for paused in [false, true] {
            let mut app = admitted();
            scoped(&mut app, source);
            if paused {
                app.world_mut()
                    .resource_mut::<RunControl>()
                    .request(Request::Pause);
                frame(&mut app, 1000);
                frame(&mut app, 1001);
                assert_eq!(
                    app.world().resource::<Script>().status().phase(),
                    Phase::Paused
                );
            }
            enter(
                &mut app.world_mut().resource_mut::<OnlineState>(),
                8,
                "samplezone",
            );
            frame(&mut app, 2000);
            refused(&app);
        }
    }
}

#[test]
fn a_transfer_withdraws_scoped_held_input_and_pending_clicks() {
    let mut app = admitted();
    scoped(&mut app, "hold(\"W\", 1000)\npress(\"A\")\n");
    assert!(
        app.world()
            .resource::<ButtonInput<KeyCode>>()
            .pressed(KeyCode::KeyW)
    );
    let button = app
        .world_mut()
        .spawn((
            Node::default(),
            Interaction::Pressed,
            InheritedVisibility::VISIBLE,
        ))
        .id();
    {
        let mut script = app.world_mut().resource_mut::<Script>();
        script.clicked = Some(MouseButton::Left);
        script.pressed = Some(button);
    }
    app.world_mut()
        .resource_mut::<ButtonInput<MouseButton>>()
        .press(MouseButton::Left);
    session::news(
        &mut app.world_mut().resource_mut::<OnlineState>(),
        [WorldEvent::ZoneTransfer(ZoneOffer {
            zone_id: 2,
            instance_id: 0,
            position: default(),
            reason: 0,
            to_bind: false,
            solicited: true,
        })],
    );
    frame(&mut app, 10);
    transfer_refused(&app);
    assert_eq!(
        app.world().get::<Interaction>(button),
        Some(&Interaction::None)
    );
    assert!(
        !app.world()
            .resource::<crate::clicks::LeftButton>()
            .clicked(button)
    );
}

fn receive_new_admission(app: &mut App) {
    app.add_systems(
        Update,
        (|mut online: ResMut<OnlineState>| enter(&mut online, 8, "samplezone"))
            .before(super::super::super::guard_scope),
    );
}

#[test]
fn late_waiting_scope_refusal_preserves_native_click_and_release() {
    let mut app = admitted();
    scoped(&mut app, "wait(1000)\n");
    let native = app
        .world_mut()
        .spawn((
            Node::default(),
            Interaction::Pressed,
            InheritedVisibility::VISIBLE,
        ))
        .id();
    app.world_mut()
        .resource_mut::<ButtonInput<MouseButton>>()
        .press(MouseButton::Left);
    frame(&mut app, 1);
    app.world_mut()
        .resource_mut::<ButtonInput<MouseButton>>()
        .clear();
    *app.world_mut().get_mut::<Interaction>(native).unwrap() = Interaction::Hovered;
    app.world_mut()
        .resource_mut::<ButtonInput<MouseButton>>()
        .release(MouseButton::Left);
    // clicks::track sees the native release in PreUpdate, then Receive
    // withdraws the script world before the ordinary Input handlers run.
    receive_new_admission(&mut app);
    frame(&mut app, 2);
    refused(&app);
    assert!(
        app.world()
            .resource::<crate::clicks::LeftButton>()
            .clicked(native)
    );
    assert!(
        app.world()
            .resource::<ButtonInput<MouseButton>>()
            .just_released(MouseButton::Left)
    );
    assert_eq!(
        app.world().get::<Interaction>(native),
        Some(&Interaction::Hovered)
    );
}

#[test]
fn late_waiting_scope_refusal_preserves_an_unrelated_native_hotbar_drag() {
    use crate::hud::hotbar::{
        Action,
        carry::{self, Carry, Pickable, Presses, Source},
    };
    use bevy::{ecs::system::RunSystemOnce, ui::RelativeCursorPosition};
    let mut app = admitted();
    scoped(&mut app, "wait(1000)\n");
    app.world_mut().spawn((
        Node::default(),
        Interaction::Pressed,
        InheritedVisibility::VISIBLE,
        Pickable(Source::Fixed(Action::Sit)),
        RelativeCursorPosition {
            cursor_over: true,
            normalized: Some(Vec2::ZERO),
        },
    ));
    app.world_mut()
        .resource_mut::<ButtonInput<MouseButton>>()
        .press(MouseButton::Left);
    app.world_mut().run_system_once(carry::route).unwrap();
    assert!(app.world().resource::<Presses>().pending());
    app.world_mut()
        .resource_mut::<ButtonInput<MouseButton>>()
        .clear();
    app.world_mut().resource_mut::<Presses>().hold_past();
    app.world_mut().run_system_once(carry::route).unwrap();
    assert_eq!(app.world().resource::<Carry>().hotkey(), Some(Action::Sit));
    let own_right = app
        .world_mut()
        .spawn((
            Node::default(),
            Interaction::Pressed,
            InheritedVisibility::VISIBLE,
        ))
        .id();
    {
        let mut script = app.world_mut().resource_mut::<Script>();
        script.clicked = Some(MouseButton::Right);
        script.pressed = Some(own_right);
    }
    app.world_mut()
        .resource_mut::<ButtonInput<MouseButton>>()
        .press(MouseButton::Right);
    receive_new_admission(&mut app);
    frame(&mut app, 2);
    refused(&app);
    // Check the script barrier's output before a hotbar handler applies its
    // own admission/profile rules. The script cannot erase native ownership.
    assert!(app.world().resource::<Presses>().pending());
    assert_eq!(app.world().resource::<Carry>().hotkey(), Some(Action::Sit));
    assert_eq!(
        app.world().get::<Interaction>(own_right),
        Some(&Interaction::None)
    );
    assert!(
        app.world()
            .resource::<ButtonInput<MouseButton>>()
            .pressed(MouseButton::Left)
    );
}

#[test]
fn late_scope_refusal_cancels_only_the_owned_pending_or_just_released_click() {
    use crate::{
        hud::hotbar::{
            Action,
            carry::{self, Pickable, Presses, Source},
        },
        script::{ClickTarget, Step},
    };
    use bevy::{ecs::system::RunSystemOnce, ui::RelativeCursorPosition};
    for released_in_preupdate in [false, true] {
        let mut app = admitted();
        super::super::super::install_input(&mut app);
        scoped(&mut app, "wait(1000)\n");
        let own = app
            .world_mut()
            .spawn((
                Node::default(),
                Interaction::Pressed,
                InheritedVisibility::VISIBLE,
                Pickable(Source::Fixed(Action::Sit)),
                RelativeCursorPosition {
                    cursor_over: true,
                    normalized: Some(Vec2::ZERO),
                },
            ))
            .id();
        {
            let mut script = app.world_mut().resource_mut::<Script>();
            script.clicked = Some(MouseButton::Left);
            script.pressed = Some(own);
        }
        app.world_mut()
            .resource_mut::<ButtonInput<MouseButton>>()
            .press(MouseButton::Left);
        frame(&mut app, 1);
        app.world_mut().run_system_once(carry::route).unwrap();
        assert!(app.world().resource::<Presses>().pending());
        app.world_mut()
            .resource_mut::<ButtonInput<MouseButton>>()
            .clear();
        if released_in_preupdate {
            // Exercise the real driver's hold-release branch. It clears
            // Script::pressed before Receive, retaining the authored target.
            app.world_mut().resource_mut::<Script>().current = Some((
                Step::HoldClick(
                    ClickTarget::Button("synthetic", "own"),
                    Duration::from_millis(1),
                ),
                Duration::ZERO,
            ));
        }
        receive_new_admission(&mut app);
        frame(&mut app, 2);
        refused(&app);
        assert!(
            !app.world()
                .resource::<crate::clicks::LeftButton>()
                .clicked(own)
        );
        assert!(!app.world().resource::<Presses>().pending());
        assert!(!app.world().resource::<crate::clicks::Holds>().clicked(own));
        assert_eq!(
            app.world().get::<Interaction>(own),
            Some(&Interaction::None)
        );
    }
}

#[test]
fn receiving_a_new_world_after_preupdate_cancels_that_frames_synthetic_edges() {
    #[derive(Resource, Default)]
    struct Change(bool);
    fn change(mut change: ResMut<Change>, mut online: ResMut<OnlineState>) {
        if std::mem::take(&mut change.0) {
            enter(&mut online, 8, "samplezone");
        }
    }
    let mut app = admitted();
    super::super::super::install_input(&mut app);
    app.init_resource::<Change>()
        .add_systems(Update, change.before(super::super::super::guard_scope));
    scoped(&mut app, "wait(1)\npress(\"A\")\n");
    app.world_mut()
        .resource_mut::<ButtonInput<KeyCode>>()
        .press(KeyCode::KeyK);
    let native = app
        .world_mut()
        .write_message(bevy::input::keyboard::KeyboardInput {
            key_code: KeyCode::KeyK,
            logical_key: bevy::input::keyboard::Key::Character("k".into()),
            state: bevy::input::ButtonState::Pressed,
            text: Some("k".into()),
            repeat: false,
            window: Entity::PLACEHOLDER,
        });
    app.world_mut().resource_mut::<Change>().0 = true;
    frame(&mut app, 1);
    refused(&app);
    assert!(
        app.world()
            .resource::<ButtonInput<KeyCode>>()
            .pressed(KeyCode::KeyK)
    );
    let messages = app
        .world()
        .resource::<Messages<bevy::input::keyboard::KeyboardInput>>();
    let mut cursor = messages.get_cursor();
    assert!(
        cursor
            .read(messages)
            .filter(|event| event.key_code == KeyCode::KeyA)
            .all(|event| !event.state.is_pressed() && event.text.is_none())
    );
    let (native, _) = messages.get_message(native.unwrap().id).unwrap();
    assert!(native.state.is_pressed());
    assert_eq!(native.text.as_deref(), Some("k"));
}

#[test]
fn delayed_social_dispatch_checks_the_current_world_even_before_driver_observation() {
    let mut app = admitted();
    scoped(&mut app, "wait(1000)\n");
    let owner = app.world().resource::<Script>().status().identity.clone();
    assert!(
        app.world()
            .resource::<Script>()
            .social_dispatch(&owner, app.world().resource::<OnlineState>())
            .is_some()
    );
    enter(
        &mut app.world_mut().resource_mut::<OnlineState>(),
        8,
        "samplezone",
    );
    assert!(
        app.world()
            .resource::<Script>()
            .social_dispatch(&owner, app.world().resource::<OnlineState>())
            .is_none()
    );
}

#[test]
fn controlled_gm_and_chat_queue_the_originating_admission() {
    use eq_client_core::{ClientCommand, OutboundChat};
    let mut app = admitted();
    let (queue, received) = std::sync::mpsc::sync_channel(4);
    app.insert_resource(crate::outbox::Outbox::new(Some(queue)));
    scoped(
        &mut app,
        "gm(\"level 1\")\nchat(\"say synthetic\")\nwait(1000)\n",
    );
    for ms in 1..10 {
        frame(&mut app, ms);
    }
    for expected in ["#level 1", "synthetic"] {
        let ClientCommand::Chat(Stamped { stamp, command }) = received.try_recv().unwrap() else {
            panic!("expected the words {expected:?}");
        };
        assert_eq!(
            (stamp.session_id, command),
            (
                7,
                ChatCommand::InAdmission {
                    message: OutboundChat::Say(expected.into()),
                    tongue: eq_client_core::Tongue::COMMON
                }
            )
        );
    }
    request(&mut app, 2, json!({"op":"stop","run_id":1}));
    app.world()
        .resource::<crate::outbox::Outbox>()
        .send(
            app.world().resource::<OnlineState>().world(),
            ClientCommand::SendChat(OutboundChat::Say("native".into())),
        )
        .unwrap();
    assert!(matches!(
        received.try_recv(),
        Ok(ClientCommand::SendChat(_))
    ));
}

#[test]
fn synthetic_enter_stamps_its_draft_without_changing_native_chat() {
    use eq_client_core::ClientCommand;
    let mut app = admitted();
    super::super::super::install_input(&mut app);
    let (queue, received) = std::sync::mpsc::sync_channel(4);
    app.insert_resource(crate::outbox::Outbox::new(Some(queue)))
        .add_systems(
            Update,
            crate::chat::input
                .in_set(crate::keys::Keyboard::Line)
                .after(super::super::super::guard_scope),
        );
    scoped(
        &mut app,
        "press(\"Enter\")\npress(\"H\")\npress(\"I\")\npress(\"Enter\")\nwait(1000)\n",
    );
    for ms in 1..20 {
        frame(&mut app, ms);
    }
    assert!(matches!(
        received.try_recv(),
        Ok(ClientCommand::Chat(Stamped {
            stamp: Stamp { session_id: 7, .. },
            command: ChatCommand::InAdmission { .. }
        }))
    ));
    assert!(received.try_recv().is_err());
}

#[test]
fn a_scripted_hail_key_queues_a_current_admission_message() {
    use eq_client_core::ClientCommand;
    let mut app = admitted();
    let (queue, received) = std::sync::mpsc::sync_channel(4);
    app.insert_resource(crate::outbox::Outbox::new(Some(queue)))
        .insert_resource(crate::keys::testing::map(&[(
            crate::keys::Act::Hail,
            crate::keys::Chord::key(KeyCode::KeyY),
        )]))
        .add_systems(
            Update,
            crate::combat::input.after(super::super::super::guard_scope),
        );
    scoped(&mut app, "press(\"Y\")\nwait(1000)\n");
    assert!(matches!(
        received.try_recv(),
        Ok(ClientCommand::Chat(Stamped {
            stamp: Stamp { session_id: 7, .. },
            command: ChatCommand::InAdmission { .. }
        }))
    ));
}

#[test]
fn the_outbox_answers_for_the_script_only_while_its_input_is_the_scripts() {
    /// The admission each frame's sends are bound to.
    #[derive(Resource, Default)]
    struct Issued(Vec<Option<u64>>);
    fn note(
        online: Res<OnlineState>,
        outbox: ResMut<crate::outbox::Outbox>,
        mut issued: ResMut<Issued>,
    ) {
        issued.0.push(
            outbox
                .script_world(online.world())
                .map(|world| world.admission_id),
        );
    }
    #[derive(Resource, Default)]
    struct Change(bool);
    fn change(mut change: ResMut<Change>, mut online: ResMut<OnlineState>) {
        if std::mem::take(&mut change.0) {
            enter(&mut online, 8, "samplezone");
        }
    }
    let mut app = admitted();
    super::super::super::install_input(&mut app);
    let (queue, _received) = std::sync::mpsc::sync_channel(4);
    app.insert_resource(crate::outbox::Outbox::new(Some(queue)))
        .init_resource::<Issued>()
        .init_resource::<Change>()
        .add_systems(
            Update,
            (
                change.before(super::super::super::guard_scope),
                note.after(super::super::super::guard_scope),
            ),
        );
    let last = |app: &App| *app.world().resource::<Issued>().0.last().unwrap();
    frame(&mut app, 1);
    assert_eq!(last(&app), None, "no script runs");
    scoped(&mut app, "wait(1000)\n");
    frame(&mut app, 2);
    assert_eq!(last(&app), Some(7), "a key or click here is the script's");
    // The player holds a key: what is sent now is the player's.
    for (ms, state, expected) in [
        (3, bevy::input::ButtonState::Pressed, None),
        (4, bevy::input::ButtonState::Released, None),
        (5, bevy::input::ButtonState::Released, Some(7)),
    ] {
        if ms < 5 {
            app.world_mut()
                .write_message(bevy::input::keyboard::KeyboardInput {
                    key_code: KeyCode::KeyK,
                    logical_key: bevy::input::keyboard::Key::Character("k".into()),
                    state,
                    text: None,
                    repeat: false,
                    window: Entity::PLACEHOLDER,
                });
        }
        frame(&mut app, ms);
        assert_eq!(last(&app), expected, "{ms}");
    }
    // The client's own sends for a new admission are not the old run's.
    app.world_mut().resource_mut::<Change>().0 = true;
    frame(&mut app, 6);
    refused(&app);
    assert_eq!(last(&app), None);
}

#[test]
fn deferred_target_world_stamp_is_withdrawn_but_native_replacement_survives() {
    use crate::script::ExpectedWorld;
    for native_replacement in [false, true] {
        let mut app = admitted();
        app.world_mut()
            .resource_mut::<eq_client_state::asks::Asks>()
            .ask_in(
                crate::target::Named("Scoped".into()),
                Some(ExpectedWorld {
                    admission_id: 7,
                    zone: "samplezone".into(),
                }),
            );
        if native_replacement {
            crate::chat::commands::testing::request_in(&mut app, "/target Native")
                .unwrap()
                .unwrap();
        }
        enter(
            &mut app.world_mut().resource_mut::<OnlineState>(),
            8,
            "samplezone",
        );
        frame(&mut app, 1);
        assert_eq!(
            crate::chat::commands::testing::waiting(&app),
            native_replacement
                .then(|| crate::target::Named("Native".into()))
                .as_ref()
        );
    }
}

#[test]
fn deferred_guild_world_stamp_is_withdrawn_but_native_replacement_survives() {
    use crate::{guild::Command, script::ExpectedWorld};
    for (admission, zone) in [(8, "samplezone"), (7, "otherzone")] {
        for native_replacement in [false, true] {
            let mut app = admitted();
            app.world_mut()
                .resource_mut::<eq_client_state::asks::Asks>()
                .ask_in(
                    Command::SetMotd("scoped".into()),
                    Some(ExpectedWorld {
                        admission_id: 7,
                        zone: "samplezone".into(),
                    }),
                );
            if native_replacement {
                crate::chat::commands::testing::request_in(&mut app, "/guildmotd native")
                    .unwrap()
                    .unwrap();
            }
            enter(
                &mut app.world_mut().resource_mut::<OnlineState>(),
                admission,
                zone,
            );
            frame(&mut app, 1);
            assert_eq!(
                crate::chat::commands::testing::waiting(&app),
                native_replacement
                    .then(|| Command::SetMotd("native".into()))
                    .as_ref()
            );
        }
    }
}

#[test]
fn scripted_follow_defers_to_ordinary_follow_without_a_network_command() {
    let mut app = admitted();
    let (queue, received) = std::sync::mpsc::sync_channel(4);
    app.insert_resource(crate::outbox::Outbox::new(Some(queue)));
    assert_eq!(
        scoped(&mut app, "slash(\"follow\")\nwait(1000)\n").code,
        "start_queued"
    );
    assert_eq!(app.world().resource::<RunStatus>().phase(), Phase::Running);
    assert!(
        app.world()
            .resource::<eq_client_state::asks::Asks>()
            .waiting::<crate::motion::Follow>()
            .is_some()
    );
    assert_eq!(
        app.world()
            .resource::<Script>()
            .status()
            .expected_world
            .as_ref(),
        Some(&crate::script::ExpectedWorld {
            admission_id: 7,
            zone: "samplezone".into(),
        })
    );
    assert!(received.try_recv().is_err());
}

#[test]
fn scripted_follow_world_stamp_is_withdrawn_but_native_replacement_survives() {
    for (admission, zone) in [(8, "samplezone"), (7, "otherzone")] {
        for native_replacement in [false, true] {
            let mut app = admitted();
            scoped(&mut app, "slash(\"follow\")\nwait(1000)\n");
            assert!(
                app.world()
                    .resource::<eq_client_state::asks::Asks>()
                    .waiting::<crate::motion::Follow>()
                    .is_some()
            );
            if native_replacement {
                crate::chat::commands::testing::request_in(&mut app, "/follow")
                    .unwrap()
                    .unwrap();
            }
            enter(
                &mut app.world_mut().resource_mut::<OnlineState>(),
                admission,
                zone,
            );
            frame(&mut app, 1);
            refused(&app);
            assert_eq!(
                app.world()
                    .resource::<eq_client_state::asks::Asks>()
                    .waiting::<crate::motion::Follow>()
                    .is_some(),
                native_replacement
            );
        }
    }
}

#[test]
fn stopping_before_a_follow_step_does_not_queue_follow() {
    let mut app = admitted();
    let (queue, received) = std::sync::mpsc::sync_channel(4);
    app.insert_resource(crate::outbox::Outbox::new(Some(queue)));
    scoped(&mut app, "wait(1000)\nslash(\"follow\")\n");
    assert_eq!(
        request(&mut app, 2, json!({"op":"stop","run_id":1})).code,
        "stop_requested"
    );
    frame(&mut app, 2000);
    assert!(!app.world().contains_resource::<Script>());
    assert_eq!(app.world().resource::<RunStatus>().phase(), Phase::Stopped);
    assert!(
        app.world()
            .resource::<eq_client_state::asks::Asks>()
            .waiting::<crate::motion::Follow>()
            .is_none()
    );
    assert!(received.try_recv().is_err());
}

#[test]
fn a_script_runs_a_chat_channel_command_as_typing_does() {
    // A script may do whatever the player can (6.584): slash() takes the
    // chat server's commands as the chat line does, and the typed handler
    // refuses what it refuses from the keyboard, such as the chat server's
    // mail words.
    for (command, queued) in [
        ("join general", 1),
        ("1 hello", 1),
        ("leaveall", 1),
        ("chat mailto Someone hi", 0),
    ] {
        let mut app = admitted();
        let (queue, _received) = std::sync::mpsc::sync_channel(4);
        app.insert_resource(crate::outbox::Outbox::new(Some(queue)));
        assert_eq!(
            scoped(&mut app, &format!("slash(\"{command}\")\n")).code,
            "start_queued",
            "{command}"
        );
        for ms in 1..10 {
            frame(&mut app, ms);
        }
        assert_eq!(
            app.world_mut()
                .resource_mut::<eq_client_state::asks::Asks>()
                .take_all::<crate::chat_channels::Asked>()
                .len(),
            queued,
            "{command}"
        );
    }
}

fn offered(online: &mut OnlineState, selection_id: u64) {
    let choice = |slot, name: &str| eq_client_core::CharacterChoice {
        slot,
        name: name.to_owned(),
        zone_id: None,
        level: None,
        look: None,
    };
    session::news(
        online,
        [WorldEvent::CharacterSelection {
            connection_id: 17,
            selection_id,
            creation: None,
            deletion: None,
            characters: vec![choice(1, "First"), choice(5, "Other")],
        }],
    );
    let list = online.world().characters().unwrap().clone();
    online.deletion.listed(&list);
    online.selection = Some(crate::character_select::Selection::from_list(
        &list, None, None,
    ));
}

fn character_app() -> (
    App,
    std::sync::mpsc::Receiver<eq_client_core::ClientCommand>,
) {
    let (mut app, window) = background_app();
    app.world_mut().get_mut::<Window>(window).unwrap().focused = true;
    app.world_mut()
        .resource_mut::<crate::ViewerSettings>()
        .0
        .local_session = true;
    let (tx, rx) = std::sync::mpsc::sync_channel(8);
    app.insert_resource(crate::outbox::Outbox::new(Some(tx)))
        .insert_resource(crate::login::testing::past_login())
        .init_resource::<crate::character_create::Editor>()
        .init_resource::<crate::select_preview::Preview>()
        .init_resource::<crate::navigation::NavigationKeys>()
        .init_resource::<crate::options::OptionsState>()
        .init_resource::<crate::skinned::Skinned>()
        .init_resource::<crate::confirm::Asked>()
        .add_systems(Update, crate::character_select::update);
    offered(&mut app.world_mut().resource_mut::<OnlineState>(), 83);
    let now = app.world().resource::<Time<Real>>().startup();
    app.insert_resource(crate::real_clock::TestNow(now));
    let mut view = agent::Observations::default();
    view.record(
        app.world().resource::<OnlineState>(),
        4,
        now,
        Some(crate::login::Screen::Characters),
        None,
    );
    let mut bridge = app.world_mut().resource_mut::<Bridge>();
    bridge.agent = Some(view);
    let snapshot: Value = serde_json::from_slice(&bridge.snapshot()).unwrap();
    assert_eq!(snapshot["session"]["phase"], "characters");
    assert_eq!(snapshot["session"]["selection"]["choices"][1]["slot"], 5);
    assert_eq!(snapshot["agent"], Value::Null);
    (app, rx)
}

fn enter_other() -> Value {
    json!({"op":"enter_world","selection_id":83,"slot":5,"observed_revision":4})
}

#[test]
fn entry_rechecks_the_exact_live_list_after_receive_without_emitting_an_enter_key() {
    for replace in [false, true] {
        let (mut app, rx) = character_app();
        if replace {
            app.add_systems(
                Update,
                (|mut online: ResMut<OnlineState>,
                  script: Option<Res<Script>>,
                  clock: crate::real_clock::RealClock| {
                    // Change the actual received list only in the interval between
                    // the script arming this step and the real screen reading it.
                    if script.is_some_and(|run| run.pending_entry(&online, clock.now()).is_some()) {
                        offered(&mut online, 84);
                    }
                })
                .before(crate::character_select::update),
            );
        }
        assert_eq!(request(&mut app, 1, enter_other()).code, "start_queued");
        for frame_ms in [10, 20, 40, 100] {
            frame(&mut app, frame_ms);
            assert!(
                !app.world()
                    .resource::<ButtonInput<KeyCode>>()
                    .pressed(KeyCode::Enter)
            );
        }
        let phase = app.world().resource::<RunStatus>().phase();
        if replace {
            assert_eq!(
                app.world()
                    .resource::<OnlineState>()
                    .selection
                    .as_ref()
                    .unwrap()
                    .id(),
                84
            );
            assert_eq!(phase, Phase::Failed);
        } else {
            assert!(matches!(
                rx.try_recv(),
                Ok(eq_client_core::ClientCommand::SelectCharacter {
                    selection_id: 83,
                    slot: 5,
                    ..
                })
            ));
            assert!(
                app.world()
                    .resource::<OnlineState>()
                    .selection
                    .as_ref()
                    .unwrap()
                    .entering()
            );
            assert_eq!(phase, Phase::Completed);
            let online = app.world().resource::<OnlineState>();
            let mut view = agent::Observations::default();
            view.record(
                online,
                5,
                app.world().resource::<Time<Real>>().startup(),
                Some(crate::login::Screen::Characters),
                None,
            );
            assert_eq!(view.session["phase"], "entering");
            assert!(view.session["selection"].is_null());
        }
        assert!(rx.try_recv().is_err());
    }
}

#[test]
fn entry_needs_opt_in_a_current_revision_and_an_occupied_slot() {
    let (mut app, rx) = character_app();
    app.world_mut()
        .resource_mut::<crate::ViewerSettings>()
        .0
        .local_session = false;
    assert_eq!(request(&mut app, 1, enter_other()).code, "agent_disabled");
    app.world_mut()
        .resource_mut::<crate::ViewerSettings>()
        .0
        .local_session = true;
    for (id, key, value, reason) in [
        (2, "observed_revision", 3, "observation_expired"),
        (3, "selection_id", 84, "selection_changed"),
        (4, "slot", 4, "selection_changed"),
    ] {
        let mut action = enter_other();
        action[key] = json!(value);
        assert_eq!(request(&mut app, id, action).code, reason);
    }
    let now = app.world().resource::<Time<Real>>().startup();
    app.insert_resource(crate::real_clock::TestNow(now + Duration::from_secs(3)));
    assert_eq!(
        request(&mut app, 5, enter_other()).code,
        "observation_expired"
    );
    assert!(rx.try_recv().is_err());
}

#[test]
fn camp_uses_the_current_admission_once_and_keeps_reply_evidence_distinct() {
    use eq_client_core::{CampStatus, ClientCommand, LeaveCommand};
    for (status, evidence) in [
        (CampStatus::Camped, "logout_reply"),
        (
            CampStatus::ClosedWithoutReply,
            "local_deadline_without_reply",
        ),
        (
            CampStatus::ServerClosedWithoutReply,
            "server_closed_without_reply",
        ),
    ] {
        let mut app = admitted();
        let (tx, rx) = std::sync::mpsc::sync_channel(4);
        app.insert_resource(crate::outbox::Outbox::new(Some(tx)));
        observe_agent(&mut app);
        let action = direct(json!({"kind":"camp"}));
        assert_eq!(request(&mut app, 1, action.clone()).code, "start_queued");
        for ms in [10, 20, 50, 100] {
            frame(&mut app, ms);
        }
        let sends = rx.try_iter().collect::<Vec<_>>();
        assert!(
            matches!(
                sends.as_slice(),
                [
                    ClientCommand::Posture(Stamped {
                        stamp: Stamp { session_id: 7, .. },
                        ..
                    }),
                    ClientCommand::Leave(Stamped {
                        stamp: Stamp { session_id: 7, .. },
                        command: LeaveCommand::Camp
                    })
                ]
            ),
            "{sends:?}"
        );
        let online = app.world().resource::<OnlineState>();
        let snapshot = lifecycle::snapshot(online, None, None);
        assert_eq!(snapshot["phase"], "world");
        session::news(
            &mut app.world_mut().resource_mut::<OnlineState>(),
            [WorldEvent::Camp(CampStatus::Preparing)],
        );
        let snapshot = lifecycle::snapshot(app.world().resource::<OnlineState>(), None, None);
        assert_eq!(snapshot["phase"], "camping");
        assert!(snapshot["camp"].is_null());
        assert_eq!(request(&mut app, 2, action).code, "already_camping");
        session::news(
            &mut app.world_mut().resource_mut::<OnlineState>(),
            [WorldEvent::Camp(status)],
        );
        let online = app.world().resource::<OnlineState>();
        let snapshot = lifecycle::snapshot(online, None, None);
        assert_eq!(
            snapshot["camp"],
            json!({"admission_id":7,"destination":"character_select","evidence":evidence})
        );
        assert!(rx.try_recv().is_err());
    }
}

#[test]
fn player_input_between_agent_actions_retires_the_old_observation() {
    let (mut app, window) = background_app();
    app.world_mut().get_mut::<Window>(window).unwrap().focused = true;
    app.world_mut()
        .resource_mut::<crate::ViewerSettings>()
        .0
        .local_session = true;
    enter(
        &mut app.world_mut().resource_mut::<OnlineState>(),
        7,
        "samplezone",
    );
    let now = observe_agent(&mut app);
    for (i, state) in [
        bevy::input::ButtonState::Pressed,
        bevy::input::ButtonState::Released,
    ]
    .into_iter()
    .enumerate()
    {
        app.world_mut()
            .write_message(bevy::input::mouse::MouseButtonInput {
                button: MouseButton::Left,
                state,
                window,
            });
        frame(&mut app, if i == 0 { 10 } else { 20 });
    }
    frame(&mut app, 30);
    assert_eq!(request(&mut app, 1, forward()).code, "player_takeover");
    assert!(!app.world().contains_resource::<Script>());
    app.world_mut()
        .resource_scope(|world, mut bridge: Mut<Bridge>| {
            let view = bridge.agent.as_mut().unwrap();
            view.record(world.resource::<OnlineState>(), 4, now, None, None);
            assert_eq!(view.latest["player_input_revision"], 1);
            assert_eq!(view.latest["player_active"], false);
        });
    let mut next = forward();
    next["observed_revision"] = json!(4);
    assert_eq!(request(&mut app, 2, next).code, "start_queued");
}

#[test]
fn character_entry_and_camp_respect_the_same_manual_handback() {
    let (mut select, rx) = character_app();
    let mut playing = background_app().0;
    playing
        .world_mut()
        .resource_mut::<crate::ViewerSettings>()
        .0
        .local_session = true;
    enter(
        &mut playing.world_mut().resource_mut::<OnlineState>(),
        7,
        "samplezone",
    );
    observe_agent(&mut playing);
    let mut camp = forward();
    camp["action"] = json!({"kind":"camp"});
    for (app, command) in [(&mut select, enter_other()), (&mut playing, camp)] {
        let mut bridge = app.world_mut().resource_mut::<Bridge>();
        let view = bridge.agent.as_mut().unwrap();
        view.input(true);
        view.input(false);
        assert_eq!(request(app, 1, command).code, "player_takeover");
        assert!(!app.world().contains_resource::<Script>());
    }
    assert!(rx.try_recv().is_err());
}

fn combat_app(
    available: bool,
) -> (
    App,
    std::sync::mpsc::Receiver<eq_client_core::ClientCommand>,
    u64,
) {
    use eq_client_core::{
        stamp::Admitted,
        targets::{TargetAnswer, TargetState},
    };
    let mut app = admitted();
    let (tx, rx) = std::sync::mpsc::sync_channel(8);
    app.insert_resource(crate::outbox::Outbox::new(Some(tx)))
        .init_resource::<crate::options::OptionsState>()
        .init_resource::<crate::trade::TradeState>()
        .init_resource::<crate::hud::hotbar::Bindings>()
        .init_resource::<crate::spellbook::SpellNames>()
        .add_systems(
            Update,
            (
                crate::combat::input,
                crate::cast_loot::run,
                crate::slash::answers,
            )
                .chain()
                .after(super::super::super::guard_scope),
        );
    let mut player = session::player(9);
    player.memorized_spells[7] = Some(14);
    player.spell_refresh_ms = Some([0; 8]);
    let mut online = app.world_mut().resource_mut::<OnlineState>();
    session::news(
        &mut online,
        [WorldEvent::Entered {
            capabilities: if available {
                eq_client_core::Capability::ALL.to_vec()
            } else {
                vec![]
            },
            choices: vec![],
            session_id: 7,
            zone: "samplezone".into(),
            player: Box::new(player),
            far_clip: None,
            server: eq_client_core::server_rules::Server::EqEmu,
            zone_id: 0,
        }],
    );
    session::spawn_entry(&mut online, 42, session::pet(42, 99));
    session::news(
        &mut online,
        [WorldEvent::TargetAnswer(Admitted {
            session_id: 7,
            event: TargetAnswer::Changed {
                request_id: 0,
                state: TargetState {
                    revision: 901,
                    spawn_id: Some(42),
                    available: true,
                },
            },
        })],
    );
    let revision = online.world().spawn(42).unwrap().revision;
    (app, rx, revision)
}

#[test]
fn direct_combat_rechecks_selection_and_capability_before_real_owners_send_once() {
    use eq_client_core::{CastCommand, ClientCommand, combat::CombatCommand};
    for kind in ["attack_on", "cast"] {
        for mode in ["ordinary", "capability", "gem", "replacement"] {
            let (mut app, rx, revision) = combat_app(mode != "capability");
            observe_agent(&mut app);
            let mut action = json!({"kind":kind,"spawn_id":42,"revision":revision});
            if kind == "cast" {
                action["gem"] = json!(8);
                action["spell_id"] = json!(if mode == "gem" { 15 } else { 14 });
            }
            if mode == "replacement" {
                app.add_systems(
                    Update,
                    (|mut online: ResMut<OnlineState>| {
                        session::spawns(&mut online, vec![session::pet(42, 99)]);
                    })
                    .before(crate::combat::input),
                );
            }
            let receipt = request(&mut app, 1, direct(action));
            if mode == "capability" {
                assert_eq!(receipt.code, "capability_unavailable");
            } else if mode == "gem" && kind == "cast" {
                assert_eq!(receipt.code, "gem_changed");
            } else {
                assert_eq!(receipt.code, "start_queued");
                frame(&mut app, 30);
                if mode == "replacement" {
                    assert_eq!(app.world().resource::<RunStatus>().phase(), Phase::Failed);
                } else if kind == "attack_on" {
                    assert!(matches!(
                        rx.try_recv(),
                        Ok(ClientCommand::Combat(Stamped {
                            stamp: Stamp { session_id: 7, .. },
                            command: CombatCommand::AutoAttack { enabled: true }
                        }))
                    ));
                    assert!(app.world().resource::<OnlineState>().world().attack().on());
                    observe_agent(&mut app);
                    assert_eq!(
                        request(&mut app, 2, direct(json!({"kind":"attack_off"}))).code,
                        "start_queued"
                    );
                    frame(&mut app, 70);
                    assert!(matches!(
                        rx.try_recv(),
                        Ok(ClientCommand::Combat(Stamped {
                            command: CombatCommand::AutoAttack { enabled: false },
                            ..
                        }))
                    ));
                } else {
                    assert!(matches!(
                        rx.try_recv(),
                        Ok(ClientCommand::Casting(Stamped {
                            stamp: Stamp { session_id: 7, .. },
                            command: CastCommand::Spell {
                                gem: 7,
                                spell_id: 14,
                                target_id: 42,
                                ..
                            }
                        }))
                    ));
                }
            }
            assert!(rx.try_recv().is_err());
        }
    }
}

#[test]
fn direct_interrupt_requires_the_observed_begin_and_never_invents_a_completion() {
    use eq_client_core::{CastCommand, ClientCommand, SpellUpdate};
    let (mut app, rx, _) = combat_app(true);
    session::spell(
        &mut app.world_mut().resource_mut::<OnlineState>(),
        SpellUpdate::Began {
            caster_id: 9,
            spell_id: 14,
            duration_ms: 5000,
        },
    );
    observe_agent(&mut app);
    let action = |id| direct(json!({"kind":"interrupt","spell_id":14,"cast_revision":id}));
    assert_eq!(request(&mut app, 1, action(2)).code, "cast_changed");
    assert_eq!(request(&mut app, 2, action(3)).code, "start_queued");
    frame(&mut app, 20);
    assert!(matches!(
        rx.try_recv(),
        Ok(ClientCommand::Casting(Stamped {
            stamp: Stamp { session_id: 7, .. },
            command: CastCommand::Stop
        }))
    ));
    assert!(rx.try_recv().is_err());
    assert!(
        app.world()
            .resource::<OnlineState>()
            .world()
            .completed_cast_of(9)
            .is_none()
    );
}

#[test]
fn combat_observations_keep_each_begin_stable_and_the_timer_unknown_without_spell_data() {
    use eq_client_core::SpellUpdate;
    let (mut app, rx, _) = combat_app(true);
    let mut view = agent::Observations::default();
    let now = app.world().resource::<Time<Real>>().startup();
    let mut online = app.world_mut().resource_mut::<OnlineState>();
    let begin = || SpellUpdate::Began {
        caster_id: 9,
        spell_id: 14,
        duration_ms: 5000,
    };
    session::spell(&mut online, begin());
    for revision in [4, 5] {
        view.record(&online, revision, now, None, None);
        let combat = &view.latest["combat"];
        assert_eq!(combat["active"], json!({"spell_id":14,"cast_revision":4}));
        assert_eq!(
            combat["gems"],
            json!([{"gem":8,"spell_id":14,"wait_ms":null}])
        );
        assert_eq!(combat["cast_held"], true);
        assert!(combat["last_landing"].is_null());
        assert!(combat["interruption_revision"].is_null());
    }
    session::spell(
        &mut online,
        SpellUpdate::Interrupted {
            caster_id: 9,
            message_id: 0,
            caster_name: None,
        },
    );
    for revision in [6, 7] {
        view.record(&online, revision, now, None, None);
        let combat = &view.latest["combat"];
        assert!(combat["active"].is_null());
        assert_eq!(combat["interruption_revision"], 6);
        assert!(combat["last_landing"].is_null());
    }
    session::spell(&mut online, begin());
    view.record(&online, 8, now, None, None);
    assert_eq!(view.latest["combat"]["active"]["cast_revision"], 8);
    assert!(rx.try_recv().is_err());
}

#[test]
fn a_closed_combat_outbox_fails_the_request_without_changing_local_intent() {
    let (mut app, rx, revision) = combat_app(true);
    drop(rx);
    observe_agent(&mut app);
    let attack = direct(json!({"kind":"attack_on","spawn_id":42,"revision":revision}));
    assert_eq!(request(&mut app, 1, attack).code, "start_queued");
    frame(&mut app, 30);
    frame(&mut app, 70);
    assert_eq!(app.world().resource::<RunStatus>().phase(), Phase::Failed);
    assert!(!app.world().resource::<OnlineState>().world().attack().on());
}

#[test]
fn discovery_withdraws_actions_on_takeover_and_rechecks_the_selection_on_handback() {
    use eq_client_core::inventory::InventoryUpdate;
    let (mut app, _, _) = combat_app(true);
    let mut online = app.world_mut().resource_mut::<OnlineState>();
    session::inventory(&mut online, InventoryUpdate::Snapshot(vec![]));
    session::empty_carried_coins(&mut online);
    let now = observe_agent(&mut app);
    app.world_mut()
        .resource_scope(|world, mut bridge: Mut<Bridge>| {
            let view = bridge.agent.as_mut().unwrap();
            let offered = |session: &Value, name: &str| {
                session["capabilities"]
                    .as_array()
                    .unwrap()
                    .iter()
                    .any(|v| v == name)
            };
            assert!(offered(&view.session, "target"));
            assert!(offered(&view.session, "attack_on"));
            view.input(true);
            let mut online = world.resource_mut::<OnlineState>();
            view.record(&online, 4, now, None, None);
            assert_eq!(view.session["capabilities"], json!([]));
            session::spawns(&mut online, vec![session::pet(42, 99)]);
            view.input(false);
            view.record(&online, 5, now, None, None);
            assert!(offered(&view.session, "target"));
            assert!(!offered(&view.session, "attack_on"));
            assert!(!offered(&view.session, "approach"));
        });
}

#[test]
fn a_graphical_session_distinguishes_implemented_controls_from_current_capabilities() {
    for enabled in [true, false] {
        let (mut app, _, _) = combat_app(enabled);
        observe_agent(&mut app);
        let status: Value =
            serde_json::from_slice(&app.world().resource::<Bridge>().snapshot()).unwrap();
        let session = &status["session"];
        assert_eq!(session["target_method"], "scene_click");
        let implemented = session["supported"].as_array().unwrap();
        let current = session["capabilities"].as_array().unwrap();
        assert!(implemented.contains(&json!("enter_world")));
        assert!(!current.contains(&json!("enter_world")));
        for name in [
            "camp",
            "say",
            "move",
            "face",
            "approach",
            "attack_on",
            "cast",
        ] {
            assert!(implemented.contains(&json!(name)));
            assert_eq!(current.contains(&json!(name)), enabled, "{name}");
        }
        // The cursor is unknown, a pet is selected, and there is no invitation,
        // active attack or active spell.
        for name in [
            "target",
            "group_invite",
            "group_accept",
            "attack_off",
            "interrupt",
        ] {
            assert!(implemented.contains(&json!(name)));
            assert!(!current.contains(&json!(name)), "{name}");
        }
    }
}

#[path = "control_attack.rs"]
mod attack;
#[path = "control_selection.rs"]
mod selection;
#[path = "control_social.rs"]
mod social;

#[path = "control_camp.rs"]
mod camp;
#[path = "control_nearby.rs"]
mod nearby;
#[path = "control_play.rs"]
mod play;

#[test]
fn a_brief_player_takeover_retires_speech_and_combat_requests() {
    for kind in ["say", "attack_on", "attack_off", "cast", "interrupt"] {
        let (mut app, rx, revision) = combat_app(true);
        observe_agent(&mut app);
        let action = match kind {
            "say" => json!({"kind":kind,"text":"Hello"}),
            "attack_on" => json!({"kind":kind,"spawn_id":42,"revision":revision}),
            "attack_off" => json!({"kind":kind}),
            "cast" => json!({"kind":kind,"spawn_id":42,"revision":revision,"gem":8,"spell_id":14}),
            _ => json!({"kind":kind,"spell_id":14,"cast_revision":3}),
        };
        {
            let mut bridge = app.world_mut().resource_mut::<Bridge>();
            let view = bridge.agent.as_mut().unwrap();
            view.input(true);
            view.input(false);
        }
        let receipt = request(&mut app, 1, direct(action));
        assert_eq!(receipt.code, "player_takeover", "{kind}");
        assert!(!app.world().contains_resource::<Script>());
        assert!(rx.try_recv().is_err());
    }
}

#[test]
fn a_scoped_zone_wait_explains_the_stop_without_internal_admission_details() {
    let mut app = admitted();
    assert_eq!(
        scoped(&mut app, "wait_zone(\"qeynos2\")\npress(\"A\")\n").code,
        "start_queued"
    );
    frame(&mut app, 10);
    assert!(app.world().contains_resource::<Script>());
    enter(
        &mut app.world_mut().resource_mut::<OnlineState>(),
        8,
        "qeynos2",
    );
    frame(&mut app, 20);
    transfer_refused(&app);
}
