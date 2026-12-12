//! Parser -> executor -> scoped gesture -> shared wheel -> preview UI consumer.
use super::world_input::{fixture as world_fixture, frame};
use super::*;

fn choice(slot: u8, name: &str) -> eq_client_core::CharacterChoice {
    eq_client_core::CharacterChoice {
        slot,
        name: name.into(),
        level: Some(1),
        zone_id: Some(4),
        look: Some(eq_client_core::CharacterLook::default()),
    }
}

fn fixture(steps: Vec<Step>) -> (App, Entity) {
    let (mut app, _, camera) = world_fixture(steps);
    let key = {
        let mut online = app.world_mut().resource_mut::<crate::online::OnlineState>();
        online.selection = Some(crate::character_select::Selection::new(
            7,
            vec![choice(2, "First"), choice(3, "Other")],
        ));
        crate::select_preview::current_listed(&online).unwrap()
    };
    app.insert_resource(crate::select_preview::Preview::for_tests(key, 25.0));
    app.add_systems(
        Update,
        crate::select_preview::turn.in_set(crate::Stage::Scene),
    );
    app.add_systems(
        Update,
        crate::select_preview::orbit_input
            .in_set(crate::Stage::Present)
            .before(crate::orbit_camera),
    );
    (app, camera)
}

#[test]
fn preview_wheel_parsed_action_reaches_the_ui_consumer_once_and_obeys_its_option() {
    for enabled in [false, true] {
        let steps = parse::parse("wheel(\"preview\", 1)\nwait(100)", Path::new(".")).unwrap();
        let (mut app, camera) = fixture(steps);
        app.world_mut()
            .resource_mut::<crate::options::OptionsState>()
            .options
            .wheel_zoom = enabled;
        frame(&mut app, 0);
        let expected = if enabled {
            25.0 * (-0.12_f32).exp()
        } else {
            25.0
        };
        assert!(
            (app.world()
                .get::<crate::OrbitCamera>(camera)
                .unwrap()
                .radius
                - expected)
                .abs()
                < 1e-4
        );
        assert!(
            !app.world()
                .get::<crate::OrbitCamera>(camera)
                .unwrap()
                .is_first_person()
        );
        for ms in [10, 20, 30] {
            frame(&mut app, ms);
        }
        assert!(
            (app.world()
                .get::<crate::OrbitCamera>(camera)
                .unwrap()
                .radius
                - expected)
                .abs()
                < 1e-4
        );
        assert_eq!(
            app.world()
                .resource::<crate::online::OnlineState>()
                .selection
                .as_ref()
                .unwrap()
                .chosen(),
            Some(2)
        );
        assert!(!app.world().resource::<crate::camera::MouseLook>().held);
    }
}

#[test]
fn preview_wheel_public_background_ownership_needs_no_focus_or_world_admission() {
    for focused in [false, true] {
        let steps = parse::parse("wheel(\"preview\", 1)\nwait(100)", Path::new(".")).unwrap();
        let (mut app, camera) = fixture(steps);
        app.world_mut().resource_mut::<Script>().offline = false;
        app.world_mut().resource_mut::<Script>().local = false;
        app.world_mut()
            .resource_mut::<crate::online::OnlineState>()
            .enabled = true;
        let mut windows = app.world_mut().query::<&mut Window>();
        windows.single_mut(app.world_mut()).unwrap().focused = focused;
        frame(&mut app, 0);
        // Background ownership explicitly works without native window focus,
        // including public-session models; it still uses preview UI routing.
        let expected = 25.0 * (-0.12_f32).exp();
        assert!(
            (app.world()
                .get::<crate::OrbitCamera>(camera)
                .unwrap()
                .radius
                - expected)
                .abs()
                < 1e-4
        );
        assert!(
            app.world()
                .resource::<crate::online::OnlineState>()
                .world()
                .session_id()
                .is_none()
        );
    }
}

#[test]
fn preview_wheel_rejects_full_ui_cover_and_world_wheel_keeps_its_world_requirement() {
    for covered in [false, true] {
        let step = if covered {
            Step::PreviewWheel(64.0)
        } else {
            Step::WorldWheel(64.0)
        };
        let (mut app, camera) = fixture(vec![step]);
        if covered {
            app.world_mut().spawn((
                crate::windows::Frame::default(),
                ComputedNode {
                    size: Vec2::splat(100_000.0),
                    ..default()
                },
                UiGlobalTransform::default(),
            ));
        }
        frame(&mut app, 0);
        frame(&mut app, 10);
        assert_eq!(app.world().resource::<RunStatus>().phase(), Phase::Failed);
        assert_eq!(
            app.world()
                .get::<crate::OrbitCamera>(camera)
                .unwrap()
                .radius,
            25.0
        );
        assert!(!app.world().resource::<WorldInput>().active);
    }
}

#[test]
fn preview_wheel_is_withdrawn_on_same_frame_highlight_list_or_connection_replacement() {
    for boundary in 0..3 {
        let (mut app, camera) = fixture(vec![Step::PreviewWheel(64.0)]);
        app.add_systems(
            Update,
            (move |mut online: ResMut<crate::online::OnlineState>| match boundary {
                0 => {
                    assert!(online.selection.as_mut().unwrap().choose_exact("Other"));
                }
                1 => {
                    online.selection = Some(crate::character_select::Selection::new(
                        8,
                        vec![choice(2, "First")],
                    ));
                }
                _ => online.connection_revision += 1,
            })
            .in_set(crate::Stage::Receive)
            .before(guard_scope),
        );
        frame(&mut app, 0);
        assert_eq!(app.world().resource::<RunStatus>().phase(), Phase::Failed);
        assert_eq!(
            app.world()
                .get::<crate::OrbitCamera>(camera)
                .unwrap()
                .radius,
            25.0
        );
        assert!(!app.world().resource::<WorldInput>().active);
    }
}

#[derive(Component)]
struct Cover;

#[test]
fn preview_wheel_rechecks_ui_that_appears_after_the_executor_hit_test() {
    let (mut app, camera) = fixture(vec![Step::PreviewWheel(64.0)]);
    app.world_mut().spawn((
        Cover,
        crate::windows::Frame::default(),
        ComputedNode {
            size: Vec2::splat(100_000.0),
            ..default()
        },
        UiGlobalTransform::default(),
        InheritedVisibility::HIDDEN,
    ));
    app.add_systems(
        Update,
        (|mut panels: Query<&mut InheritedVisibility, With<Cover>>| {
            for mut panel in &mut panels {
                *panel = InheritedVisibility::VISIBLE;
            }
        })
        .in_set(crate::Stage::Receive)
        .before(guard_scope),
    );
    frame(&mut app, 0);
    assert_eq!(
        app.world()
            .get::<crate::OrbitCamera>(camera)
            .unwrap()
            .radius,
        25.0
    );
}

#[test]
fn preview_wheel_cannot_be_reused_by_the_world_camera_after_scene_replacement() {
    let (mut app, camera) = fixture(vec![Step::PreviewWheel(64.0)]);
    app.add_systems(
        Update,
        (|mut online: ResMut<crate::online::OnlineState>,
          mut preview: ResMut<crate::select_preview::Preview>| {
            online.selection = None;
            *preview = crate::select_preview::Preview::default();
        })
        .in_set(crate::Stage::Present)
        .after(crate::script::world_input)
        .before(crate::select_preview::orbit_input),
    );
    frame(&mut app, 0);
    assert!(
        !app.world()
            .get::<crate::OrbitCamera>(camera)
            .unwrap()
            .is_first_person()
    );
    assert_eq!(
        app.world()
            .get::<crate::OrbitCamera>(camera)
            .unwrap()
            .radius,
        25.0
    );
}
