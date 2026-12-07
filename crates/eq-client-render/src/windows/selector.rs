//! Availability of the installed selector's Guild and Combat Skills buttons.
use super::WindowId;
use eq_client_core::{GameDialect, world::ClientWorld};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Gate {
    Guild,
    CombatSkills,
}

impl Gate {
    pub(crate) const fn for_target(target: WindowId) -> Option<Self> {
        match target {
            WindowId::Guild => Some(Self::Guild),
            WindowId::CombatAbilities => Some(Self::CombatSkills),
            _ => None,
        }
    }

    pub(crate) const fn screen_id(self) -> &'static str {
        match self {
            Self::Guild => "SELW_GuildToggleButton",
            Self::CombatSkills => "SELW_CombatSkillsToggleButton",
        }
    }

    pub(crate) fn offered(self, world: &ClientWorld) -> bool {
        if !world.connected() || world.player().is_none() {
            return false;
        }
        match world.generation() {
            GameDialect::Titanium => match self {
                // The constructor enables the control from the world's expansion mask:
                // 0x552eb5 reads bit 4 stored at 0x4538ba.
                Self::Guild => world.expansions().is_some_and(|mask| mask.includes(5)),
                // The class test (0x552f0c -> 0x4bc547) is the discipline class list.
                Self::CombatSkills => world
                    .player()
                    .and_then(|p| p.class)
                    .is_some_and(|class| crate::disciplines::CLASSES.contains(&class)),
            },
            // Preserve the existing in-world window menu on these generations.
            GameDialect::EqMac | GameDialect::Rof2 => true,
        }
    }
}

/// Other selector entries keep their ordinary availability.
pub(super) fn allowed(target: WindowId, world: &ClientWorld) -> bool {
    Gate::for_target(target).is_none_or(|gate| gate.offered(world))
}

#[cfg(test)]
mod tests;
