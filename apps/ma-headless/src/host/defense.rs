//! Defend during setup and finish confirmed fights at shutdown.
use super::{AgentController, Host, Instant, Output};

impl Host {
    pub(super) fn defending(&self) -> bool {
        self.controller
            .as_ref()
            .is_some_and(AgentController::setup_defending)
    }

    pub(super) fn can_decide(&self) -> bool {
        self.defending() || (self.goal_bound && self.outage.is_none())
    }

    pub(super) fn under_attack(&self, now: Instant) -> bool {
        self.controller.as_ref().is_some_and(|agent| {
            agent.under_attack(&self.world, self.elapsed(now))
                || self.group.is_none()
                    && self.camp_due(now)
                    && agent.finishing_fight(&self.world, self.elapsed(now))
        })
    }

    pub(super) fn ending_together(&self, now: Instant) -> bool {
        self.queue.group_managed && self.phase != super::CampPhase::LoggingOut && self.camp_due(now)
    }

    /// Sample all slots after draining events, before anyone can sit down.
    pub fn group_under_attack<'a>(
        members: impl IntoIterator<Item = &'a Self>,
        now: Instant,
    ) -> bool {
        members
            .into_iter()
            .any(|member| !member.done() && member.ending_together(now) && member.under_attack(now))
    }

    pub(super) fn defend(&mut self, now: Instant, output: &mut Output, group: bool) -> bool {
        if !group && !self.under_attack(now) {
            return false;
        }
        let elapsed = self.elapsed(now);
        let Some(agent) = self.controller.as_mut() else {
            return false;
        };
        if self.options.policy.is_none() {
            return false;
        }
        if !agent.setup_defending() {
            if self.goal_bound {
                output.record(agent.gap());
                self.goal_bound = false;
            }
            if self.outage.is_some() {
                agent.reconnect();
            }
            if group || self.group.is_none() {
                agent.begin_group_defense();
            } else {
                agent.begin_setup_defense();
            }
            if !agent.setup_defending() {
                return false;
            }
            agent.arm(u64::try_from(elapsed.as_millis()).unwrap_or(u64::MAX));
        }
        if self.finish_until.is_some_and(|end| now >= end) {
            let (motion, world) = (&self.motion, &self.world);
            agent.withdraw(world, elapsed, |threat| motion.retreat(world, threat));
        }
        true
    }

    pub(super) fn end_defense(&mut self, now: Instant, output: &mut Output) {
        if let Some(agent) = self.controller.as_mut()
            && agent.setup_defending()
        {
            output.record(agent.end_setup_defense());
            if self.outage.is_some() {
                agent.disconnect();
            }
            self.end_pause(now);
        }
    }
}
