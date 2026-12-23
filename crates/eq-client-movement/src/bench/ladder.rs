//! Ladders: a solid that a body walks up, by hand and on a script's route.

use super::{
    Bench, ScriptWalk,
    edge::{mapped, routed},
    moved,
    rest::with_body,
};
use crate::{Act, Vec3};
use eq_client_core::movement::{AirborneController, CollisionWorld, smooth_ladder};
use std::time::Duration;

const FRAME: Duration = Duration::from_micros(16_667);
/// How high the floor lies that the ladder leads to.
const TOP: f32 = 24.0;

type Triangles = Vec<[[f32; 3]; 3]>;

/// The flat face with these corners, seen from where they run left about.
fn face(a: Vec3, b: Vec3, c: Vec3, d: Vec3) -> [[[f32; 3]; 3]; 2] {
    [[a, b, c], [a, c, d]].map(|face| face.map(|at| at.to_array()))
}

/// A bar from `low` to `high`, half as thick as `half` each way.
fn bar(low: Vec3, high: Vec3, half: Vec3) -> Triangles {
    let corner = |end: Vec3, x: f32, z: f32| end + half * Vec3::new(x, 0.0, z);
    let around = [(-1.0, -1.0), (-1.0, 1.0), (1.0, 1.0), (1.0, -1.0)];
    (0..4)
        .flat_map(|side| {
            let ((ax, az), (bx, bz)) = (around[side], around[(side + 1) % 4]);
            face(
                corner(low, ax, az),
                corner(low, bx, bz),
                corner(high, bx, bz),
                corner(high, ax, az),
            )
        })
        .collect()
}

/// A ladder of two rails and a rung for each 1.5 up, its foot at the origin,
/// that leans toward +x by this angle and ends a little over the floor at
/// [`TOP`], which begins there. With `shaft`, walls stand close at its sides.
fn scene(degrees: f32, shaft: bool) -> (Triangles, CollisionWorld) {
    let lean = degrees.to_radians().tan();
    let at = |y: f32, z: f32| Vec3::new(y * lean, y, z);
    let brink = TOP * lean + 0.5;
    let level = |y: f32, from: f32| {
        face(
            Vec3::new(from, y, -30.0),
            Vec3::new(from, y, 30.0),
            Vec3::new(50.0, y, 30.0),
            Vec3::new(50.0, y, -30.0),
        )
    };
    let mut ground = level(0.0, -50.0).to_vec();
    ground.extend(level(TOP, brink));
    ground.extend(face(
        Vec3::new(brink, 0.0, -30.0),
        Vec3::new(brink, 0.0, 30.0),
        Vec3::new(brink, TOP, 30.0),
        Vec3::new(brink, TOP, -30.0),
    ));
    if shaft {
        let (near, far) = (Vec3::X * -8.0, Vec3::X * brink);
        let up = Vec3::Y * TOP;
        for side in [Vec3::Z * 2.0, Vec3::Z * -2.0] {
            let wall = face(near + side, far + side, far + side + up, near + side + up);
            let turned = wall.map(|[a, b, c]| [a, c, b]);
            ground.extend(if side.z > 0.0 { turned } else { wall });
        }
    }
    let mut ladder = Triangles::new();
    for z in [-1.6, 1.6] {
        ladder.extend(bar(at(-1.0, z), at(TOP + 1.0, z), Vec3::new(0.3, 0.0, 0.3)));
    }
    let mut rung = 1.0;
    while rung < TOP {
        let ends = [-1.6, 1.6].map(|z| at(rung, z));
        let up = Vec3::Y * 0.3;
        ladder.extend(face(ends[0], ends[1], ends[1] + up, ends[0] + up));
        rung += 1.5;
    }
    let first = u32::try_from(ground.len()).unwrap();
    ground.extend(smooth_ladder(&ladder).unwrap());
    let ladder = first..u32::try_from(ground.len()).unwrap();
    let world = CollisionWorld::new(ground.clone()).unwrap();
    (ground, with_body(world.with_ladders([ladder])))
}

/// The heading into the ladder but for `turn` degrees.
fn east(turn: f32) -> f32 {
    eq_client_core::world_heading((90.0 + turn).to_radians())
}

/// A player before the ladder of `world`, this far to its side, who faces it.
fn climber(world: &CollisionWorld, aside: f32) -> Bench {
    let mut bench = Bench::new(world.clone(), Vec3::new(-6.0, 3.0, aside), east(0.0));
    bench.controls.vertical.airborne = Some(AirborneController::default());
    bench
}

/// Runs `seconds` of frames, or fewer once `done` says so of the feet.
fn run(bench: &mut Bench, seconds: u16, mut done: impl FnMut(Vec3) -> bool) -> bool {
    (0..seconds * 60).any(|_| {
        for request in bench.frame(FRAME).into_iter().filter_map(moved) {
            bench.accept(&request);
        }
        done(bench.origin() - Vec3::Y * 3.0)
    })
}

#[test]
fn a_walk_into_a_ladder_goes_up_it_and_off_onto_the_floor_it_leads_to() {
    for (degrees, shaft) in [(4.0, true), (7.0, false), (7.0, true), (10.0, false)] {
        let (_, world) = scene(degrees, shaft);
        for (aside, turn) in [(0.0, 0.0), (0.5, 20.0), (-0.5, 35.0), (0.4, -35.0)] {
            let mut bench = climber(&world, if shaft { aside / 4.0 } else { aside * 2.0 });
            bench.script.walk = ScriptWalk::Routed;
            bench.hold(&[Act::Forward]);
            // To its foot first, so that a turned one doesn't pass beside it.
            assert!(run(&mut bench, 5, |feet| feet.y > 1.0), "{degrees} {shaft}");
            bench.script.faces = Some(east(turn));
            let up = run(&mut bench, 60, |feet| feet.y > TOP - 0.1);
            let feet = bench.origin() - Vec3::Y * 3.0;
            assert!(up, "{degrees} {shaft} {aside} {turn}: {feet}");
        }
    }
}

#[test]
fn who_stops_on_a_ladder_stays_and_who_backs_off_it_falls_from_there() {
    let (_, world) = scene(7.0, true);
    let mut bench = climber(&world, 0.0);
    bench.script.walk = ScriptWalk::Routed;
    bench.hold(&[Act::Forward]);
    assert!(run(&mut bench, 30, |feet| feet.y > 12.0));
    bench.release();
    run(&mut bench, 1, |_| false);
    let hangs = bench.origin();
    let peak = |bench: &Bench| {
        let body = bench.controls.vertical.airborne.as_ref();
        body.and_then(AirborneController::peak)
    };
    assert!(!run(&mut bench, 5, |feet| (feet.y + 3.0 - hangs.y).abs() > 0.05));
    assert_eq!(peak(&bench), None, "it falls");
    // Away from it.
    bench.script.faces = Some(east(180.0));
    bench.hold(&[Act::Forward]);
    assert!(run(&mut bench, 2, |feet| feet.y + 3.0 < hangs.y - 1.0));
    let from = peak(&bench).unwrap() + 3.0;
    assert!((from - hangs.y).abs() < 0.5, "{from} from {}", hangs.y);
    assert!(run(&mut bench, 5, |feet| feet.y < 0.1));
}

#[test]
fn a_routed_walk_goes_up_a_ladder_that_the_map_knows() {
    let (low, high) = (Vec3::new(-30.0, 0.0, 9.0), Vec3::new(30.0, TOP, -8.0));
    for (degrees, shaft) in [(4.0, true), (7.0, false), (10.0, true)] {
        let (ground, world) = scene(degrees, shaft);
        let end = routed(world.clone(), mapped(&ground, &world), low, high).unwrap();
        assert!((end.y - TOP).abs() < 0.1, "{degrees} {shaft}: {end}");
    }
    // One that leans over who comes to it leads nobody up.
    let (ground, world) = scene(-7.0, false);
    routed(world.clone(), mapped(&ground, &world), low, high).unwrap_err();
}
