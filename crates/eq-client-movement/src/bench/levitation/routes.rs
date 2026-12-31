//! Walk actual routes while suspended and let the spell wear off mid-stride.
use super::{Bench, CollisionWorld, Duration, FlyMode, Vec3, WorldEvent, suspend};
use crate::bench::{edge, rest::with_body};
use std::sync::Arc;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Travel {
    Ground,
    Hover,
    WearOff,
}

fn traverse(
    world: &CollisionWorld,
    mesh: Option<eq_client_core::movement::navmesh::NavMesh>,
    start: Vec3,
    end: Vec3,
    travel: Travel,
) -> Result<Vec3, String> {
    let height = if travel == Travel::Ground { 3.0 } else { 4.0 };
    let mut bench = Bench::new(world.clone(), start + Vec3::Y * height, 0.);
    bench.controls.granted.speed = Some(20.);
    bench.script.drops = Some((Arc::default(), false));
    if travel != Travel::Ground {
        suspend(&mut bench, FlyMode::Off);
    }
    let expire = travel == Travel::WearOff;
    let mut wore_off = false;
    let feet = edge::followed(
        bench,
        (mesh, world),
        end,
        Duration::from_millis(33),
        std::convert::identity,
        |bench, feet| {
            if expire && !wore_off && (feet - start).with_y(0.).length() >= 7. {
                bench.news([WorldEvent::BuffSnapshot(Vec::new())]);
                assert!(!crate::levitation::active(
                    bench.client,
                    &bench.online.world,
                    bench.spells
                ));
                wore_off = true;
            }
        },
    )?;
    assert_eq!(wore_off, expire);
    Ok(feet)
}

#[test]
fn routed_levitation_crosses_a_rise_and_a_drop_even_when_the_buff_ends() {
    for rise in [1.5, -0.75] {
        let ground = edge::ledge(rise);
        for travel in [Travel::Hover, Travel::WearOff] {
            let goal = Vec3::new(25., rise, 0.);
            let start = Vec3::new(-25., 0., 0.);
            let world = with_body(CollisionWorld::new(ground.clone()).unwrap());
            let mesh = edge::mapped(&ground, &world);
            let feet = traverse(&world, Some(mesh), start, goal, travel).unwrap();
            assert!(crate::walking::reached(feet, goal, 2.), "{feet:?}");
            if travel == Travel::WearOff {
                assert!((feet.y - rise).abs() < 0.1, "{feet:?}");
            } else if rise < 0.0 {
                assert!((feet.y - start.y - 1.0).abs() < 0.1, "{feet:?}");
            }
        }
    }
}

#[test]
#[ignore = "set EQ_SURVEY_DIR to a local Titanium installation"]
fn seeded_hover_routes_over_installed_terrain() {
    let directory = std::env::var_os("EQ_SURVEY_DIR").expect("EQ_SURVEY_DIR");
    let mut seed = 2263_u32;
    let mut next = || {
        seed = seed.wrapping_mul(1_664_525).wrapping_add(1_013_904_223);
        f32::from((seed >> 16) as u16) / 65536.
    };
    for zone in ["arena", "qeynos2", "gfaydark", "ecommons"] {
        let terrain = eq_client_assets::load_zone_collision(std::path::Path::new(&directory), zone)
            .unwrap()
            .collision;
        let world = with_body(CollisionWorld::new(terrain).unwrap());
        let mut count = 0;
        for _ in 0..1000 {
            let at = Vec3::new((next() - 0.5) * 300., 8., (next() - 0.5) * 300.);
            let Some(y) = world.ground(at, 10., 80.) else {
                continue;
            };
            let start = at.with_y(y);
            let direction = Vec3::new(1., 0., next() - 0.5).normalize();
            let end = start + direction * (22. + next() * 14.);
            let Some(z) = world.ground(end, 1.5, 0.9) else {
                continue;
            };
            let goal = end.with_y(z);
            // Use the grid planner over the complete installed terrain.
            // Choose walks an ordinary player can complete on this terrain.
            if !traverse(&world, None, start, goal, Travel::Ground)
                .is_ok_and(|feet| crate::walking::reached(feet, goal, 2.))
            {
                continue;
            }
            for travel in [Travel::Hover, Travel::WearOff] {
                let result = traverse(&world, None, start, goal, travel);
                assert!(
                    result
                        .as_ref()
                        .is_ok_and(|feet| crate::walking::reached(*feet, goal, 2.)),
                    "{zone} {start:?} {goal:?} {travel:?} {result:?}"
                );
            }
            count += 1;
            if count == 8 {
                break;
            }
        }
        eprintln!("{zone} {count} pairs");
        assert_eq!(count, 8, "{zone}");
    }
}
