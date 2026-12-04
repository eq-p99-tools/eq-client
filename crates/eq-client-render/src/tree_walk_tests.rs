//! A walker meets an installed tree as the engine's walking sweep does (read
//! R49-49c): through the real asset loader and the movement world.
use super::*;

/// Walks a body from before a tree's branch, along it, to past its trunk,
/// on the zone's walking world. Returns the highest the feet stood above
/// the floor and how far past the trunk they ended (negative: short of it).
fn walk_into(
    world: &eq_client_core::movement::CollisionWorld,
    zone: &ZoneAsset,
    name: &str,
) -> (f32, f32) {
    let object = zone
        .objects
        .iter()
        .find(|object| zone.models[object.model].name == name)
        .unwrap();
    let transform = object_transform(object).to_matrix();
    let points: Vec<Vec3> = zone.models[object.model]
        .primitives
        .iter()
        .flat_map(|primitive| primitive.positions.iter())
        .map(|&point| transform.transform_point3(Vec3::from_array(point)))
        .collect();
    let floor = points
        .iter()
        .map(|point| point.y)
        .fold(f32::INFINITY, f32::min);
    let top = *points.iter().max_by(|a, b| a.y.total_cmp(&b.y)).unwrap();
    // The branch's far end from the trunk, on the floor.
    let start = points
        .iter()
        .copied()
        .max_by(|a, b| {
            let flat = |point: Vec3| Vec3::new(point.x - top.x, 0.0, point.z - top.z).length();
            flat(*a).total_cmp(&flat(*b))
        })
        .unwrap();
    let across = Vec3::new(top.x - start.x, 0.0, top.z - start.z);
    let toward = across.normalize();
    // The branch's middle line, 5 before it.
    let side = Vec3::Y.cross(toward);
    let middle = start + side * side.dot(top - start);
    let mut feet = Vec3::new(middle.x, floor, middle.z) - toward * 5.0;
    let mut highest = 0.0_f32;
    for _ in 0..50 {
        feet = world.step(feet, toward * 0.5, 6.0);
        highest = highest.max(feet.y - floor);
    }
    let past = toward.dot(feet - Vec3::new(top.x, floor, top.z));
    (highest, past)
}

#[test]
fn a_walker_passes_through_a_no_hit_tree_and_is_never_stood_on_its_branch() {
    let install = std::env::temp_dir().join(format!("eq-grove-{}", std::process::id()));
    std::fs::create_dir_all(&install).unwrap();
    eq_client_assets::testing::write_grove(&install);
    let zone = eq_client_assets::load_zone(&install, "grove");
    std::fs::remove_dir_all(&install).unwrap();
    let zone = zone.unwrap();
    let world = collision_world(&zone, collision_triangles(&zone), None).unwrap();

    // The no-hit tree: its branch 3 under the walker's path never lifts the
    // feet off the floor, and its trunk doesn't stop them.
    let (highest, past) = walk_into(&world, &zone, "NOHIT_ACTORDEF");
    assert!(highest < 0.01, "lifted {highest} onto the no-hit branch");
    assert!(past > 5.0, "stopped {past} from the no-hit trunk");

    // The same shape on a referenced mesh is met: the walker is stood on
    // the branch or stopped at the trunk.
    let (highest, past) = walk_into(&world, &zone, "SOLID_ACTORDEF");
    assert!(
        highest > 2.0 || past < 0.0,
        "the referenced tree was walked through ({highest}, {past})"
    );

    let bare = eq_client_core::movement::ZoneTerrain::new(&zone.collision).unwrap();
    let view = world.for_object_passthrough(Some(&bare), |_| false);
    let (highest, past) = walk_into(&view, &zone, "SOLID_ACTORDEF");
    assert!(
        highest < 0.01 && past > 5.0,
        "solid tree in movement view: {highest}, {past}"
    );

    // A door built from either model keeps every face the per-face rule
    // keeps: how the engine sets a door's mode is unread (read R49-49d).
    let door = |name: &str| {
        let model = zone.models.iter().find(|model| model.name == name).unwrap();
        crate::doors::collision(model.collision.clone(), model.no_hit_collision.clone())
    };
    assert_ne!(door("NOHIT_ACTORDEF"), Vec::<[[f32; 3]; 3]>::new());
    assert_eq!(door("NOHIT_ACTORDEF"), door("SOLID_ACTORDEF"));
}

#[test]
fn changing_the_setting_or_session_changes_the_players_solid_floor_immediately() {
    use crate::{online::OnlineState, options::OptionsState};
    use bevy::ecs::system::RunSystemOnce;
    use eq_client_core::{
        movement::{CollisionWorld, ZoneTerrain},
        qol::Fix,
    };
    let floor = |y| [[[-10.0, y, -10.0], [10.0, y, 10.0], [10.0, y, -10.0]]];
    let world = CollisionWorld::new(floor(0.0).into_iter().chain(floor(4.0))).unwrap();
    let mut app = App::new();
    app.insert_resource(crate::Collision(Some(world)))
        .insert_resource(BareTerrain(ZoneTerrain::new(&floor(0.0)).unwrap()))
        .insert_resource(OnlineState::new(false))
        .init_resource::<OptionsState>();
    let height = |app: &mut App| {
        app.world_mut()
            .run_system_once(|collision: PlayerCollision, online: Res<OnlineState>| {
                collision
                    .view(&online)
                    .unwrap()
                    .ground(Vec3::new(1.0, 5.0, -1.0), 0.0, 8.0)
                    .unwrap()
            })
            .unwrap()
    };
    let enable = |app: &mut App, on| {
        app.world_mut()
            .resource_mut::<OptionsState>()
            .options
            .qol
            .set(Fix::WalkThroughObjects, on);
    };
    assert!((height(&mut app) - 4.0).abs() < 0.01);
    enable(&mut app, true);
    assert!(height(&mut app).abs() < 0.01);
    // Before a connected session offers departures the full world still applies.
    app.insert_resource(OnlineState::new(true));
    assert!((height(&mut app) - 4.0).abs() < 0.01);
    app.insert_resource(OnlineState::new(false));
    enable(&mut app, false);
    assert!((height(&mut app) - 4.0).abs() < 0.01);
}

#[test]
#[ignore = "requires EQ_PROBE_INSTALL with Wakening Lands installed"]
fn wakening_rock_blocks_an_ordinary_straight_walk_and_allows_passthrough() {
    let install = std::path::PathBuf::from(std::env::var_os("EQ_PROBE_INSTALL").unwrap());
    let zone = eq_client_assets::load_zone_collision(&install, "wakening").unwrap();
    let world = collision_world(&zone, collision_triangles(&zone), None).unwrap();
    let bare = eq_client_core::movement::ZoneTerrain::new(&zone.collision).unwrap();
    let view = world.for_object_passthrough(Some(&bare), |_| false);
    for object in &zone.objects {
        let model = &zone.models[object.model];
        if !model.name.contains("ROCK") || model.collision.is_empty() {
            continue;
        }
        let origin = Vec3::from_array(object.translation);
        let mut start = origin - Vec3::X * 16.0;
        let Some(y) = view.ground(start, 24.0, 40.0) else {
            continue;
        };
        start.y = y;
        let walk = |world: &eq_client_core::movement::CollisionWorld| {
            (0..64).fold(start, |feet, _| world.step(feet, Vec3::X * 0.5, 6.0))
        };
        let off = walk(&world);
        if off.x > origin.x + 1.0 {
            continue;
        }
        let on = walk(&view);
        if on.x > origin.x + 14.0 && (on.z - start.z).abs() < 0.5 {
            eprintln!(
                "{} at {origin:?}, feet {start:?}, off {off:?}, on {on:?}",
                model.name
            );
            return;
        }
    }
    panic!("no straight walk through a solid placed Wakening Lands rock");
}
