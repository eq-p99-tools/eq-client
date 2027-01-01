//! The healer sees its own character, the group window and local spell landings.
use super::{
    ClientWorld, Duration, Host, Instant, Phase, WorldEvent, WorldUpdate, casting::ResultOfCast,
    spells::Spells,
};
use eq_client_assets::spells::{BaseDuration, Definition};
use eq_client_core::PostureState;
use std::collections::BTreeMap;

const BLIND: u32 = 20;
pub(crate) const TANK_LIMIT: u8 = 70;
type Key = (u16, u64);

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Care {
    Heal,
    Cure,
    Buff,
}

#[derive(Clone, Copy)]
struct Patient {
    key: Key,
    hp: Option<u8>,
    below: u8,
    distance: f32,
}

impl Patient {
    /// Health is compared as a share of each one's own limit. A tank just
    /// under its high limit can wait, but one at half of it goes before a
    /// member who is a little lower and just under a low limit.
    fn need(self, blind: bool) -> Option<(u8, Care)> {
        match self.hp {
            Some(0) => None,
            Some(hp) if hp < self.below && hp < 100 => {
                let share = u16::from(hp) * 100 / u16::from(self.below);
                Some((u8::try_from(share).unwrap_or(99), Care::Heal))
            }
            _ if blind => Some((100, Care::Cure)),
            _ => None,
        }
    }
}

/// How long a spell refused for lack of mana rests without more mana.
const SHORT_AGAIN: Duration = Duration::from_secs(30);

#[derive(Default)]
pub(super) struct Healer {
    limits: Vec<u8>,
    tank_player: Option<String>,
    blind: BTreeMap<Key, Instant>,
    buffed: BTreeMap<Key, (u32, Instant)>,
    pub(super) retry: BTreeMap<u16, Instant>,
    /// Mana and time of the last server refusal, by spell across all gems
    /// and patients.
    short: BTreeMap<u32, (u32, Instant)>,
    next: Option<Instant>,
    up: Option<Instant>,
}

impl Healer {
    /// People have no slot limit. The one who tanks gets the tank's default.
    fn guest_limit(&self, name: &str) -> u8 {
        let tank = self
            .tank_player
            .as_ref()
            .is_some_and(|n| n.eq_ignore_ascii_case(name));
        if tank { TANK_LIMIT } else { 50 }
    }

    pub(super) fn reset(&mut self) {
        self.blind.clear();
        self.buffed.clear();
        self.retry.clear();
        self.short.clear();
        self.next = None;
        self.up = None;
    }

    pub(super) fn observe(
        &mut self,
        world: &ClientWorld,
        spells: &Spells,
        update: &WorldUpdate,
        now: Instant,
    ) {
        use eq_client_core::combat::{DamageOutcome, SPELL_DAMAGE_KIND};

        if let Some(mana) = world.vitals().mana {
            self.short.retain(|_, (refused, _)| mana <= *refused);
        }

        // A landing can precede the first slot report. Once the cleric
        // sees the buff in a slot, the list replaces the estimate.
        if let Some(me) = world.player()
            && let Some(&(spell, _)) = self.buffed.get(&(me.spawn_id, 0))
            && world
                .buffs()
                .slots()
                .is_some_and(|slots| slots.values().any(|buff| buff.spell_id == spell))
        {
            self.buffed.remove(&(me.spawn_id, 0));
        }
        // EQEmu Mob::SpellOnTarget sends the success action to the caster
        // and target. Bystanders get a spell damage record with zero damage.
        // The initial animation alone can still be resisted.
        let (id, spell_id, level) = match update {
            WorldUpdate::Game(WorldEvent::SpellEffect(effect))
                if world.rules().and_then(|r| r.spell_landing_flag.value)
                    == Some(effect.effect_flag) =>
            {
                (effect.target_id, effect.spell_id, effect.caster_level)
            }
            WorldUpdate::Game(WorldEvent::Damage(hit))
                if hit.kind == SPELL_DAMAGE_KIND
                    && hit.outcome == DamageOutcome::Landed
                    && !world.is_player(hit.target_id)
                    && !world.is_player(hit.source_id) =>
            {
                let Some(spell) = hit.spell_id else { return };
                // This record has no level. Estimate the duration from the
                // visible caster, conservatively using level one if unseen.
                let level = world
                    .spawn(hit.source_id)
                    .map_or(1, |s| s.state.level.max(1));
                (hit.target_id, spell, u16::from(level))
            }
            _ => return,
        };
        let revision = if world.is_player(id) {
            0
        } else if let Some(row) = eq_client_agent::observed_roster(world)
            .into_iter()
            .find(|row| row.spawn_id == Some(id) && row.hp_pct != Some(0))
            && let Some(revision) = row.revision
        {
            revision
        } else {
            return;
        };
        let Some(spell) = spells.definition(u32::from(spell_id)) else {
            return;
        };
        let Some(data) = &spell.mechanics else { return };
        if suitable(spell, Care::Buff)
            && let Some(BaseDuration::Ticks(ticks)) = data.base_duration(level)
        {
            self.buffed.insert(
                (id, revision),
                (
                    u32::from(spell_id),
                    now + Duration::from_secs(u64::from(ticks) * 6),
                ),
            );
        }
        if !data.effects.iter().any(|e| e.id == BLIND) {
            return;
        }
        let key = (id, revision);
        match spell.beneficial {
            Some(true) => {
                self.blind.remove(&key);
            }
            Some(false) => {
                if let Some(BaseDuration::Ticks(ticks)) = data.base_duration(level) {
                    self.blind
                        .insert(key, now + Duration::from_secs(u64::from(ticks) * 6));
                }
            }
            None => {}
        }
    }

    pub(super) fn insufficient_mana(&mut self, spell: u32, mana: u32, now: Instant) {
        // A local High Keep run showed repeated refusals even though the
        // file cost fit. Do not keep standing up to try the same spell.
        self.short.insert(spell, (mana, now));
        self.up = None;
    }

    pub(super) fn completed(&mut self, target: u16, result: ResultOfCast, now: Instant) {
        // Wait for fresh health after a landing. A bad target must not
        // starve somebody else who is within range.
        let seconds = match result {
            ResultOfCast::Resisted
            | ResultOfCast::NoLineOfSight
            | ResultOfCast::OutOfRange
            | ResultOfCast::NoEffect => 5,
            ResultOfCast::Refused(_) | ResultOfCast::TimedOut => 2,
            _ => 1,
        };
        self.retry
            .insert(target, now + Duration::from_secs(seconds));
        self.next = Some(now + Duration::from_millis(500));
        self.up = Some(now + Duration::from_secs(seconds.min(2)) + Duration::from_millis(500));
    }

    /// A buff that can't land holds nobody back. Leave this member out until
    /// then, as if they had it.
    fn give_up(&mut self, key: Key, spell: u32, until: Instant) {
        self.buffed.insert(key, (spell, until));
    }

    /// Whether to stay on the spot and on one's feet. Between two casts the
    /// healer does not sit down for a second. A retreat breaks off a cast.
    fn busy(&self, casting: bool, phase: Option<Phase>, now: Instant) -> bool {
        !matches!(phase, Some(Phase::Escape(_) | Phase::Gather(_)))
            && (casting || self.up.is_some_and(|until| now < until))
    }
}

fn suitable(data: &Definition, care: Care) -> bool {
    // Require a beneficial single-target gem. Do not select group heals,
    // HoTs or an offensive blind that shares the cure's effect number.
    data.beneficial == Some(true)
        && data.target_type == Some(5)
        && data.mechanics.as_ref().is_some_and(|m| match care {
            Care::Heal => m.instant() && m.effects.iter().any(|e| e.id == 0 && e.base > 0),
            // EQEmu spdat.h TotalHP. Ignore temporary heals and group spells.
            Care::Buff => !m.instant() && m.effects.iter().any(|e| e.id == 69 && e.base > 0),
            Care::Cure => m.effects.iter().any(|e| e.id == BLIND),
        })
}

impl Host {
    /// Mana at its maximum, or standing where only sitting restores it,
    /// cannot rise above the refused value. Ask the server again in time.
    pub(super) fn waiting_for_mana(&self, spell: u32, now: Instant) -> bool {
        self.healer.as_ref().is_some_and(|h| {
            h.short
                .get(&spell)
                .is_some_and(|&(_, at)| now.saturating_duration_since(at) < SHORT_AGAIN)
        })
    }

    pub(crate) fn configure_healer(&mut self, limits: Vec<u8>, tank_player: Option<String>) {
        self.healer = Some(Healer {
            limits,
            tank_player,
            ..Healer::default()
        });
    }

    fn patients(&self, healer: &Healer) -> Vec<Patient> {
        let mut patients = Vec::new();
        if let Some(player) = self.world.player()
            && let Some(&below) = healer.limits.get(self.slot as usize - 1)
        {
            patients.push(Patient {
                key: (player.spawn_id, 0),
                hp: self.world.observed_player_health(),
                below,
                distance: 0.,
            });
        }
        for row in eq_client_agent::observed_roster(&self.world) {
            let below = self
                .agents
                .iter()
                .position(|name| name.eq_ignore_ascii_case(&row.name))
                .and_then(|index| healer.limits.get(index))
                .copied()
                .unwrap_or_else(|| healer.guest_limit(&row.name));
            if let (Some(id), Some(revision), Some(distance)) =
                (row.spawn_id, row.revision, row.distance)
                && self.world.spawn(id).is_some_and(|s| !s.is_corpse())
            {
                patients.push(Patient {
                    key: (id, revision),
                    hp: row.hp_pct,
                    below,
                    distance,
                });
            }
        }
        patients
    }

    fn learned(&self, spell: u32, care: Care) -> Option<&Definition> {
        let player = self.world.player()?;
        let class = usize::try_from(player.class?.checked_sub(1)?).ok()?;
        let data = self.motion.spells.definition(spell)?;
        (suitable(data, care) && (*data.class_levels.get(class)?)? <= player.level).then_some(data)
    }

    // Mana and recast waits are temporary. Neither rules out a restored heal.
    pub(super) fn has_heal(&self) -> bool {
        self.world
            .gems()
            .into_iter()
            .flatten()
            .any(|spell| self.learned(spell, Care::Heal).is_some())
    }

    fn gem_for(&self, patient: Patient, care: Care, now: Instant) -> Option<u8> {
        let player = self.world.player()?;
        let available = self.world.vitals().mana?;
        player
            .memorized_spells
            .iter()
            .take(8)
            .enumerate()
            .find_map(|(slot, id)| {
                let spell = (*id)?;
                let slot = u8::try_from(slot).ok()?;
                let data = self.learned(spell, care)?;
                if self.waiting_for_mana(spell, now)
                    || data.mana? > available
                    || patient.distance > data.range?
                    || !self
                        .world
                        .casting()
                        .gem_cast_wait(slot, spell, data.linked_timer, now)?
                        .is_zero()
                {
                    return None;
                }
                Some(slot)
            })
    }

    /// The cleric's cast ended. A target that already has something better
    /// is served for the spell's duration, one out of sight for a minute.
    pub(super) fn buff_ended(&mut self, key: Key, spell: u32, result: ResultOfCast, now: Instant) {
        let Some(BaseDuration::Ticks(ticks)) = self
            .learned(spell, Care::Buff)
            .and_then(|data| data.mechanics.as_ref())
            .zip(self.world.player())
            .and_then(|(m, me)| m.base_duration(u16::from(me.level)))
        else {
            return;
        };
        let wait = match result {
            ResultOfCast::NoEffect => u64::from(ticks) * 6,
            ResultOfCast::NoLineOfSight
            | ResultOfCast::OutOfRange
            | ResultOfCast::Resisted
            | ResultOfCast::NoMana
            | ResultOfCast::Refused(_)
            | ResultOfCast::TimedOut => 60,
            _ => return,
        };
        if let Some(healer) = &mut self.healer {
            healer.give_up(key, spell, now + Duration::from_secs(wait));
        }
    }

    // Keep enough for two casts of the cheapest memorized direct heal.
    pub(super) fn heal_reserve(&self) -> Option<u32> {
        self.world
            .gems()
            .into_iter()
            .flatten()
            .filter_map(|id| self.learned(id, Care::Heal)?.mana)
            .min()?
            .checked_mul(2)
    }

    fn missing_buff(&self, now: Instant) -> Option<(Patient, u8, u32)> {
        let healer = self.healer.as_ref()?;
        let me = self.world.player()?;
        if me.class != Some(2) {
            return None;
        }
        let (slot, spell, cost, range) =
            me.memorized_spells.iter().enumerate().find_map(|(i, id)| {
                let spell = (*id)?;
                let data = self.learned(spell, Care::Buff)?;
                let BaseDuration::Ticks(1..) = data
                    .mechanics
                    .as_ref()?
                    .base_duration(u16::from(me.level))?
                else {
                    return None;
                };
                Some((u8::try_from(i).ok()?, spell, data.mana?, data.range?))
            })?;
        let patient = self.patients(healer).into_iter().find(|p| {
            p.hp != Some(0)
                && p.distance <= range
                && (p.key.0 != me.spawn_id || !self.world.buffs().spells().any(|id| id == spell))
                && healer
                    .buffed
                    .get(&p.key)
                    .is_none_or(|&(id, until)| id != spell || now >= until)
        })?;
        Some((patient, slot, cost))
    }

    pub(super) fn preparing_buffs(&self, now: Instant) -> bool {
        let (Some(reserve), Some((_, slot, cost))) = (self.heal_reserve(), self.missing_buff(now))
        else {
            return false;
        };
        // Rest ends here. Mana may never rise further while standing, so
        // waiting for the rest would never end.
        if self
            .mana
            .percent
            .is_none_or(|p| p < self.options.rest_until())
        {
            return true;
        }
        let refused = self.world.gems()[usize::from(slot)]
            .is_some_and(|spell| self.waiting_for_mana(spell, now));
        !refused
            && self
                .world
                .vitals()
                .mana
                .is_none_or(|mana| mana >= cost + reserve)
    }

    fn buff(&self, now: Instant) -> Option<(Key, u8)> {
        if self.camp_phase != Some(Phase::Hold)
            || !self.camp_rested(now)
            || self.camp_threats(now).next().is_some()
        {
            return None;
        }
        let (patient, slot, cost) = self.missing_buff(now)?;
        if self
            .healer
            .as_ref()?
            .retry
            .get(&patient.key.0)
            .is_some_and(|until| now < *until)
            || self.world.vitals().mana?.checked_sub(cost)? < self.heal_reserve()?
            || self.gem_for(patient, Care::Buff, now)? != slot
        {
            return None;
        }
        Some((patient.key, slot))
    }

    fn treatment(&self, now: Instant) -> Option<(Key, u8)> {
        let healer = self.healer.as_ref()?;
        if self.pull_world(now).is_none()
            || self.gap.is_some()
            // Healers never pull. They only walk out to a person who needs help.
            || !matches!(
                self.camp_phase,
                Some(Phase::Hold | Phase::Defend(_) | Phase::WalkOut(_))
            )
            || !self.controller.as_ref()?.armed()
            || healer.next.is_some_and(|at| now < at)
        {
            return None;
        }
        self.patients(healer)
            .into_iter()
            .filter_map(|patient| {
                if healer.retry.get(&patient.key.0).is_some_and(|at| now < *at) {
                    return None;
                }
                let blind = healer
                    .blind
                    .get(&patient.key)
                    .is_some_and(|until| now < *until);
                let (urgency, care) = patient.need(blind)?;
                Some((urgency, patient.key, self.gem_for(patient, care, now)?))
            })
            .min_by_key(|(hp, key, _)| (*hp, *key))
            .map(|(_, key, gem)| (key, gem))
            .or_else(|| self.root_add(now))
            .or_else(|| self.buff(now))
    }

    pub(super) fn heal(&mut self, now: Instant) {
        if let Some(healer) = &mut self.healer {
            healer.retry.retain(|_, until| now < *until);
            healer.buffed.retain(|&(id, rev), (_, until)| {
                now < *until
                    && (self.world.is_player(id)
                        || self
                            .world
                            .spawn(id)
                            .is_some_and(|s| s.revision == rev && !s.is_corpse()))
            });
            healer.blind.retain(|_, until| now < *until);
        }
        let gem = if self.cast.is_none() {
            self.treatment(now)
        } else {
            None
        };
        let casting = gem.is_some() || self.cast.is_some();
        if let (Some(healer), Some(agent)) = (&self.healer, &mut self.controller) {
            agent.set_healer(healer.busy(casting, self.camp_phase, now));
        }
        let Some(gem) = gem else { return };
        let Some(player) = self.world.player() else {
            return;
        };
        if self.world.posture(player.spawn_id).or(player.posture) != Some(PostureState::Standing)
            || !self.motion.at_rest()
            || self.world.attack().on()
        {
            return;
        }
        let (key, slot) = gem;
        let spell = player.memorized_spells[usize::from(slot)];
        if let Err(reason) = self.cast_gem(slot, key, now) {
            if let Some(healer) = &mut self.healer {
                healer.completed(key.0, ResultOfCast::Refused(reason), now);
            }
            if let Some(spell) = spell {
                self.buff_ended(key, spell, ResultOfCast::Refused(reason), now);
            }
            eprintln!("slot {} heal refused ({reason})", self.slot);
        }
    }
}

#[cfg(test)]
mod tests;
