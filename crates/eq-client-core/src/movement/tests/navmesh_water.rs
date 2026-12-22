//! Synthetic lakes, sewers and ledges a route has to swim.
use super::*;
use crate::movement::liquids::Boxes;
use crate::movement::{
    Fallback, Liquid, Navigator, Passage, PathProgress, Planned, RouteSearch, Scope, SearchRequest,
};
use std::sync::Arc;

const HEIGHT: f32 = 6.0;
/// The top of the water.
const SURFACE: f32 = -1.0;

/// A strip of ground 40 wide through these points, each `(x, y)`.
fn strip(points: &[(f32, f32)]) -> Vec<[[f32; 3]; 3]> {
    points
        .windows(2)
        .flat_map(|pair| {
            let ((a, ay), (b, by)) = (pair[0], pair[1]);
            quad([a, ay, -20.0], [a, ay, 20.0], [b, by, 20.0], [b, by, -20.0])
        })
        .collect()
}

fn zone(triangles: &[[[f32; 3]; 3]], water: Vec<(Vec3, Vec3)>) -> (CollisionWorld, MeshNavigator) {
    let boxes = water
        .into_iter()
        .map(|(low, high)| (low, high, Liquid::Water))
        .collect();
    let world = CollisionWorld::new(triangles.to_vec())
        .unwrap()
        .with_liquids(Boxes(boxes));
    let (mesh, _) = NavMesh::build_in(
        triangles,
        Some(&world),
        &settings(),
        2,
        &AtomicBool::new(false),
    )
    .unwrap();
    (world, MeshNavigator::new(Arc::new(mesh)))
}

/// A lake 100 across and 20 deep between two sloping banks.
fn lake() -> (CollisionWorld, MeshNavigator) {
    let ground = strip(&[
        (-90.0, 0.0),
        (-50.0, 0.0),
        (-10.0, -20.0),
        (10.0, -20.0),
        (50.0, 0.0),
        (90.0, 0.0),
    ]);
    let water = (
        Vec3::new(-90.0, -40.0, -20.0),
        Vec3::new(90.0, SURFACE, 20.0),
    );
    zone(&ground, vec![water])
}

fn search(
    mesh: &MeshNavigator,
    world: &CollisionWorld,
    (start, goal): (Vec3, Vec3),
    swims: Option<f32>,
) -> (PathProgress, Box<dyn RouteSearch>) {
    let mut search = mesh.search(SearchRequest {
        start,
        goal,
        reach: 1.0,
        height: HEIGHT,
        doors: Vec::new(),
        pads: Arc::default(),
        lifts: Arc::default(),
        drops: 0.0,
        swims,
        ducks: None,
        scope: Scope::Whole,
        goal_height: Some(1.0),
    });
    for _ in 0..1000 {
        match search.advance(world, 256) {
            PathProgress::Searching => (),
            progress => return (progress, search),
        }
    }
    panic!("the search did not finish");
}

fn found(progress: PathProgress) -> Vec<Vec3> {
    match progress {
        PathProgress::Found(path) => path,
        other => panic!("no way was found: {other:?}"),
    }
}

/// The positions of `path` swum to.
fn swum(path: &[Vec3], search: &dyn RouteSearch) -> Vec<Vec3> {
    path.iter()
        .zip(search.passages())
        .filter(|(_, passage)| *passage == Some(Passage::Swim))
        .map(|(at, _)| *at)
        .collect()
}

fn fallback(search: &dyn RouteSearch) -> Option<Fallback> {
    match search.planned() {
        Planned::Mesh { fallback, .. } => fallback,
        Planned::Grid => panic!("the mesh planned nothing"),
    }
}

#[test]
fn a_lake_with_no_dry_way_round_is_swum_with_the_head_out() {
    let (world, mesh) = lake();
    let ends = (Vec3::new(-80.0, 0.0, 0.0), Vec3::new(80.0, 0.0, 0.0));
    let (progress, search) = search(&mesh, &world, ends, Some(0.0));
    let path = found(progress);
    let swum = swum(&path, &*search);
    assert_eq!(fallback(&*search), None);
    assert!(swum.len() >= 6, "{path:?}");
    for at in &swum {
        assert!(at.y + HEIGHT > SURFACE, "the head goes under at {at}");
        assert!(at.y < SURFACE - HEIGHT / 2.0, "out of the water at {at}");
        assert!(at.z.abs() < 5.0, "straight across, not {at}");
    }
    assert!(path.last().unwrap().distance(ends.1) < 1.0);
}

#[test]
fn a_walker_who_keeps_out_of_water_has_no_way_over_a_lake() {
    let (world, mesh) = lake();
    let ends = (Vec3::new(-80.0, 0.0, 0.0), Vec3::new(80.0, 0.0, 0.0));
    let (progress, _) = search(&mesh, &world, ends, None);
    assert!(!matches!(progress, PathProgress::Found(_)), "{progress:?}");
}

/// Two pools in one floor, joined by nothing but a tunnel `long` under it.
fn pools(long: f32) -> (CollisionWorld, MeshNavigator) {
    let end = long / 2.0;
    // Each pool is a basin with a bank to walk out by, open to the tunnel at
    // its foot; the tunnel is 10 high.
    let bank = strip(&[
        (-end - 120.0, 0.0),
        (-end - 80.0, 0.0),
        (-end - 20.0, -30.0),
    ]);
    let mirrored = |triangle: [[f32; 3]; 3]| {
        let [a, b, c] = triangle.map(|[x, y, z]| [-x, y, z]);
        [a, c, b]
    };
    let far: Vec<_> = bank.iter().copied().map(mirrored).collect();
    let bed = strip(&[(-end - 20.0, -30.0), (end + 20.0, -30.0)]);
    let roof = block([-end, -20.0, -20.0], [end, 20.0, 20.0]);
    let under = quad(
        [-end, -20.0, -20.0],
        [end, -20.0, -20.0],
        [end, -20.0, 20.0],
        [-end, -20.0, 20.0],
    );
    let ground = [bank, far, bed, roof, under.to_vec()].concat();
    let water = (
        Vec3::new(-end - 120.0, -60.0, -20.0),
        Vec3::new(end + 120.0, SURFACE, 20.0),
    );
    zone(&ground, vec![water])
}

#[test]
fn a_tunnel_under_water_is_swum_for_as_long_as_the_breath_lasts() {
    let (world, mesh) = pools(60.0);
    let ends = (Vec3::new(-140.0, 0.0, 0.0), Vec3::new(140.0, 0.0, 0.0));
    let (progress, held) = search(&mesh, &world, ends, Some(150.0));
    let path = found(progress);
    let deepest = swum(&path, &*held)
        .into_iter()
        .map(|at| at.y)
        .fold(0.0, f32::min);
    assert!(deepest + HEIGHT <= -20.0, "{path:?}");
    let (progress, _) = search(&mesh, &world, ends, Some(50.0));
    assert!(!matches!(progress, PathProgress::Found(_)), "{progress:?}");
}

#[test]
fn water_that_goes_on_past_the_top_of_a_shaft_gives_no_air() {
    // The far pool's water has no surface anywhere near, as in a shaft drawn
    // without a lid: a way in and out of it stays down where it came in.
    let long = 60.0;
    let (world, mesh) = pools(long);
    let end = long / 2.0;
    let boxes = vec![
        (
            Vec3::new(-end - 120.0, -60.0, -20.0),
            Vec3::new(0.0, SURFACE, 20.0),
            Liquid::Water,
        ),
        (
            Vec3::new(0.0, -60.0, -20.0),
            Vec3::new(end + 20.0, 400.0, 20.0),
            Liquid::Water,
        ),
    ];
    let world = world.with_liquids(Boxes(boxes));
    let bank = Vec3::new(-140.0, 0.0, 0.0);
    let shaft = Vec3::new(end + 10.0, -28.0, 0.0);
    for ends in [(bank, shaft), (shaft, bank)] {
        let (progress, held) = search(&mesh, &world, ends, Some(150.0));
        let path = found(progress);
        assert_eq!(fallback(&*held), None);
        let highest = path.iter().filter(|at| at.x > 0.0).map(|at| at.y);
        assert!(highest.fold(f32::MIN, f32::max) < -20.0, "{path:?}");
    }
}

#[test]
fn one_already_under_water_is_led_out_however_far_it_is() {
    let (world, mesh) = pools(60.0);
    let bank = Vec3::new(-140.0, 0.0, 0.0);
    let middle = Vec3::new(0.0, -28.0, 0.0);
    let (progress, _) = search(&mesh, &world, (bank, middle), Some(5.0));
    assert!(!matches!(progress, PathProgress::Found(_)), "{progress:?}");
    let (progress, out) = search(&mesh, &world, (middle, bank), Some(5.0));
    let path = found(progress);
    assert_eq!(fallback(&*out), None);
    assert!(path.last().unwrap().distance(bank) < 1.0, "{path:?}");
}

#[test]
fn a_place_under_water_is_swum_to_and_from() {
    let (world, mesh) = lake();
    let bank = Vec3::new(-80.0, 0.0, 0.0);
    let deep = Vec3::new(3.0, -17.0, 5.0);
    let (progress, there) = search(&mesh, &world, (bank, deep), Some(200.0));
    let path = found(progress);
    assert_eq!(fallback(&*there), None);
    assert!(path.last().unwrap().distance(deep) < 0.1, "{path:?}");
    let (progress, up) = search(&mesh, &world, (deep, bank), Some(200.0));
    let path = found(progress);
    assert_eq!(fallback(&*up), None);
    assert!(path.last().unwrap().distance(bank) < 1.0, "{path:?}");
    // From one place in the water to another.
    let near = Vec3::new(6.0, -15.0, 8.0);
    let (progress, both) = search(&mesh, &world, (deep, near), Some(200.0));
    let path = found(progress);
    assert_eq!(swum(&path, &*both), path);
    assert!(path.last().unwrap().distance(near) < 0.1, "{path:?}");
}

#[test]
fn a_dry_way_is_taken_however_much_shorter_the_water_is() {
    // A bridge along the lake's one side.
    let (world, mesh) = {
        let mut ground = strip(&[
            (-90.0, 0.0),
            (-50.0, 0.0),
            (-10.0, -20.0),
            (10.0, -20.0),
            (50.0, 0.0),
            (90.0, 0.0),
        ]);
        ground.extend(quad(
            [-55.0, 0.2, 12.0],
            [-55.0, 0.2, 20.0],
            [55.0, 0.2, 20.0],
            [55.0, 0.2, 12.0],
        ));
        let water = (
            Vec3::new(-90.0, -40.0, -20.0),
            Vec3::new(90.0, SURFACE, 20.0),
        );
        zone(&ground, vec![water])
    };
    let ends = (Vec3::new(-80.0, 0.0, -10.0), Vec3::new(80.0, 0.0, -10.0));
    let (progress, dry) = search(&mesh, &world, ends, Some(200.0));
    let path = found(progress);
    assert_eq!(swum(&path, &*dry), Vec::<Vec3>::new(), "{path:?}");
}

#[test]
fn a_ledge_over_water_is_a_way_in_but_not_out() {
    // A quay 6 over the water on one side, a bank on the other.
    let ground = [
        strip(&[(-90.0, 5.0), (-30.0, 5.0)]),
        quad(
            [-30.0, 5.0, -20.0],
            [-30.0, 5.0, 20.0],
            [-30.0, -20.0, 20.0],
            [-30.0, -20.0, -20.0],
        )
        .to_vec(),
        strip(&[(-30.0, -20.0), (10.0, -20.0), (50.0, 0.0), (90.0, 0.0)]),
    ]
    .concat();
    let water = (
        Vec3::new(-30.0, -40.0, -20.0),
        Vec3::new(90.0, SURFACE, 20.0),
    );
    let (world, mesh) = zone(&ground, vec![water]);
    let ends = (Vec3::new(-80.0, 5.0, 0.0), Vec3::new(80.0, 0.0, 0.0));
    let (progress, off) = search(&mesh, &world, ends, Some(0.0));
    let path = found(progress);
    assert!(!swum(&path, &*off).is_empty(), "{path:?}");
    let (progress, _) = search(&mesh, &world, (ends.1, ends.0), Some(0.0));
    assert!(!matches!(progress, PathProgress::Found(_)), "{progress:?}");
}

#[test]
fn a_wide_sea_is_crossed_without_a_search_all_over_it() {
    // Two beaches 1,600 apart on open water as wide, with a rock 500 across
    // between them: far more of it than one search looks at.
    let near = strip(&[(-840.0, 0.0), (-800.0, -20.0)]);
    let far = strip(&[(800.0, -20.0), (840.0, 0.0)]);
    let rock = block([-20.0, -60.0, -250.0], [20.0, 30.0, 250.0]).to_vec();
    let sea = (
        Vec3::new(-840.0, -60.0, -840.0),
        Vec3::new(840.0, SURFACE, 840.0),
    );
    let (world, mesh) = zone(&[near, far, rock].concat(), vec![sea]);
    let ends = (Vec3::new(-839.0, -0.5, 0.0), Vec3::new(839.0, -0.5, 0.0));
    let (progress, search) = search(&mesh, &world, ends, Some(0.0));
    let path = found(progress);
    assert!(swum(&path, &*search).len() > 100, "{}", path.len());
    let (looked, _) = search.searched();
    assert!(looked < 20_000, "{looked}");
}

/// The farthest `path` from `start` goes with the head under in one go.
fn longest_dive(start: Vec3, path: &[Vec3], search: &dyn RouteSearch) -> f32 {
    let (mut at, mut run, mut most) = (start, 0.0_f32, 0.0_f32);
    for to in swum(path, search) {
        for share in super::super::shares(at.distance(to), 0.2).windows(2) {
            if at.lerp(to, share[0]).y + HEIGHT < SURFACE {
                run += at.distance(to) * (share[1] - share[0]);
                most = most.max(run);
            } else {
                run = 0.0;
            }
        }
        at = to;
    }
    most
}

#[test]
fn a_dive_counts_from_the_surface_and_back_to_it() {
    // A wall 50 deep across a basin of 70.
    let ground = [
        strip(&[(-60.0, -70.0), (60.0, -70.0)]),
        block([-30.0, -50.0, -20.0], [30.0, 20.0, 20.0]).to_vec(),
        quad(
            [-30.0, -50.0, -20.0],
            [30.0, -50.0, -20.0],
            [30.0, -50.0, 20.0],
            [-30.0, -50.0, 20.0],
        )
        .to_vec(),
        strip(&[(60.0, 0.0), (90.0, 0.0)]),
    ]
    .concat();
    let water = (
        Vec3::new(-60.0, -90.0, -20.0),
        Vec3::new(60.0, SURFACE, 20.0),
    );
    let (world, mesh) = zone(&ground, vec![water]);
    let ends = (Vec3::new(-50.0, -5.0, 0.0), Vec3::new(50.0, -5.0, 0.0));
    let mut found = 0;
    for breath in [60.0, 120.0, 140.0, 160.0, 180.0, 200.0, 240.0] {
        let (progress, held) = search(&mesh, &world, ends, Some(breath));
        if let PathProgress::Found(path) = progress {
            let most = longest_dive(ends.0, &path, &*held);
            assert!(most <= breath, "{most} on {breath}");
            found += 1;
        }
    }
    assert!((2..6).contains(&found), "{found}");
}

#[test]
fn a_straightened_way_comes_up_where_the_search_did() {
    let bed = strip(&[(-840.0, 0.0), (-800.0, -40.0), (800.0, -40.0), (840.0, 0.0)]);
    let sea = (
        Vec3::new(-840.0, -60.0, -20.0),
        Vec3::new(840.0, SURFACE, 20.0),
    );
    let (world, mesh) = zone(&bed, vec![sea]);
    let bank = Vec3::new(-839.0, -0.5, 0.0);
    let deep = Vec3::new(600.0, -30.0, 5.0);
    let afloat = Vec3::new(-700.0, -5.0, 0.0);
    for (start, goal) in [(afloat, deep), (bank, deep), (deep, bank)] {
        let (progress, held) = search(&mesh, &world, (start, goal), Some(150.0));
        let most = longest_dive(start, &found(progress), &*held);
        assert!(most <= 60.0, "{most} from {start}");
    }
}
