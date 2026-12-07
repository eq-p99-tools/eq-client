use super::*;
use crate::chat_filters::{ChatFilters, hidden_locally};
use eq_network_game::filters::{FilterCategory, FilterMode};

struct Catalog;
impl SpellCatalog for Catalog {
    fn timing(&self, _: u32) -> Option<SpellTiming> {
        None
    }
    fn instant_effect(&self, _: u32) -> bool {
        false
    }
    fn feigns(&self, _: u32) -> bool {
        false
    }
    fn begin_spell(&self, spell: u32) -> Option<BeginSpell<'_>> {
        (spell != 16).then_some(BeginSpell {
            name: "Test spell",
            bard_text: Some(if spell == 15 { "" } else { " hums." }),
            affect_index: if spell == 17 { 61 } else { 0 },
        })
    }
}

fn cast(world: &mut ClientWorld, caster_id: u16, spell_id: u16) -> Changes {
    world.apply(
        &WorldUpdate::Game(WorldEvent::Spell(SpellUpdate::Began {
            caster_id,
            spell_id,
            duration_ms: 2000,
        })),
        Instant::now(),
        &Catalog,
    )
}

#[test]
fn other_cast_begin_filters_by_caster_group_class_and_pet_ownership() {
    use FilterCategory::{BardSongs, NpcSpells, PcSpells, PetSpells};
    use SpawnKind::{Npc, Player};
    let mut world = admitted();
    world.carry_as(crate::GameDialect::Titanium);
    let mut filters = ChatFilters::default();
    for (kind, bard, owner, grouped, category, color) in [
        (Player, false, None, false, PcSpells, 288),
        (Player, false, None, true, PcSpells, 288),
        (Npc, false, None, false, NpcSpells, 288),
        (Npc, false, Some(77), false, PetSpells, 336),
        (Player, true, None, true, BardSongs, 288),
        (Player, true, None, false, BardSongs, 288),
        (Npc, true, Some(77), false, BardSongs, 336),
    ] {
        let mut actor = spawn(20);
        actor.name = if grouped { "Friend" } else { "Caster" }.into();
        actor.kind = kind;
        actor.class = Some(if bard { 8 } else { 2 });
        actor.pet_owner = owner;
        game(&mut world, WorldEvent::Spawns(vec![actor]));
        game(
            &mut world,
            WorldEvent::Group(crate::group::GroupUpdate::Members {
                leader: "Example".into(),
                members: vec!["Example".into(), "friend".into()],
            }),
        );
        let changes = cast(&mut world, 20, 14);
        let [notice @ Notice::OtherCastBegan(begin)] = changes.notices.as_slice() else {
            panic!("missing other-caster begin");
        };
        assert_eq!(changes.cast, None);
        assert_eq!(
            (begin.filter, begin.grouped, notice.message_type()),
            (category, grouped, Some(color))
        );
        assert_eq!(begin.bard_text.as_deref(), bard.then_some(" hums."));
        assert_eq!(begin.gm_spell, None);
        for (mode, hidden) in [(FilterMode::Show, false), (FilterMode::Hide, true)] {
            filters.set(category, mode);
            assert_eq!(
                hidden_locally(&filters, crate::GameDialect::Titanium, notice),
                hidden
            );
        }
        if matches!(
            category,
            FilterCategory::PcSpells | FilterCategory::BardSongs
        ) {
            filters.set(category, FilterMode::GroupOnly);
            assert_eq!(
                hidden_locally(&filters, crate::GameDialect::Titanium, notice),
                !grouped
            );
        }
    }
}

#[test]
fn other_cast_begin_requires_visible_caster_installed_spell_and_supported_dialect() {
    let mut world = admitted();
    world.carry_as(crate::GameDialect::Titanium);
    let mut bard = spawn(20);
    bard.class = Some(8);
    game(&mut world, WorldEvent::Spawns(vec![bard]));
    for (caster, spell) in [
        (20, 0),
        (20, 10_000),
        (20, u16::MAX),
        (20, 15),
        (20, 16),
        (20, 17),
        (30, 14),
        (9, 14),
    ] {
        assert!(
            !cast(&mut world, caster, spell)
                .notices
                .iter()
                .any(|n| matches!(n, Notice::OtherCastBegan(_)))
        );
    }
    world.player.as_mut().unwrap().appearance.titanium_gm = Some(1);
    let changes = cast(&mut world, 20, 14);
    let [Notice::OtherCastBegan(begin)] = changes.notices.as_slice() else {
        panic!("missing GM-observed cast");
    };
    assert_eq!(begin.gm_spell.as_deref(), Some("Test spell"));
    for dialect in [crate::GameDialect::EqMac, crate::GameDialect::Rof2] {
        world.carry_as(dialect);
        assert_eq!(cast(&mut world, 20, 14).notices, Vec::<Notice>::new());
    }
}
