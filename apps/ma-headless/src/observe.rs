//! A bounded candidate list from received actors, without screen or hit claims.
use eq_client_core::{
    SpawnKind, WorldPosition, entities, inventory::InventorySlot, world::ClientWorld,
};
use eq_client_script::control::party;
use serde_json::{Value, json};
use std::collections::BTreeSet;

fn position(p: WorldPosition) -> Value {
    json!({"x":p.x, "y":p.y, "z":p.z})
}

/// The selected identity shared by the status, observation history and command check.
pub(crate) fn target(world: &ClientWorld) -> Option<(u16, u64)> {
    let id = world.target_intent()?.spawn_id?;
    let actor = world.spawn(id)?;
    if actor.state.invisible || world.hides_by_body(&actor.state) {
        return None;
    }
    Some((id, actor.revision))
}

pub(crate) fn snapshot(
    world: &ClientWorld,
    connection: u64,
    actors: &mut Vec<(u16, u64)>,
) -> Value {
    let Some(player) = world.player() else {
        return Value::Null;
    };
    let from = player.position;
    let ids = entities::nearby(
        world
            .spawns()
            .values()
            .map(|actor| &actor.state)
            .filter(|s| !world.hides_by_body(s) && world.can_see(s)),
        player.spawn_id,
        from,
        &BTreeSet::new(),
        f32::MAX,
        12,
    );
    let nearby: Vec<_> = ids
        .into_iter()
        .filter_map(|id| {
            let actor = world.spawn(id)?;
            let name = entities::display_name(&actor.state.name);
            let to = actor.state.position;
            let distance = (to.x - from.x).hypot(to.y - from.y).hypot(to.z - from.z);
            if name.len() > 128 || name.chars().any(char::is_control) || !distance.is_finite() {
                return None;
            }
            let kind = match world.displayed_spawn_kind(&actor.state) {
                SpawnKind::Player => "player",
                SpawnKind::Npc => "npc",
                SpawnKind::PlayerCorpse | SpawnKind::NpcCorpse => "corpse",
                SpawnKind::Unknown(_) => return None,
            };
            actors.push((id, actor.revision));
            Some(
                json!({"spawn_id":id, "revision":actor.revision, "name":name,
            "kind":kind,"position":position(to),"distance":distance}),
            )
        })
        .collect();
    let target = target(world).map(|(id, revision)| {
        let hp = if world.is_player(id) {
            world.observed_player_health()
        } else {
            world.health(id)
        };
        json!({"spawn_id":id,"revision":revision,"hp_percent":hp})
    });
    json!({"version":1,"connection_revision":connection,
        "inventory":eq_client_script::control::packs::Snapshot::capture(world).map(|packs|packs.json()),
        "player_input_revision":0,"player_active":false,
        "player":{"position":position(from),"heading":from.heading,"hp_percent":world.observed_player_health()},
        "group":party::roster(world), "group_invitation":party::invitation(world),
        "target":target, "nearby":nearby})
}

pub(crate) fn empty_cursor(world: &ClientWorld) -> Result<(), &'static str> {
    let bag = world.worker_inventory();
    if !bag.received() || bag.stale() {
        return Err("cursor_inventory_unknown");
    }
    if world.inventory_moves_pending() {
        return Err("cursor_pending");
    }
    if bag.queued().next().is_some() {
        return Err("cursor_queued");
    }
    if bag.items().contains_key(&InventorySlot::CURSOR) {
        return Err("cursor_item");
    }
    match world.known_cursor_coins() {
        None => Err("cursor_coins_unknown"),
        Some(coins) if !coins.is_empty() => Err("cursor_coins"),
        Some(_) => Ok(()),
    }
}
