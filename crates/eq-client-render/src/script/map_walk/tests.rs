//! Walks asked for on the map, run by the production executor on a small
//! floor. No window backend, OS input or network.
use super::*;
use crate::{
    chat::ChatState,
    map::walk::{Goal, MapWalk, update},
    motion::Controls,
    online::{OnlineState, testing},
    options::OptionsState,
    script::{
        Phase, RunStatus,
        tests::{frame_at, native_key},
        walking::tests::{floor, pending_walk},
    },
    zone_navmesh::ZoneNavMesh,
};
use bevy::prelude::*;
use eq_client_core::{
    chat::ChatTab,
    movement::navmesh::{NavMesh, Settings},
    qol::Fix,
};
use std::{sync::atomic::AtomicBool, time::Instant};

/// A zone with a built mesh, where the player at its middle has turned the
/// option on and no script runs.
struct Walker {
    app: App,
    now: u64,
}

impl Walker {
    fn new() -> Self {
        let mut app = pending_walk();
        app.world_mut().remove_resource::<Script>();
        let (mesh, _) =
            NavMesh::build(&floor(), &Settings::walker(6.0), 1, &AtomicBool::new(false)).unwrap();
        app.world_mut()
            .resource_mut::<ZoneNavMesh>()
            .complete_for_test(Some(mesh));
        app.init_resource::<MapWalk>()
            .init_resource::<Controls>()
            .init_resource::<crate::navigation::NavigationKeys>()
            .add_systems(
                Update,
                (
                    crate::navigation::update,
                    crate::script::interrupt_walk,
                    update,
                )
                    .chain(),
            );
        let mut walker = Self { app, now: 0 };
        walker.option(true);
        walker.frame();
        walker
    }

    fn option(&mut self, on: bool) {
        self.app
            .world_mut()
            .resource_mut::<OptionsState>()
            .options
            .qol
            .set(Fix::WalkFromMap, on);
    }

    fn frame(&mut self) {
        self.now += 10;
        frame_at(&mut self.app, self.now);
    }

    fn map(&self) -> &MapWalk {
        self.app.world().resource()
    }

    fn ask(&mut self, goal: Goal) {
        self.app.world_mut().resource_mut::<MapWalk>().ask(goal);
        self.frame();
    }

    fn until(&mut self, done: impl Fn(&Self) -> bool) {
        let began = Instant::now();
        while !done(self) {
            assert!(
                began.elapsed() < Duration::from_secs(30),
                "{:?}",
                self.said()
            );
            self.frame();
            std::thread::yield_now();
        }
    }

    /// Puts the player's feet at this map point.
    fn stand_at(&mut self, at: Vec2) {
        let world = self.app.world_mut();
        let position = eq_client_core::WorldPosition {
            x: -at.x,
            y: -at.y,
            z: 3.75,
            heading: 0.0,
        };
        world
            .query_filtered::<&mut Transform, With<crate::Player>>()
            .single_mut(world)
            .unwrap()
            .translation = Vec3::from_array(eq_client_core::render_position(position));
        testing::place(&mut world.resource_mut::<OnlineState>(), position);
    }

    fn said(&self) -> Vec<String> {
        self.app
            .world()
            .resource::<ChatState>()
            .history
            .lines(ChatTab::All)
            .iter()
            .map(|(_, line)| line.message.text.clone())
            .collect()
    }

    fn last_said(&self) -> String {
        self.said().pop().unwrap_or_default()
    }

    fn walking(&self) -> bool {
        self.app.world().contains_resource::<Script>()
    }
}

const SPOT: Vec2 = Vec2::new(12.0, 20.0);

#[test]
fn a_spot_on_the_map_is_walked_to_and_the_way_is_drawn_until_arrival() {
    let mut walker = Walker::new();
    walker
        .app
        .world_mut()
        .resource_mut::<Controls>()
        .set_autorun(true);
    walker.ask(Goal::Spot(SPOT));
    assert_eq!(
        walker.last_said(),
        "You start walking to the spot you picked. Move to stop."
    );
    assert!(!walker.app.world().resource::<Controls>().autorun());
    walker.until(|walker| !walker.map().points().is_empty());
    let way = walker.map().points().to_vec();
    assert!(way[0].distance(Vec2::ZERO) < 0.1, "{way:?}");
    assert!(way.last().unwrap().distance(SPOT) < 0.1, "{way:?}");
    let drawn = walker.map().revision();

    walker.stand_at(SPOT);
    walker.until(|walker| !walker.map().active());
    assert_eq!(walker.last_said(), "You reach the spot you picked.");
    assert_eq!(walker.map().points(), []);
    assert!(walker.map().revision() > drawn);
    walker.frame();
    assert!(!walker.walking());
}

#[test]
fn the_players_own_movement_key_ends_the_walk() {
    let mut walker = Walker::new();
    walker.ask(Goal::Spot(SPOT));
    walker.until(|walker| !walker.map().points().is_empty());
    let window = walker
        .app
        .world_mut()
        .query_filtered::<Entity, With<bevy::window::PrimaryWindow>>()
        .single(walker.app.world())
        .unwrap();
    native_key(&mut walker.app, window, KeyCode::KeyW, true);
    walker.until(|walker| !walker.map().active());
    assert_eq!(walker.last_said(), "You stop walking.");
    assert!(!walker.walking());
}

#[test]
fn stop_and_turning_the_option_off_both_end_the_walk() {
    for option in [false, true] {
        let mut walker = Walker::new();
        walker.ask(Goal::Spot(SPOT));
        walker.frame();
        if option {
            walker.option(false);
        } else {
            walker.app.world_mut().resource_mut::<MapWalk>().stop();
        }
        walker.until(|walker| !walker.map().active());
        assert_eq!(walker.last_said(), "You stop walking.");
        assert!(!walker.walking());
    }
}

#[test]
fn a_second_pick_replaces_the_walk_without_saying_the_first_stopped() {
    let mut walker = Walker::new();
    walker.ask(Goal::Spot(SPOT));
    walker.until(|walker| !walker.map().points().is_empty());
    let other = Vec2::new(-15.0, 5.0);
    walker.ask(Goal::Landmark("Camp".into(), [-other.x, -other.y, 3.75]));
    walker.until(|walker| {
        walker
            .map()
            .points()
            .last()
            .is_some_and(|end| end.distance(other) < 0.1)
    });
    assert_eq!(
        walker.said(),
        [
            "You start walking to the spot you picked. Move to stop.",
            "You start walking to Camp. Move to stop.",
        ]
    );
}

#[test]
fn a_character_is_walked_up_to_and_one_who_left_is_refused() {
    let mut walker = Walker::new();
    let mut guard = testing::pet(9, 0);
    guard.name = "Guard_Alrik000".into();
    guard.position = eq_client_core::WorldPosition {
        x: 15.0,
        y: 15.0,
        z: 3.0,
        heading: 0.0,
    };
    testing::spawns(
        &mut walker.app.world_mut().resource_mut::<OnlineState>(),
        vec![guard],
    );
    let guard = Goal::character(walker.app.world().resource::<OnlineState>().world(), 9).unwrap();
    walker.ask(guard.clone());
    walker.until(|walker| !walker.map().points().is_empty());
    assert_eq!(
        walker.last_said(),
        "You start walking to Guard Alrik. Move to stop."
    );
    walker.app.world_mut().resource_mut::<MapWalk>().stop();
    walker.until(|walker| !walker.map().active());
    testing::news(
        &mut walker.app.world_mut().resource_mut::<OnlineState>(),
        [eq_client_core::WorldEvent::Despawn(9)],
    );
    walker.frame();
    walker.ask(guard);
    assert_eq!(walker.last_said(), "They are no longer there.");
}

#[test]
fn no_walk_begins_with_the_option_off_or_while_a_script_runs() {
    let mut walker = Walker::new();
    walker.option(false);
    walker.ask(Goal::Spot(SPOT));
    assert!(!walker.map().active() && !walker.walking());
    assert_eq!(walker.last_said(), "");

    let mut walker = Walker::new();
    let script = Script::new(vec![Step::Wait(Duration::from_secs(60))]).offline_preview(true);
    let run = script.status().run().clone();
    walker.app.insert_resource(script);
    walker.frame();
    walker.ask(Goal::Spot(SPOT));
    assert!(!walker.map().active());
    let status = walker.app.world().resource::<Script>().status();
    assert!(std::sync::Arc::ptr_eq(status.run(), &run));
    assert_eq!(
        walker.last_said(),
        "A script is running; stop it before you walk from the map."
    );
}

#[test]
fn a_sitting_player_is_asked_to_stand_first() {
    let mut walker = Walker::new();
    testing::news(
        &mut walker.app.world_mut().resource_mut::<OnlineState>(),
        [eq_client_core::WorldEvent::Posture {
            spawn_id: 7,
            posture: eq_client_core::PostureState::Sitting,
        }],
    );
    walker.ask(Goal::Spot(SPOT));
    assert!(!walker.map().active());
    assert_eq!(walker.last_said(), "You must be standing to walk there.");
}

#[test]
fn a_place_with_no_floor_says_why_the_walk_ended() {
    let mut walker = Walker::new();
    walker.ask(Goal::Spot(Vec2::new(500.0, 500.0)));
    walker.until(|walker| !walker.map().active());
    assert!(
        walker
            .last_said()
            .starts_with("You stop walking to the spot you picked: "),
        "{}",
        walker.last_said()
    );
    assert_eq!(
        walker.app.world().resource::<RunStatus>().phase(),
        Phase::Failed
    );
}

#[test]
fn another_zone_ends_the_walk_without_a_word() {
    let mut walker = Walker::new();
    walker.ask(Goal::Spot(SPOT));
    walker.until(|walker| !walker.map().points().is_empty());
    let said = walker.said();
    testing::admit(
        &mut walker.app.world_mut().resource_mut::<OnlineState>(),
        2,
        testing::player(7),
    );
    walker.until(|walker| !walker.map().active() && !walker.walking());
    assert_eq!(walker.said(), said);
}
