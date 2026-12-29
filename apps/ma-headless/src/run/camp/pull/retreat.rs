//! A retreat replaces pulling for the rest of this run. Keep one movement
//! goal even when a trapped member has to defend itself.
use super::super::{Orders, Phase};
use super::{Plan, Session, distance, walk::Progress};
use eq_client_agent::PullHold;
use std::{collections::BTreeSet, time::Instant};

const LEVEL_GAP: u8 = 10;
// A healthy group can beat a larger pull. Below this health, a member under
// attack shows that it is losing.
const LOSING: u8 = 50;

// A member who died and came back alone is not at hand yet.
fn danger(sessions: &[Session], fallen: [bool; 6], now: Instant) -> Option<&'static str> {
    let dead = fallen.iter().filter(|&&f| f).count();
    let mut living = 0;
    let mut highest = 0;
    let mut strongest: u8 = 0;
    let mut losing = false;
    // Each client has its own revisions, but the same zone spawn IDs.
    let mut attackers = BTreeSet::new();
    for session in sessions {
        let host = &session.host;
        let Some(world) = host.pull_world(now) else {
            continue;
        };
        let Some(player) = world.player() else {
            continue;
        };
        let at_hand = !fallen[host.slot as usize - 1];
        let weak = at_hand && world.observed_player_health().is_some_and(|hp| hp < LOSING);
        if at_hand {
            living += 1;
            highest = highest.max(player.level);
        }
        for (id, personal) in host.camp_attackers(now) {
            losing |= weak && personal;
            if let Some(enemy) = world.spawn(id) {
                attackers.insert(id);
                strongest = strongest.max(enemy.state.level);
            }
        }
    }
    if dead >= 2 {
        Some("two members dead")
    } else if losing && attackers.len() > living {
        Some("outnumbered and losing")
    } else if highest > 0 && strongest.saturating_sub(highest) >= LEVEL_GAP {
        Some("attacker far above group level")
    } else {
        None
    }
}

// Everyone still in the run is alive and at camp, with nobody attacking.
fn regrouped(plan: &Plan, sessions: &[Session], now: Instant) -> bool {
    sessions.iter().all(|s| {
        let host = &s.host;
        !host.in_run(now)
            || host.camp_member(now).is_some_and(|m| {
                m.phase == Some(Phase::Hold)
                    && !m.fighting
                    && distance(plan, m.position) <= plan.radius
            }) && host.camp_attackers(now).next().is_none()
    })
}

#[derive(Default)]
pub(super) struct Retreat {
    called: bool,
    // Deaths count until the group has regrouped. A respawn takes seconds.
    fallen: [bool; 6],
    members: [Escape; 6],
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
    pub(super) fn orders(
        &mut self,
        plan: &Plan,
        sessions: &mut [Session],
        now: Instant,
    ) -> Option<Orders> {
        if sessions.iter().any(|s| {
            s.host
                .pull_world(now)
                .is_some_and(|w| !plan.zone.eq_ignore_ascii_case(w.zone()))
        }) {
            return None;
        }
        if !self.called {
            for s in &*sessions {
                self.fallen[s.host.slot as usize - 1] |= s.host.camp_dead(now);
            }
            if regrouped(plan, sessions, now) {
                self.fallen = [false; 6];
            }
            let reason = danger(sessions, self.fallen, now)?;
            eprintln!("camp retreat to {:?} ({reason})", plan.escape);
            self.called = true;
        }
        let mut orders = Orders::default();
        let phase = Phase::Escape(plan.escape);
        let [x, y, z] = plan.escape;
        for s in sessions {
            let host = &mut s.host;
            host.swings.clear();
            let i = host.slot as usize - 1;
            let Some(member) = host.camp_member(now) else {
                // A new admission starts fresh. Never veto logout defense.
                self.members[i] = Escape::Waiting;
                host.set_hold(PullHold::default());
                continue;
            };
            let at = member.position;
            let gap = (at.x - x).hypot(at.y - y).hypot(at.z - z);
            orders.changes[i] = (member.phase != Some(phase)).then_some(phase);
            host.set_hold(self.members[i].hold(now, gap, host.route_left(plan.escape)));
        }
        Some(orders)
    }
}
