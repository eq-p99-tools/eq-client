use super::*;
use crate::movement::{Liquid, Liquids};

const PEOPLE: Size = Size {
    hunter: 6.0,
    quarry: 5.0,
};
const FRAME: f32 = 1.0 / 30.0;

type Triangle = [[f32; 3]; 3];

/// A square of floor, `half` each way, at `height(x, z)` on its corners.
fn floor(half: f32, height: impl Fn(f32, f32) -> f32) -> Vec<Triangle> {
    let corner = |x: f32, z: f32| [x, height(x, z), z];
    let (a, b, c, d) = (
        corner(-half, -half),
        corner(-half, half),
        corner(half, half),
        corner(half, -half),
    );
    vec![[a, b, c], [a, c, d]]
}

/// A wall between two corners, both faces solid.
fn wall(from: [f32; 2], to: [f32; 2], top: f32) -> Vec<Triangle> {
    let low = |[x, z]: [f32; 2]| [x, -5.0, z];
    let high = |[x, z]: [f32; 2]| [x, top, z];
    vec![
        [low(from), high(from), high(to)],
        [low(from), high(to), low(to)],
        [low(from), high(to), high(from)],
        [low(from), low(to), high(to)],
    ]
}

fn world(triangles: Vec<Triangle>) -> CollisionWorld {
    CollisionWorld::new(triangles).unwrap()
}

/// Water a unit deep beyond x 80.
struct Lake;

impl Liquids for Lake {
    fn liquid_at(&self, point: Vec3) -> Option<Liquid> {
        (point.x > 80.0 && point.y < 1.0).then_some(Liquid::Water)
    }

    fn passes_through(&self, from: Vec3, to: Vec3, _: Liquid) -> bool {
        [from, to].iter().any(|at| self.liquid_at(*at).is_some())
    }

    fn within(&self, _: Vec3, _: Vec3) -> Option<Box<dyn Liquids>> {
        Some(Box::new(Self))
    }
}

/// Runs `seconds` of chases, one creature after another, and checks each frame
/// against the one before; gives how many creatures fell.
fn run(ground: &CollisionWorld, start: Vec3, seconds: f32, worn: f32) -> u32 {
    let mut chase = Chase::new(ground, start, 7, PEOPLE).expect("room to run");
    let mut last = chase.step(0.0, ground);
    let mut fell = 0;
    let mut elapsed = 0.0;
    while elapsed < seconds {
        elapsed += FRAME;
        let frame = chase.step(FRAME, ground);
        for (now, before) in [(frame.hunter, last.hunter), (frame.quarry, last.quarry)] {
            assert!(now.feet.is_finite() && now.yaw.is_finite());
            let floor = ground
                .ground(now.feet, 4.0, 4.0)
                .unwrap_or_else(|| panic!("over a floor at {elapsed}: {now:?}"));
            assert!((floor - now.feet.y).abs() <= worn, "{elapsed}: {now:?}");
            let moved = now.feet.with_y(0.0).distance(before.feet.with_y(0.0));
            assert!(moved <= 34.0 * FRAME, "{elapsed}: moved {moved}");
            let climbed = (now.feet.y - before.feet.y).abs();
            assert!(climbed <= 1.2, "{elapsed}: climbed {climbed}");
            let turned = track::between(before.yaw, now.yaw).abs();
            assert!(turned <= TURN * FRAME + 0.001, "{elapsed}: turned {turned}");
        }
        let off = frame.eye.distance(frame.hunter.feet);
        assert!((3.0..=75.0).contains(&off), "{elapsed}: camera {off} off");
        let jump = frame.eye.distance(last.eye);
        assert!(jump <= 4.0, "{elapsed}: the camera jumped {jump}");
        assert!(frame.look_at.distance(last.look_at) <= 4.0);
        last = frame;
        if frame.over {
            fell += 1;
            chase.next(ground, u64::from(fell), PEOPLE);
            let next = chase.step(0.0, ground);
            assert_eq!((next.eye, next.look_at), (frame.eye, frame.look_at));
            assert_eq!(next.hunter, frame.hunter);
            assert!(!next.over);
            last.quarry = next.quarry;
        }
    }
    fell
}

#[test]
fn a_flat_plain_holds_chases_for_ten_minutes_near_where_they_started() {
    // The edge is well past where a chase turns back.
    let ground = world(floor(300.0, |_, _| 0.0));
    let fell = run(&ground, Vec3::ZERO, 600.0, 0.01);
    assert!((12..40).contains(&fell), "{fell} fell");
}

#[test]
fn a_blow_lands_before_the_creature_is_struck_and_the_last_one_kills() {
    let ground = world(floor(300.0, |_, _| 0.0));
    for seed in 0..20 {
        let mut chase = Chase::new(&ground, Vec3::ZERO, seed, PEOPLE).unwrap();
        let mut seen: Vec<Act> = Vec::new();
        let mut lay = 0.0;
        let mut longest: f32 = 0.0;
        for _ in 0..3000 {
            let frame = chase.step(FRAME, &ground);
            let apart = frame.hunter.feet.distance(frame.quarry.feet);
            longest = longest.max(apart);
            if frame.hunter.act != Act::Moves {
                assert!((3.0..8.0).contains(&apart), "struck from {apart}");
                let faces = track::toward(frame.hunter.feet, frame.quarry.feet).unwrap();
                assert!(track::between(frame.hunter.yaw, faces).abs() < 0.3);
            }
            for act in [frame.hunter.act, frame.quarry.act] {
                if act != Act::Moves && !seen.contains(&act) {
                    seen.push(act);
                }
            }
            if frame.quarry.act == Act::Dead {
                lay += FRAME;
            }
            if frame.over {
                break;
            }
        }
        let blows = blows(seed);
        let mut wanted = Vec::new();
        for count in 1..=blows {
            wanted.push(Act::Strikes { count });
            wanted.push(if count == blows {
                Act::Dead
            } else {
                Act::Struck { count }
            });
        }
        assert_eq!(seen, wanted, "seed {seed}");
        assert!((2.9..3.2).contains(&lay), "lay {lay}");
        assert!((14.0..32.0).contains(&longest), "got {longest} away");
    }
}

#[test]
fn slopes_and_stairs_are_climbed_without_popping() {
    let slope = world(floor(300.0, |x, _| x * 0.4));
    assert!(run(&slope, Vec3::ZERO, 120.0, 0.5) > 1);
    // Stairs two units high and eight deep, up along x.
    let mut stairs = Vec::new();
    for step in -40_i16..40 {
        let (low, high) = (f32::from(step) * 8.0, f32::from(step + 1) * 8.0);
        let top = f32::from(step) * 2.0;
        let rise = |x, y| [[x, y, -300.0], [x, y, 300.0]];
        let [near, far] = rise(low, top);
        let [near_edge, far_edge] = rise(high, top);
        let [near_top, far_top] = rise(high, top + 2.0);
        stairs.extend([
            [near, far, far_edge],
            [near, far_edge, near_edge],
            [near_edge, far_edge, far_top],
            [near_edge, far_top, near_top],
        ]);
    }
    assert!(run(&world(stairs), Vec3::new(4.0, 0.0, 0.0), 120.0, 2.0) > 1);
}

#[test]
fn walls_and_trees_are_run_round_and_never_through() {
    let mut triangles = floor(300.0, |_, _| 0.0);
    // A room 180 wide with a wall across part of it, and trunks about.
    let corners = [[-90.0, -90.0], [90.0, -90.0], [90.0, 90.0], [-90.0, 90.0]];
    for side in 0..4 {
        triangles.extend(wall(corners[side], corners[(side + 1) % 4], 40.0));
    }
    triangles.extend(wall([-90.0, 40.0], [20.0, 40.0], 40.0));
    for [x, z] in [[30.0, -30.0], [-40.0, -40.0], [50.0, 10.0], [-30.0, 10.0]] {
        triangles.extend(wall([x - 1.5, z], [x + 1.5, z], 40.0));
        triangles.extend(wall([x, z - 1.5], [x, z + 1.5], 40.0));
    }
    let ground = world(triangles);
    assert!(run(&ground, Vec3::ZERO, 300.0, 0.01) > 3);
    let mut chase = Chase::new(&ground, Vec3::ZERO, 3, PEOPLE).unwrap();
    let mut last = chase.step(0.0, &ground);
    for _ in 0..6000 {
        let frame = chase.step(FRAME, &ground);
        for (now, before) in [(frame.hunter, last.hunter), (frame.quarry, last.quarry)] {
            let up = Vec3::Y * 2.0;
            let moved = now.feet - before.feet;
            if let Some(way) = moved.try_normalize() {
                let hit = ground.ray_distance(before.feet + up, way, moved.length());
                assert_eq!(hit, None, "{now:?}");
            }
        }
        last = frame;
        if frame.over {
            chase.next(&ground, 5, PEOPLE);
            last = chase.step(0.0, &ground);
        }
    }
}

#[test]
fn an_island_and_a_lake_shore_are_never_left() {
    let island = world(floor(80.0, |_, _| 0.0));
    assert!(run(&island, Vec3::ZERO, 300.0, 0.01) > 3);
    let shore = world(floor(300.0, |_, _| 0.0)).with_liquids(Lake);
    let mut chase = Chase::new(&shore, Vec3::ZERO, 1, PEOPLE).unwrap();
    for turn in 0..9000 {
        let frame = chase.step(FRAME, &shore);
        assert!(frame.quarry.feet.x < 80.0 && frame.hunter.feet.x < 80.0);
        if frame.over {
            chase.next(&shore, turn, PEOPLE);
        }
    }
}

#[test]
fn no_chase_starts_without_a_floor_or_room() {
    let start = |ground: &CollisionWorld, at| Chase::new(ground, at, 1, PEOPLE).is_some();
    assert!(!start(&world(floor(15.0, |_, _| 0.0)), Vec3::ZERO));
    let plain = world(floor(300.0, |_, _| 0.0));
    assert!(start(&plain, Vec3::ZERO));
    assert!(!start(&plain, Vec3::new(500.0, 0.0, 0.0)));
    assert!(!start(&plain, Vec3::new(0.0, 50.0, 0.0)));
    assert!(!start(&plain, Vec3::NAN));
}

#[test]
fn any_frame_time_is_followed_and_a_seed_gives_one_chase() {
    let ground = world(floor(300.0, |_, _| 0.0));
    let play = |seed| {
        let mut chase = Chase::new(&ground, Vec3::ZERO, seed, PEOPLE).unwrap();
        let mut last = chase.step(0.0, &ground);
        for seconds in [0.0, 1.0, 0.001, 30.0, f32::NAN, -1.0, 0.016, 1.0, 1.0] {
            let frame = chase.step(seconds, &ground);
            let actors = [
                frame.hunter.feet,
                frame.quarry.feet,
                frame.eye,
                frame.look_at,
            ];
            assert!(actors.iter().all(|place| place.is_finite()));
            assert!(frame.hunter.feet.distance(last.hunter.feet) <= RUN + 1.0);
            last = frame;
        }
        last
    };
    assert_eq!(play(4), play(4));
    assert_ne!(play(4), play(5));
}

#[test]
fn both_are_seen_left_of_the_form() {
    let ground = world(floor(300.0, |_, _| 0.0));
    let mut chase = Chase::new(&ground, Vec3::ZERO, 2, PEOPLE).unwrap();
    let half = (22.5_f32).to_radians().tan() * 16.0 / 9.0;
    let (mut frames, mut seen) = (0_u16, 0_u16);
    for turn in 0..9000 {
        let frame = chase.step(FRAME, &ground);
        if frame.over {
            chase.next(&ground, turn, PEOPLE);
        }
        // A creature not yet reached is out of view.
        if frame.hunter.feet.distance(frame.quarry.feet) > 26.0 {
            continue;
        }
        frames += 1;
        let ahead = (frame.look_at - frame.eye).normalize();
        let right = ahead.cross(Vec3::Y).normalize();
        let across = |actor: Actor| {
            let way = actor.feet - frame.eye;
            way.dot(right) / way.dot(ahead) / half
        };
        let (hunter, quarry) = (across(frame.hunter), across(frame.quarry));
        assert!(f32::midpoint(hunter, quarry) < 0.25, "{hunter} {quarry}");
        seen += u16::from([hunter, quarry].iter().all(|x| (-0.97..0.56).contains(x)));
    }
    assert!(
        f32::from(seen) > 0.97 * f32::from(frames),
        "{seen} of {frames}"
    );
}

#[test]
fn the_camera_comes_in_before_a_wall_that_stays_in_the_way() {
    let mut triangles = floor(300.0, |_, _| 0.0);
    // A long lane, with walls 10 to each side.
    triangles.extend(wall([-10.0, -290.0], [-10.0, 290.0], 40.0));
    triangles.extend(wall([10.0, -290.0], [10.0, 290.0], 40.0));
    let ground = world(triangles);
    let size = PEOPLE;
    let (hunter, quarry) = (Vec3::ZERO, Vec3::Z * 10.0);
    let mut view = View::new(&ground, (hunter, quarry), 0.0, size);
    for _ in 0..90 {
        view.follow(&ground, (hunter, quarry), 0.0, size, FRAME);
    }
    let (eye, _) = view.placed();
    assert!(eye.x.abs() < 10.0, "{eye}");
}

#[test]
fn everyone_in_the_chase_has_a_model_and_every_place_a_spot() {
    for (index, creature) in CREATURES.iter().enumerate() {
        let model = crate::races::model(creature.race, creature.gender);
        assert!(model.is_some(), "{}", creature.name);
        for seed in 0..50 {
            assert_ne!(super::creature(seed, Some(index)), index);
        }
    }
    let picked: std::collections::HashSet<_> = (0..500).map(|seed| creature(seed, None)).collect();
    assert_eq!(picked.len(), CREATURES.len());
    let strangers: Vec<_> = (0..500).map(stranger).collect();
    for someone in &strangers {
        assert!(crate::races::race_name(someone.race).is_some());
        assert!(someone.gender < 2 && someone.face < 8 && someone.weapon > 0);
        let weapons: Vec<_> = weapons_from(someone.weapon).collect();
        assert_eq!((weapons[0], weapons.len()), (someone.weapon, WEAPONS.len()));
    }
    let kinds: std::collections::HashSet<_> =
        strangers.iter().map(|one| (one.race, one.gender)).collect();
    assert_eq!(kinds.len(), 24);
    for place in PLACES {
        assert!(crate::select_spots::Spots::built_in().get(place).is_some());
    }
}
