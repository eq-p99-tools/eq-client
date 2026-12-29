//! The tank's first swing starts the assist. It then follows whatever the
//! tank selects, so a switch between two attackers doesn't end it.
use super::super::{Orders, Phase};
use super::{Key, Plan, Role, distance, local};
use crate::session::Session;
use eq_client_core::world::ClientWorld;
use std::time::Instant;

/// A fight at the edge of the circle must not start and end the assist
/// on every step.
const LEEWAY: f32 = 10.;

/// Name the tank and its opponent while both are at the camp. The first
/// swing, even a miss, must be at the selected opponent.
fn tank<'a>(
    plan: &Plan,
    sessions: &'a [Session],
    now: Instant,
    assisting: bool,
) -> Option<(&'a str, u16)> {
    let host = &sessions
        .iter()
        .find(|s| plan.roles[s.host.slot as usize - 1] == Role::MainTank)?
        .host;
    let world = host.pull_world(now)?;
    let player = world.player()?;
    let key = local(world, world.target().selected?)?;
    let reach = plan.radius + if assisting { LEEWAY } else { 0. };
    ((assisting || host.swings.outgoing.contains(&key))
        && distance(plan, player.position) <= reach
        && distance(plan, world.spawn(key.0)?.state.position) <= reach)
        .then_some((player.name.as_str(), key.0))
}

/// Read the tank's swings before they are cleared for the next beat.
pub(super) fn assisting(plan: &Plan, sessions: &[Session], now: Instant, before: bool) -> bool {
    tank(plan, sessions, now, before).is_some()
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

pub(super) fn assign(plan: &Plan, sessions: &[Session], now: Instant, orders: &mut Orders) {
    let Some((name, opponent)) = tank(plan, sessions, now, true) else {
        return;
    };
    for s in sessions {
        let host = &s.host;
        let slot = host.slot as usize - 1;
        if matches!(plan.roles[slot], Role::MainTank | Role::Healer) {
            continue;
        }
        let Some(m) = host.camp_member(now) else {
            continue;
        };
        // Never interrupt a trip home. Loss of a binding or a dead
        // tank leaves the normal camp orders in place for this tick.
        let assisting = matches!(m.phase, Some(Phase::Assist(..)));
        if orders.changes[slot].or(m.phase) != Some(Phase::Hold)
            || !assisting && distance(plan, m.position) > plan.radius
        {
            continue;
        }
        if let Some(world) = host.pull_world(now)
            && local(world, opponent).is_some()
            && let Some((id, revision)) = member(world, name)
        {
            let next = Phase::Assist(id, revision);
            orders.changes[slot] = (m.phase != Some(next)).then_some(next);
        }
    }
}
