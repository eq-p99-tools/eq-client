//! One decision before the group's goals are bound. Only the puller's
//! current observation nominates a target. Never resolve a new actor by ID.
use super::super::{Orders, Phase};
use super::{Key, Plan, Pull, Role, distance, local};
use crate::{
    host::{Host, Shot},
    session::Session,
};
use eq_client_agent::{ActorKind, AgentObservation, GoalDirective, Hostility};
use eq_client_core::{WorldEvent, WorldPosition, WorldUpdate, combat::Damage, world::ClientWorld};
use std::{
    collections::BTreeMap,
    time::{Duration, Instant},
};

const RETRY: Duration = Duration::from_secs(10);
const FAILED_PULL: Duration = Duration::from_secs(60);
// A creature that crosses the edge of range must not end an episode on
// every step.
const AIM_AGAIN: Duration = Duration::from_secs(3);

#[derive(Default)]
pub(crate) struct Sight {
    watching: bool,
    sampled: Option<Instant>,
    candidates: Vec<Target>,
    claimed: BTreeMap<Key, Instant>,
    deaths: Vec<(Target, Instant)>,
}

impl Sight {
    pub(crate) fn watch(&mut self) {
        self.watching = true;
    }

    pub(crate) fn sample(&mut self, obs: &AgentObservation, now: Instant) {
        if !self.watching {
            return;
        }
        self.candidates.clear();
        let GoalDirective::HoldCamp { filter, .. } = &obs.goal else {
            return;
        };
        if obs.goal_has_live_target {
            return;
        }
        self.sampled = Some(now);
        for actor in obs.nearby.iter().chain(&obs.target) {
            if actor.kind == ActorKind::Npc
                && !actor.is_group_member
                && actor.hostility != Hostility::Friendly
                && !actor.combat.is_hitting_me
                && actor.combat.hitting_group_member.is_none()
                && filter.permits_name(&actor.name)
                && (!actor.con_known || actor.attackable && filter.matches(actor))
            {
                self.candidates.push(Target {
                    key: (actor.spawn_id, actor.revision),
                    admission: obs.admission_id,
                });
            }
        }
    }

    pub(crate) fn contact(&mut self, world: &ClientWorld, hit: &Damage, now: Instant) {
        if self.watching
            && let Some(key) = eq_client_agent::other_fight(world, hit)
        {
            self.claimed.retain(|_, until| *until > now);
            self.claimed.insert(key, now + RETRY);
        }
    }

    /// Call before the world applies the update, because the corpse then
    /// replaces the live revision.
    pub(crate) fn death(&mut self, world: &ClientWorld, update: &WorldUpdate, now: Instant) {
        if self.watching
            && let WorldUpdate::Game(WorldEvent::Death(death)) = update
            && let Ok(id) = u16::try_from(death.spawn_id)
            && let (Some(key), Some(admission)) = (local(world, id), world.session_id())
        {
            self.deaths.push((Target { key, admission }, now));
        }
    }

    fn claimed(&self, key: Key, now: Instant) -> bool {
        self.claimed.get(&key).is_some_and(|until| *until > now)
    }

    fn pick(
        &self,
        plan: &Plan,
        clocks: &Clocks,
        world: &ClientWorld,
        now: Instant,
        skip: impl Fn(Target) -> bool,
    ) -> Option<Target> {
        if now.saturating_duration_since(self.sampled?) > Duration::from_millis(250) {
            return None;
        }
        let me = world.player()?.position;
        self.candidates
            .iter()
            .copied()
            .filter_map(|target| {
                let point = target.position(world)?;
                if skip(target)
                    || self.claimed(target.key, now)
                    || distance(plan, point) <= plan.radius
                {
                    return None;
                }
                spawn_index(plan, world, target, point)?;
                // A kill never hides the others already seen in the same area.
                clocks
                    .origins
                    .contains_key(&target)
                    .then_some((gap(me, [point.x, point.y, point.z]), target))
            })
            .min_by(|a, b| a.0.total_cmp(&b.0).then(a.1.key.cmp(&b.1.key)))
            .map(|(_, t)| t)
    }
}

// Overlapping areas belong to the closest matching plan entry.
fn spawn_index(
    plan: &Plan,
    world: &ClientWorld,
    target: Target,
    point: WorldPosition,
) -> Option<usize> {
    use eq_client_core::entities::display_name;
    let name = display_name(&world.spawn(target.key.0)?.state.name);
    plan.spawns
        .iter()
        .enumerate()
        .filter_map(|(i, spawn)| {
            let d = gap(point, spawn.position);
            (d <= spawn.radius
                && spawn
                    .names
                    .iter()
                    .any(|n| display_name(n).eq_ignore_ascii_case(&name)))
            .then_some((i, d))
        })
        .min_by(|a, b| a.1.total_cmp(&b.1))
        .map(|(i, _)| i)
}

#[derive(Default)]
pub(super) struct Clocks {
    // Remember where each candidate came from, even after it runs to camp.
    origins: BTreeMap<Target, usize>,
    dead: BTreeMap<usize, Instant>,
}

impl Clocks {
    fn update(&mut self, plan: &Plan, host: &mut Host, now: Instant) {
        for (target, killed) in host.sight.deaths.drain(..) {
            if let Some(i) = self.origins.remove(&target) {
                let delay = Duration::from_secs(plan.spawns[i].respawn_secs.into());
                self.dead.insert(i, killed + delay);
            }
        }
        self.dead.retain(|_, until| *until > now);
        let Some(world) = host.pull_world(now) else {
            return;
        };
        self.origins.retain(|t, _| {
            world.session_id() == Some(t.admission) && local(world, t.key.0) == Some(t.key)
        });
        for &target in &host.sight.candidates {
            if let std::collections::btree_map::Entry::Vacant(entry) = self.origins.entry(target)
                && let Some(p) = target.position(world)
                && let Some(i) = spawn_index(plan, world, target, p)
                && !self.dead.contains_key(&i)
            {
                entry.insert(i);
            }
        }
    }
}

fn gap(p: WorldPosition, [x, y, z]: [f32; 3]) -> f32 {
    (p.x - x).hypot(p.y - y).hypot(p.z - z)
}

// Keep the two baselines independent. Finding or losing a route is not
// progress, and a detour can make progress while walking away from camp.
pub(super) struct Progress {
    direct: f32,
    route: Option<f32>,
    since: Instant,
}

impl Progress {
    pub(super) fn new(now: Instant, direct: f32, route: Option<f32>) -> Self {
        Self {
            direct,
            route,
            since: now,
        }
    }

    pub(super) fn stalled(&mut self, now: Instant, direct: f32, route: Option<f32>) -> bool {
        let (remaining, best) = match route {
            Some(left) => (left, self.route.get_or_insert(left)),
            None => (direct, &mut self.direct),
        };
        if remaining + 0.5 <= *best {
            *best = remaining;
            self.since = now;
        }
        now.duration_since(self.since) >= Duration::from_secs(5)
    }
}

#[derive(Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub(super) struct Target {
    key: Key,
    admission: u64,
}

impl Target {
    fn position(self, world: &ClientWorld) -> Option<WorldPosition> {
        if world.session_id()? != self.admission || local(world, self.key.0)? != self.key {
            return None;
        }
        let spawn = world.spawn(self.key.0)?;
        let s = &spawn.state;
        (!s.invisible && !world.hides_by_body(s) && world.can_see(s)).then_some(s.position)
    }
}

#[derive(Default)]
pub(super) enum Walk {
    #[default]
    Waiting,
    Out {
        target: Target,
        point: [f32; 3],
        progress: Progress,
        // The earliest next aim, or none after the session refused a shot.
        aim: Option<Instant>,
    },
    Tag {
        target: Target,
        until: Instant,
    },
    Home {
        target: Target,
        initial: f32,
        drawn: bool,
    },
    Handover,
    Done(Instant),
}

impl Walk {
    pub(super) fn tagging(&self) -> Option<Key> {
        match self {
            Self::Tag { target, .. } => Some(target.key),
            _ => None,
        }
    }
}

impl Pull {
    pub(crate) fn in_flight(&self) -> bool {
        !matches!(self.walk, Walk::Waiting | Walk::Done(_))
    }

    #[cfg(test)]
    pub(crate) fn stage(&self) -> &'static str {
        match self.walk {
            Walk::Waiting => "waiting",
            Walk::Out { .. } => "out",
            Walk::Tag { .. } => "tag",
            Walk::Home { .. } => "home",
            Walk::Handover => "handover",
            Walk::Done(_) => "done",
        }
    }

    // Keep a survivor in transit in the count, even between admissions.
    fn retreat_orders(&mut self, plan: &Plan, sessions: &mut [Session], now: Instant) -> bool {
        let retreat_underway = sessions
            .iter()
            .any(|s| s.host.in_run(now) && s.host.retreat.called());
        for s in &mut *sessions {
            let host = &mut s.host;
            if let Some(zone) = host
                .pull_world(now)
                .map(ClientWorld::zone)
                .filter(|z| !plan.zone.eq_ignore_ascii_case(z))
                .map(str::to_owned)
                && !host.retreat.accept_zone(plan, &zone)
            {
                self.departed[host.slot as usize - 1] = true;
                host.leave_plan(now);
                continue;
            }
            host.check_retreat(plan, now, retreat_underway);
        }
        // Death and leaving the plan have their own outcomes. At least one
        // survivor must have actually crossed before we start camping.
        let survivor = |s: &Session| s.host.in_run(now) && !s.host.retreat.bound();
        let mut crossing = sessions.iter().filter(|s| survivor(s)).peekable();
        if crossing.peek().is_some() && crossing.all(|s| s.host.retreat.gathered()) {
            for session in sessions.iter_mut().filter(|s| survivor(s)) {
                session.host.end_group_run(now);
            }
            return true;
        }
        let regroup = sessions
            .iter()
            .any(|s| s.host.retreat.called() && s.host.in_run(now))
            && sessions.iter().all(|s| {
                let host = &s.host;
                if !host.in_run(now) {
                    true
                } else if host.retreat.called() {
                    host.recovered(now)
                } else {
                    host.camp_rested(now)
                }
            });
        if regroup {
            for s in &mut *sessions {
                if s.host.in_run(now) && s.host.retreat.called() {
                    s.host.resume_camp();
                }
            }
        }
        false
    }

    pub(crate) fn coordinate(
        &mut self,
        plan: &Plan,
        sessions: &mut [Session],
        now: Instant,
    ) -> Result<Orders, String> {
        if self.retreat_orders(plan, sessions, now) {
            return Ok(Orders::default());
        }
        let puller = sessions.iter().position(|s| {
            plan.roles[s.host.slot as usize - 1] == Role::Puller && !s.host.retreat.called()
        });
        let mut directive = None;
        if let Some(i) = puller {
            sessions[i].host.sight.watch();
            self.clocks.update(plan, &mut sessions[i].host, now);
            let departed = self.departed;
            let ready = matches!(self.walk, Walk::Waiting | Walk::Done(_)) && {
                sessions.len() == plan.roles.len()
                    && sessions.iter().all(|s| {
                        let slot = s.host.slot as usize - 1;
                        if departed[slot] {
                            return plan.roles[slot] == Role::MeleeDps;
                        }
                        !s.host.retreat.called()
                            && s.host.ready_to_pull(now)
                            && s.host
                                .camp_member(now)
                                .is_some_and(|m| distance(plan, m.position) <= plan.radius)
                    })
            };
            let tank_gone = plan
                .roles
                .iter()
                .enumerate()
                .any(|(slot, role)| *role == Role::MainTank && departed[slot]);
            if tank_gone && matches!(self.walk, Walk::Out { .. } | Walk::Tag { .. }) {
                self.walk = Walk::Done(now + RETRY);
            }
            directive = self.step(plan, &mut sessions[i].host, now, ready);
        } else {
            self.walk = Walk::Waiting;
            self.active = None;
            self.tag = None;
        }
        // A cancelled approach can already have a hold if the NPC swung first.
        if matches!(self.walk, Walk::Done(_)) {
            self.tag = None;
            self.active = None;
        }
        self.apply(plan, sessions, now);
        if matches!(self.walk, Walk::Home { .. } | Walk::Handover) {
            if let Some(flight) = &self.active {
                if flight.creatures.values().any(|c| c.arrived.is_some()) {
                    self.walk = Walk::Handover;
                }
            } else {
                self.walk = Walk::Done(now + RETRY);
                directive = None;
            }
        }
        let mut orders = plan.coordinate(sessions.iter().map(|s| &s.host), now)?;
        if self.assisting {
            super::handover::assign(plan, sessions, now, &mut orders);
        }
        if let (Some(i), Some(phase)) = (puller, directive) {
            let host = &sessions[i].host;
            let slot = host.slot as usize - 1;
            if let Some(member) = host.camp_member(now) {
                orders.changes[slot] = (member.phase != Some(phase)).then_some(phase);
                orders.progress[slot] = None;
            }
        }
        Ok(orders)
    }

    fn step(&mut self, plan: &Plan, host: &mut Host, now: Instant, ready: bool) -> Option<Phase> {
        let Some(world) = host.pull_world(now) else {
            self.walk = Walk::Waiting;
            return None;
        };
        let me = world.player()?.position;
        let swings = &host.swings;
        if matches!(self.walk, Walk::Done(until) if now >= until) {
            self.walk = Walk::Waiting;
        }
        match &mut self.walk {
            Walk::Waiting => {
                if self.active.is_some() || self.tag.is_some() || !ready {
                    return None;
                }
                self.failed.retain(|target, until| {
                    *until > now && world.session_id() == Some(target.admission)
                });
                let target = host.sight.pick(plan, &self.clocks, world, now, |t| {
                    self.failed.contains_key(&t) || host.approach_deferred(t.key, now)
                })?;
                let p = target.position(world)?;
                let index = spawn_index(plan, world, target, p)?;
                if !host.mana_gate(plan, plan.spawns[index].hard, now) {
                    return None;
                }
                let point = [p.x, p.y, p.z];
                self.walk = Walk::Out {
                    target,
                    point,
                    progress: Progress::new(now, gap(me, point), None),
                    aim: Some(now),
                };
                Some(outward(host, target, point, now, &mut Some(now)))
            }
            Walk::Out { target, .. } | Walk::Tag { target, .. } => {
                let target = *target;
                let Some(p) = target.position(world).filter(|_| {
                    !host.sight.claimed(target.key, now)
                        && !host.approach_deferred(target.key, now)
                        && world.observed_player_health().is_some_and(|hp| hp >= 30)
                }) else {
                    self.walk = Walk::Done(now + RETRY);
                    return None;
                };
                let contact = swings.incoming.contains(&target.key);
                let tagged = host.aiming_at(target.key) == Some(Shot::Sent)
                    || self.walk.tagging().is_some() && swings.outgoing.contains(&target.key);
                let add = swings
                    .incoming
                    .iter()
                    .find(|&&key| key != target.key)
                    .copied();
                if tagged || add.is_some() {
                    // Even a miss ends the tag. The flight also collects all
                    // incoming swings from this snapshot before they clear.
                    let key = if tagged || contact { target.key } else { add? };
                    if self.active.is_none() {
                        self.tag = Some(key);
                    }
                    host.announce_pull(key.0, now);
                    self.walk = Walk::Home {
                        target,
                        initial: distance(plan, p),
                        drawn: contact || add.is_some() || self.active.is_some(),
                    };
                    return Some(Phase::Return);
                }
                if contact && self.active.is_none() {
                    self.tag = Some(target.key);
                }
                let phase = self.approach(host, me, p, now, contact);
                if phase.is_none() {
                    self.failed.insert(target, now + FAILED_PULL);
                }
                phase
            }
            Walk::Home {
                target,
                initial,
                drawn,
            } => {
                let flight = self.active.as_ref()?;
                *drawn |= !swings.incoming.is_empty()
                    || target
                        .position(world)
                        .is_some_and(|p| distance(plan, p) + 0.5 <= *initial);
                if !*drawn && now.duration_since(flight.tagged) >= RETRY {
                    if world.observed_player_health().is_some_and(|hp| hp >= 30)
                        && target.position(world).is_some()
                    {
                        self.failed.insert(*target, now + FAILED_PULL);
                    }
                    self.walk = Walk::Done(now + RETRY);
                }
                // The normal return handles inner arrival and blocked arrivals.
                None
            }
            Walk::Handover | Walk::Done(_) => None,
        }
    }

    fn approach(
        &mut self,
        host: &Host,
        me: WorldPosition,
        mob: WorldPosition,
        now: Instant,
        contact: bool,
    ) -> Option<Phase> {
        match &mut self.walk {
            Walk::Out {
                target,
                point,
                progress,
                aim,
            } => {
                let remaining = gap(me, *point);
                if contact || remaining <= 6. || gap(me, [mob.x, mob.y, mob.z]) <= 12. {
                    let target = *target;
                    self.walk = Walk::Tag {
                        target,
                        until: now + RETRY,
                    };
                    return Some(Phase::Tag(target.key.0, target.key.1));
                }
                if !host.walk_failed() && !progress.stalled(now, remaining, host.route_left(*point))
                {
                    return Some(outward(host, *target, *point, now, aim));
                }
            }
            Walk::Tag { target, until } if now < *until && !host.walk_failed() => {
                return Some(Phase::Tag(target.key.0, target.key.1));
            }
            _ => {}
        }
        self.walk = Walk::Done(now + RETRY);
        None
    }
}

// Aim shares the outward progress deadline. A blocked ray or lost
// ammunition resumes the approach without granting a fresh timeout.
// After a refused shot the puller walks up for a melee swing instead.
fn outward(
    host: &Host,
    target: Target,
    point: [f32; 3],
    now: Instant,
    aim: &mut Option<Instant>,
) -> Phase {
    let shot = host.aiming_at(target.key);
    if shot == Some(Shot::Refused) {
        *aim = None;
    }
    // The session answers a queued shot even if the way is blocked by now.
    if shot == Some(Shot::Queued)
        || aim.is_some_and(|at| now >= at) && host.can_aim(target.key, now)
    {
        return Phase::Aim(target.key.0, target.key.1);
    }
    if shot.is_some() && aim.is_some() {
        *aim = Some(now + AIM_AGAIN);
    }
    Phase::WalkOut(point)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_detour_can_keep_moving_away_for_longer_than_the_stall_limit() {
        let now = Instant::now();
        let mut progress = Progress::new(now, 40., None);
        assert!(!progress.stalled(now, 40., Some(100.)));
        for n in 1..=8_u16 {
            let at = now + Duration::from_secs(u64::from(n));
            assert!(!progress.stalled(at, 40. + f32::from(n), Some(100. - f32::from(n))));
        }
        // A shortening straight gap cannot disguise a stalled route.
        assert!(progress.stalled(now + Duration::from_secs(13), 20., Some(92.)));
    }
}
