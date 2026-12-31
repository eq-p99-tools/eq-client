//! One decision before the group's goals are bound. Only the puller's
//! current observation nominates a target. Never resolve a new actor by ID.
use super::super::{Orders, Phase};
use super::{Key, Observer, Plan, Pull, Track, distance, local};
use crate::{
    host::{Host, Shot},
    session::Session,
};
use eq_client_agent::{ActorKind, AgentObservation, GoalDirective, Hostility};
use eq_client_core::{WorldPosition, combat::Damage, world::ClientWorld};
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
        // Only current sightings on a quiet decision can start a pull.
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

    fn claimed(&self, key: Key, now: Instant) -> bool {
        self.claimed.get(&key).is_some_and(|until| *until > now)
    }

    fn pick(
        &self,
        plan: &Plan,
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
                Some((gap(me, [point.x, point.y, point.z]), target))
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

pub(super) fn gap(p: WorldPosition, [x, y, z]: [f32; 3]) -> f32 {
    (p.x - x).hypot(p.y - y).hypot(p.z - z)
}

// Keep the two baselines independent. Finding or losing a route is not
// progress, and a detour can make progress while walking away from camp.
pub(super) struct Progress {
    direct: f32,
    route: Option<f32>,
    since: Instant,
    paused: Option<Instant>,
}

impl Progress {
    pub(super) fn new(now: Instant, direct: f32, route: Option<f32>) -> Self {
        Self {
            direct,
            route,
            since: now,
            paused: None,
        }
    }

    pub(super) fn return_stalled(
        &mut self,
        now: Instant,
        direct: f32,
        route: Option<f32>,
        stunned: bool,
    ) -> bool {
        if stunned {
            self.paused.get_or_insert(now);
            return false;
        }
        if let Some(start) = self.paused.take() {
            self.since += now.saturating_duration_since(start);
        }
        self.stalled(now, direct, route)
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
    pub(crate) fn in_flight(&self, slot: u32) -> bool {
        !matches!(
            self.tracks[slot as usize - 1].walk,
            Walk::Waiting | Walk::Done(_)
        )
    }

    #[cfg(test)]
    pub(crate) fn skipped_targets(&self) -> usize {
        self.tracks[0].failed.len()
    }

    #[cfg(test)]
    pub(crate) fn stage(&self) -> &'static str {
        match self.tracks[0].walk {
            Walk::Waiting => "waiting",
            Walk::Out { .. } => "out",
            Walk::Tag { .. } => "tag",
            Walk::Home { .. } => "home",
            Walk::Handover => "handover",
            Walk::Done(_) => "done",
        }
    }

    pub(crate) fn coordinate(
        &mut self,
        plan: &Plan,
        sessions: &mut [Session],
        now: Instant,
    ) -> Result<Orders, String> {
        // A permanent loss cannot clear with a mana check. Use the plan's
        // normal shutdown path before any member can start another pull.
        if let Some(session) = sessions.iter().find(|s| s.host.lost_heal()) {
            return Err(format!(
                "slot {} has no usable heal after bind",
                session.host.slot
            ));
        }
        let mut directives = [None; 6];
        for session in &mut *sessions {
            let host = &mut session.host;
            host.check_retreat(plan, now);
            let index = host.slot as usize - 1;
            let track = &mut self.tracks[index];
            let pulling = host.pull_slot(plan, now) == Some(index);
            track.watch.observe(plan, host, now, pulling);
            let held = host.pulls_held(now, pulling);
            if host.retreat.called() || !pulling {
                host.consider_split(false, false, now);
                track.walk = Walk::Waiting;
                track.active = None;
                track.tag = None;
                continue;
            }
            let ready = matches!(track.walk, Walk::Waiting | Walk::Done(_))
                && !held
                && host.ready_to_pull(now)
                && host
                    .camp_member(now)
                    .is_some_and(|me| distance(plan, me.position) <= plan.radius)
                && host.camp_threats(now).next().is_none()
                && host.sees_support(plan, now, false)
                && track.watch.ready(host, now);
            host.sight.watch();
            directives[index] = track.step(plan, host, now, ready);
            let outside = host
                .camp_member(now)
                .is_some_and(|m| distance(plan, m.position) > plan.radius);
            host.consider_split(matches!(track.walk, Walk::Home { .. }), outside, now);
            if matches!(track.walk, Walk::Done(_)) {
                track.tag = None;
                track.active = None;
            }
        }
        self.apply(plan, sessions, now);
        let mut orders = plan.coordinate(sessions.iter().map(|s| &s.host), now)?;
        for session in sessions {
            let host = &session.host;
            let slot = host.slot as usize - 1;
            let track = &mut self.tracks[slot];
            if let Some(help) = rescue(plan, host, &self.observers[slot], now) {
                directives[slot] = Some(help);
            } else if let Some((id, revision)) = track.cover.target {
                directives[slot].get_or_insert(Phase::Cover(id, revision));
            } else if let Some(assist) = &track.assist {
                assist.assign(plan, host, now, &mut orders);
            }
            if matches!(track.walk, Walk::Home { .. } | Walk::Handover) {
                if let Some(flight) = &track.active {
                    if flight.creatures.values().any(|c| c.arrived.is_some()) {
                        track.walk = Walk::Handover;
                    }
                } else {
                    track.walk = Walk::Done(now + RETRY);
                    continue;
                }
            }
            if let Some(phase) = directives[slot]
                && let Some(member) = host.camp_member(now)
            {
                orders.changes[slot] = (member.phase != Some(phase)).then_some(phase);
                orders.progress[slot] = None;
            }
        }
        Ok(orders)
    }
}

// At a distance there may be no combat lines. Go to the person,
// never to an NPC picked from chat or a change in health.
fn rescue(plan: &Plan, host: &Host, observer: &Observer, now: Instant) -> Option<Phase> {
    let name = plan.puller_player.as_ref()?;
    let world = host.pull_world(now)?;
    // A fighter's own opponent keeps it out there. A healer has none, so
    // it stays with the puller while the group still fights outside.
    let caring = plan.healer(host.slot) && observer.fight_outside(plan, host, world, now);
    if host.retreat.called() || host.retreat.bound() || host.camp_member(now)?.fighting && !caring {
        return None;
    }
    let row = eq_client_agent::observed_roster(world)
        .into_iter()
        .find(|r| r.name.eq_ignore_ascii_case(name))?;
    let key = row.spawn_id.zip(row.revision)?;
    let actor = world.spawn(key.0)?;
    let away = distance(plan, actor.state.position);
    if away <= plan.radius
        || row.hp_pct == Some(0)
        || actor.is_corpse()
        || !(caring || host.pull_calls(key, now).help || observer.rescue.is_some())
    {
        return None;
    }
    let point = match host.camp_member(now)?.phase {
        Some(Phase::WalkOut(previous))
            if gap(actor.state.position, previous) <= super::RESCUE_REACH =>
        {
            previous
        }
        _ => row.pos?,
    };
    Some(Phase::WalkOut(point))
}

impl Track {
    fn cancel(&mut self, now: Instant) -> Option<Phase> {
        self.walk = Walk::Done(now + RETRY);
        None
    }

    // Leaving Aim would discard any proof that arrives on the next tick.
    // Keep the original deadline and cancel as soon as the shot is refused.
    fn lost_support(&mut self, key: Key, shot: Option<Shot>, now: Instant) -> Option<Phase> {
        if matches!(shot, Some(Shot::Waiting(_))) {
            Some(Phase::Aim(key.0, key.1))
        } else {
            self.cancel(now)
        }
    }

    fn depart(&mut self, plan: &Plan, host: &mut Host, now: Instant) -> Option<Phase> {
        let world = host.pull_world(now)?;
        let me = world.player()?.position;
        self.failed
            .retain(|target, until| *until > now && world.session_id() == Some(target.admission));
        let target = host.sight.pick(plan, world, now, |t| {
            self.failed.contains_key(&t) || host.approach_deferred(t.key, now)
        })?;
        let p = target.position(world)?;
        let index = spawn_index(plan, world, target, p)?;
        let hard = plan.spawns[index].hard;
        let crowded = plan.healer_player.is_some()
            && world
                .spawns()
                .iter()
                .filter(|(id, s)| {
                    local(world, **id).is_some()
                        && !s.state.invisible
                        && !world.hides_by_body(&s.state)
                        && world.can_see(&s.state)
                        && gap(s.state.position, [p.x, p.y, p.z]) <= 30.
                })
                .nth(2)
                .is_some();
        if !self.watch.healer_ready(host, now, hard || crowded) || !host.mana_gate(plan, hard, now)
        {
            return None;
        }
        let goal = host.spawn_waypoint(target.key.0).unwrap_or(p);
        let point = [goal.x, goal.y, goal.z];
        self.walk = Walk::Out {
            target,
            point,
            progress: Progress::new(now, gap(me, point), None),
            aim: Some(now),
        };
        Some(outward(host, target, point, now, &mut Some(now)))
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
                self.depart(plan, host, now)
            }
            Walk::Out { target, .. } | Walk::Tag { target, .. } => {
                let target = *target;
                let Some(p) = target.position(world).filter(|_| {
                    !host.sight.claimed(target.key, now)
                        && !host.approach_deferred(target.key, now)
                        && world.observed_player_health().is_some_and(|hp| hp >= 30)
                }) else {
                    return self.cancel(now);
                };
                let incoming = &swings.incoming;
                let contact = incoming.contains(&target.key);
                let shot = host.aiming_at(target.key, now);
                let tagged = matches!(shot, Some(Shot::Confirmed))
                    || self.walk.tagging().is_some() && swings.outgoing.contains(&target.key);
                let add = incoming.iter().copied().find(|&key| key != target.key);
                let lost = !host.sees_tank(plan, now)
                    || plan.healer_player.is_some()
                        && (!host.sees_support(plan, now, true) || !self.watch.healer_available());
                if tagged || add.is_some() || (contact && lost) {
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
                if lost {
                    return self.lost_support(target.key, shot, now);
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
                if matches!(
                    host.aiming_at(target.key, now),
                    Some(Shot::Waiting(_) | Shot::Refused)
                ) || host.recovering_swing(target.key, now)
                {
                    // Waiting to fire or confirm is not a stalled walk.
                    progress.since = now;
                }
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
    let shot = host.aiming_at(target.key, now);
    if matches!(shot, Some(Shot::Refused)) {
        *aim = None;
    }
    // Give a projectile its bounded wait even after losing range.
    if matches!(shot, Some(Shot::Waiting(_)))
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
