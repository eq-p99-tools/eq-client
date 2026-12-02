//! Auto-duck under a low ceiling, run through the whole step: a walk the
//! ceiling refuses stays where it is, and the next frame ducks, once,
//! where the player's options have Titanium do so.
use super::{Bench, PLAYER, moved};
use crate::PlayerBody;
use eq_client_core::{
    ClientCommand, Posture, PostureCommand, PostureState, WorldEvent,
    movement::{CollisionWorld, keys::Act},
    stamp::Stamped,
};
use glam::Vec3;
use std::time::Duration;

/// A level surface 40 units on a side at this height, facing up or down.
fn plane(height: f32, up: bool) -> Vec<[[f32; 3]; 3]> {
    let mut faces = vec![
        [
            [-20.0, height, -20.0],
            [-20.0, height, 20.0],
            [20.0, height, 20.0],
        ],
        [
            [-20.0, height, -20.0],
            [20.0, height, 20.0],
            [20.0, height, -20.0],
        ],
    ];
    if !up {
        for face in &mut faces {
            face.swap(1, 2);
        }
    }
    faces
}

/// The postures these commands ask for.
fn postures(commands: &[ClientCommand]) -> Vec<Posture> {
    commands
        .iter()
        .filter_map(|command| match command {
            ClientCommand::Posture(Stamped {
                command: PostureCommand::Set { posture, .. },
                ..
            }) => Some(*posture),
            _ => None,
        })
        .collect()
}

#[test]
fn a_walk_the_ceiling_refuses_ducks_once_on_the_next_frame_where_allowed() {
    let frame = Duration::from_micros(16_667);
    for (auto_duck, auto_stand) in [(false, false), (true, false), (false, true), (true, true)] {
        // A human standing in a room 7.9 high: room to stand, none to walk.
        let room =
            CollisionWorld::new(plane(0.0, true).into_iter().chain(plane(7.9, false))).unwrap();
        let mut bench = Bench::new(room, Vec3::new(0.0, 3.75, 0.0), 0.0);
        bench.body = PlayerBody {
            feet_offset: 3.75,
            height: 6.677_319_5,
            size: 6.0,
        };
        bench.auto_duck = auto_duck;
        bench.auto_stand = auto_stand;
        bench.news([WorldEvent::Posture {
            spawn_id: PLAYER,
            posture: PostureState::Standing,
        }]);
        let stays = bench.world.player().unwrap().position;
        bench.hold(&[Act::Forward]);

        let first = bench.frame(frame);
        assert!(bench.controls.vertical.headroom_refused, "{first:?}");
        assert!(postures(&first).is_empty(), "{first:?}");
        assert!(
            first
                .iter()
                .cloned()
                .filter_map(moved)
                .any(|request| request.command.position == stays),
            "the refused walk's sample stays: {first:?}"
        );

        let second = bench.frame(frame);
        let expected = if auto_duck {
            vec![Posture::Ducking]
        } else {
            Vec::new()
        };
        assert_eq!(
            postures(&second),
            expected,
            "duck={auto_duck}, stand={auto_stand}"
        );

        // No second ask before the session shows the posture.
        let third = bench.frame(frame);
        assert!(postures(&third).is_empty(), "{third:?}");
        assert_eq!(
            bench.world.posture(PLAYER),
            Some(PostureState::Standing),
            "the posture changes when the session says so"
        );
    }
}
