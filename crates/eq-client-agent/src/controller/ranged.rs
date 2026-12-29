//! A host-owned action between two v1 episodes. Sample current evidence
//! without giving a policy control of the tag or creating a training row.
use super::{AgentController, SimulationFrame};
use crate::{ActionDispatch, CombatRequest, GoalDirective, TargetAction, ranged_loadout};
use eq_client_core::{
    ClientCommand,
    combat::{CombatCommand, ranged::RangedAttack},
};

impl AgentController {
    /// Select and consider the pinned NPC through normal dispatch. Return
    /// true only when the outbox accepts the shot. The host must leave the
    /// aiming phase on that first acceptance, without waiting for damage.
    pub fn ranged_tag<R: Into<crate::ModelRadius>>(
        &mut self,
        frame: SimulationFrame<'_, R>,
    ) -> bool {
        let GoalDirective::EngageTarget {
            spawn_id, revision, ..
        } = *self.goal()
        else {
            return false;
        };
        let world = frame.world;
        let key = (spawn_id, revision);
        let Some(loadout) = ranged_loadout(world, key, frame.observation.now) else {
            return false;
        };
        if !self.armed() || self.setup_defending() {
            return false;
        }
        let Ok(live) = self
            .evidence
            .live(world, &mut self.goals, frame.observation, frame.radius)
        else {
            return false;
        };
        if live.self_state.status.stunned || live.self_state.status.unconscious {
            return false;
        }
        let action = if let Some(target) = world
            .target_intent()
            .filter(|t| t.spawn_id == Some(spawn_id))
        {
            let Some(actor) = live.target.filter(|a| (a.spawn_id, a.revision) == key) else {
                return false;
            };
            if live.nav_hint.target_los != Some(true) {
                return false;
            }
            if actor.con_known {
                let shot = CombatCommand::Ranged(RangedAttack { target, loadout });
                let command = ClientCommand::Combat(frame.commands.stamp.on(shot));
                if !actor.combat.goal_authorized
                    || frame.sender.deliver(world, command.clone()).is_err()
                {
                    return false;
                }
                self.external_sent(world, &command);
                return true;
            }
            TargetAction::Consider { spawn_id, revision }
        } else {
            if world.target().selected == Some(spawn_id) && !world.target_stale() {
                return false;
            }
            TargetAction::Select { spawn_id, revision }
        };
        let mut sink = self.dispatch.frame(
            world,
            &mut self.evidence,
            frame.sender,
            frame.commands,
            self.timeline.policy_epoch(),
            &mut self.motion,
        );
        let _ = sink.submit(CombatRequest::Target(action));
        false
    }
}
