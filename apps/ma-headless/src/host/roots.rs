//! Only locally observed roots protect an enemy from this agent.
use super::{Duration, Host, Instant, Phase, WorldEvent, WorldUpdate};
use eq_client_assets::spells::{BaseDuration, Definition};
use eq_client_core::{
    SpawnKind, WorldPosition,
    combat::{DamageOutcome, SPELL_DAMAGE_KIND},
};
use std::collections::BTreeMap;
type Key = (u16, u64);

pub(super) struct Root {
    until: Instant,
    at: WorldPosition,
    quiet: bool,
    runner: bool,
}

#[derive(Default)]
pub(super) struct Roots {
    pub(super) active: BTreeMap<Key, Root>,
    tank: Option<Key>,
    // One vote per group member, even for a flurry of attacks.
    swings: BTreeMap<Key, (Key, Instant)>,
}

impl Roots {
    fn extra(&self, attackers: &[Key]) -> Option<Key> {
        let &second = attackers.get(1)?;
        let mut votes = BTreeMap::new();
        let mut tank = None;
        let mut helpers = 0_usize;
        for (&who, &(target, _)) in &self.swings {
            if !attackers.contains(&target) {
                continue;
            }
            if Some(who) == self.tank {
                tank = Some(target);
            } else {
                *votes.entry(target).or_insert(0_usize) += 1;
                helpers += 1;
            }
        }
        let majority = votes
            .into_iter()
            .find_map(|(key, count)| (count * 2 > helpers).then_some(key));
        if tank.is_none() && majority.is_none() {
            return Some(second);
        }
        attackers
            .iter()
            .copied()
            .find(|&a| Some(a) != tank && Some(a) != majority)
    }

    pub(super) fn quiet(&self) -> impl Iterator<Item = (Key, bool)> + '_ {
        self.active
            .iter()
            .filter(|(_, root)| root.quiet)
            .map(|(&key, root)| (key, root.runner))
    }
}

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

    pub(crate) fn observe_root_focus(
        &mut self,
        tank: Option<Key>,
        roster: &[eq_client_agent::GroupMemberObs],
        now: Instant,
    ) {
        if self.healer.is_none() {
            return;
        }
        self.roots.tank = tank;
        let member = |who| {
            roster
                .iter()
                .any(|m| m.spawn_id.zip(m.revision) == Some(who) && m.hp_pct != Some(0))
        };
        self.roots.swings.retain(|&who, (_, at)| {
            member(who) && now.saturating_duration_since(*at) < Duration::from_secs(5)
        });
        for &(from, to) in &self.swings.seen {
            if member(from) {
                self.roots.swings.insert(from, (to, now));
            }
        }
    }

    pub(super) fn see_root(&mut self, update: &WorldUpdate, now: Instant) {
        // Keep receipt order even when a swing and the landing arrive
        // within the same decision interval. A miss counts too.
        if let WorldUpdate::Game(WorldEvent::Damage(hit)) = update
            && let Some(source) = self.world.spawn(hit.source_id)
            && let Some(root) = self.roots.active.get_mut(&(hit.source_id, source.revision))
            && eq_client_agent::observed_melee(&self.world, hit)
        {
            root.quiet = false;
        }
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
        if !self.world.is_player(target)
            && let Some(s) = self.world.spawn(target)
            && self.world.displayed_spawn_kind(&s.state) == SpawnKind::Npc
            && !s.is_corpse()
            && let Some(data) = self.motion.spells.definition(u32::from(spell))
            && root(data)
            && let Some(BaseDuration::Ticks(ticks)) =
                data.mechanics.as_ref().and_then(|m| m.base_duration(level))
        {
            let key = (target, s.revision);
            let runner = self
                .controller
                .as_ref()
                .is_some_and(|agent| agent.chasing(&self.world, self.elapsed(now), key));
            self.roots.active.insert(
                key,
                Root {
                    until: now + Duration::from_secs(u64::from(ticks) * 6),
                    at: s.state.position,
                    quiet: true,
                    runner,
                },
            );
        }
    }

    pub(crate) fn update_roots(&mut self, now: Instant) {
        self.roots.active.retain(|&(id, rev), root| {
            let p = root.at;
            now < root.until
                && self.world.spawn(id).is_some_and(|s| {
                    let at = s.state.position;
                    s.revision == rev
                        && self.world.displayed_spawn_kind(&s.state) == SpawnKind::Npc
                        && !s.is_corpse()
                        && (at.x - p.x).hypot(at.y - p.y) < 3.
                })
        });
        if let Some(agent) = &mut self.controller {
            agent.set_quiet_roots(self.roots.quiet());
        }
    }

    pub(super) fn root_add(&self, now: Instant) -> Option<(Key, u8)> {
        let me = self.world.player()?;
        if me.class != Some(2)
            || self.camp_phase != Some(Phase::Hold)
            || !self.roots.active.is_empty()
        {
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
            self.roots.extra(&attackers)?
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

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn root_spares_the_tank_target_and_the_helpers_majority() {
        let now = Instant::now();
        let [a, b, c] = [(47, 1), (48, 1), (49, 1)];
        let tank = (10, 1);
        let mut roots = Roots {
            tank: Some(tank),
            ..Roots::default()
        };
        roots.swings.insert(tank, (b, now));
        assert_eq!(roots.extra(&[a, b]), Some(a));
        roots.swings.insert((11, 1), (a, now));
        roots.swings.insert((12, 1), (a, now));
        roots.swings.insert((13, 1), (b, now));
        assert_eq!(roots.extra(&[a, b]), None);
        assert_eq!(roots.extra(&[a, b, c]), Some(c));
        roots.swings.remove(&tank);
        assert_eq!(roots.extra(&[a, b]), Some(b));
        roots.swings.insert((11, 1), (b, now));
        assert_eq!(roots.extra(&[a, b]), Some(a));
    }
}
