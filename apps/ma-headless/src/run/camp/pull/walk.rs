//! One decision before the group's goals are bound. Only the puller's
//! current observation nominates a target. Never resolve a new actor by ID.
use super::super::{Orders, Phase};
use super::{Key, Observer, Plan, Pull, Track, distance, local};
use crate::{
    host::{Host, Shot, Wait},
    session::Session,
};
use eq_client_agent::{AgentObservation, GoalDirective};
use eq_client_core::{WorldPosition, combat::Damage, world::ClientWorld};
use std::{
    collections::BTreeMap,
    time::{Duration, Instant},
};

/// The pulled creature died or left view.
pub(super) const LOST: &str = "target lost";
const RETRY: Duration = Duration::from_secs(10);
const FAILED_PULL: Duration = Duration::from_secs(60);
// A creature that crosses the edge of range must not end an episode on
// every step.
const AIM_AGAIN: Duration = Duration::from_secs(3);

#[derive(Default)]
pub(crate) struct Sight {
    watching: bool,
    sampled: Option<Instant>,
    blocked: Option<Wait>,
    candidates: Vec<Target>,
    claimed: BTreeMap<Key, Instant>,
}

impl Sight {
    pub(crate) fn watch(&mut self) {
        self.watching = true;
    }

    pub(crate) fn watching(&self) -> bool {
        self.watching
    }

    pub(crate) fn sample(&mut self, obs: &AgentObservation, keys: &[Key], now: Instant) {
        if !self.watching {
            return;
        }
        // A look that rules out pulling is still a fresh observation.
        self.sampled = Some(now);
        self.candidates.clear();
        self.blocked = match &obs.goal {
            GoalDirective::HoldCamp { .. } if obs.goal_has_live_target => {
                // The selected actor need not be the one keeping this goal busy.
                let live = obs
                    .nearby
                    .iter()
                    .chain(&obs.target)
                    .filter(|a| a.combat.goal_authorized)
                    .min_by(|a, b| {
                        a.distance
                            .total_cmp(&b.distance)
                            .then(a.spawn_id.cmp(&b.spawn_id))
                    });
                Some(live.map_or_else(
                    || Wait::new("live_target"),
                    |a| Wait::actor("live_target", a.spawn_id),
                ))
            }
            GoalDirective::HoldCamp { .. } => None,
            GoalDirective::EngageTarget { spawn_id, .. } => {
                Some(Wait::actor("not_holding", *spawn_id))
            }
            _ => Some(Wait::new("not_holding")),
        };
        if self.blocked.is_some() {
            return;
        }
        self.candidates.extend(keys.iter().map(|&key| Target {
            key,
            admission: obs.admission_id,
        }));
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
        me: WorldPosition,
        now: Instant,
        skip: impl Fn(Target) -> bool,
    ) -> Result<(Target, WorldPosition, usize), Wait> {
        if self
            .sampled
            .is_none_or(|at| now.saturating_duration_since(at) > Duration::from_millis(250))
        {
            return Err(Wait::new("looking_stale"));
        }
        if let Some(reason) = self.blocked {
            return Err(reason);
        }
        // Rank valid pulls first. Only when none qualify does the nearest
        // rejected candidate explain the wait, with the same tie break.
        let (_, _, decision) = self
            .candidates
            .iter()
            .copied()
            .filter_map(|target| {
                let point = target.position(world)?;
                let index = if skip(target) || self.claimed(target.key, now) {
                    Err(Wait::actor("all_skipped", target.key.0))
                } else if distance(plan, point) > plan.radius
                    && let Some(i) = spawn_index(plan, world, target, point)
                {
                    Ok(i)
                } else {
                    Err(Wait::actor("outside_plan", target.key.0))
                };
                let decision = index.map(|i| (target, point, i));
                Some((gap(me, [point.x, point.y, point.z]), target.key, decision))
            })
            .min_by(|(da, ka, a), (db, kb, b)| {
                a.is_err()
                    .cmp(&b.is_err())
                    .then_with(|| da.total_cmp(db))
                    .then_with(|| ka.cmp(kb))
            })
            .ok_or_else(|| Wait::new("none_seen"))?;
        decision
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
    fn approach_position(
        self,
        host: &Host,
        world: &ClientWorld,
        now: Instant,
    ) -> Result<WorldPosition, &'static str> {
        let position = self.position(world).ok_or(LOST)?;
        if host.sight.claimed(self.key, now) {
            return Err("claimed");
        }
        if host.approach_deferred(self.key, now) {
            return Err("approach deferred");
        }
        if world.observed_player_health().ok_or("health unknown")? < 30 {
            return Err("low health");
        }
        Ok(position)
    }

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
    pub(crate) fn wait_reason(&self) -> Option<Wait> {
        self.tracks[0].wait.current()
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
                track.wait.report(
                    host.slot,
                    "pull_wait",
                    pulling.then(|| Wait::new("retreat")),
                    now,
                );
                host.consider_split(false, false, now);
                track.withdraw(
                    host.slot,
                    if host.retreat.called() {
                        "retreat"
                    } else {
                        "puller changed"
                    },
                );
                track.walk = Walk::Waiting;
                track.active = None;
                track.tag = None;
                continue;
            }
            let wait = track.blocked(plan, host, now, held);
            host.sight.watch();
            directives[index] = track.step(plan, host, now, wait, held);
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
    // Report only the transition out of a live pull. No names, chat or observer copies.
    fn withdraw(&mut self, slot: u32, reason: &str) {
        let (stage, target) = match &self.walk {
            Walk::Out { target, .. } => ("out", target),
            Walk::Tag { target, .. } => ("tag", target),
            Walk::Home { target, .. } => ("home", target),
            Walk::Waiting | Walk::Handover | Walk::Done(_) => return,
        };
        let line = format!(
            "slot {slot} withdrew pull target={} stage={stage} reason={reason}",
            target.key.0
        );
        eprintln!("{line}");
        #[cfg(test)]
        self.withdrawals.push(line);
    }

    pub(super) fn return_failed(&mut self, host: &mut Host, now: Instant, reason: &str) {
        if matches!(self.walk, Walk::Home { .. }) {
            self.withdraw(host.slot, reason);
            // A puller who is hurt, held up or timed out can still be followed.
            // Only a creature that is gone ends the warning.
            if reason == LOST {
                host.cancel_pull_call(now);
            }
        }
    }

    fn cancel(&mut self, slot: u32, now: Instant, reason: &str) -> Option<Phase> {
        self.withdraw(slot, reason);
        self.walk = Walk::Done(now + RETRY);
        None
    }

    fn blocked(&mut self, plan: &Plan, host: &mut Host, now: Instant, held: bool) -> Option<Wait> {
        match self.walk {
            Walk::Out { target, .. } => return Some(Wait::actor("out", target.key.0)),
            Walk::Tag { target, .. } => return Some(Wait::actor("tag", target.key.0)),
            Walk::Home { target, .. } => return Some(Wait::actor("home", target.key.0)),
            Walk::Handover => return Some(Wait::new("handover")),
            Walk::Waiting | Walk::Done(_) => {}
        }
        if held {
            return Some(host.pull_holder());
        }
        if let Some((id, _)) = host.camp_threats(now).next() {
            return Some(Wait::actor("threat", id));
        }
        if let Some(wait) = host.personal_wait(now) {
            return Some(wait);
        }
        if !host
            .camp_member(now)
            .is_some_and(|me| plan.at_camp(me.position))
        {
            return Some(Wait::new("outside_camp"));
        }
        host.support_wait(plan, now, false)
            .or_else(|| self.watch.wait(host, plan, now))
    }

    fn try_depart(
        &mut self,
        plan: &Plan,
        host: &mut Host,
        now: Instant,
        wait: Option<Wait>,
    ) -> Option<Phase> {
        let result = if let Some(key) = self.tag {
            Err(Wait::actor("pending_tag", key.0))
        } else if self.active.is_some() {
            Err(Wait::new("active_pull"))
        } else if let Some(reason) = wait {
            Err(reason)
        } else {
            self.depart(plan, host, now)
        };
        self.wait
            .report(host.slot, "pull_wait", result.as_ref().err().copied(), now);
        result.ok()
    }

    fn depart(&mut self, plan: &Plan, host: &mut Host, now: Instant) -> Result<Phase, Wait> {
        let world = host
            .pull_world(now)
            .ok_or_else(|| Wait::new("world_unavailable"))?;
        let me = world
            .player()
            .ok_or_else(|| Wait::new("player_unavailable"))?
            .position;
        self.failed
            .retain(|target, until| *until > now && world.session_id() == Some(target.admission));
        let (target, p, index) = host.sight.pick(plan, world, me, now, |t| {
            self.failed.contains_key(&t) || host.approach_deferred(t.key, now)
        })?;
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
        if !self.watch.healer_ready(host, now, hard || crowded) {
            return Err(Wait::new("healer_reply"));
        }
        if let Some(reason) = host.mana_wait(plan, hard, now) {
            return Err(reason);
        }
        let goal = host.spawn_waypoint(target.key.0).unwrap_or(p);
        let point = [goal.x, goal.y, goal.z];
        self.walk = Walk::Out {
            target,
            point,
            progress: Progress::new(now, gap(me, point), None),
            aim: Some(now),
        };
        Ok(outward(host, target, point, now, &mut Some(now)))
    }

    fn stop_reason(
        &self,
        plan: &Plan,
        host: &Host,
        now: Instant,
        held: bool,
    ) -> Option<&'static str> {
        if held {
            Some("hold")
        } else if !host.sees_tank(plan, now) {
            Some("tank unavailable")
        } else if plan.healer_player.is_some()
            && (host.support_wait(plan, now, true).is_some() || !self.watch.healer_available())
        {
            Some("healer unavailable")
        } else {
            None
        }
    }

    fn step(
        &mut self,
        plan: &Plan,
        host: &mut Host,
        now: Instant,
        mut wait: Option<Wait>,
        held: bool,
    ) -> Option<Phase> {
        let Some(world) = host.pull_world(now) else {
            self.withdraw(host.slot, "world unavailable");
            self.walk = Walk::Waiting;
            return None;
        };
        let me = world.player()?.position;
        let swings = &host.swings;
        if matches!(self.walk, Walk::Done(until) if now >= until) {
            self.walk = Walk::Waiting;
        }
        if matches!(self.walk, Walk::Done(_)) && wait.is_none() {
            wait = Some(Wait::new("retry"));
        }
        if matches!(self.walk, Walk::Waiting) {
            return self.try_depart(plan, host, now, wait);
        }
        self.wait.report(host.slot, "pull_wait", wait, now);
        match &mut self.walk {
            Walk::Out { target, .. } | Walk::Tag { target, .. } => {
                let target = *target;
                let p = match target.approach_position(host, world, now) {
                    Ok(point) => point,
                    Err(reason) => return self.cancel(host.slot, now, reason),
                };
                let incoming = &swings.incoming;
                let contact = incoming.contains(&target.key);
                let shot = host.aiming_at(target.key, now);
                let tagged = matches!(shot, Some(Shot::Confirmed))
                    || self.walk.tagging().is_some() && swings.outgoing.contains(&target.key);
                let add = incoming.iter().copied().find(|&key| key != target.key);
                let stop = self.stop_reason(plan, host, now, held);
                // A hold cancels an approach, never the return with a
                // creature that struck on this beat or an earlier one.
                let drawn = contact || self.active.is_some();
                if tagged || add.is_some() || (stop.is_some() && drawn) {
                    // Even a miss ends the tag. The flight also collects all
                    // incoming swings from this snapshot before they clear.
                    let key = if tagged || drawn { target.key } else { add? };
                    if self.active.is_none() {
                        self.tag = Some(key);
                    }
                    host.announce_pull(key.0, now);
                    self.walk = Walk::Home {
                        target,
                        initial: distance(plan, p),
                        drawn: drawn || add.is_some(),
                    };
                    return Some(Phase::Return);
                }
                if let Some(reason) = stop {
                    // Keep Aim until the existing deadline so a late confirmation still counts.
                    if matches!(shot, Some(Shot::Waiting(_))) {
                        return Some(Phase::Aim(target.key.0, target.key.1));
                    }
                    return self.cancel(host.slot, now, reason);
                }
                if contact && self.active.is_none() {
                    self.tag = Some(target.key);
                }
                match self.approach(host, me, p, now, contact) {
                    Ok(phase) => Some(phase),
                    Err(reason) => {
                        self.failed.insert(target, now + FAILED_PULL);
                        self.cancel(host.slot, now, reason)
                    }
                }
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
                    host.cancel_pull_call(now);
                    return self.cancel(host.slot, now, "no response");
                }
                // The normal return handles inner arrival and blocked arrivals.
                None
            }
            Walk::Waiting | Walk::Handover | Walk::Done(_) => None,
        }
    }

    fn approach(
        &mut self,
        host: &Host,
        me: WorldPosition,
        mob: WorldPosition,
        now: Instant,
        contact: bool,
    ) -> Result<Phase, &'static str> {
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
                    return Ok(Phase::Tag(target.key.0, target.key.1));
                }
                if let Some(reason) = host.walk_failure() {
                    return Err(reason);
                }
                if progress.stalled(now, remaining, host.route_left(*point)) {
                    return Err("no progress");
                }
                Ok(outward(host, *target, *point, now, aim))
            }
            Walk::Tag { target, until } => {
                if now >= *until {
                    return Err("tag timeout");
                }
                if let Some(reason) = host.walk_failure() {
                    return Err(reason);
                }
                Ok(Phase::Tag(target.key.0, target.key.1))
            }
            _ => unreachable!("only an outbound walk or tag can approach"),
        }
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
