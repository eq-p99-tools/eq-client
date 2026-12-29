//! One explicit, unrecorded gem press. No target selection or healing policy.
use super::Host;
use eq_client_core::{
    CastAnswer, CastProducerKey, CastProducerOutcome, SpellUpdate, WorldEvent, WorldUpdate,
    world::{ClientWorld, SpellAim},
};
use std::{
    num::NonZeroU16,
    str::FromStr,
    time::{Duration, Instant},
};

/// The caller numbers gems from one. Only the SDK sees the zero-based slot.
#[derive(Clone, Copy, Debug)]
pub(crate) struct Gem {
    slot: u8,
    target: Option<NonZeroU16>,
}

impl FromStr for Gem {
    type Err = &'static str;

    fn from_str(text: &str) -> Result<Self, Self::Err> {
        let (gem, target) = text
            .split_once('@')
            .ok_or("expected GEM@self or GEM@SPAWN_ID")?;
        let slot = gem
            .parse::<u8>()
            .ok()
            .filter(|g| (1..=8).contains(g))
            .ok_or("expected gem 1 through 8")?
            - 1;
        let target = match target {
            "self" => None,
            id => Some(
                id.parse()
                    .map_err(|_| "expected self or a nonzero spawn ID")?,
            ),
        };
        Ok(Self { slot, target })
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum ResultOfCast {
    Landed,
    Fizzled,
    Interrupted,
    NoMana,
    OutOfRange,
    NoLineOfSight,
    /// The cast went through, but did nothing to its target.
    NoEffect,
    /// No cast went through.
    Refused(&'static str),
    TimedOut,
}

#[derive(Debug)]
pub(super) enum Cast {
    Armed(Gem),
    Waiting(Attempt),
}

#[derive(Debug, PartialEq, Eq)]
enum Stage {
    Queued,
    Sent,
    Begun,
}

#[derive(Debug)]
pub(super) struct Attempt {
    session: u64,
    request: u64,
    caster: u16,
    target: u16,
    revision: Option<u64>,
    gem: u8,
    spell: u32,
    stage: Stage,
    deadline: Instant,
}

const GRACE: Duration = Duration::from_secs(5);

impl Host {
    pub(crate) fn arm_cast(&mut self, gem: Option<Gem>) {
        self.cast = gem.map(Cast::Armed);
    }

    pub(super) fn start_cast(&mut self, now: Instant) {
        let Some(Cast::Armed(gem)) = self.cast else {
            return;
        };
        if self.camp_due(now)
            || self.options.record_trajectories.is_some()
            || self.options.policy.is_some()
        {
            self.end_cast(ResultOfCast::Refused("local"));
            return;
        }
        if let Some(attempt) = self.press(gem, now) {
            self.cast = Some(Cast::Waiting(attempt));
        } else {
            self.end_cast(ResultOfCast::Refused("local"));
        }
    }

    fn press(&mut self, gem: Gem, now: Instant) -> Option<Attempt> {
        let world = &self.world;
        let session = world.session_id()?;
        let player = world.player()?;
        let caster = player.spawn_id;
        let spell = player.memorized_spells[usize::from(gem.slot)]?;
        let data = self.motion.spells.definition(spell)?;
        let duration = Duration::from_millis(u64::from(data.cast_ms?));
        let level = player
            .class
            .and_then(|class| usize::try_from(class.checked_sub(1)?).ok())
            .and_then(|index| data.class_levels.get(index).copied().flatten());
        if world.is_stunned()
            || world.is_unconscious()
            || world.ability_reply_pending()
            || world.casting().holds_item_use()
            || level.is_some_and(|required| required > player.level)
            || !world
                .casting()
                .gem_cast_wait(gem.slot, spell, data.linked_timer, now)?
                .is_zero()
        {
            return None;
        }
        let target = gem.target.map_or(caster, NonZeroU16::get);
        let aim = SpellAim {
            target_type: data.target_type?,
            discipline: data.discipline().unwrap_or(false),
            never_on_caster: data.never_on_caster.unwrap_or(false),
            calls_pets: data
                .mechanics
                .as_ref()?
                .effects
                .iter()
                .any(|effect| effect.id == 152),
        };
        if world.cast_target(Some(aim), Some(target), false).ok()? != target {
            return None;
        }
        let revision = if target == caster {
            None
        } else {
            let spawn = world.spawn(target)?;
            if !world.can_see(&spawn.state) || world.refuses_target(&spawn.state) {
                return None;
            }
            Some(spawn.revision)
        };
        let request = self.queue.post_gem(world, gem.slot, spell, target)?;
        Some(Attempt {
            session,
            request,
            caster,
            target,
            revision,
            gem: gem.slot,
            spell,
            stage: Stage::Queued,
            deadline: now + duration + GRACE,
        })
    }

    pub(super) fn cast_update(
        &mut self,
        update: Option<&WorldUpdate>,
        now: Instant,
    ) -> Option<ResultOfCast> {
        let Cast::Waiting(attempt) = self.cast.as_mut()? else {
            return None;
        };
        let result = attempt.observe(&self.world, update, now)?;
        self.end_cast(result);
        Some(result)
    }

    pub(crate) fn finish_cast(&mut self) {
        self.end_cast(ResultOfCast::TimedOut);
    }

    fn end_cast(&mut self, result: ResultOfCast) {
        if self.cast.take().is_some() {
            eprintln!("slot {} cast {result:?}", self.slot);
        }
    }
}

impl Attempt {
    fn observe(
        &mut self,
        world: &ClientWorld,
        update: Option<&WorldUpdate>,
        now: Instant,
    ) -> Option<ResultOfCast> {
        if now >= self.deadline {
            return Some(ResultOfCast::TimedOut);
        }
        if world.session_id() != Some(self.session)
            || !world.in_world()
            || !world.is_player(self.caster)
            || self.replaced(world)
        {
            return Some(ResultOfCast::Interrupted);
        }
        self.answer(world, update?, now)
    }

    // A spell can kill its target, and the death arrives before the action
    // that says it landed. So a fallen or missing target ends nothing by
    // itself. Another spawn under the same ID does.
    fn replaced(&self, world: &ClientWorld) -> bool {
        self.revision.is_some_and(|revision| {
            world.spawn(self.target).is_some_and(|spawn| {
                spawn.revision != revision && spawn.state.kind != spawn.state.kind.corpse()
            })
        })
    }

    fn answer(
        &mut self,
        world: &ClientWorld,
        update: &WorldUpdate,
        now: Instant,
    ) -> Option<ResultOfCast> {
        use ResultOfCast::{Interrupted, Landed, Refused};
        match update {
            WorldUpdate::Game(WorldEvent::CastAnswer(answer))
                if answer.session_id == self.session =>
            {
                match &answer.event {
                    CastAnswer::Pending {
                        spell_id: Some(id),
                        gem: Some(slot),
                    } if self.stage == Stage::Queued && *id == self.spell && *slot == self.gem => {
                        self.stage = Stage::Sent;
                    }
                    CastAnswer::ProducerSettled {
                        producer: CastProducerKey::Gem { request_id },
                        outcome:
                            CastProducerOutcome::Refused { .. } | CastProducerOutcome::NoCastWait,
                    } if *request_id == self.request => return Some(Refused("session")),
                    _ => {}
                }
            }
            // The worker publishes Pending after the write. Until then even
            // same-spell traffic can only belong to an earlier command.
            _ if self.stage == Stage::Queued => {}
            WorldUpdate::Game(WorldEvent::Spell(SpellUpdate::Began {
                caster_id,
                spell_id,
                duration_ms,
            })) if self.stage == Stage::Sent && self.matches(*caster_id, *spell_id) => {
                self.stage = Stage::Begun;
                self.deadline = now + Duration::from_millis(u64::from(*duration_ms)) + GRACE;
            }
            WorldUpdate::Game(WorldEvent::Spell(SpellUpdate::Interrupted {
                caster_id,
                message_id,
                ..
            })) if *caster_id == u32::from(self.caster) => {
                return Some(message(*message_id).unwrap_or(Interrupted));
            }
            // EQEmu zone/spells.cpp sends OP_Action twice. Only the second
            // carries success. Neither mana nor refreshing a gem proves it.
            WorldUpdate::Game(WorldEvent::SpellEffect(effect))
                if self.matches(effect.caster_id, effect.spell_id)
                    && effect.target_id == self.target
                    && world.rules().and_then(|r| r.spell_landing_flag.value)
                        == Some(effect.effect_flag) =>
            {
                return Some(Landed);
            }
            WorldUpdate::ServerMessage { string_id, .. } => return message(*string_id),
            _ => {}
        }
        None
    }

    fn matches(&self, caster: u16, spell: u16) -> bool {
        caster == self.caster && u32::from(spell) == self.spell
    }
}

// EQEmu zone/string_ids.h, caster-facing lines only. Nearby casters have
// separate IDs. Unrecognized text is never positive evidence of a result.
fn message(id: u32) -> Option<ResultOfCast> {
    use ResultOfCast::{
        Fizzled, Interrupted, NoEffect, NoLineOfSight, NoMana, OutOfRange, Refused,
    };
    Some(match id {
        100 => OutOfRange,
        108 => NoLineOfSight,
        // A Bard misses a note instead.
        173 | 180 => Fizzled,
        199 => NoMana,
        // Did not take hold, looks unaffected, would not have taken hold,
        // resisted.
        263 | 268 | 271 | 425 => NoEffect,
        439 => Interrupted,
        207 | 214 | 234 | 236 | 237 | 240 | 243 | 251 | 4045 | 9190 | 9191 | 12_441 | 12_442 => {
            Refused("server")
        }
        _ => return None,
    })
}
