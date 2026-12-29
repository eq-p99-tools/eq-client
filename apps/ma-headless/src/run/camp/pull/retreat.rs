//! Each member acts on its own roster, combat evidence and group chat.
//! The call persists for this run, but movement progress is admission-local.
use super::{Plan, distance, walk::Progress};
use crate::host::Host;
use eq_client_agent::{PullHold, observed_roster};
use eq_client_core::{WorldEvent, WorldUpdate, world::ClientWorld};
use std::{collections::BTreeSet, time::Instant};

const LEVEL_GAP: u8 = 10;
const LOSING: u8 = 50;

#[derive(Default)]
pub(crate) struct Retreat {
    called: bool,
    fallen: BTreeSet<String>,
    escape: Escape,
}

#[derive(Default)]
enum Escape {
    #[default]
    Waiting,
    Moving(Progress),
    Defending,
}

impl Escape {
    fn hold(&mut self, now: Instant, gap: f32, route: Option<f32>) -> PullHold {
        if matches!(self, Self::Waiting) {
            *self = Self::Moving(Progress::new(now, gap, route));
        }
        if let Self::Moving(progress) = self {
            if !progress.stalled(now, gap, route) {
                return PullHold::retreat();
            }
            // Do not restart the veto on movement from a swing or a push.
            *self = Self::Defending;
        }
        PullHold::default()
    }
}

impl Retreat {
    pub(crate) fn called(&self) -> bool {
        self.called
    }

    fn fell(&self, name: &str) -> bool {
        self.fallen.iter().any(|n| n.eq_ignore_ascii_case(name))
    }

    // Bind the death to a roster name before applying the corpse replacement.
    // A missing spawn alone does not mean a member died.
    pub(crate) fn death(&mut self, world: &ClientWorld, update: &WorldUpdate) {
        let WorldUpdate::Game(WorldEvent::Death(death)) = update else {
            return;
        };
        let Ok(id) = u16::try_from(death.spawn_id) else {
            return;
        };
        if let Some(me) = world.player().filter(|me| me.spawn_id == id) {
            self.fallen.insert(me.name.clone());
        } else if let Some(row) = observed_roster(world)
            .into_iter()
            .find(|m| m.spawn_id == Some(id))
        {
            self.fallen.insert(row.name);
        }
    }
}

impl Host {
    // Check each attacker's current victim, never just the lowest health in
    // the group. Held creatures still count, and each NPC counts only once.
    fn danger(&self, now: Instant) -> Option<&'static str> {
        let world = self.pull_world(now)?;
        let me = world.player()?;
        let roster = observed_roster(world);
        let waiting = self.retreat.fell(&me.name);
        let mut dead = usize::from(waiting);
        let mut living = usize::from(!waiting);
        let mut highest = if waiting { 0 } else { me.level };
        let mut weak = BTreeSet::new();
        if !waiting && world.observed_player_health().is_some_and(|hp| hp < LOSING) {
            weak.insert(me.spawn_id);
        }
        for row in &roster {
            if self.retreat.fell(&row.name) || row.hp_pct == Some(0) {
                dead += 1;
                continue;
            }
            if let Some(id) = row.spawn_id
                && let Some(member) = world.spawn(id)
            {
                living += 1;
                highest = highest.max(member.state.level);
                if row.hp_pct.is_some_and(|hp| hp < LOSING) {
                    weak.insert(id);
                }
            }
        }
        if dead >= 2 {
            return Some("two members dead");
        }
        let mut attackers = 0_usize;
        let mut losing = false;
        for (id, victim) in self.camp_threats(now) {
            if highest > 0
                && world
                    .spawn(id)
                    .is_some_and(|enemy| enemy.state.level.saturating_sub(highest) >= LEVEL_GAP)
            {
                return Some("attacker far above group level");
            }
            attackers += 1;
            losing |= weak.contains(&victim);
        }
        (losing && attackers > living).then_some("outnumbered and losing")
    }

    fn regrouped(&self, plan: &Plan, now: Instant) -> bool {
        let Some(world) = self.pull_world(now) else {
            return false;
        };
        self.camp_member(now)
            .is_some_and(|me| !me.fighting && distance(plan, me.position) <= plan.radius)
            && self.camp_threats(now).next().is_none()
            && world.group().is_some()
            && observed_roster(world).iter().all(|row| {
                match row.spawn_id.and_then(|id| world.spawn(id)) {
                    Some(member) => {
                        row.hp_pct != Some(0)
                            && distance(plan, member.state.position) <= plan.radius
                    }
                    // Someone in another zone is only waited for after a death.
                    None => !self.retreat.fell(&row.name),
                }
            })
    }

    pub(super) fn check_retreat(&mut self, plan: &Plan, now: Instant) {
        let Some(member) = self.camp_member(now) else {
            self.retreat.escape = Escape::Waiting;
            self.set_hold(PullHold::default());
            return;
        };
        let at = member.position;
        if !self.retreat.called {
            if !self.retreat.fallen.is_empty() && self.regrouped(plan, now) {
                self.retreat.fallen.clear();
            }
            let reason = if self.heard_run() {
                "group call"
            } else if let Some(reason) = self.danger(now) {
                self.announce_run();
                reason
            } else {
                return;
            };
            eprintln!("slot {} retreat to {:?} ({reason})", self.slot, plan.escape);
            self.retreat.called = true;
        }
        let [x, y, z] = plan.escape;
        let gap = (at.x - x).hypot(at.y - y).hypot(at.z - z);
        let route = self.route_left(plan.escape);
        let hold = self.retreat.escape.hold(now, gap, route);
        self.set_hold(hold);
    }
}
