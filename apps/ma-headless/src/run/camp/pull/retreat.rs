//! Each member acts on its own roster, combat evidence and group chat.
//! A stopped flight becomes a local defensive camp. Only a transfer ends the run.
mod bind;
use super::super::{Exit, Phase, point_arrived, point_height_allowance};
use super::{Plan, Role, walk::Progress};
use crate::host::Host;
use eq_client_agent::{PullHold, observed_roster};
use eq_client_core::{PostureState, WorldEvent, WorldUpdate, world::ClientWorld};
use std::{
    collections::BTreeSet,
    time::{Duration, Instant},
};

// Wait for delayed group and spawn updates, never for another session.
const GATHER_WAIT: Duration = Duration::from_secs(15);

const QUIET: Duration = Duration::from_secs(5);
const POINT_RADIUS: f32 = 3.;

// One-based plan positions stay identifiable even without a group binding.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Companion {
    Slot(usize),
    EssentialPlayer(usize),
}

fn losing(
    dead: usize,
    living: usize,
    total: usize,
    attackers: usize,
    limit: usize,
) -> Option<&'static str> {
    if attackers == 0 {
        // Whatever it cost, the fight is over. There is nothing to run from.
        None
    } else if dead >= 2 {
        Some("two members dead")
    } else if living > 0 && total < limit * living && attackers >= 2 * living {
        Some("group critically low and outnumbered")
    } else {
        None
    }
}

#[derive(Default)]
pub(crate) struct Retreat {
    phase: Option<Phase>,
    quiet: Option<Instant>,
    transfer: Transfer,
    returning: bool,
    arrived: Option<Instant>,
    fallen: BTreeSet<String>,
    last_death: Option<Instant>,
    departure: bind::Departure,
    escape: Escape,
}

#[derive(Default)]
enum Transfer {
    #[default]
    None,
    Crossing,
    // A death ends this member's part in the escape, even after re-entry.
    Bound,
}

#[derive(Default)]
enum Escape {
    #[default]
    Waiting,
    Moving(Progress),
    Defending,
}

impl Escape {
    fn hold(&mut self, now: Instant, gap: f32, route: Option<f32>, stunned: bool) -> PullHold {
        if matches!(self, Self::Waiting) {
            *self = Self::Moving(Progress::new(now, gap, route));
        }
        if let Self::Moving(progress) = self {
            if !progress.return_stalled(now, gap, route, stunned) {
                return PullHold::retreat();
            }
            // Do not restart the veto on movement from a swing or a push.
            *self = Self::Defending;
        }
        PullHold::default()
    }
}

impl Retreat {
    pub(super) fn fell(&self, name: &str) -> bool {
        self.fallen.iter().any(|n| n.eq_ignore_ascii_case(name))
    }

    pub(crate) fn called(&self) -> bool {
        self.phase.is_some()
    }
    pub(crate) fn phase(&self) -> Option<Phase> {
        self.phase.or_else(|| self.departure.defense())
    }
    pub(crate) fn across(&self) -> bool {
        matches!(self.phase, Some(Phase::Gather(_)))
    }
    pub(crate) fn gathered(&self) -> bool {
        self.across() && self.arrived.is_some()
    }
    pub(crate) fn bound(&self) -> bool {
        matches!(self.transfer, Transfer::Bound)
    }
    fn accept_zone(&mut self, plan: &Plan, zone: &str) -> bool {
        let Some(Exit::ZoneLine {
            zone: expected,
            gather,
            ..
        }) = &plan.escape
        else {
            return false;
        };
        if !matches!(self.transfer, Transfer::Crossing) || !zone.eq_ignore_ascii_case(expected) {
            return false;
        }
        if !self.across() {
            self.quiet = None;
            self.phase = Some(Phase::Gather(*gather));
        }
        true
    }

    // Bind the death to a roster name before applying the corpse replacement.
    // A missing spawn alone does not mean a member died.
    pub(crate) fn death(
        &mut self,
        world: &ClientWorld,
        update: &WorldUpdate,
        now: Instant,
    ) -> Option<String> {
        let (id, confirmed) = match update {
            WorldUpdate::Game(WorldEvent::Death(death)) => {
                (u16::try_from(death.spawn_id).ok()?, true)
            }
            WorldUpdate::Game(WorldEvent::HealthPercent {
                spawn_id,
                percent: 0,
            }) if self.before_return() => (*spawn_id, false),
            _ => return None,
        };
        let row = observed_roster(world)
            .into_iter()
            .find(|m| m.spawn_id == Some(id))?;
        if self.before_return() {
            self.departure.lost(&row.name, id);
        }
        // A bar at zero can also be someone alive below one percent, who
        // gets healed again. It must not extend the one wait.
        if !confirmed {
            return None;
        }
        self.fallen.insert(row.name.clone());
        self.last_death = Some(now);
        Some(row.name)
    }

    // The world confirms our death once, whether the death packet or the
    // bind transfer arrives first. A bind is never a successful crossing.
    pub(crate) fn own_death(&mut self, world: &ClientWorld, now: Instant) {
        if let Some(me) = world.player() {
            self.fallen.insert(me.name.clone());
        }
        *self = Self {
            transfer: Transfer::Bound,
            departure: bind::Departure::at_death(world),
            last_death: Some(now),
            fallen: std::mem::take(&mut self.fallen),
            ..Self::default()
        };
    }
}

impl Host {
    // Treat unknown health as full. Each attacker is counted only once.
    fn danger(&self, plan: &Plan, now: Instant) -> Option<&'static str> {
        let world = self.pull_world(now)?;
        let me = world.player()?;
        let roster = observed_roster(world);
        let waiting = self.retreat.fell(&me.name);
        let mut dead = usize::from(waiting);
        let mut living = usize::from(!waiting);
        let mut total = if waiting {
            0
        } else {
            usize::from(world.observed_player_health().unwrap_or(100))
        };
        for row in &roster {
            if self.retreat.fell(&row.name) || row.hp_pct == Some(0) {
                dead += 1;
            } else if row.spawn_id.and_then(|id| world.spawn(id)).is_some() {
                living += 1;
                total += usize::from(row.hp_pct.unwrap_or(100));
            }
        }
        // The ordinary attacker and death checks still apply. A departed
        // healer removes support but is not another death.
        let planned = plan.healer_player.as_ref().or_else(|| {
            let index = plan.roles.iter().position(|r| *r == Role::Healer)?;
            self.agents.get(index)
        });
        let missing = planned.is_some_and(|name| {
            if plan.healer(self.slot) {
                return waiting || self.restoring_spells();
            }
            self.waiting_for_spells(name)
                || !roster.iter().any(|row| {
                    row.name.eq_ignore_ascii_case(name)
                        && !self.retreat.fell(name)
                        && row.hp_pct != Some(0)
                        && row
                            .spawn_id
                            .and_then(|id| world.spawn(id))
                            .is_some_and(|s| !s.is_corpse())
                })
        });
        losing(
            dead,
            living,
            total,
            self.camp_threats(now).count(),
            if missing { 50 } else { 30 },
        )
    }

    // The same members must recover after a retreat and return after a death.
    // Anyone's explicit hold still gates departure separately in pulls_held.
    fn recovery_members<'a>(
        &'a self,
        plan: &'a Plan,
    ) -> impl Iterator<Item = (&'a str, Companion)> {
        self.agents
            .iter()
            .enumerate()
            .filter(move |(i, _)| i + 1 != self.slot as usize)
            .map(|(i, name)| (name.as_str(), Companion::Slot(i + 1)))
            .chain(
                plan.essential_players
                    .iter()
                    .enumerate()
                    .map(|(i, name)| (name.as_str(), Companion::EssentialPlayer(i + 1))),
            )
    }

    fn waits_for_recovery(&self, plan: &Plan, name: &str) -> bool {
        self.recovery_members(plan)
            .any(|(member, _)| member.eq_ignore_ascii_case(name))
    }

    fn regrouped(&mut self, plan: &Plan, now: Instant) -> bool {
        let Some(world) = self.pull_world(now) else {
            return false;
        };
        let roster = observed_roster(world);
        // An empty view just after a bind is not a reunion.
        let present = !self.retreat.bound()
            || roster
                .iter()
                .any(|row| row.spawn_id.is_some() && row.hp_pct != Some(0));
        let reunited = present
            && self
                .camp_member(now)
                .is_some_and(|me| !self.camp_fighting(&me, now) && plan.at_camp(me.position))
            && world.group().is_some()
            && roster
                .iter()
                .filter(|row| self.waits_for_recovery(plan, &row.name))
                .all(|row| {
                    match row.spawn_id.and_then(|id| world.spawn(id)) {
                        Some(member) => {
                            row.hp_pct != Some(0) && plan.sees_at_camp(member.state.position)
                        }
                        // Someone in another zone is only waited for after a death.
                        None => !self.retreat.fell(&row.name),
                    }
                });
        if self.retreat.bound() && !reunited {
            let mut departure = std::mem::take(&mut self.retreat.departure);
            departure.observe(self, plan, &roster, now);
            self.retreat.departure = departure;
        }
        reunited
    }

    fn start_retreat(&mut self, plan: &Plan, now: Instant, here: [f32; 3]) {
        let heard = self.heard_run();
        let exit = plan.escape.as_ref().filter(|exit| {
            let (point, limit) = exit.route();
            let direct = gap(here, point);
            direct <= limit && self.route_left(point).is_none_or(|left| left <= limit)
        });
        if !heard {
            if exit.is_none() || self.danger(plan, now).is_none() {
                return;
            }
            self.announce_run(now);
        }
        self.retreat.transfer = if matches!(exit, Some(Exit::ZoneLine { .. })) {
            Transfer::Crossing
        } else {
            Transfer::None
        };
        self.retreat.returning = exit.is_none();
        let goal = exit.map_or(plan.anchor, |e| e.route().0);
        self.retreat.phase = Some(Phase::Escape(goal));
        eprintln!("slot {} regrouping at {goal:?}", self.slot);
    }

    pub(super) fn check_retreat(&mut self, plan: &Plan, now: Instant) {
        let line = matches!(plan.escape, Some(Exit::ZoneLine { .. }));
        let crossing = line && self.heard_zoned();
        if let Some(world) = self.pull_world(now) {
            if !plan.zone.eq_ignore_ascii_case(world.zone()) {
                let zone = world.zone().to_owned();
                if !self.retreat.accept_zone(plan, &zone) {
                    self.leave_plan(now);
                    return;
                }
            } else if (crossing || line && self.said_zoned()) && self.retreat.bound() {
                self.leave_plan(now);
                return;
            }
        }
        self.advance_retreat(plan, now);
        self.regroup(plan, now, crossing);
    }

    fn advance_retreat(&mut self, plan: &Plan, now: Instant) {
        let Some(member) = self.camp_member(now) else {
            self.retreat.escape = Escape::Waiting;
            self.retreat.quiet = None;
            if self.in_run(now) {
                self.retreat.arrived = None;
            }
            self.set_hold(PullHold::default());
            return;
        };
        let at = member.position;
        let here = [at.x, at.y, at.z];
        let fighting = self.camp_fighting(&member, now);
        if !self.retreat.called() {
            if self.retreat.bound() {
                // A call meant for the others must not outlive the reunion.
                self.clear_run();
            }
            if !self.retreat.fallen.is_empty() && self.regrouped(plan, now) {
                self.retreat.fallen.clear();
                self.retreat.last_death = None;
                self.retreat.departure = bind::Departure::default();
                self.retreat.transfer = Transfer::None;
            }
            if !self.retreat.bound() {
                self.start_retreat(plan, now, here);
            }
        }
        match self.retreat.phase {
            Some(Phase::Gather(point)) => {
                self.set_hold(PullHold::default());
                if !arrived_at(here, point) {
                    self.retreat.arrived = None;
                    return;
                }
                let since = *self.retreat.arrived.get_or_insert(now);
                if now.saturating_duration_since(since) >= GATHER_WAIT
                    || self.said_zoned() && self.sees_party_at(point, now)
                {
                    self.end_group_run(now);
                }
            }
            Some(Phase::Escape(goal)) => {
                let remaining = gap(here, goal);
                // Reaching the coordinates does not prove we crossed.
                let arrived =
                    !matches!(self.retreat.transfer, Transfer::Crossing) && arrived_at(here, goal);
                if !arrived {
                    let route = self.route_left(goal);
                    let stunned = self.pull_world(now).is_some_and(ClientWorld::is_stunned);
                    let hold = self.retreat.escape.hold(now, remaining, route, stunned);
                    if !matches!(self.retreat.escape, Escape::Defending) {
                        self.set_hold(hold);
                        return;
                    }
                }
                // Fix the defense center once. Knockback and fleeing
                // opponents must not move it or restart the veto.
                self.retreat.phase = Some(Phase::Defend(if self.retreat.returning && arrived {
                    plan.anchor
                } else {
                    here
                }));
                // Fight our attackers here, but never open another fight at the post.
                self.set_hold(PullHold::default().follow_tank(true));
            }
            Some(Phase::Defend(_)) => {
                self.set_hold(PullHold::default().follow_tank(true));
                if fighting {
                    self.retreat.quiet = None;
                } else {
                    self.retreat.quiet.get_or_insert(now);
                }
            }
            _ => {}
        }
    }

    // Group information can lag behind entry. An empty or partial roster
    // cannot prove everyone arrived. A silent member costs at most GATHER_WAIT.
    fn sees_party_at(&self, point: [f32; 3], now: Instant) -> bool {
        let Some(world) = self.pull_world(now) else {
            return false;
        };
        let roster = observed_roster(world);
        !roster.is_empty()
            && self.agents.iter().enumerate().all(|(i, name)| {
                i + 1 == self.slot as usize
                    || self.retreat.fell(name)
                    || roster.iter().any(|row| row.name.eq_ignore_ascii_case(name))
            })
            && roster.iter().all(|row| {
                self.retreat.fell(&row.name)
                    || row.hp_pct == Some(0)
                    || row.pos.is_some_and(|p| arrived_at(p, point))
            })
    }

    fn recovered(&self, plan: &Plan, now: Instant) -> bool {
        self.retreat
            .quiet
            .is_some_and(|t| now.saturating_duration_since(t) >= QUIET)
            && self.camp_rested(now)
            && self.group_recovered(plan, now)
    }

    // Optional mana recovery is only for holding camp. At the retreat
    // point agents still stand after resting. A person can stay seated.
    // Only people the plan needs are waited for while low on health.
    fn group_recovered(&self, plan: &Plan, now: Instant) -> bool {
        self.pull_world(now).is_some_and(|world| {
            let sits = |id| world.posture(id) == Some(PostureState::Sitting);
            !world.player().is_some_and(|me| sits(me.spawn_id))
                && observed_roster(world).iter().all(|row| {
                    if self.retreat.fell(&row.name) || row.hp_pct == Some(0) {
                        return true;
                    }
                    if row.hp_pct.is_some_and(|hp| hp < self.rest_below())
                        && self.waits_for_recovery(plan, &row.name)
                    {
                        return false;
                    }
                    !row.spawn_id.is_some_and(sits)
                        || !self
                            .agents
                            .iter()
                            .any(|name| name.eq_ignore_ascii_case(&row.name))
                })
        })
    }

    /// Each member decides alone when to go back to camp. Once someone has
    /// crossed the line, the others follow instead, however far away.
    fn regroup(&mut self, plan: &Plan, now: Instant, crossed: bool) {
        let rested = match self.retreat.phase {
            None => crossed && self.camp_rested(now),
            Some(Phase::Defend(_)) => self.recovered(plan, now),
            _ => false,
        };
        if !rested || self.retreat.bound() {
            return;
        }
        if crossed && let Some(Exit::ZoneLine { point, .. }) = &plan.escape {
            self.retreat = Retreat {
                phase: Some(Phase::Escape(*point)),
                transfer: Transfer::Crossing,
                fallen: std::mem::take(&mut self.retreat.fallen),
                ..Retreat::default()
            };
            self.set_hold(PullHold::retreat());
        } else {
            self.resume_camp(now);
        }
    }

    fn resume_camp(&mut self, now: Instant) {
        self.retreat = Retreat::default();
        self.finish_retreat_calls(now);
        self.set_hold(PullHold::default());
    }
}

fn arrived_at(at: [f32; 3], point: [f32; 3]) -> bool {
    point_arrived(
        (at[0] - point[0]).hypot(at[1] - point[1]),
        at[2] - point[2],
        POINT_RADIUS,
        point_height_allowance(),
    )
}

fn gap(a: [f32; 3], b: [f32; 3]) -> f32 {
    (a[0] - b[0]).hypot(a[1] - b[1]).hypot(a[2] - b[2])
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn two_deaths_or_under_thirty_percent_and_two_attackers_each() {
        assert!(losing(2, 1, 100, 1, 30).is_some());
        assert!(losing(2, 1, 100, 0, 30).is_none());
        assert!(losing(1, 2, 60, 4, 30).is_none());
        assert!(losing(1, 2, 59, 3, 30).is_none());
        assert!(losing(1, 2, 59, 4, 30).is_some());
        assert!(losing(0, 3, 89, 6, 30).is_some());
    }
}
