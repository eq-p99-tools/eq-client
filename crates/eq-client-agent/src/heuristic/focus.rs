//! Recent swings seen by the tank. A remembered opponent still needs
//! current attack permission and the best combat rank.
use super::{ActorKind, Key, Obs, Role, actors, current_role, key, living, member};
use crate::AgentEvent;
use std::collections::BTreeMap;

const QUIET_MS: u64 = 2_000;
// Warriors can take three to four seconds between swings.
const SWING_MS: u64 = 5_000;

#[derive(Debug, Default)]
pub(super) struct TankFocus {
    // Each helper's most recent opponent and the time of the swing.
    swings: BTreeMap<Key, (Key, u64)>,
    // Keep attackers separate so one death cannot clear another's hit.
    attacks: BTreeMap<Key, u64>,
}

impl TankFocus {
    pub(super) fn observe(&mut self, obs: &Obs) {
        if current_role(obs) != Some(Role::MainTank) {
            self.swings.clear();
            self.attacks.clear();
            return;
        }
        let now = obs.tick_ms;
        let npc = |id| {
            actors(obs)
                .find(|a| a.spawn_id == id && a.kind == ActorKind::Npc && living(a))
                .map(key)
        };
        let helper = |id| {
            let entry = obs.group.iter().find(|m| m.spawn_id == Some(id))?;
            let who = (id, entry.revision?);
            member(obs, who).then_some(who)
        };
        self.swings.retain(|&who, (target, at)| {
            now.saturating_sub(*at) < SWING_MS
                && helper(who.0) == Some(who)
                && npc(target.0) == Some(*target)
        });
        self.attacks
            .retain(|&enemy, at| now.saturating_sub(*at) < QUIET_MS && npc(enemy.0) == Some(enemy));
        for event in &obs.events {
            let AgentEvent::CombatHit {
                attacker_id: Some(from),
                defender_id,
                is_melee,
                is_damage_shield,
                damage,
            } = *event
            else {
                continue;
            };
            if is_melee && let Some(who) = helper(from) {
                // Even a miss identifies the helper's choice. A switch
                // to an unseen opponent supersedes the previous choice.
                if let Some(target) = defender_id.and_then(npc) {
                    self.swings.insert(who, (target, now));
                } else {
                    self.swings.remove(&who);
                }
            }
            // A shield hurts the helper on the helper's own swing. It
            // tells us nothing about whom the creature is attacking.
            if damage > 0
                && !is_damage_shield
                && defender_id.and_then(helper).is_some()
                && let Some(enemy) = npc(from)
            {
                self.attacks.insert(enemy, now);
            }
        }
    }

    pub(super) fn helped(&self, target: Key) -> bool {
        self.swings.values().any(|&(enemy, _)| enemy == target)
    }

    pub(super) fn can_rejoin(&self, obs: &Obs, current: Key) -> bool {
        !self.swings.is_empty()
            && !self.helped(current)
            && self.attacks.is_empty()
            && !actors(obs).any(|a| living(a) && a.combat.hitting_group_member.is_some())
    }
}
