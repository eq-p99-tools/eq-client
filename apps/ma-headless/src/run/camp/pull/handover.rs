//! Each helper binds its own tank and asks through the normal assist goal.
//! A swing is evidence of a fight, never a command to attack a target.
use super::super::{Orders, Phase};
use super::{Key, Plan, Role, View, distance, local, walk::gap};
use crate::host::Host;
use std::time::{Duration, Instant};

// Inside this range the helper should see blows directly. A drop
// alone could just be lingering poison. Allow five units for movement
// near the local server's 50-unit damage message boundary.
const NEAR_TANK: f32 = 45.;
const LEEWAY: f32 = 10.;
const ASK_AFTER: Duration = Duration::from_secs(4);
const SWING_MEMORY: Duration = Duration::from_secs(5);

pub(super) struct Assist {
    admission: u64,
    tank: Key,
    health: Option<u8>,
    loss: Option<Instant>,
    fight: Option<Fight>,
}

struct Fight {
    opponent: Key,
    since: Instant,
    last_contact: Option<Instant>,
    active: bool,
}

pub(super) fn observe(
    previous: Option<Assist>,
    plan: &Plan,
    host: &Host,
    view: &View<'_>,
    now: Instant,
    held: &mut Vec<Key>,
) -> Option<Assist> {
    if matches!(view.role, Role::MainTank | Role::Healer) {
        return None;
    }
    let world = view.world;
    let admission = world.session_id()?;
    let tank = view.member(plan, &Role::MainTank)?;
    let previous = previous.filter(|a| a.admission == admission && a.tank == tank);
    let me = world.player()?.position;
    let health = view
        .roster
        .iter()
        .find(|r| r.spawn_id.zip(r.revision) == Some(tank))
        .filter(|r| r.pos.is_some_and(|p| gap(me, p) > NEAR_TANK))
        .and_then(|r| r.hp_pct);
    let dropped = previous
        .as_ref()
        .and_then(|a| a.health)
        .zip(health)
        .is_some_and(|(old, new)| new < old);
    let loss = previous.as_ref().and_then(|a| a.loss);
    let previous = previous.and_then(|a| a.fight);
    let active = previous.as_ref().is_some_and(|a| a.active);
    let reach = plan.radius + if active { LEEWAY } else { 0. };
    let inside = |id| {
        world
            .spawn(id)
            .is_some_and(|s| distance(plan, s.state.position) <= reach)
    };
    if !inside(tank.0) {
        return None;
    }
    // In a wide camp the group window can show damage beyond the
    // server's blow messages. Time the first drop, never pick an NPC
    // from health alone, and expire an unanswered request. A helper that
    // runs in on the answer keeps it until the next blow it can see.
    let loss = loss
        .filter(|&at| now.saturating_duration_since(at) < ASK_AFTER + SWING_MEMORY)
        .or_else(|| dropped.then_some(now));
    let fight = fight(previous.as_ref(), host, view, tank, now, held, inside);
    Some(Assist {
        admission,
        tank,
        health,
        loss: loss.filter(|_| fight.is_none()),
        fight,
    })
}

fn fight(
    previous: Option<&Fight>,
    host: &Host,
    view: &View<'_>,
    tank: Key,
    now: Instant,
    held: &mut Vec<Key>,
    inside: impl Fn(u16) -> bool,
) -> Option<Fight> {
    let world = view.world;
    let active = previous.is_some_and(|a| a.active);
    // Use the helper's spawn revisions even when two clients happen to
    // assign the same numeric ID. A missed blow counts as a swing too.
    let swings = view.swings.seen.iter().rev().filter_map(|&(from, to)| {
        (from == tank && local(world, to.0) == Some(to) && inside(to.0)).then_some((from.0, to))
    });
    let threats = || {
        host.camp_threats(now)
            .filter_map(|(id, victim)| inside(id).then_some((local(world, id)?, victim)))
    };
    let observed = eq_client_agent::tank_opponent(tank.0, swings, threats());
    // A stunned tank or one that falls behind a runner stops swinging. The
    // helper then finishes the fight it is in.
    let fighting = active && host.camp_member(now).is_some_and(|m| m.fighting);
    let recent = previous.filter(|a| {
        (fighting
            || a.last_contact
                .is_some_and(|at| now.saturating_duration_since(at) < SWING_MEMORY))
            && local(world, a.opponent.0) == Some(a.opponent)
            && inside(a.opponent.0)
    });
    let defending = view
        .swings
        .incoming
        .iter()
        .copied()
        .find(|key| inside(key.0) && local(world, key.0) == Some(*key) && !held.contains(key));
    // Only time a known fight. An idle creature standing at the anchor
    // must never start a new one. A returning pull may outlast its last hit.
    let waiting = previous.filter(|a| {
        !a.active && local(world, a.opponent.0) == Some(a.opponent) && inside(a.opponent.0)
    });
    let opponent = observed
        .or(defending)
        .or_else(|| recent.or(waiting).map(|a| a.opponent))
        .or_else(|| threats().map(|(key, _)| key).min())
        .or_else(|| held.iter().copied().find(|key| inside(key.0)))?;
    let since = previous
        .filter(|a| a.opponent == opponent)
        .map_or(now, |a| a.since);
    let swung = view.swings.seen.contains(&(tank, opponent));
    let start = observed.is_some()
        || defending.is_some()
        || now.saturating_duration_since(since) >= ASK_AFTER;
    let last_contact = if swung || defending.is_some() || !active && start {
        Some(now)
    } else {
        recent
            .filter(|a| a.opponent == opponent)
            .and_then(|a| a.last_contact)
    };
    // With only an incoming blow as evidence, ask the tank first through
    // AssistMember instead of directly selecting its attacker.
    if !active && !swung && observed.is_some() && defending.is_none() {
        held.push(opponent);
    }
    Some(Fight {
        opponent,
        since,
        last_contact,
        active: active || start,
    })
}

impl Assist {
    pub(super) fn assign(&self, plan: &Plan, host: &Host, now: Instant, orders: &mut Orders) {
        let Some(m) = host.camp_member(now) else {
            return;
        };
        let slot = host.slot as usize - 1;
        let ask = self
            .loss
            .is_some_and(|at| now.saturating_duration_since(at) >= ASK_AFTER);
        if !(ask || self.fight.as_ref().is_some_and(|f| f.active))
            || orders.changes[slot].or(m.phase) != Some(Phase::Hold)
            || !matches!(m.phase, Some(Phase::Assist(..)))
                && distance(plan, m.position) > plan.radius
        {
            return;
        }
        let next = Phase::Assist(self.tank.0, self.tank.1);
        orders.changes[slot] = (m.phase != Some(next)).then_some(next);
    }
}
