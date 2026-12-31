//! The local `EQEmu` endpoint uses the installed spell table. Load it once
//! before starting the workers, with no file access from simulation frames.
use eq_client_assets::{
    spells::{Definitions, Effect, Mechanics},
    ui::{Detected, InstalledClient},
};
use eq_client_core::world::{ClientWorld, SpellCatalog, SpellTiming};
use std::{path::Path, sync::Arc};

#[derive(Clone, Default)]
pub(super) struct Spells(Arc<Definitions>);

impl eq_client_movement::attributes::SpellNames for Spells {
    fn mechanics(&self, id: u32) -> Option<&Mechanics> {
        Self::mechanics(self, id)
    }
}

impl Spells {
    #[cfg(test)]
    pub(super) fn example() -> Self {
        Self::test_spells(&[&[(15, "456"), (86, "3"), (87, "74")]])
    }

    #[cfg(test)]
    pub(super) fn heal() -> Self {
        // A level one Cleric's direct heal with a three-second recast.
        Self::test_spells(&[
            &[
                (9, "100"),
                (15, "3000"),
                (19, "5"),
                (20, "25"),
                (83, "1"),
                (105, "1"),
            ],
            &[(0, "74"), (16, "5"), (86, "20")],
            &[
                (0, "75"),
                (9, "100"),
                (19, "5"),
                (83, "1"),
                (86, "20"),
                (105, "1"),
            ],
        ])
    }

    #[cfg(test)]
    pub(super) fn test_spells(rows: &[&[(usize, &str)]]) -> Self {
        let lines = rows
            .iter()
            .map(|&values| {
                let mut fields = vec!["0"; 220];
                fields[0] = "73";
                fields[1] = "Example";
                fields[13] = "1000";
                fields[14] = "123";
                fields[98] = "5";
                for &(index, value) in values {
                    fields[index] = value;
                }
                fields.join("^")
            })
            .collect::<Vec<_>>()
            .join("\n");
        Self(Arc::new(Definitions::parse(
            &lines,
            &eq_client_assets::spells::Layout::TITANIUM,
        )))
    }

    pub(super) fn definition(&self, id: u32) -> Option<&eq_client_assets::spells::Definition> {
        self.0.get(id)
    }

    pub(super) fn read(path: &Path) -> Self {
        if path.as_os_str().is_empty() {
            return Self::default();
        }
        let Detected::Clear(client) = InstalledClient::detect(path) else {
            return Self::default();
        };
        Self(Arc::new(
            Definitions::read(path, &client.spell_file()).unwrap_or_default(),
        ))
    }

    fn mechanics(&self, id: u32) -> Option<&Mechanics> {
        self.0.get(id)?.mechanics.as_ref()
    }
    pub(super) fn effects(&self, id: u32) -> Option<Vec<Effect>> {
        Some(self.mechanics(id)?.effects.to_vec())
    }
    pub(super) fn mounted(&self, world: &ClientWorld) -> bool {
        world.buffs().spells().any(|id| {
            self.effect_ids(id)
                .is_some_and(|slots| slots.contains(&113))
        })
    }
}

impl SpellCatalog for Spells {
    fn timing(&self, id: u32) -> Option<SpellTiming> {
        self.0.get(id)?.timing.map(|t| SpellTiming {
            recast_ms: t.recast_ms,
            recovery_ms: t.recovery_ms,
        })
    }
    fn instant_effect(&self, id: u32) -> bool {
        self.mechanics(id).is_some_and(Mechanics::instant)
    }
    fn feigns(&self, id: u32) -> bool {
        self.effect_ids(id).is_some_and(|slots| slots.contains(&74))
    }
    fn effect_ids(&self, id: u32) -> Option<[u32; 12]> {
        Some(self.mechanics(id)?.effects.map(|slot| slot.id))
    }
    fn target_type(&self, id: u32) -> Option<u32> {
        self.0.get(id)?.target_type
    }
    fn cast_duration(&self, id: u32) -> Option<std::time::Duration> {
        Some(std::time::Duration::from_millis(u64::from(
            self.0.get(id)?.cast_ms?,
        )))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn installed_mechanics_are_bound_to_the_exact_spell_id() {
        let spells = Spells::example();
        assert_eq!(spells.effects(73).unwrap()[0].id, 3);
        assert!(spells.feigns(73));
        assert_eq!(spells.timing(73).unwrap().recast_ms, 456);
        assert!(spells.effects(74).is_none() && !spells.feigns(74));
    }
}
