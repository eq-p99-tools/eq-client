//! Received spell and inventory fixtures for the shared air calculation.
use super::{SpellNames, Unavailable};
use eq_client_core::ItemHitPoints;
use eq_client_movement::breath::testing::{Need, read};

mod tests {
    use super::*;
    use eq_client_core::{alternate_advancement::AdvancementAnswer, stamp::Admitted};

    #[test]
    fn capacity_and_maximum_hp_require_received_inputs() {
        use crate::online::{OnlineState, testing};
        use eq_client_core::{
            BaseAttributes, WorldEvent, hazards::TitaniumEnvironment, inventory::InventoryUpdate,
        };

        let spells = SpellNames::default();
        let mut player = testing::player(7);
        player.base_attributes = Some(BaseAttributes {
            stamina: 75,
            ..BaseAttributes::default()
        });
        player.titanium_environment = Some(TitaniumEnvironment {
            zone_id: 27,
            base_fire_resistance: 25,
            base_cold_resistance: 25,
            base_magic_resistance: 25,
            base_disease_resistance: 15,
            base_poison_resistance: 15,
            base_armor_class: 0,
            base_attack: 0,
            has_alternate_advancement: false,
        });
        let mut online = OnlineState::new(true);
        testing::admit(&mut online, 5, player.clone());
        testing::news(
            &mut online,
            [WorldEvent::AdvancementAnswer(Admitted {
                session_id: 5,
                event: AdvancementAnswer::Updated {
                    updates: vec![eq_client_core::alternate_advancement::Update::Selections(
                        Some(Vec::new()),
                    )],
                },
            })],
        );
        assert!(matches!(
            read(online.world(), &spells, &player, Need::Air),
            Err(Unavailable::Equipment)
        ));
        testing::inventory(&mut online, InventoryUpdate::Snapshot(vec![]));
        assert!(matches!(
            read(online.world(), &spells, &player, Need::Air),
            Err(Unavailable::BuffSlots)
        ));
        testing::buffs(&mut online, std::collections::BTreeMap::default());
        let inputs = read(online.world(), &spells, &player, Need::Air).unwrap();
        assert_eq!(inputs.stamina, Some(75));
        assert_eq!(inputs.maximum_hp(online.world()), None);
        testing::news(
            &mut online,
            [WorldEvent::HitPoints {
                spawn_id: 7,
                current: 45,
                maximum: 80,
                items: ItemHitPoints::LeftOutOfCurrent,
            }],
        );
        assert_eq!(inputs.maximum_hp(online.world()), Some(80));
        player
            .titanium_environment
            .as_mut()
            .unwrap()
            .has_alternate_advancement = true;
        testing::news(
            &mut online,
            [WorldEvent::AdvancementAnswer(Admitted {
                session_id: 5,
                event: AdvancementAnswer::Updated {
                    updates: vec![eq_client_core::alternate_advancement::Update::Selections(
                        None,
                    )],
                },
            })],
        );
        assert!(matches!(
            read(online.world(), &spells, &player, Need::Air),
            Err(Unavailable::AlternateAdvancement)
        ));
    }

    #[test]
    fn worn_stamina_requires_mechanics_and_an_unslotted_change_stays_unresolved() {
        use crate::online::{OnlineState, testing};
        use eq_client_core::{
            BaseAttributes, EquipmentRules, ItemBonuses, SpellEffect, WorldEvent,
            hazards::TitaniumEnvironment,
            inventory::{InventorySlot, InventoryUpdate},
        };
        use eq_network_game::items::WornEffect;

        let mut player = testing::player(7);
        player.base_attributes = Some(BaseAttributes {
            stamina: 40,
            ..BaseAttributes::default()
        });
        player.titanium_environment = Some(TitaniumEnvironment {
            zone_id: 27,
            base_fire_resistance: 0,
            base_cold_resistance: 25,
            base_magic_resistance: 25,
            base_disease_resistance: 15,
            base_poison_resistance: 15,
            base_armor_class: 0,
            base_attack: 0,
            has_alternate_advancement: false,
        });
        let mut online = OnlineState::new(true);
        testing::admit(&mut online, 5, player.clone());
        testing::news(
            &mut online,
            [WorldEvent::AdvancementAnswer(Admitted {
                session_id: 5,
                event: AdvancementAnswer::Updated {
                    updates: vec![eq_client_core::alternate_advancement::Update::Selections(
                        Some(Vec::new()),
                    )],
                },
            })],
        );
        testing::buffs(&mut online, std::collections::BTreeMap::new());
        let mut item = crate::preview::items().remove(0);
        item.slot = InventorySlot(13);
        item.bag_slots = 0;
        item.details.slots = u32::MAX;
        item.details.races = u32::MAX;
        item.details.classes = u32::MAX;
        item.details.bonuses = Some(ItemBonuses::default());
        item.details.equipment = Some(EquipmentRules {
            worn: Some(WornEffect {
                spell_id: 42,
                effect_type: 2,
                level: 0,
                level2: 0,
            }),
            ..EquipmentRules::default()
        });
        testing::inventory(&mut online, InventoryUpdate::Snapshot(vec![item]));
        assert!(matches!(
            read(online.world(), &SpellNames::default(), &player, Need::Air),
            Err(Unavailable::Effects)
        ));
        let mut fields = vec!["0"; 183];
        fields[0] = "42";
        fields[1] = "Synthetic stamina effect";
        fields[20] = "5";
        fields[70] = "100";
        fields[86] = "7";
        let spells = SpellNames::parse(&fields.join("^"));
        let read_air = |online: &OnlineState| read(online.world(), &spells, &player, Need::Air);
        assert_eq!(read_air(&online).unwrap().stamina, Some(45));

        testing::news(
            &mut online,
            [WorldEvent::SpellEffect(SpellEffect {
                spell_id: 42,
                caster_level: 1,
                effect_flag: 4,
                instrument_modifier: 10,
                target_id: 7,
                caster_id: 7,
                spell_level: 1,
                push: None,
            })],
        );
        assert!(matches!(
            read_air(&online),
            Err(Unavailable::UnslottedModifier)
        ));
    }
}
