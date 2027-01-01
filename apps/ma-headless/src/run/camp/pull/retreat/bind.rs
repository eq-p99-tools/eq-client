//! Decide once, on the walk back from bind. Each observer uses its own
//! route, roster, visible actors and group chat, never another slot's state.
use super::{Companion, Host, POINT_RADIUS, Phase, Plan, QUIET, Retreat, point_height_allowance};
use crate::run::camp::pull::{Key, distance, local};
use eq_client_agent::{GroupMemberObs, observed_roster};
use eq_client_core::{
    entities::display_name,
    world::{ClientWorld, Spawn},
};
use eq_network_game::abilities::{Body, in_melee_range};
use std::{
    collections::{BTreeMap, BTreeSet},
    time::{Duration, Instant},
};

#[derive(Default)]
pub(super) struct Departure {
    phase: Option<Phase>,
    point: Option<[f32; 3]>,
    left: bool,
    watch: Watch,
}

#[derive(Default)]
struct Watch {
    before: Vec<(String, u16)>,
    hostile: BTreeSet<Key>,
    quiet: Option<Instant>,
    members: BTreeMap<Key, Contact>,
    gathered: BTreeSet<Key>,
    trails: BTreeMap<Key, Vec<[f32; 3]>>,
    announce: bool,
    wait: WaitLog,
}

#[derive(Clone, Copy)]
struct Spot {
    point: [f32; 3],
    here: [f32; 3],
}

impl Spot {
    fn nearby(self, [x, y, z]: [f32; 3]) -> bool {
        // Everyone coasts past a slightly different stopping point. Widen
        // the horizontal check only, keeping the walker's height limit.
        [self.point, self.here].into_iter().any(|[px, py, pz]| {
            (x - px).hypot(y - py) <= 15.
                && (z - pz).abs() <= POINT_RADIUS + point_height_allowance()
        })
    }
}

#[derive(Debug, PartialEq, Eq)]
enum Missing {
    Group,
    AbleToMove,
    LiveMember(Companion),
    PlaceAndLine(Companion),
    OwnLine,
}

#[derive(Default)]
struct WaitLog {
    since: Option<Instant>,
    last: Vec<Missing>,
}

impl WaitLog {
    fn report(&mut self, slot: u32, now: Instant, missing: Vec<Missing>) -> bool {
        let elapsed = now.saturating_duration_since(*self.since.get_or_insert(now));
        if elapsed <= Duration::from_secs(15) || missing == self.last {
            return false;
        }
        eprintln!(
            "slot {slot} waiting_at_watch elapsed_secs={} missing={missing:?}",
            elapsed.as_secs()
        );
        self.last = missing;
        true
    }
}

#[derive(Clone, Copy, Default)]
struct Contact {
    hp: Option<u8>,
    fight: Option<Instant>,
    camp: bool,
}

impl Retreat {
    pub(crate) fn observe_enemies(&mut self, obs: &eq_client_agent::AgentObservation) {
        if self.before_return() {
            self.departure.watch.hostile.clear();
            self.departure.watch.hostile.extend(
                obs.nearby
                    .iter()
                    .chain(&obs.target)
                    .filter(|a| a.hostility == eq_client_agent::Hostility::Hostile)
                    .map(|a| (a.spawn_id, a.revision)),
            );
        }
    }

    pub(crate) fn before_return(&self) -> bool {
        self.bound() && !self.departure.left
    }

    pub(crate) fn call_at_watch(&self) -> bool {
        self.bound() && self.departure.watch.announce
    }
}

impl Departure {
    pub(super) fn at_death(world: &ClientWorld) -> Self {
        // The death reset preserves the other spawns. Entering the zone
        // clears them and the group before new bindings become available.
        let before = observed_roster(world)
            .into_iter()
            .filter(|row| row.hp_pct != Some(0))
            .filter_map(|row| Some((row.name, row.spawn_id?)))
            .collect();
        Self {
            watch: Watch {
                before,
                ..Watch::default()
            },
            ..Self::default()
        }
    }

    pub(super) fn lost(&mut self, name: &str, id: u16) {
        self.watch.forget_survivor(name);
        self.watch.gathered.retain(|&(spawn, _)| spawn != id);
        self.watch.trails.retain(|&(spawn, _), _| spawn != id);
    }

    pub(super) fn defense(&self) -> Option<Phase> {
        self.phase
    }

    pub(super) fn observe(
        &mut self,
        host: &Host,
        plan: &Plan,
        roster: &[GroupMemberObs],
        now: Instant,
    ) {
        // Group chat runs just after this decision, including on the frame
        // that releases a lone returnee or a watcher joining a held fight.
        self.watch.announce = false;
        if self.left {
            return;
        }
        let Some(world) = host.pull_world(now) else {
            return;
        };
        let Some(me) = world.player() else { return };
        let at = me.position;
        let here = [at.x, at.y, at.z];
        // A return call is evidence even while we are still walking or
        // stunned. Remember it beyond the lifetime of the chat signal.
        for row in roster {
            let Some(key) = row.spawn_id.zip(row.revision) else {
                continue;
            };
            if row.hp_pct == Some(0) {
                self.watch.gathered.remove(&key);
                self.watch.trails.remove(&key);
                self.watch.forget_survivor(&row.name);
                continue;
            }
            if let Some(pos) = row.pos {
                self.watch.passed(key, pos);
            }
            if host.heard_at_watch(key, now) {
                self.watch.gathered.insert(key);
                self.watch.forget_survivor(&row.name);
            }
        }
        if world.is_stunned() || world.is_unconscious() {
            if self.point.is_some() {
                self.watch
                    .wait
                    .report(host.slot, now, vec![Missing::AbleToMove]);
            }
            self.phase = Some(Phase::Defend(self.point.unwrap_or(here)));
            return;
        }
        // One clock, including travel and time spent stunned. Never let a
        // missing report, a blocked route or a losing fight extend it.
        let limit = Duration::from_secs(plan.longest_wait_secs.into());
        if host
            .retreat
            .last_death
            .is_some_and(|death| now.saturating_duration_since(death) >= limit)
        {
            eprintln!(
                "slot {} returning to camp reason=longest_wait elapsed_limit_secs={}",
                host.slot, plan.longest_wait_secs
            );
        } else if !plan.at_camp(at) {
            // Follow the real return path until it has at most this much
            // left. A straight-line gap through a wall is not a shortcut.
            if self.point.is_none() {
                if plan.offset(at).flat > plan.watch_distance
                    || host
                        .walk_distance(plan.anchor)
                        .is_none_or(|left| left > plan.watch_distance)
                {
                    self.phase = Some(
                        if host
                            .camp_threats(now)
                            .any(|(_, victim)| world.is_player(victim))
                        {
                            Phase::Defend(here)
                        } else {
                            Phase::Return
                        },
                    );
                    return;
                }
                self.point = Some(here);
            }
            let point = self.point.unwrap_or(here);
            self.phase = Some(Phase::Defend(point));
            self.watch.announce = true;
            if world.group().is_none() {
                self.watch.quiet = None;
                self.watch.wait.report(host.slot, now, vec![Missing::Group]);
                return;
            }
            if !self
                .watch
                .can_leave(host, plan, world, roster, Spot { point, here }, now)
            {
                return;
            }
        }
        if !self.watch.wait.last.is_empty() {
            self.watch.wait.report(host.slot, now, Vec::new());
        }
        // A companion can leave sight on the final leg. Never stop again.
        self.left = true;
        self.phase = None;
    }
}

fn body(spawn: &Spawn) -> Body {
    let pos = spawn.reported_position();
    Body {
        race: spawn.state.race,
        size: spawn.state.size,
        x: pos.x,
        y: pos.y,
    }
}

#[derive(Default)]
struct Enemies {
    inside: bool,
    near: Vec<Body>,
    through: Option<Instant>,
}

impl Enemies {
    fn visible(
        host: &Host,
        plan: &Plan,
        world: &ClientWorld,
        now: Instant,
        hostile: &BTreeSet<Key>,
    ) -> Self {
        let mut enemies = Self::default();
        let threats: BTreeSet<_> = host.camp_threats(now).map(|(id, _)| id).collect();
        for (&id, actor) in world.spawns() {
            let Some(key) = local(world, id) else {
                continue;
            };
            let state = &actor.state;
            if state.invisible
                || world.hides_by_body(state)
                || !world.can_see(state)
                || state.hp_percent == Some(0)
            {
                continue;
            }
            let position = actor.reported_position();
            let gap = distance(plan, position);
            if gap > plan.watch_distance + plan.radius {
                continue;
            }
            // A planned quarry may not have attacked yet. Do not treat
            // every visible guard, merchant or bystander as an attacker.
            let name = display_name(&state.name);
            if !threats.contains(&id)
                && !host.swings.fights.contains(&key)
                && !hostile.contains(&key)
                && !plan
                    .spawns
                    .iter()
                    .flat_map(|s| &s.names)
                    .any(|n| display_name(n).eq_ignore_ascii_case(&name))
            {
                continue;
            }
            enemies.inside |= gap <= plan.radius;
            enemies.near.push(body(actor));
            // Carried positions change every frame even with no new report.
            // A moving threat cannot demonstrate quiet past its last update.
            let report = actor.motion_report();
            if report.forward != 0. || report.velocity.iter().any(|&v| v != 0.) {
                enemies.through = Some(enemies.through.map_or(report.at, |t| t.min(report.at)));
            }
        }
        enemies
    }
}

impl Watch {
    fn forget_survivor(&mut self, name: &str) {
        self.before.retain(|(n, _)| !n.eq_ignore_ascii_case(name));
    }

    // Companions can leave the spot before this agent reaches it. Their
    // way is kept because the spot is only known on arrival there.
    fn passed(&mut self, key: Key, pos: [f32; 3]) {
        let trail = self.trails.entry(key).or_default();
        let apart = |last: &[f32; 3]| last.iter().zip(pos).any(|(a, b)| (a - b).abs() > 5.);
        if trail.last().is_none_or(apart) {
            trail.push(pos);
        }
    }

    fn can_leave(
        &mut self,
        host: &Host,
        plan: &Plan,
        world: &ClientWorld,
        roster: &[GroupMemberObs],
        spot: Spot,
        now: Instant,
    ) -> bool {
        let enemies = Enemies::visible(host, plan, world, now, &self.hostile);
        let previous = std::mem::take(&mut self.members);
        for row in roster {
            let Some(key) = row.spawn_id.zip(row.revision) else {
                continue;
            };
            let Some(member) = world.spawn(key.0) else {
                continue;
            };
            if row.hp_pct == Some(0) || member.is_corpse() {
                continue;
            }
            let camp = plan.sees_at_camp(member.reported_position());
            // Anyone in the group can be seen fighting, a person who is
            // not essential too. Only a reply is asked of fewer members.
            let mut contact = previous.get(&key).copied().unwrap_or_default();
            let falling = contact
                .hp
                .zip(row.hp_pct)
                .is_some_and(|(old, new)| new < old);
            if falling
                || host.swings.fights.contains(&key)
                || enemies
                    .near
                    .iter()
                    .any(|&enemy| in_melee_range(body(member), enemy))
            {
                contact.fight = Some(now);
            }
            contact.hp = row.hp_pct;
            contact.camp = camp;
            self.members.insert(key, contact);
        }
        // A fight on the way or at the watch is no quiet, but it holds
        // nothing at camp for another member to join.
        let fighting = || {
            self.members.values().filter(|c| {
                c.fight
                    .is_some_and(|at| now.saturating_duration_since(at) < QUIET)
            })
        };
        if fighting().filter(|c| c.camp).count() >= 2 {
            return true;
        }
        let engaged = fighting().next().is_some();

        let occupied = self.members.values().any(|c| c.camp);
        if !occupied || enemies.inside || self.members.values().any(|c| c.camp && c.hp.is_none()) {
            self.quiet = None;
        } else {
            let changed = previous
                .iter()
                .filter(|(_, c)| c.camp)
                .map(|(k, _)| k)
                .ne(self.members.iter().filter(|(_, c)| c.camp).map(|(k, _)| k));
            if changed {
                self.quiet = Some(now);
            }
            let since = self.quiet.get_or_insert(now);
            for at in self.members.values().filter_map(|c| c.fight) {
                *since = (*since).max(at);
            }
        }
        if !engaged
            && self.quiet.is_some_and(|at| {
                enemies.through.unwrap_or(now).saturating_duration_since(at) >= QUIET
            })
        {
            return true;
        }
        // Even a lone survivor can be reinforced once all returnees are here.
        self.together(host, plan, roster, spot, now)
    }

    fn together(
        &mut self,
        host: &Host,
        plan: &Plan,
        roster: &[GroupMemberObs],
        spot: Spot,
        now: Instant,
    ) -> bool {
        self.gathered.retain(|key| self.members.contains_key(key));
        let mut missing = Vec::new();
        let mut returning_agent = false;
        for (name, companion) in host.recovery_members(plan) {
            let live = roster
                .iter()
                .find(|m| m.name.eq_ignore_ascii_case(name))
                .and_then(|peer| {
                    let key = peer.spawn_id.zip(peer.revision)?;
                    Some((peer, key, self.members.get(&key)?))
                });
            let Some((peer, key, contact)) = live else {
                missing.push(Missing::LiveMember(companion));
                continue;
            };
            // Inferred from the local runs: a respawn changes the spawn
            // number. Compare it by name across admissions, never the local
            // revision. A surviving fighter can be anywhere on the slope.
            let survived = !host.retreat.fell(name)
                && self
                    .before
                    .iter()
                    .any(|(n, id)| *id == key.0 && n.eq_ignore_ascii_case(name));
            if contact.hp.is_some() && (contact.camp || survived) {
                continue;
            }
            // Either their own call or seeing them here is enough. They
            // may already be gone when the last companion arrives.
            returning_agent |= matches!(companion, Companion::Slot(_));
            let trail = self.trails.get(&key).into_iter().flatten();
            if trail.copied().chain(peer.pos).any(|p| spot.nearby(p)) {
                self.gathered.insert(key);
            }
            if !self.gathered.contains(&key) {
                missing.push(Missing::PlaceAndLine(companion));
            }
        }
        if (returning_agent || !missing.is_empty()) && !host.said_at_watch(now) {
            missing.push(Missing::OwnLine);
        }
        if missing.is_empty() {
            return true;
        }
        self.wait.report(host.slot, now, missing);
        false
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn gathering_uses_either_position_without_widening_the_height_limit() {
        let spot = Spot {
            point: [0., 0., 4.],
            here: [0., 3., 4.],
        };
        assert!(spot.nearby([0., -15., 4.]));
        assert!(spot.nearby([0., 18., 4.]));
        assert!(!spot.nearby([0., 18.1, 4.]));
        assert!(!spot.nearby([0., 1., 19.]));
    }

    #[test]
    fn a_long_wait_logs_each_change_of_blockers_once() {
        let mut log = WaitLog::default();
        let start = Instant::now();
        let mut report = |secs, slot| {
            log.report(
                1,
                start + Duration::from_secs(secs),
                vec![Missing::PlaceAndLine(Companion::Slot(slot))],
            )
        };
        assert!(!report(0, 2));
        assert!(!report(15, 3));
        assert!(report(16, 3));
        assert!(!report(18, 3));
        assert!(report(19, 2));
        let later = start + Duration::from_secs(20);
        assert!(log.report(1, later, vec![Missing::OwnLine]));
        assert!(!log.report(1, later, vec![Missing::OwnLine]));
        assert!(log.report(1, later, Vec::new()));
    }
}
