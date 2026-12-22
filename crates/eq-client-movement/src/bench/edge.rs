//! Edges higher than a step, which the program's own stride takes a body up
//! onto and a script's route leads them to.

use super::{Bench, ScriptWalk, moved, rest::with_body};
use crate::{Act, InstalledClient, Vec3};
use eq_client_core::movement::{
    AirborneController, CollisionWorld, Ledges, Route, RouteStep,
    navmesh::{MeshNavigator, NavMesh, Settings},
};
use std::sync::{Arc, atomic::AtomicBool};
use std::time::Duration;

const FRAME: Duration = Duration::from_micros(16_667);

/// Two floors 40 wide that meet at `x` 0 in a face `height` tall.
fn ledge(height: f32) -> Vec<[[f32; 3]; 3]> {
    let floor = |y: f32, a: f32, b: f32| {
        [
            [[a, y, -20.0], [a, y, 20.0], [b, y, 20.0]],
            [[a, y, -20.0], [b, y, 20.0], [b, y, -20.0]],
        ]
    };
    let mut ground = floor(0.0, -40.0, 0.0).to_vec();
    ground.extend(floor(height, 0.0, 40.0));
    ground.extend([
        [[0.0, 0.0, -20.0], [0.0, height, -20.0], [0.0, height, 20.0]],
        [[0.0, 0.0, -20.0], [0.0, height, 20.0], [0.0, 0.0, 20.0]],
    ]);
    ground
}

/// Where a route's walk from the low floor to `goal` on the high one ends, by
/// the frames themselves.
fn walk(height: f32, goal: Vec3) -> Result<Vec3, String> {
    let ground = ledge(height);
    let start = Vec3::new(-30.0, 0.0, 3.0);
    let world = with_body(CollisionWorld::new(ground.clone()).unwrap());
    let (mesh, _) = NavMesh::build_in(
        &ground,
        Some(&world),
        &Settings::walker(6.0),
        2,
        &AtomicBool::new(false),
    )
    .unwrap();
    let mut bench = Bench::new(world, start + Vec3::Y * 3.0, 0.0);
    bench.controls.vertical.airborne = Some(AirborneController::default());
    bench.script.walk = ScriptWalk::Routed;
    let up = crate::stride_up(InstalledClient::Titanium, &bench.online.world, &bench.body);
    let mut route = Route::new(start, goal, 1.0, bench.body.height)
        .with_navigator(Box::new(MeshNavigator::new(Arc::new(mesh))))
        .with_exact_height()
        .with_ledges(Ledges { down: 0.0, up });
    let mut now = Duration::ZERO;
    for _ in 0..2_000 {
        let feet = bench.origin() - Vec3::Y * 3.0;
        let world = bench.collision.clone();
        match route.next(&world, feet, goal, 4096, now) {
            RouteStep::Arrived => return Ok(feet),
            RouteStep::Searching => bench.release(),
            RouteStep::Toward(next) => {
                let to = next - feet;
                let yaw = to.x.atan2(to.z);
                bench.script.faces = Some(eq_client_core::world_heading(yaw));
                if route.can_advance_facing(&world, feet, next, yaw) {
                    bench.hold(&[Act::Forward]);
                } else {
                    bench.release();
                }
            }
            other => return Err(format!("{other:?} at {feet}, {:?}", route.planned())),
        }
        for request in bench.frame(FRAME).into_iter().filter_map(moved) {
            bench.accept(&request);
        }
        now += FRAME;
    }
    Err("still on the way".into())
}

#[test]
fn a_routed_walk_strides_up_an_edge_no_higher_than_the_body_takes() {
    for height in [2.5, 3.5, 4.0] {
        let end = walk(height, Vec3::new(30.0, height, -4.0)).unwrap();
        assert!((end.y - height).abs() < 0.1, "{height}: {end}");
    }
    walk(5.0, Vec3::new(30.0, 5.0, -4.0)).unwrap_err();
}
