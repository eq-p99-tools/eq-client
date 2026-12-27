//! Facts both local hosts can report without inferring server acceptance.
use eq_client_core::{
    Capability, PostureState,
    camp::{CampOutcome, CampTo, Completion},
    inventory::InventorySlot,
    world::ClientWorld,
};
use serde_json::{Value, json};

/// The selected identity shared by the status, observation history and command check.
#[must_use]
pub fn target(world: &ClientWorld) -> Option<(u16, u64)> {
    let id = world.target_intent()?.spawn_id?;
    let actor = world.spawn(id)?;
    if actor.state.invisible || world.hides_by_body(&actor.state) {
        return None;
    }
    Some((id, actor.revision))
}

/// The last departure, including the distinction between close and logout reply.
#[must_use]
pub fn camp(completion: Completion) -> Value {
    json!({
        "admission_id":completion.admission_id,
        "destination":match completion.destination {
            CampTo::CharacterSelect=>"character_select",
            CampTo::Desktop=>"desktop",
        },
        "evidence":match completion.outcome {
            CampOutcome::LogoutReply=>"logout_reply",
            CampOutcome::LocalDeadline=>"local_deadline_without_reply",
            CampOutcome::ServerClosedWithoutReply=>"server_closed_without_reply",
        },
    })
}

fn attack_ready(world: &ClientWorld) -> Result<u16, &'static str> {
    if world.attack_off_waits() {
        return Err("attack_off_pending");
    }
    if !world.in_world() || world.camp().is_some() {
        return Err("character_unavailable");
    }
    if !world.can(Capability::Combat) {
        return Err("capability_unavailable");
    }
    world
        .player()
        .map(|p| p.spawn_id)
        .ok_or("character_unavailable")
}

/// The admission permits combat. Check the requested direction separately.
#[must_use]
pub fn can_attack(world: &ClientWorld) -> bool {
    attack_ready(world).is_ok()
}

/// Recheck a direct attack toggle. Both hosts also bind an attack-on to the
/// observed target revision. Stopping must remain possible after target loss.
///
/// # Errors
/// The admission or selected actor is unavailable, a stop is outstanding,
/// the player is not standing or the requested toggle would do nothing.
pub fn attack(world: &ClientWorld, enabled: bool) -> Result<(), &'static str> {
    let player = attack_ready(world)?;
    if enabled {
        let (id, _) = target(world).ok_or("target_changed")?;
        if id == player {
            return Err("self_attack");
        }
        if world
            .posture(player)
            .is_some_and(|p| p != PostureState::Standing)
        {
            return Err("not_standing");
        }
    }
    if world.attack().on() == enabled {
        return Err("attack_unchanged");
    }
    Ok(())
}

/// A missing or unsettled cursor cannot establish that a click is safe.
///
/// # Errors
/// Returns the unsettled or occupied part of the cursor.
pub fn empty_cursor(world: &ClientWorld) -> Result<(), &'static str> {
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

/// Operations implemented by the windowless host before runtime restrictions.
pub const WINDOWLESS: &[&str] = &[
    "camp",
    "target",
    "say",
    "move",
    "face",
    "approach",
    "cast",
    "interrupt",
    "group_invite",
    "group_accept",
    "group_decline",
    "group_leave",
    "group_disband",
    "assist",
    "tell",
    "group_chat",
    "guild_chat",
    "raid_chat",
    "attack_on",
    "attack_off",
];

/// Which operations the current admission offers. A host can impose
/// additional constraints, such as having loaded the requested terrain.
#[must_use]
pub fn offered(world: &ClientWorld, action: &str) -> bool {
    if !world.in_world() || world.player().is_none() || world.camp().is_some() {
        return false;
    }
    match action {
        "say" => world.can(Capability::Talking),
        "group_decline" | "group_leave" | "group_disband" | "assist" | "tell" | "group_chat"
        | "guild_chat" | "raid_chat" => super::social::offered(world, action),
        "group_accept" | "group_invite" => {
            world.can(Capability::Grouping)
                && super::party::Observed::capture(world).available(action)
        }
        "target" => world.can(Capability::Targeting) && empty_cursor(world).is_ok(),
        "attack_on" | "attack_off" => attack(world, action == "attack_on").is_ok(),
        "cast" => {
            world.can(Capability::Casting)
                && target(world).is_some()
                && !world.casting().holds_item_use()
                && (0..8).any(|gem| world.gem(gem).is_some())
        }
        "interrupt" => world.can(Capability::StoppingCasts) && world.casting().cast.is_some(),
        "move" | "face" | "approach" => {
            world.can(Capability::Moving)
                && !world.is_unconscious()
                && (action != "approach" || target(world).is_some())
        }
        "camp" => {
            !world.camp_requested()
                && world.can(Capability::Camping)
                && world.can(Capability::Posture)
                && !world.is_unconscious()
        }
        _ => false,
    }
}

#[cfg(feature = "testing")]
#[path = "play_tests.rs"]
pub mod testing;
