use super::*;

#[test]
fn the_built_in_file_reads_and_names_only_known_zones() {
    let spots = Spots::built_in();
    for (zone, spot) in spots.iter() {
        assert!(crate::zones::number(zone).is_some(), "{zone}");
        assert!(spot.distance > 0.0, "{zone}");
    }
    assert!(
        BUILT_IN
            .lines()
            .any(|line| line.starts_with("# frame: y x z as /loc prints them")),
        "the header states the frame"
    );
}

#[test]
fn lines_read_back_as_written_and_a_zone_listed_twice_is_refused() {
    let spot = Spot {
        loc: [-12.5, 340.25, 3.75],
        heading: 128.0,
        distance: 22.0,
        pitch: 12.0,
        reviewed: false,
        afloat: false,
    };
    let text = format!("# a comment\n\n{}  # and another\n", spot.line("ecommons"));
    let spots = Spots::parse(&text).unwrap();
    assert_eq!(spots.get("ECommons"), Some(&spot));
    assert_eq!(
        spot.position(),
        WorldPosition {
            x: 340.25,
            y: -12.5,
            z: 3.75,
            heading: 128.0
        }
    );
    let twice = format!("{0}\n{0}\n", spot.line("ecommons"));
    assert!(Spots::parse(&twice).unwrap_err().contains("twice"));
    assert!(Spots::parse("ecommons 1 2 3 4 5 6 maybe").is_err());
    assert!(Spots::parse("ecommons 1 2 three 4 5 6 reviewed").is_err());
    assert!(Spots::parse("ecommons 1 2 3 4 5 reviewed").is_err());
}

#[test]
fn an_afloat_row_reads_back_as_written_and_afloat_alone_is_no_state() {
    let spot = Spot {
        loc: [1.46, -1.04, 313.94],
        heading: 148.0,
        distance: 25.0,
        pitch: 10.0,
        reviewed: true,
        afloat: true,
    };
    let line = spot.line("kedge");
    assert!(line.ends_with("reviewed afloat"), "{line}");
    let spots = Spots::parse(&format!("{line}  # kept: open water\n")).unwrap();
    assert_eq!(spots.get("kedge"), Some(&spot));
    assert_eq!(spots.kept("kedge"), Some("open water"));
    let floor = Spot {
        afloat: false,
        ..spot
    };
    assert!(!floor.line("kedge").contains("afloat"));
    assert_eq!(
        Spots::parse(&floor.line("kedge")).unwrap().get("kedge"),
        Some(&floor)
    );
    assert!(Spots::parse("kedge 1 2 3 4 25 10 afloat").is_err());
    assert!(Spots::parse("kedge 1 2 3 4 25 10 afloat reviewed").is_err());
}

/// A square of floor `half` across each way at height zero, as two
/// upward-facing triangles.
fn floor(half: f32, height: f32) -> Vec<[[f32; 3]; 3]> {
    let (a, b, c, d) = (
        [-half, height, -half],
        [half, height, -half],
        [half, height, half],
        [-half, height, half],
    );
    vec![[a, c, b], [a, d, c]]
}

/// An upright wall from `from` to `to` across the floor, `high` tall.
fn wall(from: [f32; 2], to: [f32; 2], high: f32) -> Vec<[[f32; 3]; 3]> {
    let (a, b, c, d) = (
        [from[0], 0.0, from[1]],
        [to[0], 0.0, to[1]],
        [to[0], high, to[1]],
        [from[0], high, from[1]],
    );
    vec![[a, b, c], [a, c, d]]
}

#[test]
fn a_strip_walled_but_to_the_south_faces_the_character_toward_the_wall() {
    // The character faces the camera's room and the camera sees the
    // long view behind them: on a strip of floor walled to the north
    // (+Z), east and west and open to the south, the long view lies
    // south, so the character faces north, toward the wall, with room
    // left for the camera.
    let (a, b, c, d) = (
        [-80.0, 0.0, -200.0],
        [80.0, 0.0, -200.0],
        [80.0, 0.0, 60.0],
        [-80.0, 0.0, 60.0],
    );
    let mut triangles = vec![[a, c, b], [a, d, c]];
    triangles.extend(wall([-80.0, 60.0], [80.0, 60.0], 40.0));
    triangles.extend(wall([-80.0, -200.0], [-80.0, 60.0], 40.0));
    triangles.extend(wall([80.0, -200.0], [80.0, 60.0], 40.0));
    let world = CollisionWorld::new(triangles).unwrap();
    let spot = propose(
        &world,
        &world,
        &world,
        (Vec3::new(-80.0, 0.0, -200.0), Vec3::new(80.0, 40.0, 60.0)),
        |_| false,
        |_| true,
    )
    .unwrap();
    let feet = eq_client_axes::from_world(Vec3::new(spot.loc[1], spot.loc[0], spot.loc[2]));
    assert!(feet.y.abs() < 0.01, "on the floor: {feet}");
    assert!(feet.z < 60.0, "on this side of the wall: {feet}");
    let yaw = eq_client_axes::render_heading(spot.heading);
    let toward = Vec3::new(yaw.sin(), 0.0, yaw.cos());
    assert!(toward.z > 0.5, "faces the wall: {toward}");
    assert!(spot.distance > 0.0 && spot.distance <= DISTANCE);
    assert!(!spot.reviewed);
}

#[test]
fn a_kept_row_says_why_and_a_kept_row_without_a_reason_is_refused() {
    let spot = Spot {
        loc: [1.0, 2.0, 3.0],
        heading: 0.0,
        distance: 25.0,
        pitch: 10.0,
        reviewed: true,
        afloat: false,
    };
    let text = format!(
        "{}  # kept: pads join the levels\n{}  # a note\n",
        spot.line("erudnint"),
        spot.line("ecommons")
    );
    let spots = Spots::parse(&text).unwrap();
    assert_eq!(spots.kept("ErudNint"), Some("pads join the levels"));
    assert_eq!(spots.kept("ecommons"), None);
    assert_eq!(spots.get("erudnint"), Some(&spot));
    let bare = format!("{}  # kept:  \n", spot.line("erudnint"));
    assert!(Spots::parse(&bare).unwrap_err().contains("reason"));
}

#[test]
fn a_cliff_top_no_walk_reaches_is_never_proposed() {
    // A wide floor with a flat-topped block in its middle, 30 high: the
    // block's top has the longest views and lies nearest the middle, so
    // without a reachability rule it wins; with one that takes only the
    // floor around it, the character stands on that floor.
    let mut triangles = floor(200.0, 0.0);
    triangles.extend(floor(40.0, 30.0));
    for (from, to) in [
        ([-40.0, -40.0], [40.0, -40.0]),
        ([40.0, -40.0], [40.0, 40.0]),
        ([40.0, 40.0], [-40.0, 40.0]),
        ([-40.0, 40.0], [-40.0, -40.0]),
    ] {
        triangles.extend(wall(from, to, 30.0));
    }
    let world = CollisionWorld::new(triangles).unwrap();
    let bounds = (
        Vec3::new(-200.0, 0.0, -200.0),
        Vec3::new(200.0, 30.0, 200.0),
    );
    let height = |spot: Spot| spot.loc[2];
    let anywhere = propose(&world, &world, &world, bounds, |_| false, |_| true).unwrap();
    assert!(
        (height(anywhere) - 30.0).abs() < 0.01,
        "today's rule takes the top: {anywhere:?}"
    );
    let walked = propose(
        &world,
        &world,
        &world,
        bounds,
        |_| false,
        |feet| feet.y < 1.0,
    )
    .unwrap();
    assert!(height(walked).abs() < 0.01, "on the floor: {walked:?}");
    assert!(propose(&world, &world, &world, bounds, |_| false, |_| false).is_none());
}

#[test]
fn in_the_open_the_character_faces_away_from_the_zones_middle() {
    // Every view reaches its limit, so only the way out from the middle
    // tells the directions apart: a quarter turn from the first.
    assert_eq!(
        facing(&[VIEW; DIRECTIONS], Vec3::X, |_, _| true),
        Some((4, VIEW))
    );
    assert_eq!(
        facing(&[VIEW; DIRECTIONS], Vec3::NEG_Z, |_, _| true),
        Some((8, VIEW))
    );
    // A longer view behind still comes first.
    let mut views = [100.0; DIRECTIONS];
    views[12] = VIEW;
    assert_eq!(facing(&views, Vec3::X, |_, _| true), Some((4, 100.0)));
    views[12] = 100.0;
    views[0] = VIEW;
    assert_eq!(
        facing(&views, Vec3::Z, |_, _| true).map(|(front, _)| front),
        Some(8)
    );
}

#[test]
fn a_closed_room_puts_the_character_inside_not_on_its_roof() {
    let mut triangles = floor(50.0, 0.0);
    triangles.extend(floor(50.0, 30.0));
    for (from, to) in [
        ([-50.0, -50.0], [50.0, -50.0]),
        ([50.0, -50.0], [50.0, 50.0]),
        ([50.0, 50.0], [-50.0, 50.0]),
        ([-50.0, 50.0], [-50.0, -50.0]),
    ] {
        triangles.extend(wall(from, to, 30.0));
    }
    let world = CollisionWorld::new(triangles).unwrap();
    let spot = propose(
        &world,
        &world,
        &world,
        (Vec3::new(-50.0, 0.0, -50.0), Vec3::new(50.0, 30.0, 50.0)),
        |_| false,
        |_| true,
    )
    .unwrap();
    assert!(spot.loc[2].abs() < 0.01, "on the room's floor: {spot:?}");
}

#[test]
fn water_and_a_zone_with_no_floor_propose_nothing() {
    let world = CollisionWorld::new(floor(100.0, 0.0)).unwrap();
    let bounds = (
        Vec3::new(-100.0, 0.0, -100.0),
        Vec3::new(100.0, 10.0, 100.0),
    );
    assert!(propose(&world, &world, &world, bounds, |_| true, |_| true).is_none());
    assert!(propose(&world, &world, &world, bounds, |_| false, |_| true).is_some());
}

#[test]
fn a_hidden_collision_shell_cannot_nominate_the_water_below_it() {
    // The proposer used to stand on a hidden collision shell, query dry
    // air there, and write its height. The preview has no drawn shell
    // and stands instead on the passable water surface below it.
    let mut solids = floor(100.0, 60.0);
    solids.extend(floor(100.0, -30.0));
    let world = CollisionWorld::new(solids).unwrap();
    let mut drawn = floor(100.0, 0.0);
    drawn.extend(floor(100.0, -30.0));
    let surfaces = CollisionWorld::new(drawn).unwrap();
    let bounds = (
        Vec3::new(-100.0, -30.0, -100.0),
        Vec3::new(100.0, 60.0, 100.0),
    );
    let wet = |point: Vec3| point.y <= 0.0 && point.y > -30.0;
    assert!(
        propose(&world, &world, &world, bounds, wet, |_| true).is_some(),
        "the old geometry would choose the shell"
    );
    assert!(propose(&world, &surfaces, &surfaces, bounds, wet, |_| true).is_none());
}

#[test]
fn a_hidden_outer_ceiling_does_not_make_a_dungeons_roof_an_interior() {
    let mut drawn = floor(50.0, 0.0);
    drawn.extend(floor(50.0, 30.0));
    for (from, to) in [
        ([-50.0, -50.0], [50.0, -50.0]),
        ([50.0, -50.0], [50.0, 50.0]),
        ([50.0, 50.0], [-50.0, 50.0]),
        ([-50.0, 50.0], [-50.0, -50.0]),
    ] {
        drawn.extend(wall(from, to, 30.0));
    }
    let surfaces = CollisionWorld::new(drawn.clone()).unwrap();
    drawn.extend(floor(50.0, 60.0));
    let solids = CollisionWorld::new(drawn).unwrap();
    let spot = propose(
        &solids,
        &surfaces,
        &surfaces,
        (Vec3::new(-50.0, 0.0, -50.0), Vec3::new(50.0, 60.0, 50.0)),
        |_| false,
        |_| true,
    )
    .unwrap();
    assert!(
        spot.loc[2].abs() < 0.01,
        "inside the room, not on its roof: {spot:?}"
    );
}

#[test]
fn dry_air_above_the_liquid_surface_does_not_make_a_dry_floor() {
    let world = CollisionWorld::new(floor(100.0, 0.0)).unwrap();
    let bounds = (
        Vec3::new(-100.0, 0.0, -100.0),
        Vec3::new(100.0, 10.0, 100.0),
    );
    // Model an exact BSP plane that reports neither kind, with liquid
    // immediately under it. The old feet+1 check sees only dry air.
    assert!(
        propose(
            &world,
            &world,
            &world,
            bounds,
            |point| point.y < 0.0,
            |_| true
        )
        .is_none()
    );
}

#[test]
fn the_first_drawn_floor_below_z_plus_five_is_the_one_checked() {
    let mut triangles = floor(100.0, 0.0);
    triangles.extend(floor(100.0, 3.0));
    let world = CollisionWorld::new(triangles).unwrap();
    let bounds = (
        Vec3::new(-100.0, 0.0, -100.0),
        Vec3::new(100.0, 15.0, 100.0),
    );
    assert!(
        propose(
            &world,
            &world,
            &world,
            bounds,
            |point| point.y > 1.5,
            |_| true
        )
        .is_none()
    );
}

#[test]
fn a_dry_standing_patch_needs_a_dry_camera_orbit() {
    let world = CollisionWorld::new(floor(100.0, 0.0)).unwrap();
    let bounds = (
        Vec3::new(-100.0, 0.0, -100.0),
        Vec3::new(100.0, 10.0, 100.0),
    );
    let wet = |point: Vec3| point.with_y(0.0).length() > 12.0 && point.y <= 0.0;
    assert!(propose(&world, &world, &world, bounds, wet, |_| true).is_none());
}

#[test]
fn an_open_view_over_only_liquid_is_rejected() {
    let world = CollisionWorld::new(floor(200.0, 0.0)).unwrap();
    let wet = |point: Vec3| point.with_y(0.0).length() > 40.0 && point.y <= 0.0;
    assert!(dry_orbit(&world, Vec3::ZERO, DISTANCE, &wet));
    assert!(!dry_background(
        &world,
        Vec3::ZERO,
        0,
        &[VIEW; DIRECTIONS],
        &wet
    ));
    let bounds = (
        Vec3::new(-200.0, 0.0, -200.0),
        Vec3::new(200.0, 10.0, 200.0),
    );
    assert!(propose(&world, &world, &world, bounds, wet, |_| true).is_none());
}

#[test]
fn the_proposal_never_relies_on_a_distance_the_preview_clamps_outward() {
    assert!(facing(&[MIN_DISTANCE + 1.0; DIRECTIONS], Vec3::X, |_, _| true).is_none());
    let (_, room) = facing(&[MIN_DISTANCE + 2.0; DIRECTIONS], Vec3::X, |_, _| true).unwrap();
    assert!((camera_distance(room) - MIN_DISTANCE).abs() < f32::EPSILON);
}
