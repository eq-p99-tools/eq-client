use super::*;
use crate::controls_base::{Button, Interaction};
use crate::login::testing as logins;
use bevy::ecs::system::RunSystemOnce;
use eq_client_assets::{MaterialMode, ZoneAsset, ZonePrimitive};
use eq_client_movement::PlayerBody;
use eq_client_state::online::testing as session;
use std::time::Duration;

const FIELD: f32 = 2000.0;
/// A spot in the middle of it.
const MIDDLE: Spot = Spot {
    zone: "field",
    at: [0.0; 3],
    bearing: 0.0,
    pitch: 0.2,
    ..SPOTS[0]
};

const LOOKS: StagedZone = StagedZone {
    sky: MIDDLE.sky,
    clip: MIDDLE.clip,
};

impl LoginScene {
    /// Hold a real read until the login test supplies a completed scene.
    pub(crate) fn pending_for_tests(app: &mut App) -> impl FnOnce(&mut App) + use<> {
        let sender = reading(app);
        move |app| {
            sender.send(Ok(loaded(app))).ok().unwrap();
            until(app, "shown", Self::shown);
        }
    }

    pub(crate) fn late_for_tests(app: &mut App) -> impl FnOnce(&mut App) + use<> {
        let sender = reading(app);
        let stop = Arc::clone(&live(app).stop);
        move |app| {
            let _ = sender.send(Ok(loaded(app)));
            let scene = live(app);
            assert!(!scene.loading.pending(Some(scene.job)));
            assert!(stop.load(Ordering::Relaxed));
        }
    }

    pub(crate) fn fail_read_for_tests(app: &mut App) {
        let send = reading(app);
        send.send(Err("no zone".to_owned())).ok().unwrap();
        until(app, "failed login scene", |live| {
            live.given_up && live.lake()
        });
    }

    /// The read fails while a login the launch began is still under way.
    pub(crate) fn fail_read_for_launch_tests(app: &mut App) {
        let send = reading(app);
        send.send(Err("no zone".to_owned())).ok().unwrap();
        until(app, "failed login scene", |live| live.given_up);
        assert!(live(app).holds_launch() && live(app).opening());
    }

    pub(crate) fn opening_for_tests() -> Self {
        Self {
            wanted: true,
            phase: Phase::Opening(0, None),
            ..default()
        }
    }

    /// A scene on screen, or none, for the login screens' own tests.
    pub(crate) fn for_tests(shown: bool) -> Self {
        if !shown {
            return Self::default();
        }
        let ground = CollisionWorld::new(field().collision).unwrap();
        let size = Size {
            hunter: 6.0,
            quarry: 6.0,
            across: 3.0,
            behind: 0.0,
        };
        Self {
            phase: Phase::Shown(Box::new(Stage {
                chase: Chase::new(&ground, &MIDDLE, 1, size, Clear::default())
                    .expect("room to run"),
                hunter: Entity::PLACEHOLDER,
                quarry: Entity::PLACEHOLDER,
                feet: [3.0; 2],
                hunter_height: size.hunter,
                hunter_race: 1,
                creature: 0,
                zone: "field".to_owned(),
                looks: LOOKS,
                over: false,
                refused: 0,
                next: Background::default(),
                asked: false,
                ready: None,
            })),
            ..Self::default()
        }
    }
}

/// A level field with room to run.
fn field() -> ZoneAsset {
    let corners = [
        [-FIELD, 0.0, -FIELD],
        [-FIELD, 0.0, FIELD],
        [FIELD, 0.0, FIELD],
        [FIELD, 0.0, -FIELD],
    ];
    let faces = [[0, 1, 2], [0, 2, 3]];
    ZoneAsset {
        short_name: "field".to_owned(),
        primitives: vec![ZonePrimitive {
            positions: corners.to_vec(),
            normals: vec![[0.0, 1.0, 0.0]; 4],
            texture_coordinates: Vec::new(),
            indices: vec![0, 1, 2, 0, 2, 3],
            texture: None,
            material_mode: MaterialMode::Opaque,
            light: Vec::new(),
        }],
        collision: faces
            .map(|face| face.map(|corner: usize| corners[corner]))
            .to_vec(),
        ..ZoneAsset::default()
    }
}

fn actor() -> CharacterAsset {
    CharacterAsset::testing_animations(&["L01", "L02"])
}

/// A creature read as the background job reads one.
fn cast(app: &mut App, creature: usize) -> Cast {
    app.world_mut()
        .run_system_once(move |scene: Scene| {
            let mut staged = scene.stage();
            let model = character::prepare(actor(), &mut staged).unwrap();
            Cast {
                creature,
                model,
                scale: 1.0,
                across: 3.0,
                behind: 0.0,
                staged: Some(staged),
            }
        })
        .unwrap()
}

/// What a load brings, without an installation.
fn loaded(app: &mut App) -> Loaded {
    app.world_mut()
        .run_system_once(|scene: Scene| {
            let mut staged = scene.stage();
            let model = character::prepare(actor(), &mut staged).unwrap();
            let mut entry = zone::Entry {
                zone: field(),
                character: Some(actor()),
                placed: Transform::default(),
                body: PlayerBody {
                    feet_offset: 3.0,
                    height: 6.0,
                    size: 6.0,
                },
                native_head: None,
                native_body: None,
                scale: 1.0,
                zone_scale: eq_client_assets::scale::ZoneScale::default(),
            }
            .prepare(zone::Preparing::default(), staged);
            entry.stand(None);
            let chase = Chase::new(
                entry.collision.0.as_ref().unwrap(),
                &MIDDLE,
                1,
                Size {
                    hunter: 6.0,
                    quarry: 6.0,
                    across: 3.0,
                    behind: 0.0,
                },
                Clear::default(),
            )
            .expect("a field has room to run");
            Loaded {
                entry,
                look: Hunter::from(stranger(1)).look,
                chase,
                cast: Cast {
                    creature: 0,
                    model,
                    scale: 1.0,
                    across: 3.0,
                    behind: 0.0,
                    staged: None,
                },
                zone: "field".to_owned(),
                looks: LOOKS,
            }
        })
        .unwrap()
}

/// The login screen up, with the scene's own systems.
fn login() -> App {
    let mut app = crate::testing::app();
    // The stores drop what nothing holds any more, as the client's do.
    app.add_plugins((bevy::app::TaskPoolPlugin::default(), AssetPlugin::default()))
        .init_asset::<Image>()
        .init_resource::<StagedSky>()
        .init_asset::<Mesh>()
        .init_asset::<StandardMaterial>()
        .init_asset::<bevy::mesh::skinning::SkinnedMeshInverseBindposes>();
    app.insert_resource(OnlineState::new(true))
        .add_systems(Update, (run, play).chain());
    app.world_mut().spawn((
        crate::OrbitCamera {
            focus: Vec3::ZERO,
            radius: 40.0,
            yaw: 0.0,
            pitch: 0.0,
            pulled: None,
            view: default(),
            look: 0.0,
        },
        Projection::default(),
        Transform::default(),
    ));
    app.world_mut().resource_mut::<LoginScene>().wanted = true;
    app
}

/// A login screen whose scene is being read; the read ends when it is sent.
fn reading(app: &mut App) -> futures_channel::oneshot::Sender<Result<Loaded, String>> {
    let (send, read) = futures_channel::oneshot::channel();
    let mut live = app.world_mut().resource_mut::<LoginScene>();
    live.phase = Phase::Loading;
    live.job += 1;
    let job = live.job;
    // A slow scene can wait for many frames. Leave the worker free to
    // answer other reads even when Bevy has only one thread in the pool.
    live.loading.stage_future(job, async move {
        read.await.unwrap_or_else(|_| Err("dropped".to_owned()))
    });
    send
}

// The headless fixture runs no wardrobe. Supply its completed look explicitly.
fn dress_fixture(app: &mut App) {
    let world = app.world_mut();
    for (mut actor, look) in world
        .query::<(&mut AnimatedCharacter, &Look)>()
        .iter_mut(world)
    {
        actor.dressed = Some((look.appearance, true));
    }
}

fn frame(app: &mut App, seconds: f32) {
    let step = Duration::from_secs_f32(seconds);
    app.world_mut().resource_mut::<Time>().advance_by(step);
    app.world_mut()
        .resource_mut::<Time<Real>>()
        .advance_by(step);
    app.update();
}

fn live(app: &App) -> &LoginScene {
    app.world().resource::<LoginScene>()
}

/// Both layers start fading together. A cover left over on a later screen counts too.
fn title_alpha(app: &mut App) -> Option<(f32, f32)> {
    let mut pictures = app.world_mut().query::<(&Name, &ImageNode)>();
    let mut alpha = |name: &str| {
        let mut found = pictures
            .iter(app.world())
            .filter(|(id, _)| id.as_str() == name);
        let alpha = found.next().map(|(_, image)| image.color.alpha());
        assert!(found.next().is_none());
        alpha
    };
    let logo = alpha("Marginal Advantage logo");
    let background = alpha("Login loading background");
    assert_eq!(logo.is_some(), background.is_some());
    logo.zip(background)
}

fn covered_login() -> App {
    let mut app = login();
    app.insert_resource(login_front()).add_systems(
        Update,
        (login::read_look, login::login_screen)
            .chain()
            .after(run)
            .before(play),
    );
    app
}

fn login_front() -> FrontEnd {
    FrontEnd::new(Box::new(logins::Fake {
        servers: vec![logins::server("Example", "remembered")],
        heard: default(),
    }))
}

/// Finish the load without running a background job or advancing either clock.
fn ready_on_the_next_frame(app: &mut App) {
    let mut data = Some(loaded(app));
    let stage = app
        .world_mut()
        .run_system_once(
            move |mut commands: Commands, mut online: ResMut<OnlineState>, mut scene: Scene| {
                raise(&mut commands, data.take().unwrap(), &mut online, &mut scene)
            },
        )
        .unwrap();
    dress_fixture(app);
    app.world_mut().resource_mut::<LoginScene>().phase = Phase::Dressing(
        Dressing {
            frames: 6,
            built: BUILT_FRAMES - 1,
        },
        Box::new(stage),
    );
}

#[test]
fn the_idle_cover_gets_a_full_second_after_its_first_frame_before_the_fade() {
    let mut app = covered_login();
    for _ in 0..2 {
        // Neither startup nor time spent preparing the first frame counts.
        frame(&mut app, 2.0);
        assert_eq!(title_alpha(&mut app), Some((1.0, 1.0)));
        ready_on_the_next_frame(&mut app);
        frame(&mut app, 2.0);
        for seconds in [0.0, 0.625, 0.25, 0.124] {
            frame(&mut app, seconds);
            assert_eq!(title_alpha(&mut app), Some((1.0, 1.0)));
            assert!(!live(&app).settled());
        }
        frame(&mut app, 0.002);
        assert!(live(&app).shown());
        assert_eq!(title_alpha(&mut app), Some((1.0, 1.0)));
        frame(&mut app, 0.1);
        let (logo, background) = title_alpha(&mut app).unwrap();
        assert!(0.0 < logo && (logo - background).abs() < f32::EPSILON && background < 1.0);
        app.insert_resource(logins::past_login());
        app.world_mut().resource_mut::<LoginScene>().wanted = false;
        frame(&mut app, 0.01);
        assert_eq!(title_alpha(&mut app), None);
        app.insert_resource(login_front());
        app.world_mut().resource_mut::<LoginScene>().wanted = true;
    }
}

#[test]
fn a_script_with_a_live_scene_gets_the_same_second_of_art() {
    let mut app = covered_login();
    app.world_mut().resource_mut::<ViewerSettings>().0.script =
        Some(crate::script::Program::parse("login()\n", Path::new(".")).unwrap());
    frame(&mut app, 0.01);
    assert_eq!(title_alpha(&mut app), Some((1.0, 1.0)));
    ready_on_the_next_frame(&mut app);
    frame(&mut app, 0.01);
    assert!(!live(&app).shown());
    frame(&mut app, 1.0);
    assert!(live(&app).shown());
    frame(&mut app, 0.01);
    assert!(title_alpha(&mut app).unwrap().1 < 1.0);
}

#[test]
fn a_long_frame_cannot_skip_the_logo_or_landscape_fade() {
    let mut app = covered_login();
    frame(&mut app, 0.01);
    frame(&mut app, 0.01);
    ready_on_the_next_frame(&mut app);
    frame(&mut app, 1.1);
    assert!(live(&app).shown());
    frame(&mut app, 2.0);
    let (logo, background) = title_alpha(&mut app).unwrap();
    assert!(0.0 < logo && (logo - background).abs() < f32::EPSILON && background < 1.0);
    frame(&mut app, 1.0);
    let (next_logo, next_background) = title_alpha(&mut app).unwrap();
    assert!(0.0 < next_logo && next_logo < logo);
    assert!(0.0 < next_background && next_background < background);
}

/// Use Bevy focus and visibility propagation, supplying just the button's
/// rectangle and stack slot in place of a full layout.
fn game_button(app: &mut App) -> (Entity, Entity) {
    use bevy::{
        app::{HierarchyPropagatePlugin, PropagateSet},
        camera::{RenderTarget, visibility::VisibilityPlugin},
        ui::{UiStack, ui_focus_system, update::propagate_ui_target_cameras},
    };
    app.init_resource::<crate::select_preview::Preview>()
        .init_resource::<bevy::input::touch::Touches>()
        .init_resource::<UiScale>()
        .add_plugins(VisibilityPlugin)
        .add_plugins(HierarchyPropagatePlugin::<ComputedUiTargetCamera>::new(
            PostUpdate,
        ))
        .add_plugins(HierarchyPropagatePlugin::<ComputedUiRenderTargetInfo>::new(
            PostUpdate,
        ))
        .add_systems(PreUpdate, ui_focus_system.before(crate::clicks::track))
        .add_systems(
            Update,
            crate::select_preview::veil
                .after(login::login_screen)
                .before(play),
        )
        .add_systems(
            PostUpdate,
            propagate_ui_target_cameras
                .before(PropagateSet::<ComputedUiTargetCamera>::default())
                .before(PropagateSet::<ComputedUiRenderTargetInfo>::default()),
        );
    let world = app.world_mut();
    world.spawn((
        Camera2d,
        Camera::default(),
        RenderTarget::default(),
        IsDefaultUiCamera,
    ));
    let hud = world.spawn((Node::default(), GlobalZIndex(10))).id();
    let centre = Vec2::new(24.0, 80.0);
    let button = world
        .spawn((
            ChildOf(hud),
            Button,
            ComputedNode {
                size: Vec2::splat(32.0),
                inverse_scale_factor: 1.0,
                ..default()
            },
            UiGlobalTransform::from_translation(centre),
        ))
        .id();
    world.insert_resource(UiStack {
        partition: std::iter::once(0..1).collect(),
        uinodes: vec![button],
    });
    world
        .query::<&mut Window>()
        .single_mut(world)
        .unwrap()
        .set_physical_cursor_position(Some(centre.as_dvec2()));
    (hud, button)
}

fn assert_still_lake_blocks_game_button(app: &mut App, hud: Entity, button: Entity) {
    assert!(live(app).lake());
    assert_eq!(title_alpha(app), Some((1.0, 1.0)));
    assert_eq!(
        app.world().get::<Visibility>(hud),
        Some(&Visibility::Hidden)
    );
    frame(app, 0.01);
    assert_eq!(
        app.world().get::<Interaction>(button),
        Some(&Interaction::None)
    );
    app.world_mut()
        .resource_mut::<ButtonInput<MouseButton>>()
        .press(MouseButton::Left);
    frame(app, 0.01);
    assert_eq!(
        app.world().get::<Interaction>(button),
        Some(&Interaction::None)
    );
    app.world_mut()
        .resource_mut::<ButtonInput<MouseButton>>()
        .reset_all();
}

#[test]
fn turning_off_the_live_scene_still_keeps_game_windows_out_of_reach() {
    let mut app = covered_login();
    turn(&mut app, false);
    let (hud, button) = game_button(&mut app);
    frame(&mut app, 0.01);
    assert_still_lake_blocks_game_button(&mut app, hud, button);
}

#[test]
fn the_opening_painting_keeps_the_pointer_off_game_windows_even_after_the_scene_fails() {
    let mut app = covered_login();
    let (hud, button) = game_button(&mut app);
    let closed = app
        .world_mut()
        .spawn((Node::default(), Visibility::Hidden))
        .id();
    frame(&mut app, 0.01);
    assert_eq!(title_alpha(&mut app), Some((1.0, 1.0)));
    assert!(live(&app).opening());
    let interaction = |app: &App| *app.world().get::<Interaction>(button).unwrap();
    frame(&mut app, 0.01);
    assert_eq!(interaction(&app), Interaction::None);
    let read = reading(&mut app);
    app.world_mut()
        .resource_mut::<ButtonInput<MouseButton>>()
        .press(MouseButton::Left);
    frame(&mut app, 0.01);
    assert_eq!(interaction(&app), Interaction::None);
    assert_eq!(
        app.world().get::<Visibility>(hud),
        Some(&Visibility::Hidden)
    );
    app.world_mut()
        .resource_mut::<ButtonInput<MouseButton>>()
        .reset_all();
    read.send(Err("no zone".to_owned())).ok().unwrap();
    until(&mut app, "still lake", LoginScene::settled);
    assert_still_lake_blocks_game_button(&mut app, hud, button);
    app.insert_resource(logins::past_login());
    app.world_mut().resource_mut::<LoginScene>().wanted = false;
    frame(&mut app, 0.01);
    assert_eq!(title_alpha(&mut app), None);
    assert_eq!(
        app.world().get::<Visibility>(hud),
        Some(&Visibility::Inherited)
    );
    assert_eq!(
        app.world().get::<Visibility>(closed),
        Some(&Visibility::Hidden)
    );
    // This harness has no form over the HUD after the cover leaves. Prove
    // that the same pointer and geometry really reach the restored button.
    frame(&mut app, 0.01);
    assert_eq!(interaction(&app), Interaction::Hovered);
    app.world_mut()
        .resource_mut::<ButtonInput<MouseButton>>()
        .press(MouseButton::Left);
    frame(&mut app, 0.01);
    assert_eq!(interaction(&app), Interaction::Pressed);
}

#[test]
fn an_online_start_keeps_the_minimum_cover_and_only_the_hud_is_veiled() {
    let mut app = covered_login();
    let mut fake = logins::Fake {
        servers: vec![logins::server("Example", "remembered")],
        heard: default(),
    };
    let crate::Connection::Session(session) =
        crate::Logins::connect(&mut fake, 0, "actor", "test").unwrap()
    else {
        unreachable!()
    };
    let (front, _updates, _commands) = FrontEnd::launched(Box::new(fake), Some(session));
    assert!(front.running());
    app.insert_resource(front)
        .init_resource::<crate::select_preview::Preview>()
        .add_systems(
            Update,
            crate::select_preview::veil
                .after(login::login_screen)
                .before(play),
        );
    let hud = app.world_mut().spawn(Node::default()).id();
    frame(&mut app, 0.01);
    assert_eq!(title_alpha(&mut app), Some((1.0, 1.0)));
    ready_on_the_next_frame(&mut app);
    frame(&mut app, 0.01);
    assert!(!live(&app).shown());
    frame(&mut app, 1.0);
    assert!(live(&app).shown());
    frame(&mut app, 0.02);
    assert!(title_alpha(&mut app).unwrap().1 < 1.0);
    assert_eq!(
        app.world().get::<Visibility>(hud),
        Some(&Visibility::Hidden)
    );
    let mut pictures = app.world_mut().query::<(&Name, &ChildOf)>();
    for layer in ["Login loading background", "Marginal Advantage logo"] {
        let (_, parent) = pictures
            .iter(app.world())
            .find(|(name, _)| name.as_str() == layer)
            .unwrap();
        assert_ne!(
            *app.world().get::<Visibility>(parent.parent()).unwrap(),
            Visibility::Hidden,
            "{layer}"
        );
    }
}

fn cover_images(app: &mut App) -> [AssetId<Image>; 2] {
    let mut pictures = app.world_mut().query::<(&Name, &ImageNode)>();
    ["Login loading background", "Marginal Advantage logo"].map(|layer| {
        pictures
            .iter(app.world())
            .find(|(name, _)| name.as_str() == layer)
            .unwrap()
            .1
            .image
            .id()
    })
}

#[test]
fn the_cover_releases_both_images_after_the_fade_or_on_leaving_and_reads_once_per_visit() {
    let mut app = covered_login();
    frame(&mut app, 0.01);
    let first = cover_images(&mut app);
    frame(&mut app, 0.01);
    frame(&mut app, 1.1);
    ready_on_the_next_frame(&mut app);
    frame(&mut app, 0.01);
    frame(&mut app, 0.1);
    assert_eq!(cover_images(&mut app), first);
    for _ in 0..21 {
        frame(&mut app, 0.05);
    }
    let released = |app: &mut App, ids: [AssetId<Image>; 2]| {
        // Let Bevy collect images whose last strong handle has gone.
        for _ in 0..3 {
            frame(app, 0.01);
            assert_eq!(title_alpha(app), None);
        }
        let images = app.world().resource::<Assets<Image>>();
        for id in ids {
            assert!(!images.contains(id), "{id:?} was retained");
        }
    };
    released(&mut app, first);
    app.insert_resource(logins::past_login());
    app.world_mut().resource_mut::<LoginScene>().wanted = false;
    frame(&mut app, 0.01);
    app.insert_resource(login_front());
    app.world_mut().resource_mut::<LoginScene>().wanted = true;
    frame(&mut app, 0.01);
    let second = cover_images(&mut app);
    assert_ne!(first, second);
    frame(&mut app, 0.1);
    assert_eq!(cover_images(&mut app), second);
    app.insert_resource(logins::past_login());
    app.world_mut().resource_mut::<LoginScene>().wanted = false;
    released(&mut app, second);
}

#[test]
fn the_login_cover_fades_only_after_the_scene_can_show_and_resets_on_return() {
    let mut app = covered_login();
    frame(&mut app, 0.01);
    assert_eq!(title_alpha(&mut app), Some((1.0, 1.0)));
    let send = reading(&mut app);
    frame(&mut app, 3.0);
    assert_eq!(title_alpha(&mut app), Some((1.0, 1.0)));
    send.send(Ok(loaded(&mut app))).ok().unwrap();
    until(&mut app, "in place", |live| {
        matches!(live.phase, Phase::Dressing(..))
    });
    assert_eq!(title_alpha(&mut app), Some((1.0, 1.0)));
    until(&mut app, "shown", LoginScene::shown);
    assert_eq!(title_alpha(&mut app), Some((1.0, 1.0)));
    for step in [0.05, 0.05, 0.05] {
        frame(&mut app, step);
    }
    let (letters, sky) = title_alpha(&mut app).unwrap();
    assert!(
        0.0 < letters && (letters - sky).abs() < f32::EPSILON && sky < 1.0,
        "{letters}, {sky}"
    );
    for step in [0.04, 0.04, 0.03] {
        frame(&mut app, step);
    }
    let (letters, midway) = title_alpha(&mut app).unwrap();
    assert!((letters - midway).abs() < f32::EPSILON && 0.0 < midway && midway < sky);
    for step in [0.05, 0.05, 0.05, 0.04, 0.04] {
        frame(&mut app, step);
    }
    assert!(title_alpha(&mut app).unwrap().1 > 0.0);
    frame(&mut app, 0.02);
    let (logo, sky) = title_alpha(&mut app).unwrap();
    assert!((0.45..0.55).contains(&sky) && (logo - sky).abs() < f32::EPSILON);
    for _ in 0..10 {
        frame(&mut app, 0.05);
    }
    assert_eq!(title_alpha(&mut app), None);
    app.insert_resource(logins::past_login());
    app.world_mut().resource_mut::<LoginScene>().wanted = false;
    frame(&mut app, 0.01);
    assert_eq!(title_alpha(&mut app), None);
    app.insert_resource(login_front());
    app.world_mut().resource_mut::<LoginScene>().wanted = true;
    frame(&mut app, 0.01);
    assert_eq!(title_alpha(&mut app), Some((1.0, 1.0)));
    // Character select takes over even if the next read hasn't finished.
    app.insert_resource(logins::past_login());
    app.world_mut().resource_mut::<LoginScene>().wanted = false;
    frame(&mut app, 0.01);
    assert_eq!(title_alpha(&mut app), None);
}

/// Frames until `done`, giving the read's thread time.
fn until(app: &mut App, what: &str, done: impl Fn(&LoginScene) -> bool) {
    let deadline = std::time::Instant::now() + Duration::from_secs(10);
    while std::time::Instant::now() < deadline {
        if done(live(app)) {
            return;
        }
        dress_fixture(app);
        frame(app, 0.01);
        std::thread::yield_now();
    }
    panic!("never {what}");
}

#[test]
fn a_failed_login_read_finishes_while_other_scenes_are_still_waiting() {
    let mut app = login();
    let pool = bevy::tasks::AsyncComputeTaskPool::get_or_init(bevy::tasks::TaskPool::new);
    let mut held = Vec::new();
    // Keep one unanswered read per worker, just as concurrent slow login
    // tests do. An unrelated answer must still reach the login screen.
    for _ in 0..pool.thread_num() {
        let sender = reading(&mut app);
        frame(&mut app, 0.01);
        assert!(matches!(live(&app).phase, Phase::Loading));
        let mut scene = app.world_mut().resource_mut::<LoginScene>();
        held.push((sender, std::mem::take(&mut scene.loading), scene.job));
    }
    LoginScene::fail_read_for_tests(&mut app);
    for (_, reading, job) in &held {
        assert!(reading.pending(Some(*job)));
    }
}

/// The scene on screen.
fn shown() -> App {
    let mut app = login();
    let send = reading(&mut app);
    let loaded = loaded(&mut app);
    send.send(Ok(loaded)).ok().unwrap();
    until(&mut app, "shown", LoginScene::shown);
    app
}

fn count<T: Component>(app: &mut App) -> usize {
    app.world_mut()
        .query_filtered::<Entity, With<T>>()
        .iter(app.world())
        .count()
}

#[test]
fn the_picture_stays_until_the_scenes_character_is_in_place() {
    let mut app = login();
    let send = reading(&mut app);
    for _ in 0..20 {
        frame(&mut app, 0.01);
    }
    assert!(!live(&app).shown() && !live(&app).settled());
    assert_eq!(count::<Acting>(&mut app), 0);
    let loaded = loaded(&mut app);
    send.send(Ok(loaded)).ok().unwrap();
    until(&mut app, "in place", |live| {
        matches!(live.phase, Phase::Dressing(..))
    });
    // Both are there, behind the picture, for the look to dress.
    frame(&mut app, 0.01);
    assert_eq!((count::<Acting>(&mut app), live(&app).shown()), (2, false));
    until(&mut app, "shown", LoginScene::shown);
    assert_eq!(count::<crate::Player>(&mut app), 1);
}

#[test]
fn the_picture_stays_until_every_graphics_program_is_built() {
    let mut app = login();
    let programs = Programs::default();
    app.insert_resource(programs.clone());
    programs.set(3);
    let send = reading(&mut app);
    let loaded = loaded(&mut app);
    send.send(Ok(loaded)).ok().unwrap();
    until(&mut app, "in place", |live| {
        matches!(live.phase, Phase::Dressing(..))
    });
    dress_fixture(&mut app);
    // The gear alone doesn't do.
    for _ in 0..120 {
        frame(&mut app, 0.01);
        assert!(!live(&app).shown() && !live(&app).settled());
    }
    // The sky's own come a moment after the others are done.
    for waiting in [0, 0, 1] {
        programs.set(waiting);
        frame(&mut app, 0.01);
    }
    programs.set(0);
    for _ in 1..BUILT_FRAMES {
        frame(&mut app, 0.01);
        assert!(!live(&app).shown());
    }
    frame(&mut app, 0.01);
    assert!(live(&app).shown());
}

#[test]
fn a_frame_budget_never_lets_an_incomplete_scene_show() {
    for (dressed, missing) in [(true, 1), (false, 0)] {
        let mut dressing = Dressing::default();
        for _ in 0..1200 {
            assert!(!dressing.frame(dressed, missing));
        }
        for _ in 1..BUILT_FRAMES {
            assert!(!dressing.frame(true, 0));
        }
        assert!(dressing.frame(true, 0));
    }
}

#[test]
fn the_form_can_request_one_more_program_before_the_painting_fades() {
    let mut app = covered_login();
    let programs = Programs::default();
    app.insert_resource(programs.clone());
    frame(&mut app, 0.01);
    painting_frames(&mut app, 0);
    frame(&mut app, 0.01);
    ready_on_the_next_frame(&mut app);
    painting_frames(&mut app, 1000);
    frame(&mut app, 1.1);
    assert!(live(&app).shown());
    // On Vulkan we saw a new pipeline two frames after the form was created.
    for pending in [0, 1, 1, 0, 0, 1] {
        programs.set(pending);
        frame(&mut app, 0.01);
        assert_eq!(title_alpha(&mut app), Some((1.0, 1.0)));
    }
    programs.set(0);
    for _ in 1..BUILT_FRAMES {
        frame(&mut app, 0.01);
        assert_eq!(title_alpha(&mut app), Some((1.0, 1.0)));
    }
    frame(&mut app, 0.01);
    assert!(title_alpha(&mut app).unwrap().0 < 1.0);
}

#[test]
fn a_stalled_first_draw_also_leaves_the_lake_at_the_deadline() {
    let mut app = covered_login();
    let programs = Programs::default();
    app.insert_resource(programs.clone());
    frame(&mut app, 0.01);
    painting_frames(&mut app, 0);
    frame(&mut app, 0.01);
    ready_on_the_next_frame(&mut app);
    painting_frames(&mut app, 1000);
    frame(&mut app, 1.0);
    programs.set(1);
    frame(&mut app, 13.99);
    assert_eq!(title_alpha(&mut app), Some((1.0, 1.0)));
    frame(&mut app, 0.02);
    assert!(live(&app).lake());
    programs.set(0);
    for _ in 0..35 {
        frame(&mut app, 0.05);
        assert!(live(&app).lake());
    }
    assert_eq!(count::<Acting>(&mut app), 0);
}

#[test]
fn the_gold_spinner_moves_only_while_the_title_is_up() {
    let mut app = covered_login();
    let spinner = |app: &mut App| {
        let world = app.world_mut();
        world
            .query::<(
                &Name,
                &UiTransform,
                &bevy::ui::FocusPolicy,
                &bevy::picking::Pickable,
            )>()
            .iter(world)
            .find(|(name, ..)| name.as_str() == "Login activity")
            .map(|(_, transform, focus, pick)| {
                assert!(matches!(focus, bevy::ui::FocusPolicy::Pass));
                assert!(!pick.is_hoverable && !pick.should_block_lower);
                transform.rotation
            })
    };
    frame(&mut app, 0.01);
    let start = spinner(&mut app).unwrap();
    frame(&mut app, 0.04);
    assert_ne!(spinner(&mut app), Some(start));
    app.insert_resource(logins::past_login());
    frame(&mut app, 0.01);
    assert!(spinner(&mut app).is_none());
}

#[test]
fn the_actors_run_strike_and_fall_before_a_camera_that_stays_put() {
    let mut app = shown();
    let camera = |app: &mut App| {
        let mut cameras = app
            .world_mut()
            .query_filtered::<&Transform, With<crate::OrbitCamera>>();
        *cameras.single(app.world()).unwrap()
    };
    let runners = |app: &mut App| {
        let world = app.world_mut();
        let mut actors = world.query_filtered::<&Transform, With<Acting>>();
        let places: Vec<_> = actors.iter(world).map(|place| place.translation).collect();
        places
    };
    let (stands, before) = (camera(&mut app), runners(&mut app));
    for _ in 0..20 {
        frame(&mut app, 0.02);
    }
    for (now, before) in runners(&mut app).iter().zip(&before) {
        assert!(now.distance(*before) > 0.5);
    }
    let mut struck = false;
    for _ in 0..6000 {
        frame(&mut app, 0.02);
        assert_eq!(camera(&mut app), stands);
        let world = app.world_mut();
        let mut actors = world.query::<&Acting>();
        struck |= actors.iter(world).any(|acting| acting.motion.is_some());
        if count::<Corpse>(&mut app) == 1 {
            break;
        }
    }
    assert!(struck);
    assert_eq!(count::<Corpse>(&mut app), 1, "the creature never fell");
    let world = app.world_mut();
    let mut actors = world.query::<(&Transform, &Acting, Has<Corpse>)>();
    let mut pair = actors.iter(world);
    let (hunter, acting, _) = pair.find(|(_, _, dead)| !dead).unwrap();
    assert_eq!(acting.fall_limit, None);
    let (body, acting, _) = actors.iter(world).find(|(_, _, dead)| *dead).unwrap();
    let offset = (hunter.translation - body.translation).with_y(0.0);
    let limit = acting.fall_limit.unwrap();
    assert!(limit.length() < offset.length());
    assert!(limit.normalize().dot(offset.normalize()) > 0.999);
}

#[test]
fn each_next_creature_takes_the_last_ones_place() {
    let mut app = shown();
    let counts = |app: &mut App| {
        (
            app.world().entities().count_spawned(),
            app.world().resource::<Assets<Mesh>>().len(),
            app.world().resource::<Assets<StandardMaterial>>().len(),
            app.world().resource::<Assets<Image>>().len(),
        )
    };
    let mut seen = Vec::new();
    for round in 1..6 {
        // Read long before the last one lies still, as it would be.
        let next = cast(&mut app, round % CREATURES.len());
        app.world_mut()
            .resource_mut::<LoginScene>()
            .stage()
            .unwrap()
            .ready = Some(next);
        let quarry = |app: &mut App| {
            app.world_mut()
                .resource_mut::<LoginScene>()
                .stage()
                .unwrap()
                .quarry
        };
        let last = quarry(&mut app);
        for _ in 0..12000 {
            frame(&mut app, 0.02);
            if quarry(&mut app) != last {
                break;
            }
        }
        assert!(app.world().get_entity(last).is_err(), "round {round}");
        assert_eq!(
            (count::<Acting>(&mut app), count::<Corpse>(&mut app)),
            (2, 0)
        );
        // The stores free what the last one was drawn with.
        for _ in 0..3 {
            frame(&mut app, 0.0);
        }
        seen.push(counts(&mut app));
    }
    assert!(seen.iter().all(|counts| counts == &seen[1]), "{seen:?}");
}

#[test]
fn it_goes_with_the_login_screens_and_comes_back_with_them() {
    let mut app = shown();
    let sky = |app: &App| app.world().resource::<StagedSky>().0;
    assert_eq!(sky(&app), Some(LOOKS));
    // On to a character list, whose own scene follows.
    app.insert_resource(logins::past_login());
    app.world_mut().resource_mut::<LoginScene>().wanted = false;
    frame(&mut app, 0.01);
    assert!(matches!(live(&app).phase, Phase::Away));
    assert_eq!(sky(&app), None);
    assert_eq!(
        (count::<Acting>(&mut app), count::<SceneEntity>(&mut app)),
        (0, 0)
    );
    // Logged out again, it is read again.
    app.insert_resource(FrontEnd::default());
    app.world_mut().resource_mut::<LoginScene>().wanted = true;
    frame(&mut app, 0.01);
    assert!(matches!(live(&app).phase, Phase::Opening(..)));
}

#[test]
fn entering_a_world_drops_the_read_and_leaves_the_players_zone_alone() {
    let mut app = login();
    let send = reading(&mut app);
    frame(&mut app, 0.01);
    let stop = Arc::clone(&live(&app).stop);
    session::admit(
        &mut app.world_mut().resource_mut::<OnlineState>(),
        1,
        session::player(7),
    );
    let ground = app.world_mut().spawn(SceneEntity).id();
    app.world_mut().resource_mut::<LoginScene>().wanted = false;
    // The read is still going, and nothing waits for it.
    frame(&mut app, 0.01);
    assert!(matches!(live(&app).phase, Phase::Away));
    assert!(stop.load(Ordering::Relaxed));
    let late = loaded(&mut app);
    drop(send.send(Ok(late)));
    for _ in 0..50 {
        frame(&mut app, 0.01);
        std::thread::yield_now();
    }
    assert_eq!(count::<Acting>(&mut app), 0);
    assert!(app.world().get_entity(ground).is_ok());
}

#[test]
fn a_scene_shown_when_a_world_admits_leaves_that_zone_alone() {
    let mut app = shown();
    session::admit(
        &mut app.world_mut().resource_mut::<OnlineState>(),
        1,
        session::player(7),
    );
    let ground = app.world_mut().spawn(SceneEntity).id();
    app.world_mut().resource_mut::<LoginScene>().wanted = false;
    frame(&mut app, 0.01);
    assert!(!live(&app).shown());
    assert!(app.world().get_entity(ground).is_ok());
}

#[test]
fn a_computer_that_cant_keep_up_gets_the_picture_for_the_rest_of_the_run() {
    let mut app = shown();
    for _ in 0..=UNJUDGED + JUDGED {
        frame(&mut app, 0.05);
    }
    assert!(!live(&app).shown() && live(&app).settled());
    assert_eq!(
        (count::<Acting>(&mut app), count::<SceneEntity>(&mut app)),
        (0, 0)
    );
    assert!(live(&app).lake() && live(&app).given_up);
    let job = live(&app).job;
    // Not even after the login screens went and came back.
    for wanted in [false, true] {
        app.world_mut().resource_mut::<LoginScene>().wanted = wanted;
        for _ in 0..20 {
            frame(&mut app, 0.01);
        }
    }
    assert!(!matches!(live(&app).phase, Phase::Loading));
    assert!(live(&app).settled() && live(&app).lake());
    assert_eq!(live(&app).job, job);
}

#[test]
fn a_computer_that_keeps_up_is_held_to_the_scenes_rate() {
    let mut app = shown();
    assert_eq!(live(&app).frame_cap(), None);
    for _ in 0..=UNJUDGED + JUDGED {
        frame(&mut app, 1.0 / 60.0);
    }
    assert!(live(&app).shown());
    assert_eq!(live(&app).frame_cap(), Some(HELD_FPS));
}

#[test]
fn a_lost_or_superseded_scene_job_keeps_the_lake_but_a_slow_one_can_finish() {
    for superseded in [true, false] {
        let mut app = covered_login();
        let sender = reading(&mut app);
        frame(&mut app, 30.0);
        assert_eq!(title_alpha(&mut app), Some((1.0, 1.0)));
        assert!(!live(&app).settled());
        {
            let mut scene = app.world_mut().resource_mut::<LoginScene>();
            if superseded {
                scene.job += 1;
            } else {
                scene.loading.clear();
            }
        }
        drop(sender);
        frame(&mut app, 0.01);
        assert!(live(&app).given_up);
        assert!(live(&app).opening() && !live(&app).settled());
        frame(&mut app, 0.999);
        assert!(live(&app).opening());
        frame(&mut app, 1.0);
        assert!(live(&app).opening());
        frame(&mut app, 0.002);
        assert!(live(&app).given_up && live(&app).settled());
        assert!(live(&app).lake());
        assert_eq!(title_alpha(&mut app), Some((1.0, 1.0)));
    }
}

#[test]
fn a_panicking_scene_job_keeps_the_lake_instead_of_unwinding_the_window() {
    let mut app = covered_login();
    {
        let mut scene = app.world_mut().resource_mut::<LoginScene>();
        scene.phase = Phase::Loading;
        scene.job = 1;
        scene
            .loading
            .start(1, || panic!("failed optional scene read"));
    }
    until(&mut app, "the still login", LoginScene::settled);
    assert!(live(&app).given_up && !live(&app).shown());
    assert!(live(&app).lake());
    assert_eq!(title_alpha(&mut app), Some((1.0, 1.0)));
}

#[test]
fn a_failed_scene_keeps_the_same_art_until_login_ends_and_returns_without_a_new_job() {
    let mut app = covered_login();
    frame(&mut app, 0.01);
    let first = cover_images(&mut app);
    let stop = Arc::clone(&live(&app).stop);
    LoginScene::fail_read_for_tests(&mut app);
    let job = live(&app).job;
    assert!(stop.load(Ordering::Relaxed));
    assert!(!live(&app).loading.pending(Some(job)));
    assert!(live(&app).lake() && !live(&app).fading());
    assert_eq!(cover_images(&mut app), first);
    app.insert_resource(logins::past_login());
    app.world_mut().resource_mut::<LoginScene>().wanted = false;
    for _ in 0..4 {
        frame(&mut app, 0.01);
        assert_eq!(title_alpha(&mut app), None);
    }
    let images = app.world().resource::<Assets<Image>>();
    assert!(first.into_iter().all(|id| !images.contains(id)));
    app.insert_resource(login_front());
    app.world_mut().resource_mut::<LoginScene>().wanted = true;
    for _ in 0..=FIRST_FRAMES + 2 {
        frame(&mut app, 0.01);
        assert!(live(&app).lake() && live(&app).settled());
        assert_eq!(live(&app).job, job);
        assert_eq!(title_alpha(&mut app), Some((1.0, 1.0)));
    }
    assert_ne!(cover_images(&mut app), first);
}

#[test]
fn a_run_without_an_installation_keeps_the_original_picture_path() {
    let mut app = login();
    app.world_mut()
        .resource_mut::<ViewerSettings>()
        .0
        .eq_directory = None;
    until(&mut app, "unsupported configuration", LoginScene::settled);
    assert!(matches!(live(&app).phase, Phase::Picture));
    assert_eq!((live(&app).job, live(&app).given_up), (0, false));
}

#[test]
fn a_scene_that_cant_be_read_leaves_the_picture() {
    let mut app = login();
    let send = reading(&mut app);
    send.send(Err("no zone".to_owned())).ok().unwrap();
    until(&mut app, "settled", LoginScene::settled);
    assert!(live(&app).given_up && !live(&app).shown());
    assert!(live(&app).lake());
}

/// Turns the scene on or off for whoever has no choice of their own.
fn turn(app: &mut App, on: bool) {
    let mut options = eq_client_core::options::Options::default();
    options.qol.set(Fix::LiveLoginScene, on);
    app.insert_resource(OptionsState::new(&options));
}

#[test]
fn turned_off_nothing_is_read() {
    let mut app = login();
    app.world_mut()
        .resource_mut::<ViewerSettings>()
        .0
        .eq_directory = Some(PathBuf::from("/nowhere"));
    turn(&mut app, false);
    until(&mut app, "settled", LoginScene::settled);
    assert_eq!((live(&app).job, live(&app).given_up), (0, false));
    // Turned on again, the next login screens read it, after they have drawn.
    turn(&mut app, true);
    app.world_mut().resource_mut::<LoginScene>().wanted = false;
    frame(&mut app, 0.01);
    app.world_mut().resource_mut::<LoginScene>().wanted = true;
    for _ in 0..FIRST_FRAMES {
        frame(&mut app, 0.01);
        assert_eq!(live(&app).job, 0);
    }
    // Nothing is installed there, which leaves the picture too.
    until(&mut app, "given up", |live| live.given_up);
    assert_eq!(live(&app).job, 1);
}

#[test]
fn the_rate_is_judged_by_many_frames_against_the_players_own_cap() {
    let judged = |seconds: &dyn Fn(u32) -> f32, cap| {
        let mut pace = Pace::default();
        for index in 0..UNJUDGED + JUDGED {
            assert_eq!(pace.verdict(), None);
            pace.frame(seconds(index), cap);
        }
        pace.verdict()
    };
    assert_eq!(judged(&|_| 1.0 / 60.0, None), Some(true));
    assert_eq!(judged(&|_| 1.0 / 30.0, Some(30)), Some(true));
    assert_eq!(judged(&|_| 1.0 / 20.0, None), Some(false));
    // The driver's first work, or a stall, doesn't decide.
    assert_eq!(
        judged(
            &|frame| if frame < UNJUDGED || frame == 60 {
                1.0
            } else {
                0.02
            },
            None
        ),
        Some(true)
    );
    // Nor is a player who chose 20 frames a second slow.
    assert_eq!(judged(&|_| 1.0 / 20.0, Some(20)), Some(true));
}

#[test]
fn a_named_demo_asks_for_only_that_creature_then_the_normal_cast_can_return() {
    let spider = CREATURES
        .iter()
        .position(|c| c.name == "giant spider")
        .unwrap();
    let named = candidates("tox", 8, 1, None, Some(spider));
    assert_eq!(named.collect::<Vec<_>>(), [spider]);
    assert!(!candidates("tox", 8, 1, None, None).any(|index| index == spider));
    let next = candidates("tox", 1, 1, Some(spider), None).collect::<Vec<_>>();
    assert_eq!(next.len(), CREATURES.len() - 1);
    assert!(!next.contains(&spider));
}

#[test]
fn a_model_without_a_run_or_a_fall_is_left_out() {
    assert!(can_act(&actor()));
    assert!(can_act(&CharacterAsset::testing_animations(&["L01"])));
    assert!(!can_act(&CharacterAsset::testing()));
}

#[test]
fn a_stranger_holds_a_weapon_and_wears_nothing() {
    let chosen = stranger(1);
    let hunter = Hunter::from(chosen);
    let mut materials = hunter.look.appearance.materials;
    assert_eq!(materials[TextureSlot::Primary as usize], chosen.weapon);
    materials[TextureSlot::Primary as usize] = 0;
    assert!(materials.iter().all(|material| *material == 0));
    assert!(!hunter.played);
}

#[test]
fn a_zone_installed_only_as_its_newer_version_is_passed_over() {
    let install = std::env::temp_dir().join(format!("login-scene-zones-{}", std::process::id()));
    std::fs::create_dir_all(&install).unwrap();
    for file in ["lavastorm.eqg", "nektulos.eqg", "nektulos.s3d"] {
        std::fs::write(install.join(file), b"").unwrap();
    }
    let newer = pictured(&install, "lavastorm");
    let both = pictured(&install, "nektulos");
    std::fs::remove_dir_all(&install).unwrap();
    assert!(newer.is_err());
    assert_eq!(both, Ok(()));
}

#[test]
fn a_creature_that_finds_no_way_in_leaves_its_turn_to_another() {
    let mut app = shown();
    let ready = |app: &mut App, ready: Cast| {
        let mut live = app.world_mut().resource_mut::<LoginScene>();
        live.stage().unwrap().ready = Some(ready);
    };
    let now = |app: &mut App| {
        let mut live = app.world_mut().resource_mut::<LoginScene>();
        let stage = live.stage().unwrap();
        (stage.quarry, stage.refused, stage.creature)
    };
    let (last, ..) = now(&mut app);
    let first = cast(&mut app, 1);
    ready(&mut app, first);
    let mut turns = (0..12000).take_while(|_| {
        frame(&mut app, 0.02);
        count::<Corpse>(&mut app) == 0
    });
    assert!(turns.by_ref().count() < 12000, "the creature never fell");
    // Ground far from where the scene plays, so nothing leads into it.
    let away = [[[9e3, 0.0, 9e3], [9e3, 0.0, 9.1e3], [9.1e3, 0.0, 9e3]]];
    let away = crate::Collision(CollisionWorld::new(away.to_vec()).ok());
    let ground = app.world_mut().resource_mut::<crate::Collision>();
    let ground = std::mem::replace(ground.into_inner(), away);
    for _ in 0..500 {
        frame(&mut app, 0.02);
        if now(&mut app).1 > 0 {
            break;
        }
    }
    assert_eq!(now(&mut app), (last, 1, 1));
    assert_eq!(count::<Corpse>(&mut app), 1, "the last one lies on");
    *app.world_mut().resource_mut::<crate::Collision>() = ground;
    let next = cast(&mut app, 2);
    ready(&mut app, next);
    frame(&mut app, 0.02);
    let (quarry, refused, creature) = now(&mut app);
    assert!(quarry != last && (refused, creature) == (0, 2));
}

#[test]
fn a_place_no_creature_can_come_to_is_left_for_another_a_few_times() {
    for (spent, gives_up) in [(0, false), (TRIES - 1, true)] {
        let mut app = shown();
        app.world_mut()
            .resource_mut::<ViewerSettings>()
            .0
            .eq_directory = Some(PathBuf::from("/nowhere"));
        // Ground far from where the scene plays, so nothing leads into it.
        let away = [[[9e3, 0.0, 9e3], [9e3, 0.0, 9.1e3], [9.1e3, 0.0, 9e3]]];
        app.insert_resource(crate::Collision(CollisionWorld::new(away).ok()));
        let last = cast(&mut app, 1);
        let mut live = app.world_mut().resource_mut::<LoginScene>();
        live.spent = spent;
        let job = live.job;
        let stage = live.stage().unwrap();
        stage.ready = Some(last);
        stage.refused = CREATURES.len() - 1;
        stage.over = true;
        frame(&mut app, 0.01);
        assert_eq!(count::<Acting>(&mut app), 0);
        let live = app.world().resource::<LoginScene>();
        assert!(!live.shown());
        assert_eq!((live.given_up, live.settled()), (gives_up, gives_up));
        assert_eq!(live.lake(), gives_up);
        // Another place is read.
        frame(&mut app, 0.01);
        let live = app.world().resource::<LoginScene>();
        assert_eq!(live.job, job + u64::from(!gives_up));
    }
}

/// Plays every spot of the list on its own ground in three shapes of window.
/// One that has no room there is passed over. At the others creatures of a
/// person's width must keep coming in after the first: one that finds no way
/// in leaves its turn to another, as in the scene, but the scene must never
/// run out of them. How often one comes in is printed, a giant spider too.
#[test]
#[ignore = "requires EQ_PROBE_INSTALL with the zones of the login scene"]
fn a_next_creature_can_come_from_outside_at_every_spot() {
    let install =
        PathBuf::from(std::env::var_os("EQ_PROBE_INSTALL").expect("set EQ_PROBE_INSTALL"));
    let mut stuck = Vec::new();
    for (number, spot) in SPOTS.iter().enumerate() {
        let asset = eq_client_assets::load_zone_collision(&install, spot.zone).unwrap();
        let ground = eq_client_world::scene_collision::zone_collision(&asset).unwrap();
        for (wide, free) in [(4.0 / 3.0, 0.58), (16.0 / 9.0, 0.65), (21.0 / 9.0, 0.83)] {
            let clear = Clear::left_of(free, wide, std::f32::consts::FRAC_PI_4);
            for (quarry, across) in [(2.5, 3.0), (6.0, 4.0), (7.0, 9.0)] {
                let size = Size {
                    hunter: 6.0,
                    quarry,
                    across,
                    behind: across,
                };
                let (mut came, mut all, mut ran_out) = (0, 0, false);
                for seed in [0, 1, 2, 3, 37, 103] {
                    let Some(mut chase) = Chase::new(&ground, spot, seed, size, clear) else {
                        continue;
                    };
                    let mut refused = 0;
                    for turn in 0..20_000 {
                        if chase.step(1.0 / 30.0, &ground).over {
                            all += 1;
                            if chase.next(&ground, seed + turn, size) {
                                came += 1;
                                refused = 0;
                                continue;
                            }
                            refused += 1;
                            if refused == CREATURES.len() {
                                ran_out = true;
                                break;
                            }
                        }
                    }
                }
                println!(
                    "{} {} {wide:.2} {across}: {came} of {all}",
                    number + 1,
                    spot.zone
                );
                if ran_out && across < 5.0 {
                    stuck.push((number + 1, spot.zone));
                }
            }
        }
    }
    assert!(stuck.is_empty(), "{stuck:?}");
}

fn painting_frames(app: &mut App, end_ms: u64) {
    let start = app.world().resource::<Time<Real>>().startup();
    let art = app
        .world_mut()
        .query::<&crate::programs::Painting>()
        .single(app.world())
        .unwrap();
    for ms in (0..end_ms).step_by(50).chain([end_ms]) {
        art.complete(start + Duration::from_millis(ms));
    }
}

#[test]
fn a_failed_read_cannot_spend_the_minimum_while_the_renderer_prepares_the_painting() {
    let mut app = covered_login();
    let programs = Programs::default();
    programs.set(3);
    app.insert_resource(programs);
    frame(&mut app, 0.01);
    frame(&mut app, 0.01);
    let mut scene = app.world_mut().resource_mut::<LoginScene>();
    scene.phase = Phase::Loading;
    assert!(!scene.give_up("no zone"));
    frame(&mut app, 1.25);
    assert!(
        live(&app).opening(),
        "the renderer has not drawn the cover yet"
    );
    assert_eq!(title_alpha(&mut app), Some((1.0, 1.0)));
    painting_frames(&mut app, 0);
    frame(&mut app, 0.4);
    painting_frames(&mut app, 999);
    frame(&mut app, 0.999);
    assert!(live(&app).opening());
    painting_frames(&mut app, 1001);
    frame(&mut app, 0.002);
    assert!(live(&app).opening());
    painting_frames(&mut app, 1999);
    frame(&mut app, 0.998);
    assert!(live(&app).opening());
    painting_frames(&mut app, 2000);
    frame(&mut app, 0.001);
    assert!(live(&app).lake());
}

#[test]
fn a_missing_render_callback_cannot_extend_the_fifteen_second_deadline() {
    let mut app = covered_login();
    app.insert_resource(Programs::default());
    frame(&mut app, 0.01);
    frame(&mut app, 0.01);
    ready_on_the_next_frame(&mut app);
    frame(&mut app, 14.999);
    assert!(live(&app).opening());
    frame(&mut app, 0.002);
    assert!(live(&app).lake());
    assert_eq!(count::<Acting>(&mut app), 0);
}

#[test]
fn a_render_stall_after_the_first_painting_frame_cannot_spend_the_two_second_hold() {
    let mut app = covered_login();
    app.insert_resource(Programs::default());
    frame(&mut app, 0.01);
    let art = app
        .world_mut()
        .query::<&crate::programs::Painting>()
        .single(app.world())
        .unwrap()
        .clone();
    let start = app.world().resource::<Time<Real>>().startup();
    art.complete(start);
    frame(&mut app, 0.01);
    let mut scene = app.world_mut().resource_mut::<LoginScene>();
    scene.phase = Phase::Loading;
    assert!(!scene.give_up("no zone"));
    // The update thread keeps running but the painter has no second frame.
    frame(&mut app, 3.0);
    assert!(live(&app).opening());
    let resume = start + Duration::from_secs(3);
    art.complete(resume);
    frame(&mut app, 0.01);
    for i in 1..=18 {
        art.complete(resume + Duration::from_millis(i * 50));
        frame(&mut app, 0.05);
    }
    assert!(live(&app).opening());
    assert_eq!(title_alpha(&mut app), Some((1.0, 1.0)));
    for i in 19..=38 {
        art.complete(resume + Duration::from_millis(i * 50));
        frame(&mut app, 0.05);
        assert!(live(&app).opening());
    }
    art.complete(resume + Duration::from_millis(1950));
    frame(&mut app, 0.05);
    assert!(live(&app).lake());
}

#[cfg(windows)]
fn native_opening() -> App {
    let mut app = covered_login();
    app.insert_resource(Programs::default());
    app.init_resource::<crate::first_paint::Cover>();
    crate::first_paint::install(&mut app);
    frame(&mut app, 0.01);
    frame(&mut app, 0.01);
    app
}

#[cfg(windows)]
#[test]
fn the_native_picture_cannot_spend_the_hold_for_an_early_slide() {
    use crate::first_paint::Cover;
    let mut app = native_opening();
    let mut scene = app.world_mut().resource_mut::<LoginScene>();
    scene.phase = Phase::Loading;
    assert!(!scene.give_up("no zone"));
    frame(&mut app, 0.1);
    assert!(!app.world().resource::<Cover>().stopped());
    painting_frames(&mut app, 99);
    frame(&mut app, 0.1);
    assert!(!app.world().resource::<Cover>().stopped());
    painting_frames(&mut app, 100);
    frame(&mut app, 0.001);
    assert!(app.world().resource::<Cover>().stopped());
    // A request to close is not a completed handoff.
    painting_frames(&mut app, 2100);
    frame(&mut app, 2.);
    assert!(live(&app).opening());
    let old = app
        .world_mut()
        .query::<&crate::programs::Painting>()
        .single(app.world())
        .unwrap()
        .clone();
    app.world().resource::<Cover>().closed();
    frame(&mut app, 0.01);
    assert!(!app.world().contains_resource::<Cover>());
    old.complete(app.world().resource::<Time<Real>>().startup() + Duration::from_secs(4));
    frame(&mut app, 0.01);
    assert_eq!(live(&app).displayed, None);
    painting_frames(&mut app, 1999);
    frame(&mut app, 1.999);
    assert!(live(&app).opening());
    painting_frames(&mut app, 2000);
    frame(&mut app, 0.001);
    assert!(live(&app).lake());
}

#[cfg(windows)]
#[test]
fn the_native_picture_cannot_spend_the_fade_hold_or_extend_the_deadline() {
    use crate::first_paint::Cover;
    let mut app = native_opening();
    ready_on_the_next_frame(&mut app);
    painting_frames(&mut app, 1500);
    frame(&mut app, 1.5);
    assert!(live(&app).opening());
    app.world().resource::<Cover>().closed();
    frame(&mut app, 0.01);
    painting_frames(&mut app, 999);
    frame(&mut app, 0.999);
    assert!(!live(&app).shown());
    painting_frames(&mut app, 1000);
    frame(&mut app, 0.001);
    assert!(live(&app).shown());

    let mut app = native_opening();
    ready_on_the_next_frame(&mut app);
    frame(&mut app, 14.999);
    assert!(live(&app).opening());
    frame(&mut app, 0.002);
    assert!(live(&app).lake());
}

#[cfg(windows)]
#[test]
fn a_completed_gpu_batch_alone_cannot_dismiss_the_native_picture() {
    use crate::first_paint::{Cover, FrameCheck};
    let mut app = native_opening();
    app.init_resource::<FrameCheck>();
    ready_on_the_next_frame(&mut app);
    painting_frames(&mut app, 1500);
    frame(&mut app, 1.5);
    assert!(live(&app).opening());
    assert!(!app.world().resource::<Cover>().stopped());
}

#[cfg(windows)]
#[test]
fn a_game_image_match_starts_a_fresh_overlap_before_the_picture_leaves() {
    use crate::first_paint::{Cover, FrameCheck};
    use bevy::render::view::screenshot::{Screenshot, ScreenshotCaptured};
    use bevy::window::PrimaryWindow;
    let mut app = native_opening();
    app.init_resource::<FrameCheck>();
    ready_on_the_next_frame(&mut app);
    let window = app
        .world_mut()
        .query_filtered::<&Window, With<PrimaryWindow>>()
        .single(app.world())
        .unwrap();
    let size = window.resolution.physical_size();
    app.world().resource::<Cover>().example_frame(size);
    painting_frames(&mut app, 500);
    frame(&mut app, 0.5);
    assert!(!app.world().resource::<Cover>().stopped());
    let request = app
        .world_mut()
        .query_filtered::<Entity, With<Screenshot>>()
        .single(app.world())
        .unwrap();
    frame(&mut app, 0.1);
    assert_eq!(
        app.world_mut()
            .query_filtered::<Entity, With<Screenshot>>()
            .single(app.world())
            .unwrap(),
        request
    );
    let image = crate::sheets::image(image::RgbaImage::from_pixel(
        size.x,
        size.y,
        image::Rgba([37, 90, 131, 255]),
    ));
    app.world_mut().trigger(ScreenshotCaptured {
        entity: request,
        image,
    });
    painting_frames(&mut app, 99);
    frame(&mut app, 0.099);
    assert!(!app.world().resource::<Cover>().stopped());
    painting_frames(&mut app, 100);
    frame(&mut app, 0.001);
    assert!(app.world().resource::<Cover>().stopped());
}
