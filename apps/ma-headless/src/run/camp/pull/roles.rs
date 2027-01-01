//! The plan gives the order. Only this member's own group window, deaths
//! and authenticated group lines can change its choice.
use super::{Plan, Role};
use crate::host::{Host, Wait};
use std::time::Instant;

impl Host {
    pub(super) fn pull_slot(&self, plan: &Plan, now: Instant) -> Option<usize> {
        let first = plan.roles.iter().position(|role| *role == Role::Puller)?;
        let world = self.pull_world(now)?;
        let roster = eq_client_agent::observed_roster(world);
        let own = self.slot as usize - 1;
        // Healers have a spell controller and cannot walk out and tag.
        let others =
            plan.roles.iter().enumerate().filter_map(|(i, role)| {
                matches!(role, Role::MainTank | Role::MeleeDps).then_some(i)
            });
        for i in std::iter::once(first).chain(others) {
            if i == own {
                if !self.retreat.bound() {
                    return Some(i);
                }
                continue;
            }
            let name = self.agents.get(i)?;
            let row = roster.iter().find(|m| m.name.eq_ignore_ascii_case(name));
            if row.is_some_and(|m| m.hp_pct == Some(0)) {
                continue;
            }
            // Absence is not a death. An earlier member announcing a return
            // can resolve a disagreement before we see everyone regroup.
            if !self.retreat.fell(name) || self.heard_pulling(name, now) {
                return Some(i);
            }
        }
        None
    }

    // Losing the tank on our own screen cancels an approach. A mana
    // line or a rest that starts after departure does not.
    pub(super) fn sees_tank(&self, plan: &Plan, now: Instant) -> bool {
        let Some(world) = self.pull_world(now) else {
            return false;
        };
        if plan.roles[self.slot as usize - 1] == Role::MainTank {
            return true;
        }
        plan.tank_name(&self.agents).is_some_and(|name| {
            eq_client_agent::observed_roster(world).iter().any(|m| {
                m.name.eq_ignore_ascii_case(name)
                    && m.hp_pct != Some(0)
                    && m.spawn_id
                        .and_then(|id| world.spawn(id))
                        .is_some_and(|s| !s.is_corpse())
            })
        })
    }

    // Never infer from another session being ready that we can see the
    // tank or other essential members back at the anchor. Casters can sit
    // even when ready. Their group lines tell us when mana is low.
    pub(super) fn support_wait(
        &self,
        plan: &Plan,
        now: Instant,
        approaching: bool,
    ) -> Option<Wait> {
        let Some(world) = self.pull_world(now) else {
            return Some(Wait::new("world_unavailable"));
        };
        let roster = eq_client_agent::observed_roster(world);
        if !approaching {
            for (i, role) in plan.roles.iter().enumerate() {
                if *role == Role::Healer
                    && plan.essential(i)
                    && let Some(name) = self.agents.get(i)
                    && self.waiting_for_spells(name)
                {
                    return Some(self.member_wait("restoring_spells", name));
                }
            }
        }
        let missing = |name: &str, may_sit: bool| {
            let Some(row) = roster.iter().find(|m| m.name.eq_ignore_ascii_case(name)) else {
                return Some(Wait::new("support_missing"));
            };
            let Some(id) = row.spawn_id else {
                return Some(self.member_wait("support_unseen", name));
            };
            let reason = if !row.hp_pct.map_or(
                !plan.is_tank_player(name) && !plan.is_healer_player(name),
                |hp| hp > 0 && hp >= self.rest_below(),
            ) {
                "support_health"
            } else if !may_sit
                && !crate::host::has_mana(row.class_id)
                && world.posture(id) == Some(eq_client_core::PostureState::Sitting)
            {
                "support_sitting"
            } else if world
                .spawn(id)
                .is_none_or(|s| s.is_corpse() || !plan.sees_at_camp(s.state.position))
            {
                "support_away"
            } else {
                return None;
            };
            Some(Wait::actor(reason, id))
        };
        if approaching {
            return plan
                .healer_player
                .as_ref()
                .and_then(|name| missing(name, true));
        }
        for (i, role) in plan.roles.iter().enumerate() {
            if i == self.slot as usize - 1 || (*role != Role::MainTank && !plan.essential(i)) {
                continue;
            }
            let Some(name) = self.agents.get(i) else {
                return Some(Wait::new("support_missing"));
            };
            if let Some(wait) = missing(name, false) {
                return Some(wait);
            }
        }
        plan.essential_players
            .iter()
            .find_map(|name| missing(name, true))
    }

    pub(crate) fn plan_line(&mut self, plan: &Plan, now: Instant, walking: bool) -> bool {
        let slot = self.slot as usize - 1;
        let pulling = self.pull_slot(plan, now) == Some(slot);
        self.announce_roles(plan.roles[slot] == Role::MainTank, pulling);
        // The healer may have finished at bind before becoming visible here.
        if pulling
            && plan.roles.iter().enumerate().any(|(i, role)| {
                *role == Role::Healer
                    && self
                        .agents
                        .get(i)
                        .is_some_and(|name| self.should_ask_for_spells(name))
            })
        {
            self.ask_for_mana();
        }
        let sent = self.group_line(now, walking);
        self.log_rest(now);
        sent
    }
}
