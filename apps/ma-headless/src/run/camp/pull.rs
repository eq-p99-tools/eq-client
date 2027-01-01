//! The puller knows its own tag. Others recognize the pull from local combat.
mod cover;
mod handover;
mod retreat;
mod roles;
mod tank;
mod walk;
use super::{Plan, Role};
use crate::{
    host::{Host, split},
    session::Session,
};
use eq_client_agent::PullHold;
use eq_client_core::{SpawnKind, WorldPosition, combat::Damage, world::ClientWorld};
pub(crate) use retreat::Retreat;
use std::{
    collections::{BTreeMap, BTreeSet},
    time::{Duration, Instant},
};
pub(crate) use walk::Sight;

// Rescue limits for a person pulling, measured from the camp anchor.
const RESCUE_RADIUS: f32 = 150.;
const RESCUE_BELOW: u8 = 30;
const RESCUE_UNTIL: u8 = 60;
const RESCUE_REACH: f32 = 5.;
const RESCUE_WAIT: Duration = Duration::from_secs(10);

#[derive(Default)]
struct Rescue {
    recovering: Option<Instant>,
}

impl Rescue {
    // Only the puller's own words during partial recovery can end the wait.
    fn update(
        previous: Option<Self>,
        hp: u8,
        now: Instant,
        resumed: Option<Instant>,
    ) -> Option<Self> {
        if hp == 0 || hp >= RESCUE_UNTIL {
            return None;
        }
        if hp < RESCUE_BELOW {
            return Some(Self::default());
        }
        let mut rescue = previous?;
        let since = *rescue.recovering.get_or_insert(now);
        (now.saturating_duration_since(since) < Duration::from_secs(60)
            && resumed.is_none_or(|at| at < since))
        .then_some(rescue)
    }
}

type Key = (u16, u64);

fn lying_monk(world: &ClientWorld, id: u16) -> bool {
    world.posture(id) == Some(eq_client_core::PostureState::Lying)
        && world.spawn(id).is_some_and(|s| s.state.class == Some(7))
}

/// Melee and hits on a feigning puller seen since the previous decision.
/// Keep misses, and never consume the policy's event stream.
#[derive(Default)]
pub(crate) struct Swings {
    // Both endpoints of a visible swing (including misses) or damaging spell.
    fights: BTreeSet<Key>,
    hit_while_down: BTreeSet<Key>,
    pub(crate) own_feign_hit: bool,
    incoming: BTreeSet<Key>,
    outgoing: BTreeSet<Key>,
    // Preserve receipt order so a target switch within one beat is visible.
    pub(crate) seen: Vec<(Key, Key)>,
}

impl Swings {
    pub fn record(&mut self, world: &ClientWorld, hit: &Damage, returning: bool) {
        // Other members see the server's posture. Count a following hit
        // immediately, even if the monk stands before the next decision.
        let id = hit.target_id;
        if split::is_blow(hit)
            && !world.is_player(id)
            && lying_monk(world, id)
            && let Some(s) = world.spawn(id)
        {
            self.hit_while_down.insert((id, s.revision));
        }
        if returning && eq_client_agent::other_fight(world, hit).is_some() {
            for id in [hit.source_id, hit.target_id] {
                if let Some(actor) = world.spawn(id) {
                    self.fights.insert((id, actor.revision));
                }
            }
        }
        if eq_client_agent::observed_melee(world, hit)
            && let (Some(from), Some(to)) = (world.spawn(hit.source_id), world.spawn(hit.target_id))
        {
            self.seen
                .push(((hit.source_id, from.revision), (hit.target_id, to.revision)));
        }
        if let Some(key) = eq_client_agent::melee_opponent(world, hit) {
            if world.is_player(hit.source_id) {
                self.outgoing.insert(key);
            } else {
                self.incoming.insert(key);
            }
        }
    }

    pub fn clear(&mut self) {
        self.fights.clear();
        self.hit_while_down.clear();
        self.own_feign_hit = false;
        self.incoming.clear();
        self.outgoing.clear();
        self.seen.clear();
    }
}

#[derive(Default)]
pub(crate) struct Pull {
    pub(crate) tracks: [Track; 6],
    observers: [Observer; 6],
}

// Two members can briefly volunteer at once. Each keeps its own target,
// admission, route, hold and failed approaches even when the role changes.
#[derive(Default)]
pub(crate) struct Track {
    #[cfg(test)]
    pub(crate) withdrawals: Vec<String>,
    pub tag: Option<Key>,
    wait: crate::host::WaitLog,
    watch: tank::Watch,
    cover: cover::Cover,
    active: Option<Flight>,
    walk: walk::Walk,
    assist: Option<handover::Assist>,
    failed: BTreeMap<walk::Target, Instant>,
}

struct Flight {
    admission: u64,
    tagged: Instant,
    lying_since: Option<Instant>,
    paused: Duration,
    progress: walk::Progress,
    creatures: BTreeMap<Key, Creature>,
}

#[derive(Default)]
struct Creature {
    /// The last swing at the puller. Used by the other members only.
    swung: Option<Instant>,
    defending: bool,
    arrived: Option<Instant>,
    released: bool,
}

/// Never transfer an identity or a hold across admissions or between clients.
#[derive(Default)]
struct Observer {
    rescue: Option<Rescue>,
    binding: Option<(u64, Key)>,
    movement: Option<(WorldPosition, Instant)>,
    active: Option<Flight>,
    // Creatures seen outside camp a moment ago. A blow in camp then still
    // belongs to a pull: a puller can outrun a creature it shot.
    outside: BTreeMap<Key, Instant>,
    // Neither a stuck or timed-out pull nor a runner the group has already
    // fought opens a new hold when it strikes the puller.
    released: BTreeMap<Key, Instant>,
}

const JUST_OUTSIDE: Duration = Duration::from_secs(5);
const FOUGHT: Duration = Duration::from_secs(30);
// Without a swing for this long, a creature outside camp has gone back.
const GAVE_UP: Duration = Duration::from_secs(10);

struct View<'a> {
    role: &'a Role,
    puller: Option<usize>,
    own: bool,
    feigning: bool,
    world: &'a ClientWorld,
    swings: &'a Swings,
    roster: Vec<eq_client_agent::GroupMemberObs>,
    names: &'a [String],
}

impl Plan {
    fn is_tank_player(&self, name: &str) -> bool {
        self.tank_player
            .as_ref()
            .is_some_and(|n| n.eq_ignore_ascii_case(name))
    }

    fn tank_name<'a>(&'a self, agents: &'a [String]) -> Option<&'a str> {
        self.tank_player.as_deref().or_else(|| {
            let slot = self.roles.iter().position(|role| *role == Role::MainTank)?;
            agents.get(slot).map(String::as_str)
        })
    }
}

impl View<'_> {
    fn member(&self, plan: &Plan, role: &Role) -> Option<Key> {
        let name = match role {
            Role::MainTank => plan.tank_name(self.names)?,
            Role::Puller => plan
                .puller_player
                .as_ref()
                .or_else(|| self.names.get(self.puller?))?,
            _ => return None,
        };
        self.roster.iter().find_map(|row| {
            let key = row.spawn_id.zip(row.revision)?;
            (row.name.eq_ignore_ascii_case(name)
                && row.hp_pct != Some(0)
                && !self.world.spawn(key.0)?.is_corpse())
            .then_some(key)
        })
    }

    fn in_camp(&self, plan: &Plan, id: u16) -> bool {
        self.world
            .spawn(id)
            .is_some_and(|s| distance(plan, s.state.position) <= plan.radius)
    }

    fn other_victim(&self, key: Key, puller: Option<Key>) -> bool {
        self.swings.seen.iter().any(|&(source, target)| {
            source == key
                && Some(target) != puller
                && self
                    .roster
                    .iter()
                    .any(|row| row.spawn_id.zip(row.revision) == Some(target))
        })
    }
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
        for session in &mut *sessions {
            let host = &mut session.host;
            host.update_roots(now);
            let index = host.slot as usize - 1;
            let role = &plan.roles[index];
            let track = &mut self.tracks[index];
            let tag = track.tag.take();
            let previous = track.assist.take();
            let puller = host.pull_slot(plan, now);
            let own = puller == Some(index);
            if host.retreat.called() {
                track.cover = cover::Cover::default();
                self.observers[index] = Observer::default();
                continue;
            }
            let Some(world) = host.pull_world(now) else {
                track.cover = cover::Cover::default();
                self.observers[index] = Observer::default();
                if own {
                    track.active = None;
                }
                host.set_hold(PullHold::default());
                continue;
            };
            let view = View {
                role,
                own,
                feigning: host.feigning(),
                puller,
                world,
                swings: &host.swings,
                roster: eq_client_agent::observed_roster(world),
                names: &host.agents,
            };
            track.cover.observe(plan, host, &view, now);
            let mut held = Vec::new();
            let mut caller = None;
            let mut watching = false;
            let mut help_until = None;
            let mut failed = None;
            if own {
                self.observers[index] = Observer::default();
                failed = track
                    .observe_return(host, tag, &view, plan, now, &mut held)
                    .err();
                if let Some(key) = track.walk.tagging() {
                    held.retain(|&k| k != key);
                }
            } else {
                caller = view.member(plan, &Role::Puller);
                let calls = caller
                    .map(|key| host.pull_calls(key, now))
                    .unwrap_or_default();
                // Either puller can warn the group. Only a player can direct a rescue.
                let rescue = plan.puller_player.is_some() && calls.help;
                watching = calls.incoming && !rescue;
                let observer = &mut self.observers[index];
                observer.observe(&view, plan, now, &mut held, rescue, calls.resumed);
                if let Some(key) = caller.filter(|_| rescue) {
                    help_until = observer
                        .help_deadline(&view, plan, host, key, now)
                        .map(|until| (key, until));
                }
            }
            // A pause before departure cannot prevent defense of camp.
            // Once combat reaches camp, combat itself keeps the group up.
            let arrived =
                (watching || plan.healer_player.is_some() || plan.puller_player.is_some())
                    && host
                        .camp_threats(now)
                        .any(|(id, victim)| view.in_camp(plan, id) || view.in_camp(plan, victim));
            if !host.retreat.bound() {
                track.assist = handover::observe(previous, plan, host, &view, now, &mut held);
            }
            let tank = view.member(plan, &Role::MainTank);
            if host.retreat.before_return() {
                // A group attacker is normally authorized even outside
                // HoldCamp. Keep personal defense through PullHold::veto.
                held.extend(
                    host.camp_threats(now)
                        .filter_map(|(id, _)| local(world, id)),
                );
            }
            let follows = host.retreat.bound() || *role != Role::MainTank && tank.is_some();
            let roster = view.roster;
            if let Some(reason) = failed {
                track.return_failed(host, now, reason);
            }
            host.observe_root_focus(tank, &roster, now);
            host.finish_pull_calls(caller.filter(|_| !arrived), help_until);
            host.set_hold(
                PullHold::new(own && !held.is_empty(), held)
                    .follow_tank(follows)
                    .watch_incoming(watching || arrived),
            );
        }
        for session in sessions {
            session.host.swings.clear();
        }
    }
}

impl Track {
    fn observe_return(
        &mut self,
        host: &Host,
        tag: Option<Key>,
        view: &View<'_>,
        plan: &Plan,
        now: Instant,
        held: &mut Vec<Key>,
    ) -> Result<(), &'static str> {
        if tag.is_none() && self.active.is_none() {
            return Ok(());
        }
        let failure = if tag.is_none() {
            host.walk_failure()
        } else {
            None
        };
        let mut flight = Flight::from_tag(
            self.active.take(),
            tag,
            view,
            plan,
            now,
            host.route_left(plan.anchor),
            failure,
        )?;
        if flight.observe(view, plan, now, held) {
            self.active = Some(flight);
        } else if flight.creatures.values().all(|c| c.arrived.is_none()) {
            return Err(walk::LOST);
        }
        Ok(())
    }
}

impl Flight {
    fn new(admission: u64, now: Instant, gap: f32, route: Option<f32>) -> Self {
        Self {
            admission,
            tagged: now,
            lying_since: None,
            paused: Duration::ZERO,
            progress: walk::Progress::new(now, gap, route),
            creatures: BTreeMap::new(),
        }
    }

    fn from_tag(
        previous: Option<Self>,
        tag: Option<Key>,
        view: &View<'_>,
        plan: &Plan,
        now: Instant,
        route: Option<f32>,
        failed: Option<&'static str>,
    ) -> Result<Self, &'static str> {
        let world = view.world;
        let admission = world.session_id().ok_or("session lost")?;
        let me = world.player().ok_or("player lost")?;
        let gap = distance(plan, me.position);
        let mut flight = if let Some(key) = tag {
            if local(world, key.0) != Some(key) {
                return Err(walk::LOST);
            }
            let mut flight = Self::new(admission, now, gap, route);
            flight.creatures.insert(key, Creature::default());
            flight
        } else {
            previous.ok_or("no active pull")?
        };
        if flight.admission != admission {
            return Err("session changed");
        }
        if let Some(reason) = flight.expiry(
            view,
            me.spawn_id,
            Some(world.observed_player_health().ok_or("health unknown")?),
            now,
            |progress, time| {
                if gap <= plan.radius {
                    *progress = walk::Progress::new(time, gap, route);
                    return None;
                }
                failed.or_else(|| {
                    progress
                        .return_stalled(time, gap, route, world.is_stunned())
                        .then_some("no progress")
                })
            },
        ) {
            return Err(reason);
        }
        for &key in &view.swings.incoming {
            flight.creatures.entry(key).or_default();
        }
        Ok(flight)
    }

    fn expiry(
        &mut self,
        view: &View<'_>,
        id: u16,
        health: Option<u8>,
        now: Instant,
        stalled: impl FnOnce(&mut walk::Progress, Instant) -> Option<&'static str>,
    ) -> Option<&'static str> {
        let (down, hit) = if view.own {
            (view.feigning, view.swings.own_feign_hit)
        } else {
            let hit = view
                .world
                .spawn(id)
                .is_some_and(|s| view.swings.hit_while_down.contains(&(id, s.revision)));
            (lying_monk(view.world, id), hit)
        };
        if hit {
            return Some("hit while feigning");
        }
        // Both clients count only time spent returning. Bound the pause
        // even if the standing update never reaches this client.
        if down {
            let start = *self.lying_since.get_or_insert(now);
            return (self.paused + now.duration_since(start) >= split::WAIT + split::STAND_GRACE)
                .then_some("feign timeout");
        }
        if let Some(start) = self.lying_since.take() {
            self.paused += now.duration_since(start);
        }
        let elapsed = now.duration_since(self.tagged).saturating_sub(self.paused);
        if self.paused >= split::WAIT + split::STAND_GRACE {
            Some("feign timeout")
        } else if health.is_some_and(|hp| hp < 30) {
            Some("low health")
        } else if elapsed >= Duration::from_secs(60) {
            Some("return timeout")
        } else {
            stalled(&mut self.progress, self.tagged + elapsed)
        }
    }

    fn observe(&mut self, view: &View<'_>, plan: &Plan, now: Instant, held: &mut Vec<Key>) -> bool {
        let puller = view.member(plan, &Role::Puller);
        let tank = view.member(plan, &Role::MainTank);
        let is_tank = *view.role == Role::MainTank;
        for (&key, creature) in &mut self.creatures {
            if local(view.world, key.0) != Some(key) {
                creature.released = true;
            }
            if creature.released {
                continue;
            }
            creature.defending |= !view.own && view.swings.incoming.contains(&key);
            if creature.defending
                || view.other_victim(key, puller)
                || view
                    .world
                    .spawn(key.0)
                    .is_some_and(|s| distance(plan, s.state.position) <= plan.radius)
            {
                creature.arrived.get_or_insert(now);
            }
            let swung = if is_tank {
                view.swings.outgoing.contains(&key)
            } else {
                tank.is_some_and(|id| view.swings.seen.contains(&(id, key)))
            };
            if creature.arrived.is_some_and(|at| {
                (!is_tank && tank.is_none())
                    || swung
                    || tank.is_some_and(|id| view.swings.seen.contains(&(key, id)))
                    || now.duration_since(at) >= Duration::from_secs(4)
            }) {
                creature.released = true;
            } else if !(creature.defending || is_tank && creature.arrived.is_some()) {
                held.push(key);
            }
        }
        self.creatures.values().any(|c| !c.released)
    }
}

impl Observer {
    fn help_deadline(
        &self,
        view: &View<'_>,
        plan: &Plan,
        host: &Host,
        puller: Key,
        now: Instant,
    ) -> Option<Instant> {
        if view.in_camp(plan, puller.0) {
            return Some(now);
        }
        let reached = view.roster.iter().any(|row| {
            row.spawn_id == Some(puller.0) && row.distance.is_some_and(|d| d <= RESCUE_REACH)
        });
        if !reached {
            return None;
        }
        // We can reach the puller between swings. Stay close until we
        // see an attacker that we can fight.
        let fighting = host.camp_threats(now).any(|(id, victim)| {
            victim == puller.0
                && local(view.world, id).is_some_and(|k| self.released.contains_key(&k))
        });
        Some(if fighting { now } else { now + RESCUE_WAIT })
    }

    /// Does a released attacker still fight a member away from camp?
    fn fight_outside(&self, plan: &Plan, host: &Host, world: &ClientWorld, now: Instant) -> bool {
        host.camp_threats(now).any(|(id, victim)| {
            local(world, id).is_some_and(|k| self.released.contains_key(&k))
                && world
                    .player()
                    .filter(|me| me.spawn_id == victim)
                    .map(|me| me.position)
                    .or_else(|| world.spawn(victim).map(|s| s.state.position))
                    .is_some_and(|at| distance(plan, at) > plan.radius)
        })
    }

    fn observe(
        &mut self,
        view: &View<'_>,
        plan: &Plan,
        now: Instant,
        held: &mut Vec<Key>,
        distress: bool,
        resumed: Option<Instant>,
    ) {
        let Some(binding) = view
            .world
            .session_id()
            .zip(view.member(plan, &Role::Puller))
        else {
            *self = Self::default();
            return;
        };
        if self.binding != Some(binding) {
            *self = Self {
                binding: Some(binding),
                ..Self::default()
            };
        }
        let (admission, puller) = binding;
        let Some(actor) = view.world.spawn(puller.0) else {
            return;
        };
        let gap = distance(plan, actor.state.position);
        let health = view
            .roster
            .iter()
            .find(|m| m.spawn_id == Some(puller.0))
            .and_then(|m| m.hp_pct);
        // The binding above resets the rescue if the person leaves or changes.
        self.rescue = health
            .filter(|_| plan.puller_player.is_some() && gap <= RESCUE_RADIUS)
            .and_then(|hp| Rescue::update(self.rescue.take(), hp, now, resumed));
        let needs_help = self.rescue.is_some();
        if gap <= plan.radius {
            self.rescue = None;
        }
        self.remember(view, plan, puller, now);
        for &(key, victim) in &view.swings.seen {
            if victim != puller || local(view.world, key.0) != Some(key) {
                continue;
            }
            if let Some(until) = self.released.get_mut(&key) {
                *until = now + FOUGHT;
                continue;
            }
            let home = gap <= plan.radius;
            if home && plan.puller_player.is_none() && !self.outside.contains_key(&key) {
                continue;
            }
            let flight = self
                .active
                .get_or_insert_with(|| Flight::new(admission, now, gap, None));
            let creature = flight.creatures.entry(key).or_insert(Creature {
                arrived: home.then_some(now),
                ..Creature::default()
            });
            creature.swung = Some(now);
            // A person can stop just inside the edge while the attacker
            // is still outside. This swing proves it reached the camp.
            if home && plan.puller_player.is_some() {
                creature.arrived.get_or_insert(now);
            }
        }
        // A creature that gave up the chase must not carry this pull's clock
        // into the next one. Forget it, so that a late arrival is held again.
        if gap <= plan.radius
            && let Some(flight) = &mut self.active
        {
            flight.creatures.retain(|key, c| {
                c.arrived.is_some()
                    || !self.outside.contains_key(key)
                    || c.swung.is_none_or(|at| now.duration_since(at) < GAVE_UP)
            });
            if flight.creatures.is_empty() {
                self.active = None;
            }
        }
        let Some(flight) = &mut self.active else {
            return;
        };
        let expired = if plan.puller_player.is_some() {
            distress || needs_help
        } else {
            flight
                .expiry(view, puller.0, health, now, |_, time| {
                    // Only the puller knows its route. A detour can take it farther from camp.
                    let at = actor.state.position;
                    let (previous, since) = self.movement.get_or_insert((at, time));
                    let moved = (at.x - previous.x)
                        .hypot(at.y - previous.y)
                        .hypot(at.z - previous.z);
                    if gap <= plan.radius || moved >= 2. {
                        *previous = at;
                        *since = time;
                    }
                    (time.duration_since(*since) >= Duration::from_secs(5)).then_some("no progress")
                })
                .is_some()
        };
        let done = expired || !flight.observe(view, plan, now, held);
        for (&key, c) in &flight.creatures {
            if expired || c.released {
                self.released.insert(key, now + FOUGHT);
            }
        }
        if done {
            self.movement = None;
            self.active = None;
        }
    }

    /// Which creatures were outside camp just now, and which ones another
    /// member has already fought.
    fn remember(&mut self, view: &View<'_>, plan: &Plan, puller: Key, now: Instant) {
        self.outside.retain(|_, until| now < *until);
        self.released.retain(|_, until| now < *until);
        for (&id, spawn) in view.world.spawns() {
            if distance(plan, spawn.state.position) > plan.radius
                && let Some(key) = local(view.world, id)
            {
                self.outside.insert(key, now + JUST_OUTSIDE);
            }
        }
        let member = |key: Key| {
            key != puller
                && (view.world.is_player(key.0)
                    || view
                        .roster
                        .iter()
                        .any(|row| row.spawn_id.zip(row.revision) == Some(key)))
        };
        for &(from, to) in &view.swings.seen {
            let creature = if member(from) {
                to
            } else if member(to) {
                from
            } else {
                continue;
            };
            if local(view.world, creature.0) == Some(creature)
                && !self
                    .active
                    .as_ref()
                    .is_some_and(|f| f.creatures.contains_key(&creature))
            {
                self.released.insert(creature, now + FOUGHT);
            }
        }
    }
}
