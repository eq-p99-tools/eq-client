//! A host-owned action between two v1 episodes. Sample current evidence
//! without giving a policy control of the tag or creating a training row.
use super::{AgentController, SimulationFrame};
use crate::{ActionDispatch, CombatRequest, GoalDirective, TargetAction, ranged_loadout};
use eq_client_core::{
    ClientCommand, FULL_TURN,
    combat::{CombatCommand, ranged::RangedAttack},
};
use std::time::Duration;

const TURNING: Duration = Duration::from_millis(500);

impl AgentController {
    /// Turn to, select and consider the pinned NPC, then fire. Return
    /// true only when the outbox accepts the shot. The host must not ask
    /// again while awaiting evidence. Turn and consider during recovery.
    pub fn ranged_tag<R: Into<crate::ModelRadius>>(
        &mut self,
        frame: SimulationFrame<'_, R>,
        recovered: bool,
    ) -> bool {
        let GoalDirective::EngageTarget {
            spawn_id, revision, ..
        } = *self.goal()
        else {
            return false;
        };
        let world = frame.world;
        let now = frame.observation.now;
        let key = (spawn_id, revision);
        let Some(loadout) = ranged_loadout(world, key, now) else {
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
        // Turn while selecting and considering. Before the shot the server
        // must know a heading that points at the opponent.
        let (me, to) = (
            world.player().map(|p| p.position),
            world
                .spawn(spawn_id)
                .map(|s| s.carried(world.generation(), now)),
        );
        let Some((me, to)) = me.zip(to) else {
            return false;
        };
        let (dx, dy) = (to.x - me.x, to.y - me.y);
        let turns = dx.atan2(dy) / std::f32::consts::TAU;
        self.facing = Some(((turns * FULL_TURN).rem_euclid(FULL_TURN), now + TURNING));
        let faces = crate::relative_bearing(dx, dy, me.heading).abs() < std::f32::consts::FRAC_PI_8;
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
                if !recovered
                    || !faces
                    || !actor.combat.goal_authorized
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
