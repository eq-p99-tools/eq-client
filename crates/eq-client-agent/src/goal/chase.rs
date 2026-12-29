//! Keep a confirmed fight across the gap between the last swing and a kill.
//! No chase may start from movement or a target selection alone.
use super::{
    ActorKind, ActorObs, GoalDirective, GoalSource, GroupMemberObs, Hostility, LatestVictims,
    PostureKind, TargetEvidence,
};
use std::{collections::BTreeMap, time::Duration};

type Key = (u16, u64);
const STALL: Duration = Duration::from_secs(10);

// Use the NPC's velocity, not the rate at which the gap changes. A faster
// pursuer still wants to finish an opponent it is catching up with.
pub(crate) fn fleeing(actor: &ActorObs, from: [f32; 3]) -> bool {
    let [dx, dy] = [actor.pos[0] - from[0], actor.pos[1] - from[1]];
    actor.kind == ActorKind::Npc
        && actor.posture != PostureKind::Dead
        && actor.hp_pct.is_some_and(|hp| hp <= 25)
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
    abandoned: bool,
}

#[derive(Debug, Default)]
pub(crate) struct Chases {
    admission: Option<u64>,
    trails: BTreeMap<Key, Trail>,
    pub(crate) active: bool,
    engaged: std::collections::BTreeSet<Key>,
}

impl Chases {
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
    state: &'a mut Chases,
    unsafe_to_chase: bool,
    anchor: Option<([f32; 3], f32)>,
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
            state.trails.clear();
            state.admission = Some(victims.admission);
        }
        state.active = false;
        state.engaged.clear();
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
                state,
                unsafe_to_chase: me.hp_pct < 20 || victims.under_attack(world, now),
                anchor,
                now,
                me,
                group,
                victims,
            },
        )
    }
}

impl Pursuit<'_> {
    pub(crate) fn assess(&mut self, actor: &mut ActorObs, facts: TargetEvidence) {
        let Some((center, radius)) = self.anchor else {
            return;
        };
        let key = (actor.spawn_id, actor.revision);
        if !facts.eligible(actor) || actor.hostility == Hostility::Friendly {
            self.state.trails.remove(&key);
            return;
        }
        let running = fleeing(actor, self.me.pos);
        // A wounded passer-by must not gain priority just by crossing camp.
        if running {
            actor.combat.goal_authorized = false;
        }
        let Some(hit) = self.victims.contact(key, self.me.spawn_id, self.group) else {
            return;
        };
        if !self.state.trails.contains_key(&key) && self.now.saturating_sub(hit) >= STALL {
            return;
        }
        let trail = self.state.trails.entry(key).or_insert(Trail {
            contact: hit,
            best: actor.distance,
            progress: hit,
            chasing: false,
            abandoned: false,
        });
        if hit > trail.contact {
            trail.contact = hit;
            trail.progress = hit;
            trail.abandoned = false;
            trail.best = actor.distance;
        }
        if actor.combat.is_hitting_me || actor.combat.hitting_group_member.is_some() {
            // Bridge the last swing to the first pursuit decision. The
            // regular victim window can expire between two host beats.
            self.state.engaged.insert(key);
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
        // The last swing hides the flight for its whole window. Measure the
        // pursuit from where it starts, not from melee range at that swing.
        if running
            && !trail.chasing
            && !trail.abandoned
            && self.now.saturating_sub(trail.contact) < STALL
        {
            trail.best = actor.distance;
            trail.progress = self.now;
        }
        if actor.distance + 0.5 < trail.best {
            trail.best = actor.distance;
            trail.progress = self.now;
        }
        let stalled = self.now.saturating_sub(trail.progress) >= STALL;
        if stalled || !within(actor.pos) || !within(self.me.pos) || self.unsafe_to_chase {
            trail.abandoned = true;
        }
        if trail.abandoned {
            if running || trail.chasing {
                actor.combat.goal_authorized = false;
            }
            return;
        }
        trail.chasing |= running;
        self.state.engaged.insert(key);
        self.state.active = true;
        actor.attackable = true;
        actor.combat.goal_authorized = true;
    }
}
