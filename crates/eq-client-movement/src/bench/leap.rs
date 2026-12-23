//! Running jumps over gaps on a script's route.

use super::{
    Bench,
    edge::{followed, mapped},
    rest::with_body,
};
use crate::Vec3;
use eq_client_core::movement::CollisionWorld;

/// How fast an unhurried player runs, in units a second.
const RUN: f32 = 29.6;

type Triangles = Vec<[[f32; 3]; 3]>;

/// Two floors 40 wide this far apart along x, the second one `high`, and a
/// deep one between them that nothing leads out of.
fn gap(wide: f32, high: f32) -> Triangles {
    let floor = |y: f32, a: f32, b: f32| {
        [
            [[a, y, -20.0], [a, y, 20.0], [b, y, 20.0]],
            [[a, y, -20.0], [b, y, 20.0], [b, y, -20.0]],
        ]
    };
    let wall = |x: f32, top: f32, out: f32| {
        [
            [
                [x, -30.0, -20.0 * out],
                [x, -30.0, 20.0 * out],
                [x, top, 20.0 * out],
            ],
            [
                [x, -30.0, -20.0 * out],
                [x, top, 20.0 * out],
                [x, top, -20.0 * out],
            ],
        ]
    };
    let floors = [floor(0.0, -40.0, 0.0), floor(high, wide, wide + 40.0)];
    let mut ground = floors.concat();
    ground.extend(floor(-30.0, 0.0, wide));
    ground.extend(wall(0.0, 0.0, -1.0));
    ground.extend(wall(wide, high, 1.0));
    ground
}

/// Where a walk at `speed` over this gap ends, and the lowest the feet got;
/// from `slowed` along x on they go at a quarter of it.
fn over(
    (wide, high): (f32, f32),
    (start, end): (f32, f32),
    speed: f32,
    slowed: Option<f32>,
) -> (Result<Vec3, String>, f32) {
    let ground = gap(wide, high);
    let world = with_body(CollisionWorld::new(ground.clone()).unwrap());
    let map = mapped(&ground, &world);
    let mut bench = Bench::new(world, Vec3::new(-25.0, 3.0, start), 0.0);
    bench.controls.granted.speed = Some(speed);
    let mut lowest = 0.0_f32;
    let goal = Vec3::new(wide + 25.0, high, end);
    let ends = followed(bench, map, goal, |bench, feet| {
        lowest = lowest.min(feet.y);
        if slowed.is_some_and(|at| feet.x > at) {
            bench.controls.granted.speed = Some(speed / 4.0);
        }
    });
    (ends, lowest)
}

#[test]
fn a_routed_walk_jumps_a_gap_and_goes_on() {
    for gap in [
        (6.0, 0.0),
        (10.0, 0.0),
        (13.0, 0.0),
        (13.8, -1.7),
        (10.0, 2.0),
    ] {
        for places in [(0.0, 0.0), (12.0, -12.0), (-9.0, 4.0)] {
            let (end, lowest) = over(gap, places, RUN, None);
            let end = end.unwrap_or_else(|why| panic!("{gap:?} {places:?}: {why}"));
            assert!((end.y - gap.1).abs() < 0.1, "{gap:?} {places:?}: {end}");
            // One who just makes it is lifted over the edge, as up a step.
            assert!(
                lowest > gap.1.min(0.0) - 2.0,
                "{gap:?} {places:?}: {lowest}"
            );
        }
    }
}

#[test]
fn nobody_jumps_a_gap_their_own_speed_does_not_carry_them_over() {
    // Too wide, too slow, and slowed down on the way there.
    for (wide, speed, slowed) in [
        (17.0, RUN, None),
        (10.0, 14.0, None),
        (10.0, RUN, Some(-8.0)),
    ] {
        let (end, lowest) = over((wide, 0.0), (0.0, 0.0), speed, slowed);
        // As near as they get, without a step that the drop check had to stop.
        let why = end.unwrap_err();
        assert!(!why.starts_with("drop"), "{wide} {speed} {slowed:?}: {why}");
        assert!(lowest > -0.1, "{wide} {speed} {slowed:?}: {lowest}");
    }
}
