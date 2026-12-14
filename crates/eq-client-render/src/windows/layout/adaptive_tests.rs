//! Measured position intent and full-window launcher controls; no game or GPU.
use super::super::{WindowId, menu, pointer::PointerUi};
use super::*;
use bevy::{
    app::{HierarchyPropagatePlugin, PropagateSet, TaskPoolPlugin},
    camera::{ComputedCameraValues, RenderTargetInfo},
    ecs::system::RunSystemOnce,
    ui::{
        ComputedStackIndex, ui_layout_system, ui_surface::UiSurface,
        update::propagate_ui_target_cameras,
    },
    window::PrimaryWindow,
};

struct Scene {
    app: App,
    window: Entity,
    camera: Entity,
    launcher: Entity,
}

impl Scene {
    fn new() -> Self {
        let mut app = crate::testing::app();
        let world = app.world_mut();
        let window = world
            .query_filtered::<Entity, With<PrimaryWindow>>()
            .single(world)
            .unwrap();
        world.get_mut::<Window>(window).unwrap().resolution =
            bevy::window::WindowResolution::new(1000, 900).with_scale_factor_override(1.0);
        world.run_system_once(menu::spawn).unwrap();
        let launcher = world
            .query_filtered::<Entity, With<menu::Launcher>>()
            .single(world)
            .unwrap();
        world
            .entity_mut(launcher)
            .insert((InheritedVisibility::VISIBLE, ComputedStackIndex(99)));
        app.add_plugins(TaskPoolPlugin::default())
            .add_plugins(HierarchyPropagatePlugin::<ComputedUiTargetCamera>::new(
                PostUpdate,
            ))
            .add_plugins(HierarchyPropagatePlugin::<ComputedUiRenderTargetInfo>::new(
                PostUpdate,
            ))
            .init_resource::<UiSurface>()
            .init_resource::<bevy::text::TextPipeline>()
            .init_resource::<bevy::text::FontCx>()
            .init_resource::<bevy::text::ScaleCx>()
            .insert_resource(UiScale(1.0))
            .add_systems(
                PostUpdate,
                (
                    propagate_ui_target_cameras,
                    ui_layout_system.in_set(bevy::ui::UiSystems::Layout),
                )
                    .chain(),
            )
            .configure_sets(
                PostUpdate,
                PropagateSet::<ComputedUiTargetCamera>::default()
                    .after(propagate_ui_target_cameras)
                    .before(ui_layout_system),
            )
            .configure_sets(
                PostUpdate,
                PropagateSet::<ComputedUiRenderTargetInfo>::default()
                    .after(propagate_ui_target_cameras)
                    .before(ui_layout_system),
            )
            .add_systems(PostUpdate, remember.before(ui_layout_system))
            .add_systems(PostUpdate, constrain.after(ui_layout_system));
        let camera = app
            .world_mut()
            .spawn((
                Camera2d,
                Camera {
                    computed: ComputedCameraValues {
                        target_info: Some(RenderTargetInfo {
                            physical_size: UVec2::new(1000, 900),
                            scale_factor: 1.0,
                        }),
                        ..default()
                    },
                    ..default()
                },
            ))
            .id();
        Self {
            app,
            window,
            camera,
            launcher,
        }
    }

    fn panel(&mut self, id: WindowId, position: Vec2, size: Vec2, placed: bool) -> Entity {
        let entity = self
            .app
            .world_mut()
            .spawn((
                Node {
                    position_type: PositionType::Absolute,
                    left: px(position.x),
                    top: px(position.y),
                    width: px(size.x),
                    height: px(size.y),
                    ..default()
                },
                Frame {
                    placed,
                    ..default()
                },
                id,
                InheritedVisibility::VISIBLE,
                ComputedStackIndex(100),
            ))
            .id();
        self.app
            .world_mut()
            .entity_mut(entity)
            .insert((LayoutKey(id), DragHandle(entity)));
        entity
    }

    fn settle(&mut self) {
        for _ in 0..5 {
            self.app.update();
        }
    }

    fn resize(&mut self, size: UVec2) {
        self.app
            .world_mut()
            .get_mut::<Window>(self.window)
            .unwrap()
            .resolution
            .set_physical_resolution(size.x, size.y);
        // Feed the full physical target to Bevy's real CPU UI layout. This
        // fixture does not claim to exercise OS window events or GPU surfaces.
        self.app
            .world_mut()
            .get_mut::<Camera>(self.camera)
            .unwrap()
            .computed
            .target_info
            .as_mut()
            .unwrap()
            .physical_size = size;
        self.settle();
    }

    fn rect(&self, entity: Entity) -> Rect {
        let world = self.app.world();
        Rect::from_center_size(
            world.get::<UiGlobalTransform>(entity).unwrap().translation,
            world.get::<ComputedNode>(entity).unwrap().size(),
        )
    }

    fn hit(&mut self, point: Vec2) -> Option<Entity> {
        self.app
            .world_mut()
            .run_system_once(move |ui: PointerUi| ui.top_at(point))
            .unwrap()
    }
}

#[test]
fn ui_scale_round_trip_restores_canonical_positions_without_rebuilding_frames() {
    let mut scene = Scene::new();
    let chat = scene.panel(
        WindowId::Chat,
        Vec2::new(500.0, 650.0),
        Vec2::new(421.0, 200.0),
        false,
    );
    scene.settle();
    let original = scene.rect(chat);
    for scale in [1.5, 0.75, 1.0] {
        scene.app.world_mut().resource_mut::<UiScale>().0 = scale;
        scene.settle();
    }
    assert_eq!(scene.rect(chat), original);
    assert!(!scene.app.world().get::<Frame>(chat).unwrap().placed());
}

#[test]
fn temporary_fit_never_replaces_a_saved_explicit_position() {
    let mut scene = Scene::new();
    let chat = scene.panel(
        WindowId::Chat,
        Vec2::new(500.0, 650.0),
        Vec2::new(421.0, 200.0),
        true,
    );
    scene.settle();
    scene.app.world_mut().resource_mut::<UiScale>().0 = 1.5;
    scene.settle();
    let saved = scene.app.world().resource::<Layouts>().0[&WindowId::Chat];
    assert_eq!(saved.edges, [px(500), px(650), Val::Auto, Val::Auto]);
    scene.app.world_mut().resource_mut::<UiScale>().0 = 1.0;
    scene.settle();
    assert_eq!(scene.rect(chat).min, Vec2::new(500.0, 650.0));
}

#[test]
fn full_window_launcher_resize_distinguishes_actual_bounds_from_occlusion() {
    let mut scene = Scene::new();
    let cover = scene.panel(
        WindowId::Target,
        Vec2::new(850.0, 760.0),
        Vec2::new(150.0, 140.0),
        true,
    );
    scene.settle();
    scene.resize(UVec2::new(800, 600));
    let eq = scene.rect(scene.launcher);
    assert_eq!(
        eq,
        Rect::from_corners(Vec2::new(746.0, 546.0), Vec2::new(788.0, 588.0))
    );
    // A reachable clamped frame can cover EQ: absence alone is not evidence
    // that the launcher failed to follow the resized full-window target.
    assert_eq!(scene.hit(eq.center()), Some(cover));
    scene
        .app
        .world_mut()
        .get_mut::<Node>(cover)
        .unwrap()
        .display = Display::None;
    scene.settle();
    assert_eq!(scene.hit(eq.center()), Some(scene.launcher));
}
