//! A swing releases the hold. Assist only while the tank still selects
//! that opponent, with identities checked in each member's own world.
use super::super::{Orders, Phase};
use super::{Key, Plan, Role, distance, local};
use crate::session::Session;
use eq_client_core::world::ClientWorld;
use std::time::Instant;

pub(super) struct Handover {
    id: u16,
    bindings: [Option<(u64, u64)>; 6],
}

impl Handover {
    pub(super) fn taken(
        tank: &ClientWorld,
        id: u16,
        bindings: [Option<(u64, u64)>; 6],
    ) -> Option<Self> {
        (tank.target().selected == Some(id)).then_some(Self { id, bindings })
    }

    fn same_opponent(&self, world: &ClientWorld, slot: usize) -> bool {
        let Some((admission, revision)) = self.bindings[slot] else {
            return false;
        };
        world.session_id() == Some(admission) && local(world, self.id) == Some((self.id, revision))
    }

    fn tank<'a>(&self, plan: &Plan, sessions: &'a [Session], now: Instant) -> Option<&'a str> {
        let host = &sessions
            .iter()
            .find(|s| plan.roles[s.host.slot as usize - 1] == Role::MainTank)?
            .host;
        let world = host.pull_world(now)?;
        let player = world.player()?;
        (self.same_opponent(world, host.slot as usize - 1)
            && world.target().selected == Some(self.id)
            && distance(plan, player.position) <= plan.radius
            && distance(plan, world.spawn(self.id)?.state.position) <= plan.radius)
            .then_some(player.name.as_str())
    }

    // Use the roster rather than copying the tank's local spawn revision.
    fn member(world: &ClientWorld, name: &str) -> Option<Key> {
        let mut matches = eq_client_agent::observed_roster(world)
            .into_iter()
            .filter(|row| row.name.eq_ignore_ascii_case(name));
        let row = matches.next()?;
        if matches.next().is_some() {
            return None;
        }
        row.spawn_id.zip(row.revision)
    }

    pub(super) fn assign(
        &self,
        plan: &Plan,
        sessions: &[Session],
        now: Instant,
        orders: &mut Orders,
    ) -> bool {
        let Some(name) = self.tank(plan, sessions, now) else {
            return false;
        };
        for s in sessions {
            let host = &s.host;
            let slot = host.slot as usize - 1;
            if plan.roles[slot] == Role::MainTank {
                continue;
            }
            let Some(m) = host.camp_member(now) else {
                continue;
            };
            // Never interrupt a trip home. Loss of a binding or a dead
            // tank leaves the normal camp orders in place for this tick.
            if orders.changes[slot].or(m.phase) != Some(Phase::Hold)
                || distance(plan, m.position) > plan.radius
            {
                continue;
            }
            if let Some(world) = host.pull_world(now)
                && self.same_opponent(world, slot)
                && let Some((id, revision)) = Self::member(world, name)
            {
                let next = Phase::Assist(id, revision);
                orders.changes[slot] = (m.phase != Some(next)).then_some(next);
            }
        }
        true
    }
}
