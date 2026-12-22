use super::super::water::LIQUID_5;
use super::*;
use crate::movement::{Liquid, Liquids};
use std::ops::Range;

struct Pool;
impl Liquids for Pool {
    fn body_region(&self, at: Vec3) -> Option<u8> {
        Some(if at.y < 0. { 5 } else { 0 })
    }
    fn surface_water_identity(&self, point: Vec3) -> Option<usize> {
        (self.liquid_at(point) == Some(Liquid::Water)).then_some(0)
    }
    fn surface_water_below(
        &self,
        origin: Vec3,
        bottom: f32,
        water: SurfaceRegion,
        region: usize,
    ) -> Option<f32> {
        (origin.is_finite()
            && bottom.is_finite()
            && origin.y > 0.
            && bottom < 0.
            && water == SurfaceRegion::Water
            && region == 0)
            .then_some(0.)
    }
    fn surface_region(&self, at: Vec3) -> Option<SurfaceRegion> {
        if !at.is_finite() || at.y == 0. {
            None
        } else if at.y < 0. {
            Some(SurfaceRegion::Water)
        } else {
            Some(SurfaceRegion::Air)
        }
    }
    fn surface_segment(&self, from: Vec3, to: Vec3, water: SurfaceRegion) -> bool {
        water == SurfaceRegion::Water
            && from.is_finite()
            && to.is_finite()
            && self.surface_region(from).is_some()
            && self.surface_region(to).is_some()
    }
    fn liquid_at(&self, at: Vec3) -> Option<Liquid> {
        (at.y < 0.).then_some(Liquid::Water)
    }
    fn passes_through(&self, from: Vec3, to: Vec3, liquid: Liquid) -> bool {
        liquid == Liquid::Water && (from.y < 0. || to.y < 0.)
    }
    fn water_surface_exit(&self, from: Vec3, to: Vec3) -> bool {
        from.y < 0. && to.y > 0.
    }
    fn first_outside(&self, from: Vec3, to: Vec3, _: Liquid) -> Option<Range<f64>> {
        if from.y < 0. && to.y < 0. {
            None
        } else {
            Some(0.0..1.0)
        }
    }
    fn within(&self, _: Vec3, _: Vec3) -> Option<Box<dyn Liquids>> {
        None
    }
}
fn pool(floor: f32) -> CollisionWorld {
    CollisionWorld::new([
        [
            [-100., floor, -100.],
            [1000., floor, 100.],
            [1000., floor, -100.],
        ],
        [
            [-100., floor, -100.],
            [-100., floor, 100.],
            [1000., floor, 100.],
        ],
    ])
    .unwrap()
    .with_liquids(Pool)
    .with_swim_origin(3.75)
}
fn stroke(pitch: f32, ms: u64) -> SurfaceStroke {
    SurfaceStroke {
        set: LIQUID_5,
        input: WetInput {
            horizontal: [1.7, 0.],
            vertical: 1.7 * pitch.to_radians().sin(),
            jump: false,
        },
        seconds: std::time::Duration::from_millis(ms).as_secs_f32(),
        height: 6.677_319_5,
    }
}
fn reference(pitch: f32, millis: u64) -> (f64, f64) {
    // Independent f64 transcription of the fixed-60 read. Whole frames
    // update velocity once; the last partial uses that same velocity.
    let (mut x, mut y, mut vx, mut vy) = (0., -0.1, 0., 0.);
    let mut wet = true;
    let mut units = millis * 60;
    while units > 0 {
        let covered = units.min(1000);
        vy -= 0.4 / 3.;
        if wet {
            vx = 0.95 * vx + 0.025 * 1.7;
            vy = 0.2 * vy + 0.8 * 1.7 * f64::from(pitch).to_radians().sin();
        } else {
            vx *= 0.99;
            vy *= 0.99;
            // The swim pose's clear (0x4c08ad): the soles stay wet here.
            if vy > 0. && vy < 1. {
                vy = 0.;
            }
        }
        #[allow(clippy::cast_precision_loss)] // At most 1000 integer clock units.
        let seconds_in_steps = covered as f64 / 3000.;
        x += vx * seconds_in_steps;
        y += vy * seconds_in_steps;
        wet = y < 0.;
        units -= covered;
    }
    (x, y)
}
#[test]
fn surface_owner_matrix_carries_clock_and_joins_only_numeric_remainders() {
    for pitch in [15., 60., 85.] {
        for cadence in [
            &[100_u64][..],
            &[150][..],
            &[250][..],
            &[100, 117, 167, 200, 250][..],
        ] {
            let world = pool(-1000.);
            let (mut feet, mut state) = (Vec3::Y * -3.85, None);
            let mut tails = 0;
            let mut elapsed = 0;
            let mut deep = WetVelocity::default();
            for i in 0..50 {
                let ms = cadence[i % cadence.len()];
                let input = stroke(pitch, ms);
                let plan =
                    SurfaceClock::plan(state.as_ref(), &world, feet, WetVelocity::default(), input)
                        .unwrap_or_else(|e| {
                            panic!("pitch{pitch} cadence{cadence:?} row{i}: {e:?}")
                        });
                assert!(plan.checks > 0 && plan.pieces <= 16);
                assert!(plan.tails <= 1);
                tails += plan.tails;
                let (mut left, mut deep_h, mut deep_path) = (input.seconds, 0., 0.);
                while left > 0. {
                    let p = deep
                        .advance_piece(WetFrameMedium::Water(input.set), input.input, left)
                        .unwrap();
                    left -= p.seconds;
                    let delta = Vec3::new(p.horizontal[0], p.vertical, p.horizontal[1]);
                    deep_h += f64::from(delta.x);
                    deep_path += delta.as_dvec3().length();
                }
                assert!(f64::from(plan.feet.x - feet.x) <= deep_h);
                assert!(plan.path <= deep_path);
                elapsed += ms;
                let (x, y) = reference(pitch, elapsed);
                assert!((f64::from(plan.feet.x) - x).abs() < 0.000_2);
                assert!((f64::from(plan.feet.y) + 3.75 - y).abs() < 0.000_2);
                feet = plan.feet;
                state = Some(plan.clock);
            }
            assert!(tails > 0);
        }
    }
}
#[test]
fn surface_trials_do_not_mutate_the_original_and_contact_declines() {
    let clear = pool(-1000.);
    let first = SurfaceClock::plan(
        None,
        &clear,
        Vec3::Y * -3.85,
        WetVelocity::default(),
        stroke(15., 100),
    )
    .unwrap();
    let original = first.clock.velocity();
    let _ = SurfaceClock::plan(
        Some(&first.clock),
        &clear,
        first.feet,
        original,
        stroke(15., 117),
    )
    .unwrap();
    assert_eq!(first.clock.velocity(), original);
    let changed = pool(-1000.);
    assert!(matches!(
        SurfaceClock::plan(
            Some(&first.clock),
            &changed,
            first.feet,
            original,
            stroke(15., 100)
        ),
        Err(SurfaceDecline::Context)
    ));
    let floor = pool(-3.85);
    assert!(matches!(
        SurfaceClock::plan(
            None,
            &floor,
            Vec3::Y * -3.85,
            WetVelocity::default(),
            stroke(15., 100)
        ),
        Err(SurfaceDecline::Contact)
    ));
}
#[test]
fn surface_whole_wet_tracker_preserves_native_velocity_bits() {
    let world = pool(-1000.);
    let feet = Vec3::Y * -20.;
    let input = stroke(0., 100);
    let plan = SurfaceClock::plan(None, &world, feet, WetVelocity::default(), input).unwrap();
    assert!(!plan.active);
    let mut ordinary = WetVelocity::default();
    ordinary.advance(input.set, input.input, input.seconds);
    assert_eq!(ordinary, plan.clock.velocity());
    let mut partial = WetVelocity::default();
    partial.advance(input.set, input.input, 0.117);
    let remaining = partial.frame_phase().unwrap().remaining_seconds;
    let recovered = SurfaceClock::plan(None, &world, feet, partial, input).unwrap();
    assert_eq!(recovered.boundary_delay, remaining);
    assert!(!recovered.active);
    let mut expected = partial;
    expected.advance(input.set, input.input, input.seconds);
    assert_eq!(recovered.clock.velocity(), expected);
}

#[test]
fn surface_retake_requires_a_checked_wet_boundary_not_a_crossing_guess() {
    let world = pool(-1000.);
    let mut seed = WetVelocity::default();
    let input = stroke(85., 100);
    seed.advance(input.set, input.input, 0.117);
    assert!(!seed.frame_phase().unwrap().at_boundary);
    // The stored partial moves out of water before its first boundary.
    // The old medium cannot be inferred from the new endpoint.
    assert!(matches!(
        SurfaceClock::plan(None, &world, Vec3::Y * -3.750_001, seed, input),
        Err(SurfaceDecline::Region)
    ));
    let mut short = input;
    short.seconds = seed.frame_phase().unwrap().remaining_seconds / 2.;
    assert!(matches!(
        SurfaceClock::plan(None, &world, Vec3::Y * -20., seed, short),
        Err(SurfaceDecline::Phase)
    ));
    assert!(matches!(
        SurfaceClock::plan(None, &pool(-20.), Vec3::Y * -20., seed, input),
        Err(SurfaceDecline::Contact)
    ));
}

#[test]
fn a_spawn_or_door_moving_nearby_keeps_the_clock_and_one_reaching_the_body_declines() {
    use super::super::{CollisionInstance, CollisionMesh};
    use glam::Quat;
    // A wall square to the swimmer's +x stroke.
    let wall = [
        [[0., -5., -5.], [0., 5., -5.], [0., -5., 5.]],
        [[0., 5., -5.], [0., 5., 5.], [0., -5., 5.]],
    ];
    let mesh = Arc::new(CollisionMesh::new(wall).unwrap());
    let base = pool(-1000.);
    let spawn = |at| {
        let mut world = base.clone();
        world.set_spawn_instances(vec![(
            8,
            CollisionInstance::new(Arc::clone(&mesh), at, Quat::IDENTITY).unwrap(),
        )]);
        world
    };
    // A door's collider is made anew at each place it swings through.
    let door = |at: Vec3| {
        let mut world = base.clone();
        let placed = wall.map(|face| face.map(|corner| (Vec3::from_array(corner) + at).to_array()));
        world.set_door_obstacles(vec![(4, Arc::new(CollisionMesh::new(placed).unwrap()))]);
        world
    };
    let worlds: [&dyn Fn(Vec3) -> CollisionWorld; 2] = [&spawn, &door];
    for world in worlds {
        let first = SurfaceClock::plan(
            None,
            &world(Vec3::new(50., -4., 50.)),
            Vec3::Y * -3.85,
            WetVelocity::default(),
            stroke(15., 100),
        )
        .unwrap();
        // It moves on: every plan continues the same clock.
        let mut plan = first;
        for step in 1..20_u8 {
            let at = Vec3::new(50. - f32::from(step), -4., 50.);
            plan = SurfaceClock::plan(
                Some(&plan.clock),
                &world(at),
                plan.feet,
                plan.clock.velocity(),
                stroke(15., 100),
            )
            .unwrap_or_else(|reason| panic!("step {step}: {reason:?}"));
        }
        // Across the swimmer's next stroke it declines it.
        let ahead = plan.feet + Vec3::new(0.8, 3., 0.);
        assert!(matches!(
            SurfaceClock::plan(
                Some(&plan.clock),
                &world(ahead),
                plan.feet,
                plan.clock.velocity(),
                stroke(15., 100),
            ),
            Err(SurfaceDecline::Contact | SurfaceDecline::Shortened)
        ));
    }
}

/// The pool with a wall across +x at `at`, for a swimmer with the program's
/// body.
fn walled(at: f32) -> CollisionWorld {
    use super::super::{BodySphere, HeadroomProbe};
    let radius = 1.78;
    CollisionWorld::new([
        [[at, -50., -500.], [at, 50., -500.], [at, -50., 500.]],
        [[at, 50., -500.], [at, 50., 500.], [at, -50., 500.]],
        [
            [-100., -900., -500.],
            [900., -900., 0.],
            [-100., -900., 500.],
        ],
    ])
    .unwrap()
    .with_liquids(Pool)
    .with_swim_origin(3.75)
    .with_body_sphere(BodySphere::new(radius, 3.75, 1.9))
    .with_body_room(
        HeadroomProbe {
            floor_radius: 0.375,
            ceiling_radius: radius,
            floor_bias: 0.001,
            floor_offset: 0.,
            retreat: 0.001,
            permits_missing_floor: true,
            permits_missing_ceiling: true,
        },
        7.5,
        0.5,
    )
    .with_body_regions(1.9, false)
}

#[test]
fn a_wall_at_the_surface_turns_the_run_along_it_and_does_not_end_it() {
    let world = walled(5.);
    let speed = 1.7_f32;
    let (sin, cos) = 40_f32.to_radians().sin_cos();
    let input = WetInput {
        horizontal: [speed * cos, speed * sin],
        vertical: speed * 0.26,
        jump: false,
    };
    let aim = SurfaceStroke {
        input,
        ..stroke(15., 100)
    };
    let mut feet = Vec3::Y * -3.85;
    let mut clock: Option<SurfaceClock> = None;
    let mut met = 0;
    for step in 0..40 {
        let velocity = clock
            .as_ref()
            .map_or_else(WetVelocity::default, SurfaceClock::velocity);
        let plan = SurfaceClock::plan(clock.as_ref(), &world, feet, velocity, aim)
            .unwrap_or_else(|reason| panic!("step {step} at {feet}: {reason:?}"));
        met += u32::from((plan.feet - feet - plan.led).with_y(0.).length() > 0.01);
        feet = plan.feet;
        assert!(feet.x < 5. - 1.7, "step {step} at {feet}");
        clock = Some(plan.clock);
    }
    assert!(met > 20, "the wall turned only {met} strokes");
    // Four seconds along a wall 50 degrees off the stroke.
    assert!(feet.z > 20., "ended at {feet}");
}

#[test]
fn a_sample_that_starts_on_a_wall_is_pushed_off_by_no_more_than_a_frame() {
    let world = walled(5.);
    let height = 6.677_319_5;
    let feet = Vec3::new(5. - 1.78 - 0.000_5, -8., 0.);
    for degrees in [10_f32, 30., 50., 70.] {
        let (sin, cos) = degrees.to_radians().sin_cos();
        let ahead = Vec3::new(cos, 0., sin);
        let delta = ahead * 1.4;
        let behind = |to: Vec3| -(to - feet).dot(ahead);
        let end = world.wet_sample(feet, delta, 0.1, height, ahead * -0.3);
        assert!(
            behind(end) <= delta.length() / 6. + 0.001,
            "{degrees}: {end}"
        );
    }
    // One whole move is the program's answer to one frame of that length.
    let ahead = Vec3::new(0.5, 0., 0.75_f32.sqrt());
    let whole = world.wet_step(feet, ahead * 1.4, height);
    assert!(-(whole - feet).x > 0.3, "{whole}");
}

#[test]
fn a_hops_frame_keeps_its_rise_and_is_pushed_back_no_further_than_the_guard_allows() {
    let height = 6.677_319_5;
    let frame = crate::movement::water::WET_FRAME_SECONDS;
    let hop = Vec3::new(0.38, 0.71, 0.);
    // Just under the surface with nothing met: the whole frame, not a stop
    // at the water's edge.
    let world = walled(50.);
    let feet = world.swim_probe(height) * -1. - Vec3::Y * 0.02;
    let end = world.wet_sample(feet, hop, frame, height, Vec3::NEG_X * 0.28);
    assert!((end - feet).distance(hop) < 0.002, "{end}");
    // A solid can turn the frame; the share of it along `back` is held to
    // the length of `back`, and the frame is shortened as a whole.
    let world = walled(5.);
    let feet = feet.with_x(5. - 1.78 - 0.000_5);
    let along = Vec3::new(0.19, 0.71, 0.33);
    let free = world.wet_sample(feet, along, frame, height, Vec3::Z * 9.) - feet;
    let held = world.wet_sample(feet, along, frame, height, Vec3::Z * 0.1) - feet;
    assert!(free.z > 0.3 && free.y > 0.7, "{free}");
    assert!((held.z - 0.1).abs() < 0.001, "{held}");
    assert!(held.distance(free * (held.z / free.z)) < 0.001, "{held}");
}
