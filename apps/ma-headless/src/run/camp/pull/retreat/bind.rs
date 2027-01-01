//! One observer's decision to leave bind. A member walking home must
//! not stop again when the first walker moves out of sight.
use super::{Host, Phase, Plan, QUIET, Retreat, arrived_at};
use crate::run::camp::pull::{Key, Swings};
use eq_client_agent::GroupMemberObs;
use std::{
    collections::{BTreeMap, BTreeSet},
    time::{Duration, Instant},
};

#[derive(Default)]
pub(super) enum Departure {
    #[default]
    Pending,
    Waiting(Watch),
    Left,
}

pub(super) struct Watch {
    point: [f32; 3],
    woke: Instant,
    quiet: Option<Instant>,
    camp: BTreeMap<Key, Contact>,
    gathered: BTreeSet<Key>,
    announce: bool,
}

#[derive(Clone, Copy, Default)]
struct Contact {
    hp: Option<u8>,
    fight: Option<Instant>,
}

impl Contact {
    fn sample(&mut self, key: Key, hp: Option<u8>, swings: &Swings, now: Instant) {
        // At range the group bar can fall without a single displayed hit.
        // Up close even a miss counts. Count the member once, however many
        // creatures are attacking it.
        let swing = swings.seen.iter().any(|&(a, b)| a == key || b == key);
        if swing || self.hp.zip(hp).is_some_and(|(old, new)| new < old) {
            self.fight = Some(now);
        }
        self.hp = hp;
    }

    fn fighting(&self, now: Instant) -> bool {
        self.fight
            .is_some_and(|at| now.saturating_duration_since(at) < QUIET)
    }
}

impl Retreat {
    pub(crate) fn waiting_at_bind(&self) -> bool {
        matches!(self.departure, Departure::Waiting(_))
    }

    pub(crate) fn call_at_bind(&self) -> bool {
        matches!(&self.departure, Departure::Waiting(w) if w.announce)
    }
}

impl Departure {
    pub(super) fn defense(&self) -> Option<Phase> {
        match self {
            Self::Waiting(w) => Some(Phase::Defend(w.point)),
            _ => None,
        }
    }

    pub(super) fn observe(
        &mut self,
        host: &Host,
        plan: &Plan,
        roster: &[GroupMemberObs],
        now: Instant,
    ) {
        let Some(world) = host.pull_world(now) else {
            return;
        };
        let Some(me) = world.player() else { return };
        let at = me.position;
        if plan.at_camp(at) {
            *self = Self::Left;
            return;
        }
        if matches!(self, Self::Pending) {
            *self = Self::Waiting(Watch {
                point: [at.x, at.y, at.z],
                woke: now,
                quiet: None,
                camp: BTreeMap::new(),
                gathered: BTreeSet::new(),
                announce: false,
            });
        }
        let Self::Waiting(watch) = self else { return };
        watch.announce = false;
        watch.gathered.retain(|key| {
            roster
                .iter()
                .any(|row| row.spawn_id.zip(row.revision) == Some(*key) && row.hp_pct != Some(0))
        });
        let previous = std::mem::take(&mut watch.camp);
        for row in roster {
            let Some(key) = row.spawn_id.zip(row.revision) else {
                continue;
            };
            if row.hp_pct == Some(0)
                || !world
                    .spawn(key.0)
                    .is_some_and(|s| plan.sees_at_camp(s.state.position))
            {
                continue;
            }
            let mut contact = previous.get(&key).copied().unwrap_or_default();
            contact.sample(key, row.hp_pct, &host.swings, now);
            watch.camp.insert(key, contact);
        }
        // Losing the only known victim cannot turn the previous five
        // seconds into quiet time for a survivor.
        if watch.camp.is_empty() || watch.camp.values().any(|c| c.hp.is_none()) {
            watch.quiet = None;
        } else if watch.camp.keys().ne(previous.keys()) {
            watch.quiet = Some(now);
        } else {
            watch.quiet.get_or_insert(now);
        }
        if world.group().is_none() || world.is_stunned() || world.is_unconscious() {
            return;
        }
        if watch.can_leave(host, plan, roster, now) {
            *self = Self::Left;
        }
    }
}

impl Watch {
    fn can_leave(
        &mut self,
        host: &Host,
        plan: &Plan,
        roster: &[GroupMemberObs],
        now: Instant,
    ) -> bool {
        let fighters = self.camp.values().filter(|c| c.fighting(now)).count();
        if fighters > 0 {
            return fighters >= 2;
        }
        if !self.camp.is_empty() {
            return self
                .quiet
                .is_some_and(|at| now.saturating_duration_since(at) >= QUIET);
        }

        // An empty view isn't a quiet camp. Wait for the rest of the
        // party here. A death missed in transit can only be timed from
        // our own waking. Never read another slot's stun or control state.
        let limit = Duration::from_secs(plan.bind_wait_secs.into());
        let mut ready = true;
        for (name, agent) in host.recovery_members(plan) {
            let death = host
                .retreat
                .fallen
                .iter()
                .find(|(n, _)| n.eq_ignore_ascii_case(name))
                .and_then(|(_, at)| *at)
                .unwrap_or(self.woke);
            if now.saturating_duration_since(death) >= limit {
                continue;
            }
            let Some(peer) = roster.iter().find(|m| m.name.eq_ignore_ascii_case(name)) else {
                return false;
            };
            let Some(key) = peer.spawn_id.zip(peer.revision) else {
                return false;
            };
            // The leader can already be moving when the last reply
            // arrives. Only accept that reply for a spawn we met here.
            if peer.pos.is_some_and(|p| arrived_at(p, self.point)) {
                self.gathered.insert(key);
            }
            if peer.hp_pct == Some(0) || !self.gathered.contains(&key) {
                return false;
            }
            if agent {
                self.announce = true;
                ready &= host.heard_at_bind(key, now);
            }
        }
        ready && (!self.announce || host.said_at_bind(now))
    }
}
