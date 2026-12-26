//! A direct combat request stays with its script through the ordinary
//! input owner. A newer selection or gem must never inherit the press.
use super::{Instant, Script, Value, protocol::Combat};
use crate::{online::OnlineState, outbox::Stamp, spellbook::SpellNames};
use eq_client_core::{Capability, world::ClientWorld};
use serde_json::json;
use std::sync::OnceLock;

#[derive(Default)]
pub(super) struct History {
    active: Option<(u16, Instant, u64)>,
    interruption: Option<(Instant, u64)>,
}

impl History {
    pub(super) fn snapshot(
        &mut self,
        world: &ClientWorld,
        names: Option<&SpellNames>,
        now: Instant,
        revision: u64,
    ) -> Value {
        let casting = world.casting();
        self.active = casting.cast.map(|(spell, began, _)| {
            self.active
                .filter(|&(id, at, _)| id == spell && at == began)
                .unwrap_or((spell, began, revision))
        });
        self.interruption = casting.interrupted.map(|(at, _)| {
            self.interruption
                .filter(|&(old, _)| old == at)
                .unwrap_or((at, revision))
        });
        let completion = world
            .player()
            .and_then(|player| world.completed_cast_of(player.spawn_id));
        let gems = (0_u8..8)
            .filter_map(|gem| {
                let spell = world.gem(usize::from(gem))?;
                let wait = names
                    .filter(|data| data.spell(spell).is_some())
                    .and_then(|data| {
                        casting.gem_cast_wait(gem, spell, data.linked_timer(spell), now)
                    })
                    .and_then(|delay| u64::try_from(delay.as_nanos().div_ceil(1_000_000)).ok());
                Some(json!({"gem":gem+1,"spell_id":spell,"wait_ms":wait}))
            })
            .collect::<Vec<_>>();
        json!({
            "can_attack":world.can(Capability::Combat),"attack_on":world.attack().on(),"off_pending":world.attack_off_waits(),
            "can_cast":world.can(Capability::Casting),"can_interrupt":world.can(Capability::StoppingCasts),
            "gems":gems,"cast_held":casting.holds_item_use(),"pending_spell":casting.pending,
            "active":self.active.map(|(spell,_,id)|json!({"spell_id":spell,"cast_revision":id})),
            "last_landing":completion.map(|done|json!({"spell_id":done.spell_id,"count":done.count})),
            "interruption_revision":self.interruption.map(|(_,id)|id)
        })
    }

    pub(super) fn guard(&self, command: Combat) -> Result<Battle, &'static str> {
        let began = if let Combat::Interrupt {
            spell_id,
            cast_revision,
        } = command
        {
            Some(
                self.active
                    .filter(|&(spell, _, id)| spell == spell_id && id == cast_revision)
                    .ok_or("cast_changed")?
                    .1,
            )
        } else {
            None
        };
        Ok(Battle {
            command,
            began,
            stamp: None,
            result: OnceLock::new(),
        })
    }
}

pub(in crate::script) struct Battle {
    command: Combat,
    began: Option<Instant>,
    pub(in crate::script) stamp: Option<Stamp>,
    result: OnceLock<bool>,
}

impl Battle {
    pub(super) fn refusal(&self, world: &ClientWorld) -> Option<&'static str> {
        if let Some(sent) = self.result.get() {
            return (!sent).then_some("combat_refused");
        }
        let capability = match self.command {
            Combat::Attack(_) => Capability::Combat,
            Combat::Cast { .. } => Capability::Casting,
            Combat::Interrupt { .. } => Capability::StoppingCasts,
        };
        if !world.can(capability) {
            return Some("capability_unavailable");
        }
        let casting = world.casting();
        match self.command {
            Combat::Attack(true)
                if world
                    .target()
                    .selected
                    .is_some_and(|id| world.is_player(id)) =>
            {
                Some("self_attack")
            }
            Combat::Cast { gem, spell_id } if world.gem(usize::from(gem)) != Some(spell_id) => {
                Some("gem_changed")
            }
            Combat::Cast { .. } if casting.holds_item_use() => Some("cast_busy"),
            Combat::Interrupt { spell_id, .. }
                if !casting
                    .cast
                    .is_some_and(|(spell, at, _)| spell == spell_id && Some(at) == self.began) =>
            {
                Some("cast_changed")
            }
            _ => None,
        }
    }

    pub(super) fn finished(&self) -> bool {
        self.result.get().is_some()
    }
}

impl Script {
    /// Only the matching input owner may answer this one armed, rechecked press.
    pub(crate) fn pending_combat(
        &self,
        online: &OnlineState,
        now: Instant,
    ) -> Option<(Combat, Stamp, &OnceLock<bool>)> {
        let guard = self.direct.as_ref()?;
        let battle = guard.battle.as_ref()?;
        if battle.finished()
            || guard.refusal(online, now).is_some()
            || self.progress.expected_world.as_ref() != online.script_world().as_ref()
        {
            return None;
        }
        Some((battle.command, battle.stamp?, &battle.result))
    }
}
