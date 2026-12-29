//! Local estimates for the built-in rules. Never substitute a partial HUD sum.
use super::{ClientWorld, spells::Spells};
use eq_client_core::resources::ManaAttribute;
use eq_client_movement::attributes::{Maxima, maxima};

#[derive(Default)]
pub(super) struct Mana {
    floor: u32,
    pub(super) percent: Option<u8>,
}

impl Mana {
    pub(super) fn sample(&mut self, slot: u32, world: &ClientWorld, spells: &Spells) {
        let class = world.player().and_then(|player| player.class);
        self.percent = None;
        if matches!(class.and_then(ManaAttribute::for_class), None | Some(ManaAttribute::None)) {
            return;
        }
        // Leadership mana and tribute are assumed zero for these low-level,
        // classic characters. Keep a server correction for this character.
        self.percent = self.read(slot, world.vitals().mana, maxima(world, spells));
    }

    fn read(&mut self, slot: u32, current: Option<u32>, limit: Option<Maxima>) -> Option<u8> {
        let current = current?;
        let maximum = limit.filter(|m| m.known && m.mana > 0)?.mana;
        if current > maximum.max(self.floor) {
            if self.floor == 0 {
                eprintln!("slot {slot} server mana {current} exceeds calculated maximum {maximum}");
            }
            self.floor = current;
        }
        u8::try_from(u64::from(current) * 100 / u64::from(maximum.max(self.floor))).ok()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn missing_partial_and_non_caster_maxima_never_trigger_rest() {
        let mut mana = Mana::default();
        let mut limit = Maxima { mana: 100, endurance: 0, known: false };
        assert_eq!(mana.read(1, Some(0), None), None);
        assert_eq!(mana.read(1, Some(0), Some(limit)), None);
        limit.known = true;
        assert_eq!(mana.read(1, None, Some(limit)), None);
        assert_eq!(mana.read(1, Some(120), Some(limit)), Some(100));
        assert_eq!(mana.read(1, Some(60), Some(limit)), Some(50));
        limit.mana = 0;
        assert_eq!(mana.read(1, Some(0), Some(limit)), None);
    }
}
