//! A skill as the Titanium program counts it (0x41ace9; program read of
//! 2026-12-22), which can be under or over the server's value. Left out: an
//! advancement that raises a cap (effect 247), a buff that lowers a skill
//! (effect 122) and the most of 252 that some skills keep to.
use super::SkillCaps;
use eq_client_assets::ui::InstalledClient;
use eq_client_core::{
    PlayerState, items::SkillModifier, resources::eqemu_current_equipment, world::ClientWorld,
};

/// What a player's skills are counted with.
pub(crate) struct SkillValues<'a> {
    pub(crate) caps: Option<&'a SkillCaps>,
    pub(crate) class: u32,
    pub(crate) race: u32,
    pub(crate) level: u8,
    /// What the worn items add.
    pub(crate) modifiers: Vec<SkillModifier>,
}

impl<'a> SkillValues<'a> {
    pub(crate) fn new(
        world: &ClientWorld,
        caps: Option<&'a SkillCaps>,
        player: &PlayerState,
    ) -> Self {
        let class = player.class.unwrap_or_default();
        let worn = eqemu_current_equipment(
            world.worker_inventory(),
            class,
            player.race,
            u16::from(player.level),
        );
        Self {
            caps,
            class,
            race: player.race,
            level: player.level,
            modifiers: worn
                .items
                .iter()
                .filter_map(|(_, item)| item.bonuses.skill_modifier)
                .collect(),
        }
    }

    /// The program's cap of a skill, None where it isn't known.
    pub(crate) fn cap(&self, skill: u32) -> Option<u16> {
        self.caps?.cap(self.class, skill, self.level)
    }

    /// The server's value of a skill held to the program's cap, raised to the
    /// race's own, with the best worn item's share of it. `EQEmu` allows a
    /// Rogue more hand to hand than the program counts.
    pub(crate) fn counted(&self, skill: u32, raw: i64) -> i64 {
        let held = self.cap(skill).map_or(raw, |cap| raw.min(i64::from(cap)));
        let rules = InstalledClient::Titanium.skill_rules();
        let own = held.max(i64::from(rules.racial_base(skill, self.race)));
        own + self.best_share(skill, own)
    }

    /// The most any one item adds to a skill (0x5e3210).
    fn best_share(&self, skill: u32, own: i64) -> i64 {
        self.modifiers
            .iter()
            .filter(|modifier| u32::try_from(modifier.skill) == Ok(skill))
            .map(|modifier| {
                let share = i64::from(modifier.percent) * own / 100;
                if modifier.limit > 0 {
                    share.min(i64::from(modifier.limit))
                } else {
                    share
                }
            })
            .max()
            .unwrap_or(0)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_skill_keeps_to_its_cap_and_takes_the_race_and_the_best_item() {
        let caps = SkillCaps::testing(|_, skill, _| if skill == 28 { 66 } else { 110 });
        let share = |skill, percent, limit| SkillModifier {
            skill,
            percent,
            limit,
        };
        let mut values = SkillValues {
            caps: Some(&caps),
            class: 9,
            race: 1,
            level: 21,
            modifiers: vec![share(1, 5, 0), share(1, 10, 9), share(15, 50, 0)],
        };
        // Held to the cap, within it, and the best share of what is counted.
        for (skill, raw, wanted) in [
            (28, 84, 66),
            (28, 60, 60),
            (1, 200, 119),
            (1, 50, 55),
            (15, 10, 15),
            (33, 200, 110),
        ] {
            assert_eq!(values.counted(skill, raw), wanted, "{skill} at {raw}");
        }
        // An Iksar swims at 100 untaught.
        values.race = 128;
        assert_eq!(values.counted(50, 0), 100);
        values.caps = None;
        assert_eq!((values.cap(28), values.counted(28, 84)), (None, 84));
    }
}
