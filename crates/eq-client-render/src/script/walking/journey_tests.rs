//! A script's walk through zones, offline: the test stands in for the server
//! that takes the player on, and for what it says of each zone's lines.
use super::tests::{exit_app_with, floor_mesh, hold_mesh, stand_at};
use super::*;
use crate::online::testing;
use crate::script::{Phase, Program, RunStatus, Script, tests::frame_at};
use crate::zone_ways::ZoneWays;
use bevy::prelude::*;
use eq_client_core::{WorldEvent, atlas::Atlas, zones};
use eq_client_core::{ZoningAnswer, stamp::Admitted};
use std::collections::BTreeMap;
use std::time::{Duration, Instant};

fn number(zone: &str) -> u16 {
    zones::number(zone).unwrap()
}

/// A run of `source` in the Qeynos Hills, whose one line leads to the Greater
/// Faydark and lies between these places on the X axis. The Greater Faydark is
/// known to lead to Butcherblock.
fn journey(source: &str, line: [f32; 2]) -> App {
    let mut app = exit_app_with(PlaceDestination::ExitReference(3), true, line);
    app.world_mut().resource_mut::<OnlineState>().enabled = true;
    let program = Program::parse(source, std::path::Path::new(".")).unwrap();
    app.insert_resource(Script::from_program(program).offline_preview(true));
    let mut atlas = Atlas::default();
    atlas.tell(number("gfaydark"), [number("butcher")]);
    app.insert_resource(ZoneWays::holding(atlas));
    app
}

/// Frames until `done`, at most half a minute of them.
fn until(app: &mut App, done: impl Fn(&App) -> bool) {
    let began = Instant::now();
    while !done(app) {
        let ms = app.world().resource::<Time<Real>>().elapsed().as_millis();
        frame_at(app, u64::try_from(ms).unwrap() + 1);
        std::thread::yield_now();
        assert!(
            began.elapsed() < Duration::from_secs(30),
            "{:?}",
            app.world().resource::<RunStatus>().events()
        );
    }
}

/// The server takes the player into `zone`, whose line 3 leads to `leads`.
pub(in crate::script) fn enter(app: &mut App, admission: u64, zone: &str, leads: &str) {
    let mut online = app.world_mut().resource_mut::<OnlineState>();
    testing::news(
        &mut online,
        [
            WorldEvent::Entered {
                capabilities: eq_client_core::Capability::ALL.to_vec(),
                choices: Vec::new(),
                session_id: admission,
                zone: zone.into(),
                player: Box::new(testing::player(7)),
                far_clip: None,
                server: eq_client_core::server_rules::Server::EqEmu,
                zone_id: number(zone),
            },
            WorldEvent::ZoningAnswer(Admitted {
                session_id: admission,
                event: ZoningAnswer::LineZones {
                    pads: eq_network_game::zoning::PadLines::default(),
                    zones: BTreeMap::from([(3, number(leads))]),
                },
            }),
        ],
    );
    testing::connect(&mut online, true);
    hold_mesh(app, zone);
    floor_mesh(app);
    stand_at(app, 0.0, 0.0);
}

/// The zone the run is walking to the line of, if it is.
fn crossing(app: &App) -> Option<PlaceDestination> {
    let script = app.world().get_resource::<Script>()?;
    script.crossing.as_ref()?;
    script.current.as_ref().and_then(|(step, _)| exit_of(step))
}

#[test]
fn a_journey_crosses_every_zone_on_the_way_and_ends_at_the_place() {
    let mut app = journey(
        "travel_to(\"butcher\", 0, -20, 0, 2, 600000)\nwait(5000)\n",
        [8.0, 12.0],
    );
    until(&mut app, |app| {
        crossing(app) == Some(PlaceDestination::ExitZone(number("gfaydark")))
    });
    // Where the server says that zone leads now, not where it was known to.
    enter(&mut app, 2, "gfaydark", "lfaydark");
    app.world_mut()
        .resource_mut::<ZoneWays>()
        .atlas
        .tell(number("lfaydark"), [number("butcher")]);
    until(&mut app, |app| {
        crossing(app) == Some(PlaceDestination::ExitZone(number("lfaydark")))
    });
    // Another line on the way took them in: the way goes on from there.
    enter(&mut app, 3, "steamfont", "butcher");
    until(&mut app, |app| {
        crossing(app) == Some(PlaceDestination::ExitZone(number("butcher")))
    });
    enter(&mut app, 4, "butcher", "gfaydark");
    until(&mut app, |app| {
        let script = app.world().resource::<Script>();
        matches!(
            script.current,
            Some((
                Step::WalkPlace {
                    destination: PlaceDestination::Coordinates([0.0, -20.0, 0.0]),
                    ..
                },
                _
            ))
        )
    });
    let script = app.world().resource::<Script>();
    assert!(script.journey.is_none() && script.crossing.is_none());
    assert_eq!(script.status().phase(), Phase::Running);
}

#[test]
fn a_trip_keeps_the_runs_drop_choice_until_the_script_changes_it() {
    for (choice, allowed) in [("", false), ("with_drops(True)\n", true)] {
        let mut app = journey(
            &format!("{choice}travel_to(\"butcher\", 600000)\nwith_drops(False)\nwait(5000)\n"),
            [8.0, 12.0],
        );
        for (session, zone, next) in [(2, "gfaydark", "butcher"), (3, "butcher", "gfaydark")] {
            until(&mut app, |app| {
                crossing(app) == Some(PlaceDestination::ExitZone(number(zone)))
            });
            assert_eq!(
                app.world().resource::<Script>().allow_drops,
                allowed,
                "on the walk to {zone}"
            );
            enter(&mut app, session, zone, next);
        }
        until(&mut app, |app| {
            matches!(
                app.world().resource::<Script>().current,
                Some((Step::Wait(_), _))
            )
        });
        assert!(!app.world().resource::<Script>().allow_drops);
    }
}

#[test]
fn a_journey_that_ends_in_its_zone_goes_on_to_the_next_statement() {
    let mut app = journey("travel_to(\"gfaydark\", 600000)\nwait(5000)\n", [8.0, 12.0]);
    until(&mut app, |app| crossing(app).is_some());
    enter(&mut app, 2, "gfaydark", "butcher");
    until(&mut app, |app| {
        let script = app.world().resource::<Script>();
        matches!(script.current, Some((Step::Wait(_), _)))
    });
    let script = app.world().resource::<Script>();
    assert!(script.journey.is_none());
}

fn second_transfer(
    step: &str,
) -> (
    App,
    std::sync::mpsc::Receiver<eq_client_core::ClientCommand>,
) {
    use eq_client_core::{ClientCommand, OutboundChat, chat::ChatCommand};
    let mut app = journey(
        &format!(
            "travel_to(\"gfaydark\", 600000)\ngm(\"zone butcher\")\n{step}\ngm(\"show zone_status\")\nwait(5000)\n"
        ),
        [8.0, 12.0],
    );
    let (sender, commands) = std::sync::mpsc::sync_channel(4);
    app.insert_resource(crate::outbox::Outbox::new(Some(sender)));
    until(&mut app, |app| crossing(app).is_some());
    enter(&mut app, 2, "gfaydark", "butcher");
    until(&mut app, |app| {
        let script = app.world().resource::<Script>();
        script.journey.is_none()
            && (script.crossing.is_some()
                || matches!(script.current, Some((Step::WaitZone(_) | Step::Wait(_), _))))
    });
    let ClientCommand::Chat(chat) = commands.try_recv().unwrap() else {
        panic!("expected a zone request");
    };
    assert_eq!(chat.stamp.session_id, 2);
    assert_eq!(
        chat.command,
        ChatCommand::InAdmission {
            message: OutboundChat::Say("#zone butcher".into()),
            tongue: eq_client_core::Tongue::COMMON,
        }
    );
    assert!(commands.try_recv().is_err());
    (app, commands)
}

#[test]
fn after_a_journey_wait_zone_explains_how_to_allow_a_second_crossing() {
    for (step, offer) in [
        ("wait_zone(\"butcher\")", true),
        ("wait_zone(\"butcher\")", false),
        ("wait(1000)", true),
    ] {
        let (mut app, commands) = second_transfer(step);
        if offer {
            testing::news(
                &mut app.world_mut().resource_mut::<OnlineState>(),
                [line_offer("butcher")],
            );
        } else {
            enter(&mut app, 3, "butcher", "gfaydark");
        }
        run_frame(&mut app);
        let status = app
            .world()
            .get_resource::<Script>()
            .map_or_else(|| app.world().resource::<RunStatus>(), Script::status);
        assert_eq!(status.phase(), Phase::Failed);
        assert!(status.scope_refused);
        assert_eq!(status.expected_world.as_ref().unwrap().admission_id, 2);
        let message = &status.events().back().unwrap().message;
        assert!(
            message.contains("gfaydark")
                && !message.contains("  ")
                && message.contains("wait_zone")
                && message.contains("cross_zone"),
            "{message}"
        );
        assert!(commands.try_recv().is_err());
    }
}

#[test]
fn after_a_journey_cross_zone_waits_for_the_new_admission_before_the_next_command() {
    use eq_client_core::{ClientCommand, OutboundChat, chat::ChatCommand};
    let (mut app, commands) = second_transfer("cross_zone(\"butcher\", 60000)");
    testing::news(
        &mut app.world_mut().resource_mut::<OnlineState>(),
        [line_offer("butcher")],
    );
    run_frame(&mut app);
    assert!(commands.try_recv().is_err());
    enter(&mut app, 3, "butcher", "gfaydark");
    until(&mut app, |app| {
        matches!(
            app.world().resource::<Script>().current,
            Some((Step::Wait(_), _))
        )
    });
    let ClientCommand::Chat(chat) = commands.try_recv().unwrap() else {
        panic!("expected the next command");
    };
    assert_eq!(chat.stamp.session_id, 3);
    assert_eq!(
        chat.command,
        ChatCommand::InAdmission {
            message: OutboundChat::Say("#show zone_status".into()),
            tongue: eq_client_core::Tongue::COMMON,
        }
    );
    assert!(commands.try_recv().is_err());
}

#[test]
fn a_journey_whose_crossing_cannot_be_walked_says_so_once_no_other_is_left() {
    // The line lies where there is no floor.
    for (zone, said) in [
        (
            "butcher",
            "that can be walked from The Qeynos Hills to Butcherblock Mountains",
        ),
        (
            "neriaka",
            "no way is known from The Qeynos Hills to Neriak - Foreign Quarter",
        ),
        ("nosuchzone", "no zone is named nosuchzone"),
    ] {
        let mut app = journey(&format!("travel_to(\"{zone}\", 600000)\n"), [500.0, 510.0]);
        let failed = |app: &App| {
            app.world()
                .get_resource::<Script>()
                .is_none_or(|script| script.status().phase() == Phase::Failed)
        };
        until(&mut app, failed);
        let script = app.world().resource::<Script>();
        let end = &script.status().events().back().unwrap().message;
        assert!(end.contains(said), "{end}");
    }
}

#[test]
fn a_crossing_that_comes_out_elsewhere_twice_is_left_out() {
    let mut app = journey("travel_to(\"butcher\", 600000)\n", [8.0, 12.0]);
    let onward = |app: &App| crossing(app) == Some(PlaceDestination::ExitZone(number("gfaydark")));
    for (admission, zone) in [(2, "steamfont"), (3, "qeytoqrg"), (4, "steamfont")] {
        until(&mut app, onward);
        enter(&mut app, admission, zone, "gfaydark");
        until(&mut app, |app| crossing(app).is_none());
    }
    until(&mut app, onward);
    enter(&mut app, 5, "qeytoqrg", "gfaydark");
    until(&mut app, |app| {
        app.world().resource::<Script>().status().phase() == Phase::Failed
    });
    let script = app.world().resource::<Script>();
    let end = &script.status().events().back().unwrap().message;
    assert!(
        end.contains("that can be walked from The Qeynos Hills to Butcherblock Mountains"),
        "{end}"
    );
}

/// The server moves the player who stands in the line to elsewhere in the zone.
fn move_within(app: &mut App) {
    let mut online = app.world_mut().resource_mut::<OnlineState>();
    testing::news(
        &mut online,
        [WorldEvent::SameZoneRelocated(
            eq_client_core::SameZoneRelocation {
                session_id: 1,
                spawn_id: 7,
                position: eq_client_core::world_position([-10.0, 3.75, 0.0], 256.0),
            },
        )],
    );
    stand_at(app, -10.0, 0.0);
}

#[test]
fn a_crossing_whose_line_only_moves_within_the_zone_is_left_out() {
    for (source, said) in [
        ("travel_to(\"butcher\", 600000)\n", "that can be walked"),
        (
            "cross_zone(\"gfaydark\", 3, 2, 600000)\n",
            "another place in the same zone",
        ),
    ] {
        let mut app = journey(source, [8.0, 12.0]);
        until(&mut app, |app| crossing(app).is_some());
        stand_at(&mut app, 10.0, 0.0);
        until(&mut app, |app| {
            app.world().resource::<Script>().exit_since.is_some()
        });
        move_within(&mut app);
        until(&mut app, |app| {
            app.world().resource::<Script>().status().phase() == Phase::Failed
        });
        let script = app.world().resource::<Script>();
        let end = &script.status().events().back().unwrap().message;
        assert!(end.contains(said), "{end}");
    }
}

fn at_the_zone_line(source: &str) -> App {
    let mut app = journey(source, [8.0, 12.0]);
    until(&mut app, |app| crossing(app).is_some());
    stand_at(&mut app, 10.0, 0.0);
    until(&mut app, |app| {
        app.world().resource::<Script>().exit_since.is_some()
    });
    app
}

fn refuse_transfer(session_id: u64) -> WorldEvent {
    WorldEvent::ZoningAnswer(Admitted {
        session_id,
        event: ZoningAnswer::TransferRejected {
            reason: eq_client_core::ZoneRejection::Server(-6),
        },
    })
}

fn run_frame(app: &mut App) {
    let ms = app.world().resource::<Time<Real>>().elapsed().as_millis();
    frame_at(app, u64::try_from(ms).unwrap() + 1);
}

fn line_offer(zone: &str) -> WorldEvent {
    WorldEvent::ZoneTransfer(eq_client_core::ZoneOffer {
        zone_id: number(zone),
        instance_id: 0,
        position: eq_client_core::WorldPosition::default(),
        reason: 0,
        to_bind: false,
        solicited: false,
    })
}

fn refused_at_the_line(source: &str, split: bool) {
    assert_refused(&mut at_the_zone_line(source), split);
}

fn assert_refused(app: &mut App, split: bool) {
    testing::news(
        &mut app.world_mut().resource_mut::<OnlineState>(),
        [line_offer("gfaydark")],
    );
    // The worker reports Zoning after the offer, even for a denied request.
    testing::apply(
        &mut app.world_mut().resource_mut::<OnlineState>(),
        &eq_client_core::WorldUpdate::Connection(eq_client_core::world::Link::Zoning),
    );
    if split {
        run_frame(app);
    }
    let mut online = app.world_mut().resource_mut::<OnlineState>();
    assert!(online.world().pending_transfer().is_some());
    testing::news(&mut online, [refuse_transfer(99)]);
    assert!(online.world().pending_transfer().is_some());
    testing::news(&mut online, [refuse_transfer(1)]);
    assert!(online.world().pending_transfer().is_none());
    assert!(online.world().connected());
    testing::apply(
        &mut online,
        &eq_client_core::WorldUpdate::Connection(eq_client_core::world::Link::Connected),
    );
    run_frame(app);
    let status = app
        .world()
        .get_resource::<Script>()
        .map_or_else(|| app.world().resource::<RunStatus>(), Script::status);
    let events = status.events();
    assert_eq!(status.phase(), Phase::Failed, "{events:?}");
    let last = &events.back().unwrap().message;
    assert!(last.contains("server refused"), "{last}");
    assert!(last.contains("unavailable expansion"), "{last}");
    assert!(
        events
            .iter()
            .all(|event| !event.message.contains("Looking for another way"))
    );
}

fn waiting_for_a_named_zone() -> App {
    let mut app = journey("cross_zone(\"gfaydark\", 60000)\n", [8.0, 12.0]);
    until(&mut app, |app| {
        app.world()
            .resource::<Script>()
            .crossing
            .as_ref()
            .is_some_and(|crossing| crossing.waiting)
    });
    app
}

#[test]
fn waiting_for_a_named_zone_reports_a_refusal_in_the_same_frame_as_the_offer() {
    assert_refused(&mut waiting_for_a_named_zone(), false);
}

#[test]
fn waiting_for_a_named_zone_reports_a_refusal_after_the_offer() {
    assert_refused(&mut waiting_for_a_named_zone(), true);
}

#[test]
fn a_refused_crossing_stops_with_the_servers_answer() {
    for split in [true, false] {
        refused_at_the_line("cross_zone(\"gfaydark\", 3, 2, 600000)\n", split);
    }
}

#[test]
fn a_trip_stops_on_a_refusal_instead_of_looking_for_another_route() {
    for split in [false, true] {
        refused_at_the_line("travel_to(\"butcher\", 600000)\n", split);
    }
}

#[test]
fn an_old_refusal_or_one_for_another_line_does_not_stop_a_new_crossing() {
    let mut app = journey("cross_zone(\"gfaydark\", 3, 2, 600000)\n", [8.0, 12.0]);
    testing::news(
        &mut app.world_mut().resource_mut::<OnlineState>(),
        [line_offer("gfaydark"), refuse_transfer(1)],
    );
    until(&mut app, |app| crossing(app).is_some());
    run_frame(&mut app);
    assert!(crossing(&app).is_some());
    testing::news(
        &mut app.world_mut().resource_mut::<OnlineState>(),
        [line_offer("butcher"), refuse_transfer(1)],
    );
    run_frame(&mut app);
    assert!(crossing(&app).is_some());
    assert_eq!(
        app.world().resource::<Script>().status().phase(),
        Phase::Running
    );
}

const WALK_LINE: &str = "cross_zone(\"gfaydark\", 3, 2, 600000)\n";

fn refused_walk(split: bool) -> App {
    let mut app = at_the_zone_line(WALK_LINE);
    assert_refused(&mut app, split);
    app
}

fn retry(app: &mut App, source: &str) {
    let program = Program::parse(source, std::path::Path::new(".")).unwrap();
    app.insert_resource(Script::from_program(program).offline_preview(true));
    until(app, |app| {
        let Some(script) = app.world().get_resource::<Script>() else {
            // A stopped script leaves its final RunStatus for the observer.
            return true;
        };
        script.status().phase() == Phase::Failed
            || script
                .crossing
                .as_ref()
                .is_some_and(|crossing| crossing.waiting)
            || script.exit_since.is_some()
    });
    run_frame(app);
}

fn expect_line_answer(source: &str) {
    let mut app = refused_walk(true);
    // A position update inside the same line is still the same visit.
    stand_at(&mut app, 9.0, 0.0);
    check_line_answer(app, source);
}

fn check_line_answer(mut app: App, source: &str) {
    retry(&mut app, source);
    let status = app
        .world()
        .get_resource::<Script>()
        .map_or_else(|| app.world().resource::<RunStatus>(), Script::status);
    let events = status.events();
    assert_eq!(status.phase(), Phase::Failed, "{events:?}");
    let last = &events.back().unwrap().message;
    assert!(
        last.contains("server refused") && last.contains("unavailable expansion"),
        "{last}"
    );
    assert!(
        events
            .iter()
            .all(|event| !event.message.contains("Looking for another way"))
    );
}

#[test]
fn retrying_the_walk_without_leaving_the_line_explains_the_refusal() {
    expect_line_answer(WALK_LINE);
}

#[test]
fn retrying_the_trip_without_leaving_the_line_explains_the_refusal() {
    expect_line_answer("travel_to(\"butcher\", 600000)\n");
}

fn setback_at_refusal(source: &str) {
    let mut app = at_the_zone_line(WALK_LINE);
    stand_at(&mut app, 11.5, 0.0);
    assert_refused(&mut app, false);
    // A small server setback can still leave the player on the same line.
    let position = eq_client_core::world_position([9.27, 3.75, 0.0], 256.0);
    let mut online = app.world_mut().resource_mut::<OnlineState>();
    testing::news(
        &mut online,
        [WorldEvent::SameZoneRelocated(
            eq_client_core::SameZoneRelocation {
                session_id: 1,
                spawn_id: 7,
                position,
            },
        )],
    );
    assert_eq!(online.world().player().unwrap().position, position);
    stand_at(&mut app, 9.27, 0.0);
    check_line_answer(app, source);
}

#[test]
fn a_small_setback_inside_the_refused_line_still_explains_the_walk() {
    setback_at_refusal(WALK_LINE);
}

#[test]
fn a_small_setback_inside_the_refused_line_still_explains_the_trip() {
    setback_at_refusal("travel_to(\"butcher\", 600000)\n");
}

#[test]
fn a_wait_or_a_new_visit_does_not_reuse_a_refusal() {
    let mut app = refused_walk(false);
    retry(&mut app, "cross_zone(\"gfaydark\", 60000)\n");
    assert_eq!(
        app.world().resource::<Script>().status().phase(),
        Phase::Running
    );
    // Both placements arrive between script frames.
    stand_at(&mut app, 0.0, 0.0);
    stand_at(&mut app, 10.0, 0.0);
    assert!(
        app.world()
            .resource::<OnlineState>()
            .world()
            .refused_crossing()
            .is_some()
    );
    retry(&mut app, WALK_LINE);
    assert_eq!(
        app.world().resource::<Script>().status().phase(),
        Phase::Running
    );
}

#[test]
fn a_trip_at_another_line_to_the_same_zone_needs_its_own_answer() {
    let mut app = at_the_zone_line(WALK_LINE);
    testing::news(
        &mut app.world_mut().resource_mut::<OnlineState>(),
        [WorldEvent::ZoningAnswer(Admitted {
            session_id: 1,
            event: ZoningAnswer::LineZones {
                pads: eq_network_game::zoning::PadLines::default(),
                zones: BTreeMap::from([(3, number("gfaydark")), (4, number("gfaydark"))]),
            },
        })],
    );
    assert_refused(&mut app, false);
    // The slab fixture can display one authored reference at a time.
    app.world_mut().resource_mut::<OnlineState>().regions =
        ZoneRegions::test_zone_line_slab(8.0, 12.0, ZoneLine::Reference(4));
    stand_at(&mut app, 11.0, 0.0);
    retry(&mut app, "travel_to(\"butcher\", 600000)\n");
    assert_eq!(
        app.world().resource::<Script>().status().phase(),
        Phase::Running
    );
}

#[test]
fn sitting_down_ends_a_trip_instead_of_looking_for_another_way() {
    let mut app = journey("travel_to(\"butcher\", 600000)\nwait(5000)\n", [8.0, 12.0]);
    let (sender, commands) = std::sync::mpsc::sync_channel(8);
    app.insert_resource(crate::outbox::Outbox::new(Some(sender)));
    until(&mut app, |app| {
        crossing(app).is_some() && app.world().resource::<Script>().guidance.is_some()
    });
    testing::news(
        &mut app.world_mut().resource_mut::<OnlineState>(),
        [WorldEvent::Posture {
            spawn_id: 7,
            posture: eq_client_core::PostureState::Sitting,
        }],
    );
    run_frame(&mut app);
    let status = app
        .world()
        .get_resource::<Script>()
        .map_or_else(|| app.world().resource::<RunStatus>(), Script::status);
    assert_eq!(
        status.events().back().unwrap().message,
        "the character sat down during the walk"
    );
    assert_eq!(status.phase(), Phase::Failed);
    assert!(
        !commands
            .try_iter()
            .any(|command| matches!(command, eq_client_core::ClientCommand::Posture(_)))
    );
}
