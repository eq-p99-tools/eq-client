use super::*;
use crate::online::testing;

fn spawn(id: u16, name: &str) -> eq_client_core::SpawnState {
    eq_client_core::SpawnState {
        name: name.into(),
        kind: SpawnKind::Npc,
        ..testing::pet(id, 0)
    }
}

fn admitted() -> OnlineState {
    let mut online = OnlineState::new(true);
    testing::admit(&mut online, 7, testing::player(1));
    online
}

#[test]
fn local_find_uses_visible_received_names_and_refuses_ambiguous_display_names() {
    let mut online = admitted();
    testing::spawns(
        &mut online,
        vec![
            spawn(4, "a_bat000"),
            spawn(5, "a_bat001"),
            spawn(6, "Guard_Alrik"),
        ],
    );
    assert_eq!(named(online.world(), "A_BAT000").unwrap().state.spawn_id, 4);
    assert_eq!(
        named(online.world(), "Guard Alrik").unwrap().state.spawn_id,
        6
    );
    assert!(named(online.world(), "a bat").is_err());
    assert!(named(online.world(), "Guard").is_err());
    assert!(named(online.world(), "Example").is_err());
    assert!(named(online.world(), "Unknown").is_err());
}

#[test]
fn a_stale_find_cannot_replace_the_current_guide_and_off_clears_it() {
    let mut online = admitted();
    testing::spawns(&mut online, vec![spawn(4, "Guide")]);
    let world = online.world();
    let request = |admission, words: &str| Request {
        admission: Some(admission),
        words: words.into(),
    };
    let mut guide = Guide::default();
    let mut chat = ChatState::default();
    begin(&mut guide, world, &mut chat, request(14, "Guide"));
    assert!(!guide.active());
    begin(&mut guide, world, &mut chat, request(7, "Guide"));
    assert!(guide.active());
    guide.points = vec![Vec2::ZERO, Vec2::ONE];
    begin(&mut guide, world, &mut chat, request(14, "off"));
    assert!(guide.active());
    begin(&mut guide, world, &mut chat, request(7, "off"));
    assert!(!guide.active());
    assert_eq!(guide.points(), []);
    assert_eq!(guide.revision(), 1);
}

#[test]
fn a_find_guide_plans_supported_ground_without_a_fall_or_partial_route() {
    let floors = CollisionWorld::new(vec![
        [[-16.0, 0.0, -12.0], [16.0, 0.0, 12.0], [16.0, 0.0, -12.0]],
        [[-16.0, 0.0, -12.0], [-16.0, 0.0, 12.0], [16.0, 0.0, 12.0]],
    ])
    .unwrap();
    let start = Vec3::new(-10.0, 0.0, 0.0);
    let goal = Vec3::new(10.0, 0.0, 0.0);
    let request = SearchRequest {
        start,
        goal,
        reach: REACH,
        goal_height: Some(MAX_GROUNDED_STEP),
        height: 6.5,
        doors: Vec::new(),
        drops: false,
        scope: Scope::Whole,
    };
    let stop = AtomicBool::new(false);
    let path = plan(&GridNavigator, &floors, request.clone(), &stop).unwrap();
    let on_map = |point: Vec3| {
        super::super::map_point(eq_client_core::world_position(point.to_array(), 0.0))
    };
    assert_eq!(path.first(), Some(&on_map(start)));
    assert!(path.last().unwrap().distance(on_map(goal)) <= REACH);
    assert_eq!(
        plan(
            &GridNavigator,
            &floors,
            SearchRequest {
                goal: Vec3::new(10.0, 50.0, 0.0),
                ..request.clone()
            },
            &stop,
        ),
        None
    );
    stop.store(true, Ordering::Relaxed);
    assert_eq!(plan(&GridNavigator, &floors, request, &stop), None);
}

#[test]
fn actions_show_end_find_only_for_the_local_guide() {
    let mut app = App::new();
    app.init_resource::<Guide>().add_systems(Update, present);
    let find = app
        .world_mut()
        .spawn((ActionsSlot(false), Visibility::Hidden))
        .id();
    let end = app
        .world_mut()
        .spawn((ActionsSlot(true), Visibility::Hidden, EndFind))
        .id();
    let visible =
        |app: &App, entity| app.world().get::<Visibility>(entity) == Some(&Visibility::Inherited);

    app.update();
    assert!(visible(&app, find));
    assert!(!visible(&app, end));

    app.world_mut().resource_mut::<Guide>().target = Some(Target {
        admission: 7,
        zone: "qeytoqrg".into(),
        spawn: 4,
        incarnation: 5,
    });
    app.update();
    assert!(!visible(&app, find));
    assert!(visible(&app, end));

    app.world_mut().resource_mut::<Guide>().clear();
    app.update();
    assert!(visible(&app, find));
    assert!(!visible(&app, end));
}
