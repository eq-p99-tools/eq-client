//! A missing region refuses the move. An admitted region with no floor lets the body fall.
use super::{Bench, floor, moved};
use eq_client_assets::regions::ZoneRegions;
use eq_client_core::movement::{AirborneController, CollisionWorld};
use glam::Vec3;
use std::time::Duration;

#[test]
fn an_own_fall_stays_at_the_start_when_its_endpoint_has_no_region() {
    let start = Vec3::Y * 8.;
    for (regions, falls) in [
        (ZoneRegions::test_region_above(8.), false),
        (ZoneRegions::test_region_above(-100.), true),
        (ZoneRegions::default(), true),
    ] {
        let mut bench = Bench::new(CollisionWorld::new(floor(-500.)).unwrap(), start, 0.);
        bench.regions = regions;
        bench.controls.vertical.airborne = Some(AirborneController::default());
        for _ in 0..12 {
            for request in bench
                .frame(Duration::from_millis(50))
                .into_iter()
                .filter_map(moved)
            {
                bench.accept(&request);
            }
        }
        if falls {
            assert!(bench.origin().y < start.y);
        } else {
            assert_eq!(bench.origin(), start);
        }
    }
}
