//! Opt-in Inventory key timings. The last checkpoint is CPU layout only.

use crate::bench::Figures;
use bevy::prelude::*;
use std::{collections::VecDeque, time::Duration};

const LIMIT: usize = 100;

#[derive(Debug, PartialEq)]
struct Sample {
    dispatch: Duration,
    change: Duration,
    layout: Option<Duration>,
}

#[derive(Resource, Default)]
pub(crate) struct Trace {
    recent: VecDeque<Sample>,
}

impl Trace {
    fn record(&mut self, sample: Sample) {
        self.recent.push_back(sample);
    }

    fn layout_figures(&self) -> Option<Figures> {
        None
    }
}

fn enable(app: &mut App) {
    app.init_resource::<Trace>();
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{
        inventory::Panel,
        keys::{Act, Chord},
        real_clock::TestNow,
        windows::{Shown, WindowId},
    };
    use bevy::{
        input::{
            ButtonState, InputPlugin, InputSystems,
            keyboard::{Key, KeyboardInput},
        },
        window::PrimaryWindow,
    };
    use std::time::Instant;

    const MS: fn(u64) -> Duration = Duration::from_millis;

    fn fixture() -> (App, Entity) {
        let mut app = crate::testing::app();
        enable(&mut app);
        app.add_plugins(InputPlugin)
            .insert_resource(TestNow(Instant::now()))
            .add_systems(PreUpdate, crate::keys::presses::capture.after(InputSystems))
            .add_systems(
                Update,
                (
                    |mut time: ResMut<TestNow>| time.0 += MS(7),
                    crate::windows::toggle,
                    crate::inventory::update,
                )
                    .chain(),
            )
            .add_systems(PostUpdate, |mut time: ResMut<TestNow>| time.0 += MS(24));
        // The genuine Inventory presenter sets display before it needs any rows.
        // Supply the measured size and inherited visibility explicitly here.
        let panel = app
            .world_mut()
            .spawn((
                Panel,
                Node {
                    display: Display::None,
                    ..default()
                },
                ComputedNode {
                    size: Vec2::splat(100.0),
                    ..default()
                },
                InheritedVisibility::VISIBLE,
            ))
            .id();
        (app, panel)
    }

    fn key(app: &mut App, key_code: KeyCode, state: ButtonState, repeat: bool) {
        let world = app.world_mut();
        let window = world
            .query_filtered::<Entity, With<PrimaryWindow>>()
            .single(world)
            .unwrap();
        world.write_message(KeyboardInput {
            key_code,
            logical_key: Key::Character("i".into()),
            text: None,
            repeat,
            state,
            window,
        });
    }

    #[test]
    fn inventory_dispatch_and_cpu_layout_have_separate_controlled_delays() {
        let (mut app, panel) = fixture();
        crate::keys::testing::bind(
            &mut app,
            Act::Toggle(WindowId::Inventory),
            Chord::key(KeyCode::KeyP),
        );
        key(&mut app, KeyCode::KeyP, ButtonState::Pressed, false);
        app.update();
        assert!(app.world().resource::<Shown>().is_open(WindowId::Inventory));
        assert_eq!(
            app.world().get::<Node>(panel).unwrap().display,
            Display::Flex
        );
        let trace = app.world().resource::<Trace>();
        assert_eq!(trace.recent.len(), 1);
        assert_eq!(
            trace.recent[0],
            Sample {
                dispatch: MS(7),
                change: MS(7),
                layout: Some(MS(31))
            }
        );
        key(&mut app, KeyCode::KeyP, ButtonState::Released, false);
        app.update();
        key(&mut app, KeyCode::KeyP, ButtonState::Pressed, false);
        app.update();
        assert_eq!(
            app.world().get::<Node>(panel).unwrap().display,
            Display::None
        );
        let trace = app.world().resource::<Trace>();
        assert_eq!(trace.recent.len(), 2);
        assert_eq!(trace.recent[1].layout, Some(MS(31)));
    }

    #[test]
    fn missing_measurement_is_not_a_zero_or_a_later_frame() {
        let (mut app, panel) = fixture();
        app.world_mut().get_mut::<ComputedNode>(panel).unwrap().size = Vec2::ZERO;
        key(&mut app, KeyCode::KeyI, ButtonState::Pressed, false);
        app.update();
        app.world_mut().get_mut::<ComputedNode>(panel).unwrap().size = Vec2::splat(100.0);
        app.update();
        let trace = app.world().resource::<Trace>();
        assert_eq!(trace.recent.len(), 1);
        assert_eq!(trace.recent[0].layout, None);
        assert!(trace.layout_figures().is_none());
    }

    #[test]
    fn repeats_unfocused_and_synthetic_key_state_cannot_supply_a_native_edge() {
        let (mut app, _) = fixture();
        key(&mut app, KeyCode::KeyI, ButtonState::Pressed, true);
        app.update();
        key(&mut app, KeyCode::KeyI, ButtonState::Released, false);
        app.update();
        let world = app.world_mut();
        world
            .query::<&mut Window>()
            .single_mut(world)
            .unwrap()
            .focused = false;
        key(&mut app, KeyCode::KeyI, ButtonState::Pressed, false);
        app.update();
        let world = app.world_mut();
        world
            .query::<&mut Window>()
            .single_mut(world)
            .unwrap()
            .focused = true;
        let open = world.resource::<Shown>().is_open(WindowId::Inventory);
        app.add_systems(
            PreUpdate,
            (|mut keys: ResMut<ButtonInput<KeyCode>>| {
                keys.reset_all();
                keys.press(KeyCode::KeyI);
            })
            .after(InputSystems),
        );
        app.update();
        assert_ne!(
            app.world().resource::<Shown>().is_open(WindowId::Inventory),
            open
        );
        assert!(app.world().resource::<Trace>().recent.is_empty());
    }

    #[test]
    fn nearest_ranks_cover_only_the_last_hundred_toggles() {
        let mut trace = Trace::default();
        for delay in (1..=101).rev() {
            trace.record(Sample {
                dispatch: MS(1),
                change: MS(2),
                layout: Some(MS(delay + 2)),
            });
        }
        let stats = trace.layout_figures().unwrap();
        assert_eq!(stats.frames, LIMIT);
        for (actual, wanted) in [
            (stats.p50_ms, 52.),
            (stats.p95_ms, 97.),
            (stats.p99_ms, 101.),
            (stats.max_ms, 102.),
        ] {
            assert!((actual - wanted).abs() < 1e-9);
        }
    }
}
