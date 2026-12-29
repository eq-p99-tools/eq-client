//! Only a planned tag can start a pull. Ordinary defense stays independent.
mod handover;
mod retreat;
mod walk;
use super::{Plan, Role};
use crate::session::Session;
use eq_client_agent::PullHold;
use eq_client_core::{SpawnKind, WorldPosition, combat::Damage, world::ClientWorld};
use std::{
    collections::{BTreeMap, BTreeSet},
    time::{Duration, Instant},
};
pub(crate) use walk::Sight;

type Key = (u16, u64);

/// Only melee involving this slot since the previous group snapshot.
/// Keep misses, and never consume the policy's event stream.
#[derive(Default)]
pub(crate) struct Swings {
    incoming: BTreeSet<Key>,
    outgoing: BTreeSet<Key>,
}

impl Swings {
    pub fn record(&mut self, world: &ClientWorld, hit: &Damage) {
        if let Some(key) = eq_client_agent::melee_opponent(world, hit) {
            if world.is_player(hit.source_id) {
                self.outgoing.insert(key);
            } else {
                self.incoming.insert(key);
            }
        }
    }

    pub fn clear(&mut self) {
        self.incoming.clear();
        self.outgoing.clear();
    }
}

#[derive(Default)]
pub(crate) struct Pull {
    /// The pull routine supplies the tag once, in the puller's local identity.
    pub tag: Option<Key>,
    active: Option<Flight>,
    walk: walk::Walk,
    // A failed pull only affects selection. It never suppresses defense.
    failed: BTreeMap<walk::Target, Instant>,
    clocks: walk::Clocks,
    departed: [bool; 6],
    assisting: bool,
    retreat: retreat::Retreat,
}

struct Flight {
    admission: u64,
    tagged: Instant,
    progress: walk::Progress,
    creatures: BTreeMap<Key, Creature>,
}

#[derive(Default)]
struct Creature {
    // Bind once on each client. Spawn revisions are local to an admission.
    bindings: [Option<(u64, u64)>; 6],
    defending: [bool; 6],
    arrived: Option<Instant>,
    released: bool,
}

struct View<'a> {
    index: usize,
    role: &'a Role,
    world: &'a ClientWorld,
    swings: &'a Swings,
    route: Option<f32>,
    failed: bool,
}

fn distance(plan: &Plan, p: WorldPosition) -> f32 {
    let [x, y, z] = plan.anchor;
    (p.x - x).hypot(p.y - y).hypot(p.z - z)
}

fn local(world: &ClientWorld, id: u16) -> Option<Key> {
    let s = world.spawn(id)?;
    (world.displayed_spawn_kind(&s.state) == SpawnKind::Npc && !s.is_corpse())
        .then_some((id, s.revision))
}

impl Pull {
    pub fn apply(&mut self, plan: &Plan, sessions: &mut [Session], now: Instant) {
        let mut lists: [Vec<Key>; 6] = Default::default();
        if self.active.is_some() || self.tag.is_some() {
            let views: Vec<_> = sessions
                .iter()
                .filter_map(|session| {
                    let host = &session.host;
                    let index = host.slot as usize - 1;
                    Some(View {
                        index,
                        role: plan.roles.get(index)?,
                        world: host.pull_world(now)?,
                        swings: &host.swings,
                        route: host.route_left(plan.anchor),
                        // A failure at the tag belongs to the way out.
                        failed: self.tag.is_none() && host.walk_failed(),
                    })
                })
                .collect();
            self.active = self.advance(plan, &views, now, &mut lists);
        }
        let role = |s: &Session| &plan.roles[s.host.slot as usize - 1];
        let tank_alive = sessions
            .iter()
            .any(|s| *role(s) == Role::MainTank && s.host.pull_world(now).is_some());
        for session in &mut *sessions {
            let role = role(session);
            if self.departed[session.host.slot as usize - 1] {
                continue;
            }
            let mut held = std::mem::take(&mut lists[session.host.slot as usize - 1]);
            if *role == Role::Puller
                && let Some(key) = self.walk.tagging()
            {
                held.retain(|&k| k != key);
            }
            let returning = !held.is_empty() && *role == Role::Puller;
            let follows = tank_alive && *role != Role::MainTank;
            session
                .host
                .set_hold(PullHold::new(returning, held).follow_tank(follows));
        }
        self.assisting = handover::assisting(plan, sessions, now, self.assisting);
        for session in sessions {
            session.host.swings.clear();
        }
    }

    fn advance(
        &mut self,
        plan: &Plan,
        views: &[View<'_>],
        now: Instant,
        held: &mut [Vec<Key>; 6],
    ) -> Option<Flight> {
        let tag = self.tag.take();
        let puller = views.iter().find(|v| *v.role == Role::Puller)?;
        let world = puller.world;
        let admission = world.session_id()?;
        let gap = distance(plan, world.player()?.position);
        let mut flight = if let Some(key) = tag {
            if local(world, key.0) != Some(key) {
                return None;
            }
            Flight {
                admission,
                tagged: now,
                progress: walk::Progress::new(now, gap, puller.route),
                creatures: BTreeMap::from([(key, Creature::default())]),
            }
        } else {
            self.active.take()?
        };
        if flight.admission != admission
            || world.observed_player_health()? < 30
            || now.duration_since(flight.tagged) >= Duration::from_secs(60)
        {
            return None;
        }
        // At the anchor the puller has arrived and only waits for the creature.
        if gap <= plan.radius {
            flight.progress = walk::Progress::new(now, gap, puller.route);
        } else if puller.failed || flight.progress.stalled(now, gap, puller.route) {
            return None;
        }
        for &key in &puller.swings.incoming {
            flight.creatures.entry(key).or_default();
        }
        for (&key, creature) in &mut flight.creatures {
            if local(world, key.0) != Some(key) {
                creature.released = true;
            }
            if !creature.released {
                creature.update(key.0, plan, views, now, held);
            }
        }
        flight
            .creatures
            .values()
            .any(|c| !c.released)
            .then_some(flight)
    }
}

impl Creature {
    fn update(
        &mut self,
        id: u16,
        plan: &Plan,
        views: &[View<'_>],
        now: Instant,
        held: &mut [Vec<Key>; 6],
    ) {
        let mut keys = [None; 6];
        let mut tank_alive = false;
        let mut swung = false;
        for view in views {
            let i = view.index;
            let tank = *view.role == Role::MainTank;
            tank_alive |= tank;
            let Some(key) = local(view.world, id) else {
                continue;
            };
            let Some(admission) = view.world.session_id() else {
                continue;
            };
            let binding = (admission, key.1);
            if *self.bindings[i].get_or_insert(binding) != binding {
                continue;
            }
            keys[i] = Some(key);
            self.defending[i] |= *view.role != Role::Puller && view.swings.incoming.contains(&key);
            if self.defending[i]
                || view
                    .world
                    .spawn(id)
                    .is_some_and(|spawn| distance(plan, spawn.state.position) <= plan.radius)
            {
                self.arrived.get_or_insert(now);
            }
            swung |= tank && view.swings.outgoing.contains(&key);
        }
        if self.arrived.is_some_and(|at| {
            !tank_alive || swung || now.duration_since(at) >= Duration::from_secs(4)
        }) {
            self.released = true;
            return;
        }
        for view in views {
            let i = view.index;
            let can_engage =
                self.defending[i] || (self.arrived.is_some() && *view.role == Role::MainTank);
            if let Some(key) = keys[i]
                && !can_engage
            {
                held[i].push(key);
            }
        }
    }
}
