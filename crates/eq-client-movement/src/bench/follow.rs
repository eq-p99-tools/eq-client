//! NPC pursuit through the engine-free input, collision and command path.
use super::{Bench, floor, moved};
use eq_client_assets::ui::InstalledClient;
use eq_client_core::{
    GameDialect, SpawnKind, SpawnState, WorldEvent, WorldPosition,
    movement::{CollisionWorld, keys::Act},
};
use glam::Vec3;
use std::time::Duration;

fn target(distance: f32) -> SpawnState {
    SpawnState {
        spawn_id: 9,
        name: "FollowFixture".into(),
        kind: SpawnKind::Npc,
        race: 1,
        gender: 2,
        position: WorldPosition {
            y: distance,
            z: 3.0,
            ..WorldPosition::default()
        },
        velocity: [0.0; 3],
        forward: 0.0,
        walk_speed: 0.0,
        run_speed: 0.0,
        size: 6.0,
        invisible: false,
        appearance: eq_client_core::outfit::Appearance::default(),
        level: 1,
        listing: eq_client_core::listing::Listing::default(),
        name_parts: eq_client_core::names::NameParts::default(),
        pet_owner: None,
        hp_percent: Some(100),
        posture: None,
        body_type: None,
        class: Some(1),
    }
}

fn bench(distance: f32) -> Bench {
    let mut bench = Bench::new(CollisionWorld::new(floor(0.0)).unwrap(), Vec3::Y * 3.0, 0.0);
    bench.news([WorldEvent::Spawns(vec![target(distance)])]);
    bench.world.select_target(Some(9));
    bench.follow_asked = Some(crate::FollowAsked);
    bench
}

#[test]
fn npc_follow_moves_at_both_live_distances_on_each_client() {
    let span = Duration::from_millis(50);
    for (client, dialect) in [
        (InstalledClient::Titanium, GameDialect::Titanium),
        (InstalledClient::EqMac, GameDialect::EqMac),
        (InstalledClient::Rof2, GameDialect::Rof2),
    ] {
        for distance in [44.0, 87.0] {
            let mut bench = bench(distance);
            bench.client = client;
            bench.world.carry_as(dialect);
            let first = bench.frames_to_move(span, 30);
            bench.accept(&first);
            assert!(bench.controls.following.is_some());
            for _ in 0..60 {
                for request in bench.frame(span).into_iter().filter_map(moved) {
                    let before = bench.origin();
                    bench.accept(&request);
                    let stride = bench.origin() - before;
                    // No request can exceed the existing 150 ms host-sample
                    // window at 1.4 times this bench's granted run speed.
                    assert!(stride.length() <= 6.0 * 1.4 * 0.15 + 0.01);
                }
            }
            let own = bench.world.player().unwrap().position;
            assert!(own.y > 1.0 && own.y < distance, "{client:?}: {own:?}");
            assert!((bench.origin().y - 3.0).abs() < 0.01);
        }
    }
}

#[test]
fn npc_follow_uses_ordinary_receipts_and_yields_to_manual_input() {
    let span = Duration::from_millis(50);
    let mut bench = bench(87.0);
    let first = bench.frames_to_move(span, 30);
    let before = bench.origin();
    bench.refuse(&first, "test");
    assert_eq!(bench.origin(), before);
    // Check manual takeover on an independently accepted movement history;
    // the arbitrary refusal above must not grant a new movement permission.
    let mut bench = self::bench(87.0);
    bench.controls.granted.backward_speed = Some(3.0);
    let forward = bench.frames_to_move(span, 30);
    bench.accept(&forward);
    let before_back = bench.world.player().unwrap().position.y;
    bench.hold(&[Act::Back]);
    let settling = bench.frames_to_move(span, 30);
    assert!(bench.controls.following.is_none());
    bench.accept(&settling);
    // Calibrated Back must produce actual backward input and movement,
    // with follow ended, after any pending sample has settled.
    let mut saw_backward = false;
    for _ in 0..30 {
        for request in bench.frame(span).into_iter().filter_map(moved) {
            saw_backward |= request.command.mode == crate::MovementMode::Backward;
            bench.accept(&request);
        }
    }
    assert!(saw_backward);
    assert!(bench.world.player().unwrap().position.y < before_back);
}

#[test]
fn npc_follow_does_not_walk_through_a_solid_wall() {
    let mut bench = bench(87.0);
    let mut triangles = floor(0.0).to_vec();
    // Server +Y is renderer +X, the target's direction from this origin.
    for x in [-2.0, 2.0] {
        let faces = [
            [[x, 0.0, -20.0], [x, 0.0, 20.0], [x, 30.0, 20.0]],
            [[x, 0.0, -20.0], [x, 30.0, 20.0], [x, 30.0, -20.0]],
        ];
        for mut face in faces {
            triangles.push(face);
            face.swap(1, 2);
            triangles.push(face);
        }
    }
    bench.collision = CollisionWorld::new(triangles).unwrap();
    let start = bench.origin();
    for _ in 0..120 {
        for request in bench
            .frame(Duration::from_millis(50))
            .into_iter()
            .filter_map(moved)
        {
            bench.accept(&request);
        }
    }
    assert!(bench.controls.following.is_some());
    assert!((bench.origin() - start).length() < 2.01);
}

#[test]
fn npc_follow_stops_emitting_forward_input_when_the_target_leaves() {
    let mut bench = bench(87.0);
    let span = Duration::from_millis(50);
    let first = bench.frames_to_move(span, 30);
    bench.accept(&first);
    let at = bench.origin();
    bench.news([WorldEvent::Despawn(9)]);
    for _ in 0..30 {
        for request in bench.frame(span).into_iter().filter_map(moved) {
            bench.accept(&request);
        }
    }
    assert!(bench.controls.following.is_none());
    assert!((bench.origin() - at).length() < 0.01);
}
