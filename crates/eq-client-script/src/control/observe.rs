//! World observations shared by local control hosts. The renderer owns
//! screen visibility and hit tests. Nearby actors are only candidates.
use super::{packs, party, play};
use eq_client_core::{SpawnKind, WorldPosition, entities, world::ClientWorld};
use serde_json::{Value, json};
use std::collections::BTreeSet;

mod perception;
pub use perception::Perception;
#[cfg(test)]
mod tests;

/// One page of nearby actors, in three-dimensional distance and spawn ID order.
pub const PAGE_SIZE: usize = 12;

/// Text that the public observation reader accepts.
#[must_use]
pub fn valid_text(text: &str) -> bool {
    if text.chars().count() > 128 {
        return false;
    }
    // Rust escapes nonprinting characters, quotes, backslashes and a
    // leading combining mark. Only the first group is forbidden here.
    let sample = format!(" {text}").replace(['\'', '"', '\\'], " ");
    sample.escape_debug().eq(sample.chars())
}

fn position(point: WorldPosition) -> Value {
    json!({"x": point.x, "y": point.y, "z": point.z})
}

fn target(world: &ClientWorld) -> Option<Value> {
    let (id, revision) = play::target(world)?;
    let hp = if world.is_player(id) {
        world.observed_player_health()
    } else {
        world.health(id)
    };
    // A click addresses the actor revision, not the selection receipt.
    Some(json!({"spawn_id": id, "revision": revision, "hp_percent": hp}))
}

/// Capture both pages together and replace the retained identities with
/// exactly those published. A further eligible actor signals truncation
/// without authorizing a request for that actor.
#[must_use]
pub fn snapshot(world: &ClientWorld, connection: u64, actors: &mut Vec<(u16, u64)>) -> Value {
    actors.clear();
    let Some(player) = world.player() else {
        return Value::Null;
    };
    let from = player.position;
    // The common selector excludes self, invisible and unknown actors and
    // non-finite distances. Only stop after validating the display names,
    // so a malformed actor cannot hide another or affect the truncation bit.
    let ids = entities::nearby(
        world
            .spawns()
            .values()
            .filter(|actor| actor.revision != 0 && actor.state.spawn_id != 0)
            .map(|actor| &actor.state)
            .filter(|state| !world.hides_by_body(state) && world.can_see(state)),
        player.spawn_id,
        from,
        &BTreeSet::new(),
        f32::MAX,
        world.spawns().len(),
    );
    let mut nearby = Vec::new();
    let mut more = Vec::new();
    let mut truncated = false;
    for id in ids {
        let Some(actor) = world.spawn(id) else {
            continue;
        };
        let kind = match world.displayed_spawn_kind(&actor.state) {
            SpawnKind::Player => "player",
            SpawnKind::Npc => "npc",
            SpawnKind::PlayerCorpse | SpawnKind::NpcCorpse => "corpse",
            SpawnKind::Unknown(_) => continue,
        };
        if actor.state.name.chars().any(char::is_control) {
            continue;
        }
        let name = entities::display_name(&actor.state.name);
        if name.is_empty() || name.len() > 128 || !valid_text(&name) {
            continue;
        }
        if more.len() == PAGE_SIZE {
            truncated = true;
            break;
        }
        let page = if nearby.len() < PAGE_SIZE {
            &mut nearby
        } else {
            &mut more
        };
        let to = actor.state.position;
        page.push(json!({
            "spawn_id": id,
            "revision": actor.revision,
            "name": name,
            "kind": kind,
            "distance": (to.x - from.x).hypot(to.y - from.y).hypot(to.z - from.z),
            "position": position(to)
        }));
        actors.push((id, actor.revision));
    }
    let mut value = json!({
        "version": 1,
        "connection_revision": connection,
        "player": {
            "position": position(from),
            "heading": from.heading,
            "hp_percent": world.observed_player_health()
        },
        "inventory": packs::Snapshot::capture(world).map(|packs| packs.json()),
        "target": target(world),
        "group": party::roster(world),
        "group_invitation": party::invitation(world),
        "nearby_truncated": truncated
    });
    value["nearby"] = Value::Array(nearby);
    value["nearby_more"] = Value::Array(more);
    if let Some(perception) = Perception::capture(world) {
        value["perception"] = perception.json();
    }
    value
}
