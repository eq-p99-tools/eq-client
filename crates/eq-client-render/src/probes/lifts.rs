//! What a route would ride of an installed zone's lifts.
use super::{super::*, probe_point};
use eq_client_core::doors::{Door, DoorTable, DoorUpdate};
use eq_client_core::movement::navmesh::{self, MeshNavigator, NavMesh, Settings};
use eq_client_core::movement::{
    CollisionMesh, CollisionWorld, Navigator, PathProgress, Scope, SearchRequest,
};
use std::sync::{Arc, atomic::AtomicBool};
use std::time::Instant;

/// How tall the walker of a drawn size 6 stands.
const HEIGHT: f32 = 6.677;

/// Finds the ways across every lift of `EQ_PROBE_ZONE` that the rows of
/// `EQ_PROBE_LIFT_DOORS` place, as a scripted walk does: a private JSON list
/// of `id`, `model`, `position` (server x, y, z), `heading`, `size`,
/// `open_type`, `parameter`, `state` and `invert`. Feet are printed in
/// renderer axes. With `EQ_PROBE_FEET` and `EQ_PROBE_GOAL` (renderer points)
/// it plans that walk with the lifts and without.
#[test]
#[ignore = "requires EQ_PROBE_INSTALL, EQ_PROBE_ZONE and EQ_PROBE_LIFT_DOORS"]
fn inspect_lift_ways() {
    let install = PathBuf::from(std::env::var("EQ_PROBE_INSTALL").unwrap());
    let zone_name = std::env::var("EQ_PROBE_ZONE").unwrap();
    let zone = eq_client_assets::load_zone_collision(&install, &zone_name).unwrap();
    let mut models = crate::doors::Models::default();
    for model in &zone.models {
        let collision =
            crate::doors::collision(model.collision.clone(), model.no_hit_collision.clone());
        models.0.insert(
            crate::doors::model_key(&model.name),
            crate::doors::Model {
                primitives: Vec::new(),
                radius: crate::doors::model_radius(model.radius, &collision),
                collision,
                pick: Vec::new(),
            },
        );
    }
    let mut doors = DoorTable::default();
    doors.apply(&DoorUpdate::Spawn(rows()), Instant::now());

    let triangles = collision_triangles(&zone);
    let world = build_collision(&zone).unwrap();
    let began = Instant::now();
    let (mesh, _) = NavMesh::build_in(
        &triangles,
        Some(&world),
        &Settings::walker(6.0),
        navmesh::build_threads(),
        &AtomicBool::new(false),
    )
    .unwrap();
    println!(
        "zone={zone_name} doors={} mesh_seconds={:.1}",
        doors.entries().len(),
        began.elapsed().as_secs_f32()
    );
    let mut links = Vec::new();
    for id in doors.entries().keys().copied() {
        let Some(motion) = doors.lifts().motion(id) else {
            continue;
        };
        let Some(lift) = crate::doors::lift(&models, &doors, id) else {
            println!("door={id} travel={} no lift to ride", motion.travel);
            continue;
        };
        let switches: Vec<_> = doors.lift_movers(id).skip(1).collect();
        let places: Vec<_> = switches
            .iter()
            .map(|door| Vec3::from_array(eq_client_core::render_position(door.position)))
            .collect();
        let began = Instant::now();
        let found = lift.links(&mesh, &world, &places, HEIGHT, &AtomicBool::new(false));
        println!(
            "lift={id} travel={} switches={:?} ways={} milliseconds={}",
            motion.travel,
            switches.iter().map(|door| door.id).collect::<Vec<_>>(),
            found.len(),
            began.elapsed().as_millis()
        );
        for link in &found {
            println!("  {link:?}");
        }
        for (end, rise) in [("base", 0.0), ("far end", motion.travel)] {
            println!("lift={id} at its {end}:");
            shape(&zone, &doors.entries()[&id], rise, &world, &mesh);
        }
        links.extend(found);
    }
    if std::env::var("EQ_PROBE_GOAL").is_err() {
        return;
    }
    let (feet, goal) = (probe_point("EQ_PROBE_FEET"), probe_point("EQ_PROBE_GOAL"));
    let navigator = MeshNavigator::new(Arc::new(mesh));
    for (label, lifts) in [("with", links), ("without", Vec::new())] {
        let mut search = navigator.search(SearchRequest {
            start: feet,
            goal,
            reach: 5.0,
            height: HEIGHT,
            doors: Vec::new(),
            pads: Arc::default(),
            lifts: lifts.into(),
            drops: false,
            scope: Scope::Whole,
            goal_height: None,
        });
        let done = loop {
            match search.advance(&world, 5000) {
                PathProgress::Searching => (),
                done => break done,
            }
        };
        println!(
            "walk {label} lifts: {done:?} planned={:?}",
            search.planned()
        );
    }
}

/// Prints every place 4 apart over the lift and 12 around it that has lift
/// floor or mesh floor near its height: the lift's own floors, the zone's, and
/// whether a walker fits on the lift there.
fn shape(zone: &ZoneAsset, door: &Door, rise: f32, world: &CollisionWorld, mesh: &NavMesh) {
    let key = crate::doors::model_key(&door.model);
    let model = zone
        .models
        .iter()
        .find(|model| crate::doors::model_key(&model.name) == key)
        .unwrap();
    let place = Transform {
        translation: Vec3::from_array(eq_client_core::render_position(door.position))
            + Vec3::Y * rise,
        rotation: Quat::from_rotation_y(eq_client_core::static_yaw(door.position.heading)),
        scale: Vec3::splat(f32::from(door.size) / 100.0),
    };
    let source: Vec<[[f32; 3]; 3]> =
        crate::doors::collision(model.collision.clone(), model.no_hit_collision.clone());
    let stood =
        |point: [f32; 3]| -> [f32; 3] { place.transform_point(Vec3::from_array(point)).to_array() };
    let faces: Vec<[[f32; 3]; 3]> = source.into_iter().map(|face| face.map(stood)).collect();
    let mut with = world.clone();
    let solid = CollisionMesh::new(faces.clone()).unwrap();
    with.set_door_obstacles(vec![(door.id, Arc::new(solid))]);
    let (mut low, mut high) = (Vec3::splat(f32::MAX), Vec3::splat(f32::MIN));
    for point in faces.as_flattened() {
        low = low.min(Vec3::from_array(*point));
        high = high.max(Vec3::from_array(*point));
    }
    let alone = CollisionWorld::new(faces).unwrap();
    println!("  pivot={:?} bounds={low:?}..{high:?}", place.translation);
    let mut x = low.x - 12.0;
    while x <= high.x + 12.0 {
        let mut z = low.z - 12.0;
        while z <= high.z + 12.0 {
            shape_at((x, z), (low.y, high.y), &alone, &with, mesh);
            z += 4.0;
        }
        x += 4.0;
    }
}

/// One place of [`shape`].
fn shape_at(
    (x, z): (f32, f32),
    (low, high): (f32, f32),
    alone: &CollisionWorld,
    with: &CollisionWorld,
    mesh: &NavMesh,
) {
    let above = Vec3::new(x, high + 1.0, z);
    let lift = alone.ray_distance(above, -Vec3::Y, high - low + 2.0);
    let lift = lift.map(|down| above.y - down);
    let mut ground: Vec<f32> = Vec::new();
    for around in [-8.0_f32, -4.0, 0.0, 4.0, 8.0] {
        let at = Vec3::new(x, lift.unwrap_or(high) + around, z);
        if let Some((_, floor)) = mesh.locate(at)
            && !ground.contains(&floor)
        {
            ground.push(floor);
        }
    }
    if lift.is_none() && ground.is_empty() {
        return;
    }
    let stands = lift.map(|y| {
        let feet = Vec3::new(x, y, z);
        (with.support(feet), with.clearance(feet, HEIGHT, 0.0))
    });
    println!("  x={x:.1} z={z:.1} lift={lift:?} mesh={ground:?} support,clearance={stands:?}");
}

fn rows() -> Vec<Door> {
    let path = std::env::var("EQ_PROBE_LIFT_DOORS").unwrap();
    let rows: Vec<serde_json::Value> =
        serde_json::from_slice(&std::fs::read(path).unwrap()).unwrap();
    rows.iter()
        .map(|row| {
            let [x, y, z]: [f32; 3] = serde_json::from_value(row["position"].clone()).unwrap();
            let whole = |name: &str| row[name].as_i64().unwrap_or_default();
            #[allow(clippy::cast_possible_truncation)]
            Door {
                id: u8::try_from(whole("id")).unwrap(),
                model: row["model"].as_str().unwrap().into(),
                position: eq_client_core::WorldPosition {
                    x,
                    y,
                    z,
                    heading: row["heading"].as_f64().unwrap() as f32,
                },
                incline: 0,
                size: u16::try_from(whole("size")).unwrap(),
                open_type: u8::try_from(whole("open_type")).unwrap(),
                state_at_spawn: u8::try_from(whole("state")).unwrap(),
                invert_state: u8::try_from(whole("invert")).unwrap(),
                parameter: u32::try_from(whole("parameter")).unwrap(),
                action: None,
            }
        })
        .collect()
}
