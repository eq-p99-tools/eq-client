//! The windowless `EQEmu` host only uses the installed Titanium spell table.
use eq_client_assets::spells::{Definition, Definitions};
use eq_client_core::world::{ClientWorld, SpellAim, SpellCatalog, SpellTiming};
use std::{path::Path, time::Duration};

#[derive(Default)]
pub(in crate::host) struct Catalog(Definitions);

impl Catalog {
    pub(super) fn load(path: &Path) -> Self {
        let Some(layout) = crate::generations::spell_layout(path) else {
            return Self::default();
        };
        Self(Definitions::read(path, &layout).unwrap_or_default())
    }

    pub(in crate::host) fn ready(&self) -> bool {
        self.0.has_readable_id_index()
    }

    pub(super) fn spell(&self, spell: u32) -> Option<&Definition> {
        self.0.get(spell)
    }

    // An unread field cannot stand in for a permissive targeting rule.
    pub(super) fn aim(&self, id: u32) -> Option<SpellAim> {
        const TEMPORARY_PETS: u32 = 152;
        let spell = self.spell(id)?;
        Some(SpellAim {
            target_type: spell.target_type?,
            discipline: spell.discipline()?,
            never_on_caster: spell.never_on_caster?,
            calls_pets: self.effect_ids(id)?.contains(&TEMPORARY_PETS),
        })
    }

    pub(super) fn unmounted(&self, world: &ClientWorld) -> bool {
        // As for /stopcast, a buff with unknown effects could be a mount.
        const SUMMON_MOUNT: u32 = 113;
        world.buffs().spells().all(|id| {
            self.effect_ids(id)
                .is_some_and(|effects| !effects.contains(&SUMMON_MOUNT))
        })
    }
}

impl SpellCatalog for Catalog {
    fn timing(&self, id: u32) -> Option<SpellTiming> {
        let timing = self.spell(id)?.timing?;
        Some(SpellTiming {
            recovery_ms: timing.recovery_ms,
            recast_ms: timing.recast_ms,
        })
    }

    fn cast_duration(&self, id: u32) -> Option<Duration> {
        Some(Duration::from_millis(u64::from(self.spell(id)?.cast_ms?)))
    }

    fn instant_effect(&self, id: u32) -> bool {
        self.spell(id)
            .and_then(|spell| spell.mechanics.as_ref())
            .is_some_and(eq_client_assets::spells::Mechanics::instant)
    }

    fn effect_ids(&self, id: u32) -> Option<[u32; 12]> {
        Some(
            self.spell(id)?
                .mechanics
                .as_ref()?
                .effects
                .map(|slot| slot.id),
        )
    }

    fn target_type(&self, id: u32) -> Option<u32> {
        self.spell(id)?.target_type
    }

    fn feigns(&self, id: u32) -> bool {
        const FEIGN: u32 = 74;
        self.effect_ids(id)
            .is_some_and(|effects| effects.contains(&FEIGN))
    }
}
