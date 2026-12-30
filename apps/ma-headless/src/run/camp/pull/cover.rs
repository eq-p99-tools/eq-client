//! Temporary defense never changes who tanks or who pulls. Each observer
//! assigns the visible Warriors in plan order from its own group window.
use super::{Key, Plan, Role, View, distance, local, tank::FROZEN};
use crate::host::Host;
use std::time::Instant;

// Warrior is class 1 in the group window and the player state.
const WARRIOR: u8 = 1;
const MIN_HEALTH: u8 = 30;

#[derive(Default)]
pub(super) struct Cover {
    quiet: Option<(u64, Key, Instant)>,
    pub(super) target: Option<Key>,
}

impl Cover {
    pub(super) fn observe(&mut self, plan: &Plan, host: &Host, view: &View<'_>, now: Instant) {
        self.target = None;
        let previous = self.quiet.take();
        if !matches!(view.role, Role::MeleeDps | Role::Puller) || host.retreat.bound() {
            return;
        }
        let world = view.world;
        let Some(me) = world.player() else { return };
        if me.class != Some(WARRIOR.into()) || distance(plan, me.position) > plan.radius {
            return;
        }
        let inside = |id| {
            world
                .spawn(id)
                .is_some_and(|s| distance(plan, s.state.position) <= plan.radius)
        };
        let mut threats = host
            .camp_threats(now)
            .filter_map(|(id, victim)| {
                let hp = if victim == me.spawn_id {
                    world.observed_player_health()
                } else {
                    view.roster
                        .iter()
                        .find(|r| r.spawn_id == Some(victim))?
                        .hp_pct
                };
                (hp != Some(0) && inside(id)).then_some((
                    hp.unwrap_or(100),
                    local(world, id)?,
                    victim,
                ))
            })
            .collect::<Vec<_>>();
        if threats.is_empty() {
            return;
        }
        if let Some(tank) = view.member(plan, &Role::MainTank).filter(|t| inside(t.0)) {
            let Some(session) = world.session_id() else {
                return;
            };
            let swung = view.swings.seen.iter().any(|(from, _)| *from == tank);
            let since = previous
                .filter(|&(old, key, _)| old == session && key == tank && !swung)
                .map_or(now, |(_, _, since)| since);
            self.quiet = Some((session, tank, since));
            if now.saturating_duration_since(since) < FROZEN {
                return;
            }
        } else {
            let Some(name) = plan.tank_name(view.names) else {
                return;
            };
            if !host.retreat.fell(name)
                && !view
                    .roster
                    .iter()
                    .any(|r| r.name.eq_ignore_ascii_case(name) && r.hp_pct == Some(0))
            {
                return;
            }
        }

        let warriors = plan
            .roles
            .iter()
            .enumerate()
            .filter_map(|(slot, role)| {
                if !matches!(role, Role::MeleeDps | Role::Puller) {
                    return None;
                }
                if slot == host.slot as usize - 1 {
                    return (world.observed_player_health()? >= MIN_HEALTH).then_some(me.spawn_id);
                }
                let name = view.names.get(slot)?;
                let row = view
                    .roster
                    .iter()
                    .find(|m| m.name.eq_ignore_ascii_case(name))?;
                let id = row.spawn_id?;
                (row.class_id == Some(WARRIOR)
                    && row.hp_pct.is_none_or(|hp| hp >= MIN_HEALTH)
                    && inside(id))
                .then_some(id)
            })
            .collect::<Vec<_>>();
        // Reserve every Warrior already holding one or more attackers
        // before assigning the others in victim health order.
        threats.sort_unstable();
        let free = warriors
            .iter()
            .filter(|&&id| !threats.iter().any(|&(_, _, victim)| victim == id));
        threats.sort_unstable();
        let unheld = threats.iter().filter(|t| !warriors.contains(&t.2));
        for (&warrior, &(_, attacker, _)) in free.zip(unheld) {
            if warrior == me.spawn_id {
                // Class is visible to everyone. Only this Warrior knows
                // whether it can actually Taunt. Keep assisting if it cannot.
                let taunt = eq_client_agent::Ability::Taunt;
                if world.ability_offered(taunt) && world.abilities().contains(&taunt) {
                    self.target = Some(attacker);
                }
                return;
            }
        }
    }
}
