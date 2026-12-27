//! One nearby list split at the same boundary by both local hosts.
use eq_client_core::{SpawnKind, SpawnState, WorldEvent, WorldPosition};
use serde_json::Value;

const FIRST: [u16; 12] = [22, 23, 20, 21, 18, 19, 16, 17, 14, 15, 12, 13];
const MOVED: [u16; 12] = [10, 22, 23, 20, 21, 18, 19, 16, 17, 14, 15, 12];
const FULL: [u16; 12] = [13, 11, 24, 25, 26, 27, 28, 29, 30, 31, 32, 33];

fn actor(spawn_id: u16) -> SpawnState {
    // Two actors at each distance. A hidden body falls between the pages.
    let x = match spawn_id {
        7 => 1.5,
        8 => 6.5,
        0..=6 | 9 => 0.0,
        10..=23 => f32::from((25 - spawn_id) / 2),
        _ => f32::from(spawn_id - 16),
    };
    SpawnState {
        body_type: (spawn_id == 8).then_some(65),
        class: None,
        spawn_id,
        name: "a_rat".into(),
        kind: SpawnKind::Npc,
        race: 1,
        gender: 0,
        position: WorldPosition {
            x,
            ..WorldPosition::default()
        },
        velocity: [0.0; 3],
        forward: 0.0,
        walk_speed: 0.0,
        run_speed: 0.0,
        size: 6.0,
        invisible: spawn_id == 7,
        appearance: eq_client_core::appearance::Appearance::default(),
        level: 1,
        listing: eq_client_core::listing::Listing::default(),
        name_parts: eq_client_core::names::NameParts::default(),
        pet_owner: None,
        hp_percent: None,
        posture: None,
    }
}

fn check(status: &Value, first: &[u16], more: &[u16], truncated: bool) {
    let agent = &status["agent"];
    for (field, expected) in [("nearby", first), ("nearby_more", more)] {
        let rows = agent[field]
            .as_array()
            .unwrap_or_else(|| panic!("missing {field}"));
        assert_eq!(rows.len(), expected.len(), "{field}");
        for (row, &id) in rows.iter().zip(expected) {
            assert_eq!(row["spawn_id"], id, "{field}");
            assert!(row["revision"].as_u64().is_some_and(|n| n > 0), "{row}");
        }
    }
    assert_eq!(agent["nearby_truncated"], truncated);
}

/// Deliver each event to a fresh host with player 9 and inspect its next published status.
///
/// # Panics
/// A host includes a hidden actor, loses order, misreports overflow or reuses an identity.
pub fn compare(mut publish: impl FnMut(WorldEvent) -> Value) {
    // Insert each pair in reverse ID order. Include self and two hidden spawns.
    let initial = (12..=23).rev().chain([9, 8, 7]).map(actor).collect();
    check(&publish(WorldEvent::Spawns(initial)), &FIRST, &[], false);
    let before = publish(WorldEvent::Spawns(vec![actor(11), actor(10)]));
    check(&before, &FIRST, &[10, 11], false);
    let still = publish(WorldEvent::HealthPercent {
        spawn_id: 9,
        percent: 84,
    });
    for field in ["nearby", "nearby_more"] {
        assert_eq!(still["agent"][field], before["agent"][field]);
    }

    let moved = publish(WorldEvent::Position {
        spawn_id: 10,
        position: WorldPosition {
            x: 0.5,
            ..WorldPosition::default()
        },
        velocity: [0.0; 3],
        forward: 0.0,
        turn: 0.0,
    });
    check(&moved, &MOVED, &[13, 11], false);
    assert_eq!(
        moved["agent"]["nearby"][0]["revision"],
        before["agent"]["nearby_more"][0]["revision"]
    );
    assert_eq!(
        moved["agent"]["nearby_more"][0],
        before["agent"]["nearby"][11]
    );

    // Only page two changes when the same ID, name and position return.
    let replaced = publish(WorldEvent::Spawns(vec![actor(11)]));
    check(&replaced, &MOVED, &[13, 11], false);
    assert_eq!(replaced["agent"]["nearby"], moved["agent"]["nearby"]);
    assert_ne!(
        replaced["agent"]["nearby_more"][1]["revision"],
        moved["agent"]["nearby_more"][1]["revision"]
    );

    let extra = (24..=33).map(actor).collect();
    check(&publish(WorldEvent::Spawns(extra)), &MOVED, &FULL, false);
    check(
        &publish(WorldEvent::Spawns(vec![actor(34)])),
        &MOVED,
        &FULL,
        true,
    );
    check(&publish(WorldEvent::Despawn(34)), &MOVED, &FULL, false);
}
