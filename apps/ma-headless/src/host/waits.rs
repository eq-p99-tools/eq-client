//! Local diagnostics. Never put names, chat or continuously varying values in the change key.
use super::{Host, Instant, Phase};
use eq_client_agent::GoalDirective;
use eq_client_core::PostureState;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct Wait {
    reason: &'static str,
    spawn: u16,
    roster: usize,
}

impl Wait {
    pub(crate) fn new(reason: &'static str) -> Self {
        Self {
            reason,
            spawn: 0,
            roster: 0,
        }
    }

    pub(crate) fn actor(reason: &'static str, spawn: u16) -> Self {
        Self {
            spawn,
            ..Self::new(reason)
        }
    }
}

#[derive(Default)]
pub(crate) struct WaitLog(Option<Wait>);

impl WaitLog {
    #[cfg(test)]
    pub(crate) fn current(&self) -> Option<Wait> {
        self.0
    }

    pub(crate) fn report(&mut self, slot: u32, action: &str, next: Option<Wait>) -> bool {
        if next == self.0 {
            return false;
        }
        self.0 = next;
        let Wait {
            reason,
            spawn,
            roster,
        } = next.unwrap_or_else(|| Wait::new("clear"));
        eprintln!("slot {slot} {action} reason={reason} spawn={spawn} roster={roster}");
        true
    }
}

impl Host {
    pub(crate) fn member_wait(&self, reason: &'static str, name: &str) -> Wait {
        let Some(index) = self
            .world
            .group()
            .and_then(|g| g.members.iter().position(|n| n.eq_ignore_ascii_case(name)))
        else {
            return Wait::new(reason);
        };
        Wait {
            roster: index + 1,
            ..Wait::new(reason)
        }
    }

    pub(crate) fn log_rest(&mut self, now: Instant) {
        let next = self.called_low().then(|| self.rest_state(now));
        self.signals.rest_log.report(self.slot, "mana_rest", next);
    }

    fn rest_state(&self, now: Instant) -> Wait {
        let (Some(me), Some(agent)) = (self.world.player(), self.controller.as_ref()) else {
            return Wait::new("unavailable");
        };
        if self.world.posture(me.spawn_id).or(me.posture) == Some(PostureState::Sitting) {
            return Wait::new("sitting");
        }
        if self.world.is_stunned() {
            return Wait::new("stunned");
        }
        if self.world.is_unconscious() {
            return Wait::new("unconscious");
        }
        if self.recovery.pending() {
            return Wait::new("recovery");
        }
        if self.gap.is_some() {
            return Wait::new("observation_gap");
        }
        if self.cast.is_some() {
            return Wait::new("casting");
        }
        if let Some(reason) = agent.rest_hold() {
            return Wait::new(reason);
        }
        if let Some((id, _)) = self
            .camp_threats(now)
            .find(|&(_, victim)| victim == me.spawn_id)
        {
            return Wait::actor("under_attack", id);
        }
        if matches!(agent.goal(), GoalDirective::Rest { .. }) {
            return Wait::new("awaiting_sit");
        }
        if let Some(reason) = self.phase_wait() {
            return reason;
        }
        if let Some((id, _)) = self.camp_threats(now).next() {
            return Wait::actor("group_threat", id);
        }
        if self.camp_member(now).is_some_and(|m| m.fighting) {
            return Wait::new("combat");
        }
        Wait::new(match self.mana.percent {
            None => "mana_unknown",
            Some(p) if p >= self.options.rest_until() => "recovered",
            Some(p) if p >= self.options.rest_below() => "above_rest_threshold",
            Some(_) => "no_rest_goal",
        })
    }

    pub(super) fn rest_wait(&self, now: Instant) -> Option<Wait> {
        let Some(member) = self.camp_member(now) else {
            return Some(Wait::new("unavailable"));
        };
        let reason = if member.fighting {
            "combat"
        } else if self
            .world
            .observed_player_health()
            .is_none_or(|hp| hp < self.options.rest_below())
        {
            "health"
        } else if self
            .controller
            .as_ref()
            .is_none_or(eq_client_agent::AgentController::resting_for_health)
        {
            "recovering_health"
        } else if self.world.attack().on() || self.world.attack_off_waits() {
            "auto_attack"
        } else {
            return None;
        };
        Some(Wait::new(reason))
    }

    pub(crate) fn personal_wait(&self, now: Instant) -> Option<Wait> {
        if let Some(wait) = self.rest_wait(now) {
            return Some(wait);
        }
        if self.recovery.pending() {
            return Some(Wait::new("recovery"));
        }
        if !self.goal_bound {
            return Some(Wait::new("unbound"));
        }
        if let Some(wait) = self.phase_wait() {
            return Some(wait);
        }
        if self.gap.is_some() {
            return Some(Wait::new("observation_gap"));
        }
        let Some(agent) = self.controller.as_ref().filter(|a| a.armed()) else {
            return Some(Wait::new("unarmed"));
        };
        if agent.under_attack(&self.world, self.elapsed(now)) {
            return Some(Wait::new("under_attack"));
        }
        (!matches!(agent.base_goal(), GoalDirective::HoldCamp { .. }))
            .then(|| Wait::new("other_goal"))
    }

    fn phase_wait(&self) -> Option<Wait> {
        Some(Wait::new(match self.camp_phase {
            Some(Phase::Hold) => return None,
            Some(Phase::Return) => "return",
            Some(Phase::Escape(_)) => "escape",
            Some(Phase::Defend(_)) => "defend",
            Some(Phase::Gather(_)) => "gather",
            Some(Phase::WalkOut(_)) => "walk_out",
            Some(Phase::Tag(id, _)) => return Some(Wait::actor("tag", id)),
            Some(Phase::Aim(id, _)) => return Some(Wait::actor("aim", id)),
            Some(Phase::Assist(id, _)) => return Some(Wait::actor("assist", id)),
            Some(Phase::Cover(id, _)) => return Some(Wait::actor("cover", id)),
            None => "unbound",
        }))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_changes_in_cause_or_actor_emit_a_line_and_clearing_rearms_it() {
        let mut log = WaitLog::default();
        let threat = Some(Wait::actor("threat", 17));
        assert!(!log.report(1, "pull_wait", None));
        assert!(log.report(1, "pull_wait", threat));
        assert!(!log.report(1, "pull_wait", threat));
        assert!(log.report(1, "pull_wait", Some(Wait::actor("threat", 18))));
        assert!(log.report(1, "pull_wait", Some(Wait::new("no_target"))));
        assert!(log.report(1, "pull_wait", None));
        assert!(log.report(1, "pull_wait", threat));
    }
}
