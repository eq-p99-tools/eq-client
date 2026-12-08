//! Titanium group-slot and category targeting through the ordinary target owner.
use super::{OnlineState, Outbox, try_select, unavailable};
use crate::keys::{Act, Keys};
use bevy::prelude::Vec3;
use eq_client_core::{SpawnKind, world::ClientWorld};
use std::collections::BTreeSet;

// Both limits are inferred for keyboard targeting. Titanium's exact search
// radius and the size of its nearest/cycle candidate list remain unverified.
const CATEGORY_REACH: f32 = 500.0;
const CATEGORY_LIMIT: usize = 10;

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
struct Actor {
    id: u16,
    incarnation: Option<u64>,
}

impl Actor {
    fn at(world: &ClientWorld, id: u16) -> Option<Self> {
        let incarnation = if world.is_player(id) {
            None
        } else {
            Some(world.spawn(id)?.incarnation)
        };
        Some(Self { id, incarnation })
    }

    fn still_available(self, online: &OnlineState) -> bool {
        Self::at(online.world(), self.id) == Some(self) && unavailable(online, self.id).is_none()
    }
}

/// Admission-scoped keyboard targeting state.
#[derive(Default)]
pub(crate) struct TargetKeys {
    admission: Option<u64>,
    current: Option<Actor>,
    previous: Option<Actor>,
    /// The spawn Tab last took the player off (record [0x985ce8] +0xf4):
    /// only Tab away from a target sets it.
    toggled: Option<u16>,
    visited: [BTreeSet<Actor>; 2],
}

impl TargetKeys {
    /// Preserve only known actor identities. A recycled spawn ID never stands
    /// in for a previous choice, and received selection is never echoed.
    pub(super) fn observe(&mut self, world: &ClientWorld) {
        let admission = world
            .session_id()
            .filter(|_| world.connected() && !world.is_dead());
        if self.admission != admission || admission.is_none() {
            *self = Self {
                admission,
                ..Self::default()
            };
        }
        let current = admission
            .filter(|_| !world.target_stale())
            .and(world.target().selected)
            .and_then(|id| Actor::at(world, id));
        if current != self.current {
            self.previous = self.current.or(self.previous);
            self.current = current;
        }
    }

    pub(super) fn pressed(keys: &Keys) -> Option<Act> {
        keys.first((0..5).map(Act::TargetParty).chain([
            Act::NearestPlayer,
            Act::NearestNpc,
            Act::CyclePlayers,
            Act::CycleNpcs,
            Act::LastTarget,
            Act::ToggleTarget,
        ]))
    }

    pub(super) fn apply(&mut self, act: Act, online: &mut OnlineState, outbox: &Outbox) {
        match act {
            Act::TargetParty(slot) => {
                if let Some(choice) = party(online, usize::from(slot)) {
                    let selected = match choice {
                        PartyChoice::Clear => None,
                        PartyChoice::Member(id) => Some(id),
                    };
                    super::select(online, outbox, selected);
                }
            }
            Act::LastTarget => {
                if let Some(previous) = self.previous.filter(|actor| actor.still_available(online))
                {
                    super::select(online, outbox, Some(previous.id));
                }
            }
            Act::ToggleTarget => self.toggle(online, outbox),
            Act::NearestPlayer | Act::NearestNpc | Act::CyclePlayers | Act::CycleNpcs => {
                let npc = matches!(act, Act::NearestNpc | Act::CycleNpcs);
                let nearest = matches!(act, Act::NearestPlayer | Act::NearestNpc);
                self.category(online, outbox, npc, nearest);
            }
            _ => {}
        }
        self.observe(online.world());
    }

    /// Titanium's Tab (case 0x461b54), silent in every branch: from the
    /// player it goes back to the spawn it last left, by its number alone
    /// (0x401b28), and does nothing when none has that number; from anyone
    /// else it keeps them and targets the player; with no target it
    /// targets the player.
    fn toggle(&mut self, online: &mut OnlineState, outbox: &Outbox) {
        let world = online.world();
        let Some(own) = world.player().map(|player| player.spawn_id) else {
            return;
        };
        let current = world.target().selected.filter(|_| !world.target_stale());
        match current {
            Some(id) if id == own => {
                if let Some(back) = self.toggled.filter(|id| world.spawn(*id).is_some()) {
                    super::select(online, outbox, Some(back));
                }
            }
            Some(other) => {
                self.toggled = Some(other);
                super::select(online, outbox, Some(own));
            }
            None => super::select(online, outbox, Some(own)),
        }
    }

    fn category(&mut self, online: &mut OnlineState, outbox: &Outbox, npc: bool, nearest: bool) {
        let eligible = category(online, npc);
        let visited = &mut self.visited[usize::from(npc)];
        let Some(first) = eligible.first().copied() else {
            visited.clear();
            return;
        };
        visited.retain(|choice| eligible.contains(choice));
        let next = (!nearest)
            .then(|| {
                eligible
                    .iter()
                    .find(|actor| !visited.contains(actor))
                    .copied()
            })
            .flatten();
        let selected = next.unwrap_or(first);
        match try_select(online, outbox, Some(selected.id), None) {
            Ok(()) => {
                if next.is_none() {
                    visited.clear();
                }
                visited.insert(selected);
            }
            Err(reason) => outbox.refused(reason),
        }
    }
}

enum PartyChoice {
    Clear,
    Member(u16),
}

/// An empty slot does nothing. If an occupied seat is out of this zone,
/// Titanium clears the target (0x462784). A repeated seat press selects its
/// loaded pet (0x46275c reads the pet ID also used by 0x47bfbc).
fn party(online: &OnlineState, slot: usize) -> Option<PartyChoice> {
    let world = online.world();
    let name = world.group_place(slot)?;
    let Some(member) = world.group_member(name) else {
        return Some(PartyChoice::Clear);
    };
    let id = member.state.spawn_id;
    let selected = if world.target().selected == Some(id) && !world.target_stale() {
        owned_pet(online, id)?
    } else {
        id
    };
    unavailable(online, selected)
        .is_none()
        .then_some(PartyChoice::Member(selected))
}

pub(super) fn owned_pet(online: &OnlineState, owner: u16) -> Option<u16> {
    let id = online.world().pet_of(owner)?.state.spawn_id;
    unavailable(online, id).is_none().then_some(id)
}

/// The native passes use separate ten-entry nearest arrays with range 500
/// (0x462d71/0x462dcb and 0x4c9585). Use the received cohort and existing
/// target guards. Player-owned pets are excluded from the NPC array.
fn category(online: &OnlineState, npc: bool) -> Vec<Actor> {
    let world = online.world();
    let Some(player) = world.player() else {
        return Vec::new();
    };
    let origin = Vec3::from_array(eq_client_core::render_position(player.position));
    let kind = if npc {
        SpawnKind::Npc
    } else {
        SpawnKind::Player
    };
    let mut nearby: Vec<_> = world
        .spawns()
        .iter()
        .filter_map(|(&id, spawn)| {
            if spawn.state.kind != kind
                || id == player.spawn_id
                || unavailable(online, id).is_some()
            {
                return None;
            }
            if npc
                && (matches!(spawn.state.race, 216 | 472)
                    || spawn.state.pet_owner.is_some_and(|owner| {
                        world.is_player(owner)
                            || world
                                .spawn(owner)
                                .is_some_and(|owner| owner.state.kind == SpawnKind::Player)
                    }))
            {
                return None;
            }
            let position = Vec3::from_array(eq_client_core::render_position(spawn.state.position));
            let distance = position.distance_squared(origin);
            (distance <= CATEGORY_REACH.powi(2)).then_some((
                distance,
                Actor {
                    id,
                    incarnation: Some(spawn.incarnation),
                },
            ))
        })
        .collect();
    nearby.sort_unstable_by(|(a, left), (b, right)| a.total_cmp(b).then_with(|| left.cmp(right)));
    nearby
        .into_iter()
        .take(CATEGORY_LIMIT)
        .map(|(_, actor)| actor)
        .collect()
}
