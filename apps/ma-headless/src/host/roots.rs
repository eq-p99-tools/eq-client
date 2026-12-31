//! Only locally observed roots protect an enemy from this agent.
use super::{Duration, Host, Instant, Phase, WorldEvent, WorldUpdate};
use eq_client_assets::spells::{BaseDuration, Definition};
use eq_client_core::{
    WorldPosition,
    combat::{DamageOutcome, SPELL_DAMAGE_KIND},
};
use std::collections::BTreeMap;
type Key = (u16, u64);

#[derive(Default)]
pub(super) struct Roots(pub(super) BTreeMap<Key, (Instant, WorldPosition)>);

fn root(data: &Definition) -> bool {
    // EQEmu spdat.h Root. Never use an area spell or a damaging root here.
    data.beneficial == Some(false)
        && data.target_type == Some(5)
        && data.mechanics.as_ref().is_some_and(|m| {
            !m.instant()
                && m.effects.iter().any(|e| e.id == 99)
                && !m.effects.iter().any(|e| e.id == 0 && e.base < 0)
        })
}

impl Host {
    pub(super) fn spell_enemies(&self, now: Instant) -> impl Iterator<Item = (u16, u16)> + '_ {
        let runner = self
            .controller
            .as_ref()
            .and_then(|agent| agent.runner(&self.world, self.elapsed(now)));
        // A fleeing attacker can still have a recent swing. Keep a single
        // entry for that opponent in the recorded target list.
        self.camp_threats(now).chain(
            runner
                .filter(move |&(id, _)| !self.camp_threats(now).any(|(other, _)| other == id))
                .map(|(id, _)| (id, 0)),
        )
    }

    pub(super) fn see_root(&mut self, update: &WorldUpdate, now: Instant) {
        // As with blindness, bystanders can see spell damage instead of
        // the caster's second (successful) spell action.
        let (target, spell, level) = match update {
            WorldUpdate::Game(WorldEvent::SpellEffect(e))
                if self.world.rules().and_then(|r| r.spell_landing_flag.value)
                    == Some(e.effect_flag) =>
            {
                (e.target_id, e.spell_id, e.caster_level)
            }
            WorldUpdate::Game(WorldEvent::Damage(d))
                if d.kind == SPELL_DAMAGE_KIND
                    && d.outcome == DamageOutcome::Landed
                    && !self.world.is_player(d.source_id) =>
            {
                let Some(id) = d.spell_id else { return };
                (
                    d.target_id,
                    id,
                    self.world
                        .spawn(d.source_id)
                        .map_or(1, |s| u16::from(s.state.level.max(1))),
                )
            }
            _ => return,
        };
        if let Some(s) = self.world.spawn(target)
            && !s.is_corpse()
            && let Some(data) = self.motion.spells.definition(u32::from(spell))
            && root(data)
            && let Some(BaseDuration::Ticks(ticks)) =
                data.mechanics.as_ref().and_then(|m| m.base_duration(level))
        {
            self.roots.0.insert(
                (target, s.revision),
                (
                    now + Duration::from_secs(u64::from(ticks) * 6),
                    s.state.position,
                ),
            );
        }
    }

    pub(crate) fn update_roots(&mut self, now: Instant) {
        self.roots.0.retain(|&(id, rev), (until, p)| {
            now < *until
                && self.world.spawn(id).is_some_and(|s| {
                    let at = s.state.position;
                    s.revision == rev && !s.is_corpse() && (at.x - p.x).hypot(at.y - p.y) < 3.
                })
        });
    }

    pub(super) fn root_add(&self, now: Instant) -> Option<(Key, u8)> {
        let me = self.world.player()?;
        if me.class != Some(2) || self.camp_phase != Some(Phase::Hold) || !self.roots.0.is_empty() {
            return None;
        }
        let mut attackers: Vec<_> = self
            .camp_threats(now)
            .filter_map(|(id, _)| {
                let s = self.world.spawn(id)?;
                Some((id, s.revision))
            })
            .collect();
        attackers.sort_unstable();
        attackers.dedup();
        let key = if let Some(runner) = self
            .controller
            .as_ref()?
            .runner(&self.world, self.elapsed(now))
        {
            runner
        } else {
            *attackers.get(1)?
        };
        if self
            .healer
            .as_ref()?
            .retry
            .get(&key.0)
            .is_some_and(|until| now < *until)
        {
            return None;
        }
        let target = self.world.spawn(key.0)?.state.position;
        let gap = (me.position.x - target.x)
            .hypot(me.position.y - target.y)
            .hypot(me.position.z - target.z);
        let spend = self
            .world
            .vitals()
            .mana?
            .checked_sub(self.heal_reserve()?)?;
        me.memorized_spells.iter().enumerate().find_map(|(i, id)| {
            let spell = (*id)?;
            let slot = u8::try_from(i).ok()?;
            let data = self.motion.spells.definition(spell)?;
            (root(data)
                && data.class_levels[1]? <= me.level
                && data.mana? <= spend
                && gap <= data.range?
                && self
                    .world
                    .casting()
                    .gem_cast_wait(slot, spell, data.linked_timer, now)?
                    .is_zero())
            .then_some((key, slot))
        })
    }
}
