//! Admission changes and observations using the ordinary script driver.
use super::{background, frame_at};
use crate::online::{OnlineState, testing};
use crate::script::{InputMode, Phase, Program, RunStatus, Script};
use bevy::prelude::*;
use eq_client_core::{WorldEvent, WorldPosition, ZoneOffer};
use std::path::Path;

fn enter(app: &mut App, admission: u64, zone: &str) {
    let mut online = app.world_mut().resource_mut::<OnlineState>();
    testing::news(
        &mut online,
        [WorldEvent::Entered {
            capabilities: Vec::new(),
            choices: Vec::new(),
            session_id: admission,
            zone: zone.to_owned(),
            player: Box::new(testing::player(7)),
            far_clip: None,
            spell_landing_flag: None,
            zone_id: 0,
        }],
    );
    testing::connect(&mut online, true);
}

fn start(source: &str) -> App {
    let (mut app, _) = background(Vec::new());
    app.insert_resource(OnlineState::new(true));
    enter(&mut app, 1, "qeynos");
    let program = Program::parse(source, Path::new(".")).unwrap();
    app.insert_resource(Script::from_program(program).input_mode(InputMode::Background));
    app
}

#[test]
fn crossing_589_releases_a_latched_key_and_binds_only_the_new_destination() {
    let mut app = start(
        "abort_if(\"disconnect\")\nkey_down(\"w\")\ncross_zone(\"qeynos2\", 1000)\nwait(1000)\n",
    );
    for ms in 0..10 {
        frame_at(&mut app, ms);
    }
    let script = app.world().resource::<Script>();
    assert!(script.crossing.is_some());
    assert_eq!(script.latched, Vec::<KeyCode>::new());
    assert!(
        !app.world()
            .resource::<ButtonInput<KeyCode>>()
            .pressed(KeyCode::KeyW)
    );
    let mut online = app.world_mut().resource_mut::<OnlineState>();
    testing::news(
        &mut online,
        [WorldEvent::ZoneTransfer(ZoneOffer {
            zone_id: 2,
            instance_id: 0,
            position: WorldPosition::default(),
            reason: 0,
            to_bind: false,
            solicited: true,
        })],
    );
    testing::connect(&mut online, false);
    frame_at(&mut app, 12);
    assert!(app.world().resource::<Script>().crossing.is_some());
    enter(&mut app, 2, "qeynos2");
    frame_at(&mut app, 13);
    let script = app.world().resource::<Script>();
    assert!(script.crossing.is_none());
    assert_eq!(
        script
            .status()
            .expected_world
            .as_ref()
            .unwrap()
            .admission_id,
        2
    );
    assert!(
        !app.world()
            .resource::<ButtonInput<KeyCode>>()
            .pressed(KeyCode::KeyW)
    );
}

#[test]
fn crossing_589_rejects_wrong_zone_reconnect_and_timeout_before_next_input() {
    for case in 0..3 {
        let mut app = start("cross_zone(\"qeynos2\", 100)\nkey_down(\"w\")\n");
        for ms in 0..4 {
            frame_at(&mut app, ms);
        }
        match case {
            0 => enter(&mut app, 2, "freportw"),
            1 => {
                app.world_mut()
                    .resource_mut::<OnlineState>()
                    .connection_revision += 1;
                enter(&mut app, 2, "qeynos2");
            }
            _ => (),
        }
        for ms in 101..105 {
            frame_at(&mut app, ms);
        }
        assert_eq!(app.world().resource::<RunStatus>().phase(), Phase::Failed);
        assert!(
            !app.world()
                .resource::<ButtonInput<KeyCode>>()
                .pressed(KeyCode::KeyW)
        );
    }
}

#[test]
fn guards_589_abort_a_held_action_on_observed_hp_height_popup_or_disconnect() {
    use eq_client_core::popups::{Popup, PopupOffer};
    for (guard, case) in [
        ("\"hp_below\", 50", 0),
        ("\"height_rise\", 5", 1),
        ("\"popup\"", 2),
        ("\"disconnect\"", 3),
    ] {
        let mut app = start(&format!("abort_if({guard})\nkey_down(\"w\")\nwait(2000)\n"));
        testing::news(
            &mut app.world_mut().resource_mut::<OnlineState>(),
            [WorldEvent::HealthPercent {
                spawn_id: 7,
                percent: 50,
            }],
        );
        for ms in 0..10 {
            frame_at(&mut app, ms);
        }
        assert!(
            app.world()
                .resource::<ButtonInput<KeyCode>>()
                .pressed(KeyCode::KeyW),
            "{guard}"
        );
        let mut online = app.world_mut().resource_mut::<OnlineState>();
        match case {
            0 => testing::news(
                &mut online,
                [WorldEvent::HealthPercent {
                    spawn_id: 7,
                    percent: 49,
                }],
            ),
            1 => testing::place_axis(&mut online, |position| position.z += 5.0),
            2 => testing::news(
                &mut online,
                [WorldEvent::PopupOpened(PopupOffer {
                    session_id: 1,
                    serial: 1,
                    expires_at: None,
                    popup: Popup {
                        title: String::new(),
                        text: String::new(),
                        buttons: 1,
                        duration: None,
                        popup_id: 1,
                        negative_id: 0,
                    },
                })],
            ),
            _ => testing::connect(&mut online, false),
        }
        for ms in 11..16 {
            frame_at(&mut app, ms);
        }
        assert_eq!(
            app.world().resource::<RunStatus>().phase(),
            Phase::Failed,
            "{guard}"
        );
        assert!(
            !app.world()
                .resource::<ButtonInput<KeyCode>>()
                .pressed(KeyCode::KeyW)
        );
    }
}
