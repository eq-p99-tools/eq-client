//! Only incoming attacks permit local decisions during setup or shutdown.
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

    pub(super) fn defend(&mut self, now: Instant, output: &mut Output) -> bool {
        let elapsed = self.elapsed(now);
        let Some(agent) = self.controller.as_mut() else {
            return false;
        };
        if self.options.policy.is_none() || !agent.under_attack(&self.world, elapsed) {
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
            agent.begin_setup_defense();
            if !agent.setup_defending() {
                return false;
            }
            agent.arm(u64::try_from(elapsed.as_millis()).unwrap_or(u64::MAX));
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
