//! A still body with no key held: it comes down onto the floor its own step
//! finds, and from then on the client says nothing.

use super::{Bench, floor, stepped};
use crate::{Act, Vec3};
use eq_client_core::movement::{AirborneController, BodySphere, CollisionWorld, HeadroomProbe};
use eq_client_core::{ClientCommand, PostureState, StepCommand};
use eq_network_game::world::WorldEvent;
use std::time::Duration;

const FRAME: Duration = Duration::from_micros(16_667);

/// The body a live Titanium session gives its player: the sphere and the
/// room it needs, with the standing height of the bench's body.
fn with_body(world: CollisionWorld) -> CollisionWorld {
    let radius = 1.4;
    world
        .with_titanium_walking(3.0)
        .with_body_sphere(BodySphere::new(radius, 3.0, 1.9))
        .with_body_room(
            HeadroomProbe {
                floor_radius: 0.3,
                ceiling_radius: radius,
                floor_bias: 0.001,
                floor_offset: 0.0,
                retreat: 0.001,
                permits_missing_floor: false,
                permits_missing_ceiling: true,
            },
            6.0,
            0.5,
        )
}

/// Ground 200 units across through the origin, rising `degrees` toward
/// `toward` degrees: two triangles, their seam under the origin.
fn slope(degrees: f32, toward: f32) -> Vec<[[f32; 3]; 3]> {
    let rise = degrees.to_radians().tan();
    let (sin, cos) = toward.to_radians().sin_cos();
    floor(0.0)
        .into_iter()
        .map(|triangle| {
            triangle.map(|[x, _, z]| {
                let (x, z) = (x / 10.0, z / 10.0);
                [x, rise * (x * cos + z * sin), z]
            })
        })
        .collect()
}

/// A player who can fall, with the feet here.
fn placed(collision: CollisionWorld, feet: Vec3, seated: bool) -> Bench {
    let mut bench = Bench::new(collision, feet + Vec3::Y * 3.0, 0.0);
    bench.controls.vertical.airborne = Some(AirborneController::default());
    if seated {
        let spawn_id = bench.world.player().unwrap().spawn_id;
        bench.news([WorldEvent::Posture {
            spawn_id,
            posture: PostureState::Sitting,
        }]);
    }
    bench
}

/// Runs `frames` with no key held, each step answered, and gives what was
/// sent.
fn wait(bench: &mut Bench, frames: usize) -> Vec<ClientCommand> {
    let mut all = Vec::new();
    for _ in 0..frames {
        for command in bench.frame(FRAME) {
            all.push(command.clone());
            let Some(step) = stepped(command) else {
                continue;
            };
            match step.command {
                StepCommand::Move(request) => {
                    bench.accept(&eq_client_core::stamp::Stamped {
                        stamp: step.stamp,
                        command: request,
                    });
                }
                StepCommand::Turn { heading, .. } => bench.accept_turn(step.stamp, heading),
                _ => {}
            }
        }
    }
    all
}

fn feet(bench: &Bench) -> f32 {
    bench.origin().y - bench.body.feet_offset
}

#[test]
fn a_still_body_on_any_slope_settles_and_then_sends_nothing() {
    // On the seam of the slope's triangles and off it.
    for (degrees, at) in (0u8..=50)
        .step_by(5)
        .flat_map(|degrees| [(degrees, Vec3::ZERO), (degrees, Vec3::new(3.0, 0.0, 1.0))])
    {
        for toward in (0u16..360).step_by(40) {
            let slope = slope(f32::from(degrees), f32::from(toward));
            let world = with_body(CollisionWorld::new(slope).unwrap());
            let floor = world
                .body_candidate_floor(at + Vec3::Y * 20.0, 3.0)
                .unwrap();
            // 0.02 is what the step itself takes for standing, 0.12 and 0.4
            // are inside the program's on-ground test, 1.5 is past it.
            for (gap, seated) in [
                (0.02, false),
                (0.12, false),
                (0.4, false),
                (1.5, false),
                (0.02, true),
                (0.12, true),
                (0.4, true),
            ] {
                let on = format!("{degrees} toward {toward} at {at}, {gap} over, seated {seated}");
                let mut bench = placed(world.clone(), at.with_y(floor + gap), seated);
                wait(&mut bench, 60);
                let sent = wait(&mut bench, 60);
                assert!(sent.is_empty(), "{on}: {} sent, {:?}", sent.len(), sent[0]);
                let over = feet(&bench) - floor;
                assert!(over.abs() < 0.06, "{on}: rests {over} over its floor");
            }
        }
    }
}

#[test]
fn a_walk_that_stops_on_a_slope_sends_its_stop_and_then_nothing() {
    for degrees in [10u8, 25, 35, 45] {
        for toward in (0u16..360).step_by(40) {
            let slope = slope(f32::from(degrees), f32::from(toward));
            let mut bench = placed(
                with_body(CollisionWorld::new(slope).unwrap()),
                Vec3::ZERO,
                false,
            );
            wait(&mut bench, 60);
            let start = bench.origin();
            bench.hold(&[Act::Forward]);
            wait(&mut bench, 60);
            assert!((bench.origin() - start).with_y(0.0).length() > 1.0);
            bench.release();
            wait(&mut bench, 60);
            let sent = wait(&mut bench, 60);
            assert!(
                sent.is_empty(),
                "{degrees} toward {toward}: {} sent, {:?}",
                sent.len(),
                sent[0]
            );
        }
    }
}

#[test]
fn a_still_body_with_no_room_stops_asking_and_comes_down_when_it_has_room() {
    // On its floor the body needs 6.5 and has 6.4, so its own step is
    // refused, and would be again until something changes.
    let under = |ceiling: bool| {
        let slab = floor(6.4).map(|[a, b, c]| [a, c, b]);
        let room = floor(0.0)
            .into_iter()
            .chain(slab.into_iter().filter(|_| ceiling));
        with_body(CollisionWorld::new(room).unwrap())
    };
    let mut bench = placed(under(true), Vec3::new(3.0, 0.25, 1.0), false);
    let before = bench.origin();
    let sent = wait(&mut bench, 240);
    assert!(sent.is_empty(), "{} sent, {:?}", sent.len(), sent[0]);
    assert_eq!(bench.origin(), before, "no room, no move");
    bench.collision = under(false);
    wait(&mut bench, 60);
    assert!(feet(&bench).abs() < 0.01, "{}", feet(&bench));
    assert_eq!(wait(&mut bench, 60).len(), 0);
}
