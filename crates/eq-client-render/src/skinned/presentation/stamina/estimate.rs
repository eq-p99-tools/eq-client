//! UI-only partial sum. Missing values are omitted, never asserted to be zero.
//! The caller marks every result with `~`; HP, movement and profile use none of it.
use super::{Bonuses, SpellNames};
use eq_client_core::{PlayerState, inventory::InventorySlot, resources, world::ClientWorld};

pub(super) fn known(world: &ClientWorld, names: &SpellNames, player: &PlayerState) -> i64 {
    let mut bonuses = Bonuses::default();
    let inventory = world.worker_inventory();
    add_equipment(world, names, player, &mut bonuses);
    bonuses.stamina += food(inventory, u16::from(player.level));
    add_aa(world, player, &mut bonuses);
    add_buffs(world, names, &mut bonuses);
    let base = player
        .base_attributes
        .map_or(0, |base| i64::from(base.stamina));
    let drunk = player
        .intoxication
        .filter(|drunk| *drunk > 55)
        .map_or(0, |drunk| (i64::from(drunk) - 40) / 16);
    let cap = match player.level {
        0 => i64::MAX, // Unknown level cannot establish an upper cap.
        1..=60 => 255,
        level => (i64::from(level) * 5 - 45 + bonuses.cap).max(1),
    };
    // Even without profile attributes, the native final floor is established.
    (base + bonuses.stamina + drunk).clamp(1, cap)
}

fn add_equipment(
    world: &ClientWorld,
    names: &SpellNames,
    player: &PlayerState,
    bonuses: &mut Bonuses,
) {
    let inventory = world.worker_inventory();
    if !inventory.received()
        || inventory.stale()
        || inventory.equipment_stats_uncertain()
        || player.level == 0
    {
        return;
    }
    let Some(class) = player.class.filter(|class| (1..=16).contains(class)) else {
        return;
    };
    for (&slot, item) in inventory
        .items()
        .range(InventorySlot(0)..=InventorySlot(20))
    {
        let Ok(bit) = u32::try_from(slot.0) else {
            continue;
        };
        if item.slot != slot
            || item.bag_slots != 0
            || item.details.slots & (1 << bit) == 0
            || resources::usable_by(&item.details, class, player.race) != Some(true)
        {
            continue;
        }
        let Some(scaled) =
            resources::eqemu_equipment_by_level(&item.details, u16::from(player.level))
        else {
            continue;
        };
        bonuses.stamina += i64::from(scaled.bonuses.stamina);
        if let Some(worn) = scaled.worn.filter(|worn| worn.effect_type == 2) {
            let level = if worn.level == 0 {
                u16::from(player.level)
            } else {
                let Ok(level) = u16::try_from(worn.level) else {
                    continue;
                };
                level
            };
            // The evaluator retains known terms and reports incompleteness;
            // every path through this module is already explicitly estimated.
            let _ = bonuses.spell(names, worn.spell_id, level, 10, false);
        }
    }
}

fn food(inventory: &eq_client_core::inventory::Inventory, level: u16) -> i64 {
    if !inventory.received() || inventory.stale() {
        return 0;
    }
    if let Some((stamina, _)) = crate::speed::food_environment(inventory, level) {
        return stamina;
    }
    if inventory.prediction_origins().any(|(_, item)| {
        item.is_some_and(|item| {
            matches!(item.rules.item_type, 14 | 15)
                && item
                    .details
                    .bonuses
                    .is_none_or(|bonus| bonus.strength != 0 || bonus.stamina != 0)
        })
    }) {
        return 0;
    }
    let mut first = [false; 2];
    let mut stamina = 0;
    for slot in (22..=29).flat_map(|root| {
        let root = InventorySlot(root);
        std::iter::once(root).chain((0..10).filter_map(move |index| root.child(index)))
    }) {
        let Some(item) = inventory.items().get(&slot) else {
            continue;
        };
        if !matches!(item.rules.item_type, 14 | 15) {
            continue;
        }
        let index = usize::from(item.rules.item_type - 14);
        if first[index] {
            continue;
        }
        first[index] = true;
        if let Some(scaled) = resources::eqemu_equipment_by_level(&item.details, level) {
            stamina += i64::from(scaled.bonuses.stamina);
        }
        // A food's worn-effect behavior remains unread; do not add it here.
    }
    stamina
}

fn add_aa(world: &ClientWorld, player: &PlayerState, bonuses: &mut Bonuses) {
    let Some(class) = player.class.filter(|class| (1..=16).contains(class)) else {
        return;
    };
    if player.level == 0 {
        return;
    }
    let state = world.alternate_advancement();
    let Some(selected) = state.selections() else {
        return;
    };
    let mut seen = std::collections::BTreeSet::new();
    for selection in selected {
        if selection.id == 0 || !seen.insert(selection.id) {
            continue;
        }
        let Some(rank) = state.definition(selection.id) else {
            continue;
        };
        // Same eligibility as State::effects: exact selected ID, never the
        // selection value as a multiplier or unselected catalog ranks.
        if rank.classes & (1 << class) == 0 || rank.required_level > u32::from(player.level) {
            continue;
        }
        for effect in &rank.effects {
            bonuses.add(effect.id, i64::from(effect.value), effect.limit);
        }
    }
}

fn add_buffs(world: &ClientWorld, names: &SpellNames, bonuses: &mut Bonuses) {
    let tracker = world.buffs();
    let slots = tracker.slots();
    if let Some(slots) = slots {
        for record in slots.values() {
            let _ = bonuses.record(names, record);
        }
    }
    for effect in tracker.effects().values() {
        if slots.is_some_and(|slots| {
            slots
                .values()
                .any(|record| record.spell_id == u32::from(effect.spell_id))
        }) {
            continue;
        }
        if let Some(record) = tracker.modelled_effect_record(effect.spell_id) {
            let _ = bonuses.record(names, record);
        }
        // Raw landing values cannot replace an unresolved native record choice.
    }
}
