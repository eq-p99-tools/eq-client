//! Walk actual routes while suspended and let the spell wear off mid-stride.
use super::{Bench, CollisionWorld, Duration, FlyMode, Vec3, WorldEvent, suspend};
use crate::bench::{edge, rest::with_body};
use std::sync::Arc;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Travel {
    Hover,
    WearOff,
}

fn traverse(
    world: &CollisionWorld,
    mesh: eq_client_core::movement::navmesh::NavMesh,
    start: Vec3,
    end: Vec3,
    travel: Travel,
) -> Result<Vec3, String> {
    let mut bench = Bench::new(world.clone(), start + Vec3::Y * 4.0, 0.);
    bench.controls.granted.speed = Some(20.);
    bench.script.drops = Some((Arc::default(), false));
    suspend(&mut bench, FlyMode::Off);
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
            let feet = traverse(&world, mesh, start, goal, travel).unwrap();
            assert!(crate::walking::reached(feet, goal, 2.), "{feet:?}");
            if travel == Travel::WearOff {
                assert!((feet.y - rise).abs() < 0.1, "{feet:?}");
            } else if rise < 0.0 {
                assert!((feet.y - start.y - 1.0).abs() < 0.1, "{feet:?}");
            }
        }
    }
}
