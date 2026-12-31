//! Keep a confirmed fight across the gap between the last swing and a kill.
//! No chase may start from movement or a target selection alone.
use super::{
    ActorKind, ActorObs, GoalDirective, GoalSource, GroupMemberObs, Hostility, LatestVictims,
    PostureKind, TargetEvidence,
};
use std::{collections::BTreeMap, time::Duration};

type Key = (u16, u64);
const STALL: Duration = Duration::from_secs(10);
const RETRY: Duration = Duration::from_secs(60);
/// A runner this close is finished even while something else attacks.
const FINISH_RANGE: f32 = 30.;

#[derive(Debug)]
struct Walk {
    key: Key,
    span: Duration,
    route: Option<f32>,
}

#[derive(Debug, Default)]
struct Approach {
    direct: Option<f32>,
    routed: Option<f32>,
    stalled: Duration,
    retry_at: Option<Duration>,
}

impl Approach {
    // Track the two distances separately. A new path may lead away from
    // the target, and repeatedly losing it must not buy another ten seconds.
    fn advance(&mut self, walk: &Walk, gap: f32) -> Option<f32> {
        let (best, distance) = match walk.route {
            Some(left) => (&mut self.routed, left),
            None => (&mut self.direct, gap),
        };
        let best = best.get_or_insert(distance);
        if distance + 0.5 <= *best {
            *best = distance;
            self.stalled = Duration::ZERO;
        } else {
            self.stalled = self.stalled.saturating_add(walk.span);
        }
        (self.stalled >= STALL).then_some(*best)
    }
}

/// Weak enough to run. A rooted one can't show it by moving.
pub(crate) fn weak(actor: &ActorObs) -> bool {
    actor.hp_pct.is_some_and(|hp| hp <= 25)
}

// Use the NPC's velocity, not the rate at which the gap changes. A faster
// pursuer still wants to finish an opponent it is catching up with.
pub(crate) fn fleeing(actor: &ActorObs, from: [f32; 3]) -> bool {
    let [dx, dy] = [actor.pos[0] - from[0], actor.pos[1] - from[1]];
    actor.kind == ActorKind::Npc
        && actor.posture != PostureKind::Dead
        && weak(actor)
        && !actor.combat.is_hitting_me
        && actor.combat.hitting_group_member.is_none()
        && dx * actor.vel[0] + dy * actor.vel[1] > 0.
}

impl LatestVictims {
    pub(crate) fn dealt_hit(&mut self, admission: u64, (id, rev): Key, now: Duration) {
        if self.admission == admission && self.dealt.get(&id).is_none_or(|(_, at)| *at <= now) {
            self.dealt.insert(id, (rev, now));
        }
    }

    fn contact(&self, (id, rev): Key, me: u16, group: &[GroupMemberObs]) -> Option<Duration> {
        let received = self
            .contacts
            .get(&id)
            .filter(|c| c.revision == rev)
            .and_then(|c| {
                c.attacked
                    .iter()
                    .filter(|&(&(victim, revision), _)| {
                        (victim, revision) == (me, self.admission)
                            || group
                                .iter()
                                .any(|m| m.spawn_id.zip(m.revision) == Some((victim, revision)))
                    })
                    .map(|(_, at)| *at)
                    .max()
            });
        let dealt = self
            .dealt
            .get(&id)
            .filter(|(r, _)| *r == rev)
            .map(|(_, at)| *at);
        received.max(dealt)
    }
}

#[derive(Debug)]
struct Trail {
    contact: Duration,
    best: f32,
    progress: Duration,
    chasing: bool,
    // Struck from the spot beyond the walking limit. That is no chase yet.
    finishing: bool,
    abandoned: bool,
}

impl Trail {
    fn start(hit: Duration, distance: f32) -> Self {
        Self {
            contact: hit,
            best: distance,
            progress: hit,
            chasing: false,
            finishing: false,
            abandoned: false,
        }
    }

    fn refresh(&mut self, hit: Duration, distance: f32) {
        if hit > self.contact {
            self.contact = hit;
            self.progress = hit;
            self.abandoned = false;
            self.best = distance;
        }
    }

    fn stalled(&mut self, now: Duration, distance: f32, running: bool) -> bool {
        // Measure progress from the first visible flight. The victim window
        // can hide the first few seconds after a swing.
        let starting = running
            && !self.chasing
            && !self.finishing
            && !self.abandoned
            && now.saturating_sub(self.contact) < STALL;
        if starting || distance + 0.5 < self.best {
            self.best = distance;
            self.progress = now;
        }
        now.saturating_sub(self.progress) >= STALL
    }
}

#[derive(Debug, Default)]
pub(crate) struct Chases {
    admission: Option<u64>,
    walk: Option<Walk>,
    approaches: BTreeMap<Key, Approach>,
    trails: BTreeMap<Key, Trail>,
    pub(crate) active: bool,
    pub(crate) runner: Option<Key>,
    engaged: std::collections::BTreeSet<Key>,
    // Headings to runners that may be struck beyond the walking limit, but
    // not followed. Each observation decides anew.
    in_reach: BTreeMap<Key, f32>,
}

impl Chases {
    // The usual stick range is shorter than melee reach. Following it here
    // would let even a slow runner lead the fighter indefinitely.
    pub(crate) fn constrain(&self, motion: &mut crate::LocomotionIntent) {
        if let crate::LocomotionIntent::StickTarget {
            spawn_id, revision, ..
        } = *motion
            && let Some(&heading) = self.in_reach.get(&(spawn_id, revision))
        {
            *motion = crate::LocomotionIntent::FaceHeading(heading);
        }
    }

    pub(crate) fn deferred(&self, key: Key, now: Duration) -> bool {
        self.approaches
            .get(&key)
            .and_then(|a| a.retry_at)
            .is_some_and(|until| now < until)
    }

    pub(crate) fn stop_held(&mut self, hold: &crate::PullHold) {
        if self
            .walk
            .as_ref()
            .is_some_and(|w| hold.veto(w.key.0, w.key.1, false))
        {
            self.walk = None;
        }
        self.engaged.retain(|&(id, rev)| !hold.veto(id, rev, false));
        self.trails
            .retain(|&(id, rev), _| !hold.veto(id, rev, false));
    }

    // Only movement frames contribute time. Live receipt checks and
    // automatic rest can project the same observation more than once.
    pub(crate) fn walk(&mut self, key: Key, span: Duration, route: Option<f32>) {
        let previous = self
            .walk
            .as_ref()
            .filter(|w| w.key == key)
            .map_or(Duration::ZERO, |w| w.span);
        self.walk = Some(Walk {
            key,
            span: previous.saturating_add(span),
            route,
        });
    }

    pub(crate) fn running_enemy(
        &self,
        world: &eq_client_core::world::ClientWorld,
        now: Duration,
    ) -> Option<Key> {
        let key = self.runner?;
        self.chasing(world, now, key).then_some(key)
    }

    fn chasing(&self, world: &eq_client_core::world::ClientWorld, now: Duration, key: Key) -> bool {
        self.engaged.contains(&key)
            && self.admission == world.session_id()
            && world
                .spawn(key.0)
                .is_some_and(|s| s.revision == key.1 && !s.is_corpse())
            && self.trails.get(&key).is_some_and(|trail| {
                trail.chasing && !trail.abandoned && now.saturating_sub(trail.progress) < STALL
            })
    }

    pub(crate) fn permits(&self, actor: &ActorObs) -> bool {
        self.engaged.contains(&(actor.spawn_id, actor.revision))
    }

    // Recheck identity between the final decision and the host's camp
    // barrier. A death or transfer releases the party immediately.
    pub(crate) fn opponent<'a>(
        &self,
        world: &'a eq_client_core::world::ClientWorld,
        now: Duration,
    ) -> Option<&'a eq_client_core::world::Spawn> {
        if !world.in_world() || world.is_dead() || self.admission != world.session_id() {
            return None;
        }
        self.engaged.iter().find_map(|&key| {
            let trail = self.trails.get(&key)?;
            let spawn = world.spawn(key.0)?;
            (spawn.revision == key.1
                && !spawn.is_corpse()
                && now.saturating_sub(trail.progress) < STALL)
                .then_some(spawn)
        })
    }
}

pub(crate) struct Pursuit<'a> {
    tag_filter: Option<&'a crate::CampFilter>,
    pub(crate) hold: &'a crate::PullHold,
    walk: Option<Walk>,
    state: &'a mut Chases,
    attacked: bool,
    anchor: Option<([f32; 3], f32)>,
    follows_tank: bool,
    now: Duration,
    me: &'a crate::SelfObs,
    group: &'a [GroupMemberObs],
    victims: &'a LatestVictims,
}

impl GoalSource {
    pub(crate) fn pursuit<'a>(
        &'a mut self,
        now: Duration,
        me: &'a crate::SelfObs,
        group: &'a [GroupMemberObs],
        victims: &'a LatestVictims,
        world: &eq_client_core::world::ClientWorld,
    ) -> (&'a GoalDirective, Pursuit<'a>) {
        let state = &mut self.chases;
        if state.admission != Some(victims.admission) {
            *state = Chases::default();
            state.admission = Some(victims.admission);
        }
        state.approaches.retain(|&(id, revision), approach| {
            approach.retry_at.is_none_or(|at| now < at)
                && world
                    .spawn(id)
                    .is_some_and(|s| s.revision == revision && !s.is_corpse())
        });
        state.active = false;
        state.engaged.clear();
        state.runner = None;
        state.in_reach.clear();
        state
            .trails
            .retain(|&(id, revision), _| world.spawn(id).is_some_and(|s| s.revision == revision));
        let anchor = match &self.base {
            GoalDirective::HoldCamp {
                x, y, z, radius, ..
            } => Some(([*x, *y, *z], *radius)),
            GoalDirective::AssistMember {
                member_spawn_id,
                member_revision,
                ..
            } => group
                .iter()
                .find(|m| m.spawn_id.zip(m.revision) == Some((*member_spawn_id, *member_revision)))
                .and_then(|m| m.pos)
                .map(|pos| (pos, 0.)),
            _ => None,
        };
        (
            self.rest.as_ref().unwrap_or(&self.base),
            Pursuit {
                tag_filter: self.tag_filter.as_ref(),
                hold: &self.hold,
                walk: state.walk.take(),
                state,
                attacked: victims.under_attack(world, now),
                anchor,
                follows_tank: self.hold.follows_tank
                    && matches!(self.base, GoalDirective::HoldCamp { .. }),
                now,
                me,
                group,
                victims,
            },
        )
    }
}

fn heading_to(me: &crate::SelfObs, actor: &ActorObs) -> f32 {
    let turn = eq_client_core::FULL_TURN;
    let bearing = actor.rel_bearing * turn / std::f32::consts::TAU;
    (me.heading - bearing).rem_euclid(turn)
}

impl Pursuit<'_> {
    // Another attacker hits either way, so finish a runner that is near.
    // Below 40% only strike it while it is still in reach.
    fn dangerous(&self, actor: &ActorObs) -> bool {
        match self.me.hp_pct {
            ..20 => true,
            20..40 => self.attacked && !actor.combat.in_melee_range,
            _ => self.attacked && actor.distance > FINISH_RANGE,
        }
    }

    fn excluded(&mut self, key: Key, actor: &ActorObs) -> bool {
        if self.state.deferred(key, self.now) {
            return true;
        }
        if actor.combat.goal_authorized
            && self.me.posture == PostureKind::Standing
            && !self.me.status.stunned
            && !self.me.status.unconscious
            && let Some(walk) = self.walk.as_ref().filter(|w| w.key == key)
        {
            let approach = self.state.approaches.entry(key).or_default();
            if let Some(best) = approach.advance(walk, actor.distance) {
                approach.retry_at = Some(self.now.saturating_add(RETRY));
                eprintln!(
                    "unreachable spawn={} revision={} best={best:.2} position={:?} target={:?}",
                    key.0, key.1, self.me.pos, actor.pos
                );
                return true;
            }
        }
        false
    }

    pub(crate) fn assess(&mut self, actor: &mut ActorObs, facts: TargetEvidence, swimming: bool) {
        // Water ends pursuit, but never revokes an existing right to defend.
        if swimming {
            if !actor.combat.is_hitting_me && actor.combat.hitting_group_member.is_none() {
                actor.combat.goal_authorized = false;
            } else if actor.combat.in_melee_range {
                self.state
                    .in_reach
                    .insert((actor.spawn_id, actor.revision), heading_to(self.me, actor));
            }
        }
        if let Some(filter) = self.tag_filter {
            actor.combat.goal_authorized &= filter.matches(actor);
        }
        let key = (actor.spawn_id, actor.revision);
        if !facts.eligible(actor) || actor.hostility == Hostility::Friendly {
            self.state.trails.remove(&key);
            return;
        }
        self.assess_chase(actor, key, swimming);
    }

    fn assess_chase(&mut self, actor: &mut ActorObs, key: Key, swimming: bool) {
        let contact = self.victims.contact(key, self.me.spawn_id, self.group);
        let recent = contact.is_some_and(|hit| self.now.saturating_sub(hit) < STALL);
        // A chase given up for danger or distance ends with its contact.
        // Later the same NPC counts like any other inside the camp.
        if !recent && self.state.trails.get(&key).is_some_and(|t| t.abandoned) {
            self.state.trails.remove(&key);
        }
        if self.follows_tank && !recent && !self.state.trails.contains_key(&key) {
            actor.combat.goal_authorized = false;
        }
        if recent {
            self.state.approaches.remove(&key);
        } else if !self.state.trails.contains_key(&key) && self.excluded(key, actor) {
            actor.combat.goal_authorized = false;
            return;
        }
        let Some((center, radius)) = self.anchor else {
            return;
        };
        let running = fleeing(actor, self.me.pos);
        // A wounded passer-by must not gain priority just by crossing camp.
        // A former opponent may be finished there, unless that is unsafe.
        let dangerous = self.dangerous(actor);
        if running && (contact.is_none() || dangerous) {
            actor.combat.goal_authorized = false;
        }
        let Some(hit) = contact else {
            return;
        };
        if !recent && !self.state.trails.contains_key(&key) {
            return;
        }
        // Still project attackability. Time spent waiting for the tank
        // cannot make a runner count as a stalled pursuit.
        let held = self.hold.holds(actor);
        let mut candidate = Trail::start(hit, actor.distance);
        let trail = if held {
            &mut candidate
        } else {
            self.state.trails.entry(key).or_insert(candidate)
        };
        trail.refresh(hit, actor.distance);
        if swimming {
            trail.abandoned = true;
            trail.finishing = false;
            return;
        }
        if actor.combat.is_hitting_me || actor.combat.hitting_group_member.is_some() {
            trail.finishing = false;
            // Bridge the last swing to the first pursuit decision. The
            // regular victim window can expire between two host beats.
            if !held {
                self.state.engaged.insert(key);
            }
            return;
        }
        // A switch to an outsider also ends pursuit. That victim is
        // deliberately absent from the two group-facing v1 fields.
        if self
            .victims
            .victim(self.victims.admission, self.now, key.0, key.1)
            .is_some()
        {
            trail.abandoned = true;
        }
        let limit = radius + if trail.chasing { 150. } else { 120. };
        let within = |p: [f32; 3]| {
            (p[0] - center[0])
                .hypot(p[1] - center[1])
                .hypot(p[2] - center[2])
                <= limit
        };
        let stalled = trail.stalled(self.now, actor.distance, running);
        if stalled && !trail.abandoned && (running || trail.chasing) && !held {
            // Walking after it did not help. Leave it alone for a minute.
            self.state.trails.remove(&key);
            self.state.approaches.insert(
                key,
                Approach {
                    retry_at: Some(self.now.saturating_add(RETRY)),
                    ..Approach::default()
                },
            );
            actor.combat.goal_authorized = false;
            return;
        }
        let outside = !within(actor.pos) || !within(self.me.pos);
        if stalled || dangerous || (outside && !(running && actor.combat.in_melee_range)) {
            trail.abandoned = true;
        }
        if trail.abandoned {
            if running || trail.chasing {
                actor.combat.goal_authorized = false;
            }
            return;
        }
        // Finishing a runner beyond the start limit must not grant the
        // extra 30 units reserved for a chase that started inside it.
        trail.chasing |= running && !outside;
        trail.finishing = outside;
        if outside {
            self.state.in_reach.insert(key, heading_to(self.me, actor));
        }
        if !held {
            self.state.engaged.insert(key);
            if running && !outside {
                self.state.runner = Some(key);
            }
            self.state.active = true;
        }
        actor.attackable = true;
        actor.combat.goal_authorized = true;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn steady_progress_counts_along_the_detour_even_while_the_direct_gap_grows() {
        let mut attempt = Approach::default();
        let mut walk = Walk {
            key: (8, 1),
            span: Duration::from_secs(1),
            route: None,
        };
        for step in 0..30_u16 {
            assert!(
                attempt
                    .advance(&walk, 30. - f32::from(step) * 0.5)
                    .is_none()
            );
        }
        for step in 0..30_u16 {
            walk.route = Some(80. - f32::from(step) * 0.25);
            assert!(attempt.advance(&walk, 16. + f32::from(step)).is_none());
        }
        // Switching between a blocked direct way and the same path cannot
        // reset the clock. A quarter unit of jitter buys no extra time.
        for step in 1..=9 {
            walk.route = (step % 2 == 0).then_some(73.);
            assert_eq!(attempt.advance(&walk, 15.5).is_some(), step == 9);
        }
    }
}
