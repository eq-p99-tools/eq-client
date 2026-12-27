use super::*;
use crate::{
    GameDialect,
    combat::{Damage, DamageOutcome, SPELL_DAMAGE_KIND},
};

#[derive(Clone, Copy)]
struct Catalog {
    known: bool,
    on_you: Option<&'static str>,
    on_other: Option<&'static str>,
    target: Option<u32>,
    discipline: Option<bool>,
}
impl Default for Catalog {
    fn default() -> Self {
        Self {
            known: true,
            on_you: Some("synthetic own impact"),
            on_other: Some(" has a synthetic impact."),
            target: Some(5),
            discipline: Some(false),
        }
    }
}
impl SpellCatalog for Catalog {
    fn impact(&self, _: u32) -> Option<SpellImpact<'_>> {
        self.known.then_some(SpellImpact {
            on_you: self.on_you,
            on_other: self.on_other,
            discipline: self.discipline,
        })
    }
    fn timing(&self, _: u32) -> Option<SpellTiming> {
        None
    }
    fn instant_effect(&self, _: u32) -> bool {
        false
    }
    fn target_type(&self, _: u32) -> Option<u32> {
        self.target
    }
    fn feigns(&self, _: u32) -> bool {
        false
    }
}

fn position(x: f32, y: f32, z: f32) -> WorldPosition {
    WorldPosition {
        x,
        y,
        z,
        ..WorldPosition::default()
    }
}

fn fixture() -> ClientWorld {
    let mut world = admitted();
    world.carry_as(GameDialect::Titanium);
    for (id, name, kind) in [
        (5, "a_rat", SpawnKind::Npc),
        (6, "Caster", SpawnKind::Player),
    ] {
        let mut actor = spawn(id);
        actor.name = name.into();
        actor.kind = kind;
        actor.class = Some(1);
        game(&mut world, WorldEvent::Spawns(vec![actor]));
    }
    world
}

fn damage(source_id: u16, target_id: u16, amount: u32) -> Damage {
    Damage {
        source_id,
        target_id,
        kind: SPELL_DAMAGE_KIND,
        spell_id: Some(14),
        outcome: DamageOutcome::Hit(amount),
        push: None,
    }
}

fn receive(world: &mut ClientWorld, record: Damage, catalog: &Catalog) -> Changes {
    let changes = world.apply(
        &WorldUpdate::Game(WorldEvent::Damage(record)),
        Instant::now(),
        catalog,
    );
    assert_eq!(
        changes.damage,
        [record],
        "presentation never changes the numeric input"
    );
    changes
}

fn impact(changes: &Changes) -> (&SpellImpactLine, SpellImpactFilter, Option<u32>) {
    let [
        Notice::SpellImpact {
            line,
            filter,
            message_type,
        },
    ] = changes.notices.as_slice()
    else {
        panic!("expected one native description: {:?}", changes.notices);
    };
    (line, *filter, *message_type)
}

#[test]
fn caster_gets_one_other_description_without_amount_and_server_numeric_text_stays_independent() {
    let mut world = fixture();
    world.zone.spawns.get_mut(&5).unwrap().state.position = position(1000.0, 0.0, 0.0);
    let changes = receive(&mut world, damage(9, 5, 33), &Catalog::default());
    assert_eq!(
        impact(&changes),
        (
            &SpellImpactLine::Other {
                target: "a_rat".into(),
                text: " has a synthetic impact.".into()
            },
            SpellImpactFilter::Own,
            Some(0x108)
        )
    );
    let server = world.apply(
        &WorldUpdate::ServerMessage {
            string_id: 9073,
            arguments: vec!["caster".into(), "target".into(), "33".into()],
            message_type: Some(283),
        },
        Instant::now(),
        &Catalog::default(),
    );
    assert!(matches!(
        server.notices.as_slice(),
        [Notice::ServerString {
            id: 9073,
            message_type: Some(283),
            ..
        }]
    ));
}

#[test]
fn target_gets_one_own_description_with_each_positive_amount_and_plain_text_at_zero() {
    let mut world = fixture();
    world.zone.spawns.get_mut(&6).unwrap().state.position = position(1000.0, 0.0, 0.0);
    for amount in [1, 2, 33] {
        let changes = receive(&mut world, damage(6, 9, amount), &Catalog::default());
        assert_eq!(
            impact(&changes).0,
            &SpellImpactLine::Own {
                text: "synthetic own impact".into(),
                amount: Some(amount)
            }
        );
    }
    let mut landed = damage(6, 9, 0);
    landed.outcome = DamageOutcome::Landed;
    let changes = receive(&mut world, landed, &Catalog::default());
    assert_eq!(
        impact(&changes).0,
        &SpellImpactLine::Own {
            text: "synthetic own impact".into(),
            amount: None
        }
    );
}

#[test]
fn bystander_range_uses_target_taxicab_distance_with_inclusive_75_and_role_bypasses() {
    let mut world = fixture();
    for (source, target, shown) in [
        (position(1000.0, 0.0, 0.0), position(25.0, 25.0, 25.0), true),
        (position(0.0, 0.0, 0.0), position(50.0, 50.0, 0.0), false),
        (
            position(0.0, 0.0, 0.0),
            position(25.0, 25.0, f32::from_bits(25.0_f32.to_bits() + 1)),
            false,
        ),
        (position(1000.0, 0.0, 0.0), position(75.0, 0.0, 0.0), true),
        (position(0.0, 0.0, 0.0), position(75.001, 0.0, 0.0), false),
        (position(0.0, 0.0, 0.0), position(0.0, 0.0, 75.0), true),
        (position(0.0, 0.0, 0.0), position(0.0, 0.0, 75.001), false),
    ] {
        world.zone.spawns.get_mut(&6).unwrap().state.position = source;
        world.zone.spawns.get_mut(&5).unwrap().state.position = target;
        let changes = receive(&mut world, damage(6, 5, 2), &Catalog::default());
        assert_eq!(
            !changes.notices.is_empty(),
            shown,
            "source={source:?} target={target:?}"
        );
    }
}

#[test]
fn missing_spawns_and_missing_catalog_or_fields_do_not_invent_impact_text() {
    for missing in [5, 6] {
        let mut world = fixture();
        world.zone.spawns.remove(&missing);
        assert_eq!(
            receive(&mut world, damage(6, 5, 2), &Catalog::default()).notices,
            [] as [Notice; 0]
        );
    }
    let mut world = fixture();
    for catalog in [
        Catalog {
            known: false,
            ..Catalog::default()
        },
        Catalog {
            on_other: None,
            ..Catalog::default()
        },
        Catalog {
            on_other: Some(""),
            ..Catalog::default()
        },
    ] {
        assert_eq!(
            receive(&mut world, damage(9, 5, 2), &catalog).notices,
            [] as [Notice; 0]
        );
    }
    assert_eq!(
        receive(
            &mut world,
            damage(6, 9, 2),
            &Catalog {
                on_you: None,
                ..Catalog::default()
            }
        )
        .notices,
        [] as [Notice; 0]
    );
    let empty_target = receive(
        &mut world,
        damage(6, 9, 2),
        &Catalog {
            on_you: Some(""),
            ..Catalog::default()
        },
    );
    assert_eq!(
        impact(&empty_target).0,
        &SpellImpactLine::Own {
            text: String::new(),
            amount: Some(2)
        }
    );
    for id in [None, Some(0), Some(10_000), Some(u16::MAX)] {
        let mut record = damage(9, 5, 2);
        record.spell_id = id;
        assert_eq!(
            receive(&mut world, record, &Catalog::default()).notices,
            [] as [Notice; 0]
        );
    }
}

#[test]
fn native_filter_roles_use_actor_class_and_either_group_endpoint() {
    let mut world = fixture();
    assert_eq!(
        impact(&receive(&mut world, damage(6, 5, 2), &Catalog::default())).1,
        SpellImpactFilter::Player
    );
    world.zone.spawns.get_mut(&6).unwrap().state.kind = SpawnKind::Npc;
    assert_eq!(
        impact(&receive(&mut world, damage(6, 5, 2), &Catalog::default())).1,
        SpellImpactFilter::Npc
    );
    world.zone.spawns.get_mut(&6).unwrap().state.class = Some(8);
    assert_eq!(
        impact(&receive(&mut world, damage(6, 9, 2), &Catalog::default())).1,
        SpellImpactFilter::Bard
    );
    world.player.as_mut().unwrap().class = Some(8);
    assert_eq!(
        impact(&receive(&mut world, damage(9, 5, 2), &Catalog::default())).1,
        SpellImpactFilter::OwnBard
    );
    world.player.as_mut().unwrap().class = Some(1);
    world.zone.spawns.get_mut(&6).unwrap().state.class = Some(1);
    world.zone.spawns.get_mut(&5).unwrap().state.kind = SpawnKind::Player;
    world.groups.list(Group {
        members: vec!["A_RAT".into()],
        ..Group::default()
    });
    assert_eq!(
        impact(&receive(&mut world, damage(6, 5, 2), &Catalog::default())).1,
        SpellImpactFilter::Grouped
    );
    assert_eq!(
        impact(&receive(&mut world, damage(6, 9, 2), &Catalog::default())).1,
        SpellImpactFilter::Own
    );
}

#[test]
fn source_zero_uses_the_known_target_actor_and_unknown_class_is_not_guessed() {
    let mut world = fixture();
    assert_eq!(
        impact(&receive(&mut world, damage(0, 5, 2), &Catalog::default())).1,
        SpellImpactFilter::Npc
    );
    world.zone.spawns.get_mut(&6).unwrap().state.class = None;
    assert_eq!(
        receive(&mut world, damage(6, 5, 2), &Catalog::default()).notices,
        [] as [Notice; 0]
    );
}

#[test]
fn other_dialects_and_ordinary_melee_keep_their_existing_damage_notices() {
    for generation in [GameDialect::EqMac, GameDialect::Rof2] {
        let mut world = fixture();
        world.carry_as(generation);
        assert!(
            matches!(receive(&mut world, damage(9, 5, 2), &Catalog::default()).notices.as_slice(), [Notice::Damage { generation: observed, .. }] if *observed == generation)
        );
    }
    let mut world = fixture();
    let mut record = damage(9, 9, 33);
    record.kind = 4;
    record.spell_id = None;
    for _ in 0..2 {
        assert!(matches!(
            receive(&mut world, record, &Catalog::default())
                .notices
                .as_slice(),
            [Notice::Damage {
                generation: GameDialect::Titanium,
                ..
            }]
        ));
    }
    assert_eq!(
        receive(
            &mut world,
            damage(9, 9, 2),
            &Catalog {
                target: Some(13),
                ..Catalog::default()
            }
        )
        .notices,
        [] as [Notice; 0]
    );
}

#[test]
fn bystander_melee_uses_the_received_target_range_and_own_pet_filters() {
    use crate::chat_filters::{ChatFilters, hidden_locally};
    use eq_network_game::filters::{FilterCategory as Row, FilterMode};
    let mut world = fixture();
    let mut record = damage(6, 5, 3);
    record.kind = 4;
    record.spell_id = None;
    let mut filters = ChatFilters::default();
    for row in [
        Row::OthersHits,
        Row::OthersMisses,
        Row::PetHits,
        Row::PetMisses,
    ] {
        filters.set(row, FilterMode::Show);
    }
    for (owner, target, outcome, row, color) in [
        (None, 5, DamageOutcome::Hit(3), Row::OthersHits, 0x117),
        (Some(18), 5, DamageOutcome::Dodge, Row::OthersMisses, 0x118),
        (Some(9), 5, DamageOutcome::Miss, Row::PetMisses, 0x148),
        (Some(9), 5, DamageOutcome::Hit(3), Row::PetHits, 0x148),
    ] {
        world.zone.spawns.get_mut(&6).unwrap().state.pet_owner = owner;
        record.target_id = target;
        record.outcome = outcome;
        let changes = receive(&mut world, record, &Catalog::default());
        let [line] = changes.notices.as_slice() else {
            panic!("expected one bystander line");
        };
        assert_eq!(line.message_type(), Some(color));
        assert!(!hidden_locally(&filters, GameDialect::Titanium, line));
        let mut hidden = filters;
        hidden.set(row, FilterMode::Hide);
        assert!(hidden_locally(&hidden, GameDialect::Titanium, line));
        assert!(!hidden_locally(&hidden, GameDialect::EqMac, line));
    }
    world.player.as_mut().unwrap().position = position(0.0, 0.0, 0.0);
    for (xyz, expected) in [
        (position(50.0, 0.0, 25.0), 1),
        (position(50.0, 0.0, 26.0), 0),
    ] {
        world.zone.spawns.get_mut(&5).unwrap().state.position = xyz;
        assert_eq!(
            receive(&mut world, record, &Catalog::default())
                .notices
                .len(),
            expected
        );
    }
    world.carry_as(GameDialect::EqMac);
    world.zone.spawns.get_mut(&5).unwrap().state.position = WorldPosition::default();
    assert_eq!(
        receive(&mut world, record, &Catalog::default()).notices,
        [] as [Notice; 0]
    );
}

#[test]
fn bystander_hazards_use_their_own_lines_and_only_shield_and_elemental_kinds_check_damage_shields()
{
    use crate::chat_filters::{ChatFilters, hidden_locally};
    use eq_network_game::filters::{FilterCategory, FilterMode};
    let mut world = fixture();
    let mut hidden = ChatFilters::default();
    hidden.set(FilterCategory::DamageShields, FilterMode::Hide);
    for (kind, id, color, hides) in [
        (0xfa, 0x2f64, 0x149, true),
        (0xfb, 0x2f62, 0x117, false),
        (0xfc, 0x2f57, 0x117, false),
        (0xfd, 0x2f58, 0x117, false),
    ] {
        let mut record = damage(0, 6, 1);
        record.kind = kind;
        let changes = receive(&mut world, record, &Catalog::default());
        let [line] = changes.notices.as_slice() else {
            panic!("expected hazard line");
        };
        assert_eq!(
            line,
            &Notice::OtherHazard {
                kind,
                line: id,
                color,
                target: "Caster".into()
            }
        );
        assert_eq!(hidden_locally(&hidden, GameDialect::Titanium, line), hides);
    }
    assert_eq!(world.drowning_records(), 0);
}

#[test]
fn bystander_group_member_and_attacking_npc_have_independent_received_rows() {
    let mut world = fixture();
    world.groups.list(Group {
        members: vec!["Caster".into()],
        ..Group::default()
    });
    for (source, target) in [(6, 5), (5, 6)] {
        let mut record = damage(source, target, 3);
        record.kind = 4;
        let shown = receive(&mut world, record, &Catalog::default());
        assert!(matches!(
            shown.notices.as_slice(),
            [Notice::Damage {
                source: Some(_),
                target: Some(_),
                ..
            }]
        ));
    }
    let mut record = damage(6, 6, 3);
    record.kind = 4;
    for (gender, word) in [(0, 12188), (1, 12189), (2, 12190)] {
        world.zone.spawns.get_mut(&6).unwrap().state.gender = gender;
        let shown = receive(&mut world, record, &Catalog::default());
        assert!(
            matches!(shown.notices.as_slice(), [Notice::Damage { reflexive: Some(actual), .. }] if *actual == word)
        );
    }
    record.source_id = 5;
    record.target_id = 5;
    assert_eq!(
        receive(&mut world, record, &Catalog::default()).notices,
        [] as [Notice; 0]
    );
    record.target_id = 6;
    world.zone.spawns.get_mut(&6).unwrap().state.class = Some(62);
    record.outcome = DamageOutcome::Hit(1_000_001);
    assert_eq!(
        receive(&mut world, record, &Catalog::default()).notices,
        [] as [Notice; 0]
    );
    record.outcome = DamageOutcome::Hit(1_000_000);
    assert_eq!(
        receive(&mut world, record, &Catalog::default())
            .notices
            .len(),
        1
    );
}

// Drive the real Titanium decoder and the ordinary world reducer together.
fn fatal_hit(world: &mut ClientWorld, source: u16, target: u16, kind: u8) -> Changes {
    let mut body = [0u8; 32];
    body[..2].copy_from_slice(&target.to_le_bytes());
    body[4..6].copy_from_slice(&source.to_le_bytes());
    body[16] = 14;
    body[20] = kind;
    body[24] = 3;
    let mut event = eq_network_game::world::titanium_update(0x6160, &body)
        .unwrap()
        .unwrap();
    let WorldEvent::Death(death) = &mut event else {
        panic!("expected death");
    };
    death.corpse_name = Some("a_corpse".into());
    let result = world.apply(
        &WorldUpdate::Game(event),
        Instant::now(),
        &Catalog::default(),
    );
    assert_eq!(result.damage, [] as [Damage; 0]);
    assert!(!result.ignored());
    result
}

#[test]
fn fatal_hit_names_the_living_target_before_slain_even_after_an_equal_hit() {
    let mut world = fixture();
    world.zone.spawns.get_mut(&5).unwrap().state.position = position(400.0, 0.0, 0.0);
    let mut hit = damage(9, 5, 3);
    hit.kind = 4;
    hit.spell_id = None;
    let previous = receive(&mut world, hit, &Catalog::default());
    let result = fatal_hit(&mut world, 9, 5, 4);
    assert_eq!(result.kills, [5]);
    assert_eq!(world.zone.name(5).as_deref(), Some("a_corpse"));
    let [line @ Notice::Damage { target, .. }, Notice::Slain { .. }] = result.notices.as_slice()
    else {
        panic!("wanted hit then death: {:?}", result.notices);
    };
    assert_eq!(target.as_deref(), Some("a_rat"));
    assert_eq!(previous.notices, std::slice::from_ref(line));
}

#[test]
fn fatal_hit_bystanders_use_horizontal_victim_range_for_melee_and_spells() {
    for (at, shown) in [
        (position(30.0, 40.0, 900.0), true),
        (position(50.01, 0.0, 0.0), false),
    ] {
        for kind in [4, SPELL_DAMAGE_KIND] {
            let mut world = fixture();
            world.player.as_mut().unwrap().position = WorldPosition::default();
            world.zone.spawns.get_mut(&5).unwrap().state.position = at;
            let source = &mut world.zone.spawns.get_mut(&6).unwrap().state;
            source.position = position(500.0, 0.0, 0.0);
            source.pet_owner = Some(9);
            let result = fatal_hit(&mut world, 6, 5, kind);
            if !shown {
                assert!(matches!(result.notices.as_slice(), [Notice::Slain { .. }]));
            } else if kind == SPELL_DAMAGE_KIND {
                assert!(matches!(result.notices.as_slice(), [
                    Notice::SpellImpact { line: SpellImpactLine::Other { target, .. }, .. },
                    Notice::Slain { .. }
                ] if target == "a_rat"));
            } else {
                assert!(matches!(
                    result.notices.as_slice(),
                    [Notice::Damage { own_pet: true, .. }, Notice::Slain { .. }]
                ));
            }
        }
    }
}

#[test]
fn fatal_hit_keeps_own_spell_words_before_reset_and_skips_an_unknown_victim() {
    let mut world = fixture();
    assert_eq!(fatal_hit(&mut world, 9, 77, 4).notices, [] as [Notice; 0]);
    world.zone.spawns.get_mut(&6).unwrap().state.position = position(400.0, 0.0, 0.0);
    let own = fatal_hit(&mut world, 6, 9, SPELL_DAMAGE_KIND);
    assert!(matches!(
        own.notices.as_slice(),
        [
            Notice::SpellImpact {
                line: SpellImpactLine::Own {
                    amount: Some(3),
                    ..
                },
                ..
            },
            Notice::Slain { .. },
            ..
        ]
    ));
    assert!(world.dying.dead());
}

#[test]
fn fatal_drowning_shows_the_record_without_spending_air_twice() {
    let mut world = fixture();
    let mut tick = damage(0, 9, 3);
    tick.kind = 251;
    let first = receive(&mut world, tick, &Catalog::default());
    assert_eq!(world.drowning_records(), 1);
    let result = fatal_hit(&mut world, 0, 9, 251);
    assert!(matches!(
        result.notices.as_slice(),
        [
            Notice::EnvironmentalDamage {
                reported: None,
                record: Some((0x2f60, 0x10a))
            },
            Notice::Slain { .. },
            ..
        ]
    ));
    assert_eq!(first.notices, result.notices[..1]);
    assert_eq!(world.drowning_records(), 1);
    assert!(world.dying.dead());
}

#[test]
fn a_missing_attacker_does_not_turn_into_an_environmental_death_for_bystanders() {
    for (source, shown) in [(0, true), (77, false)] {
        let mut world = fixture();
        world.player.as_mut().unwrap().position = WorldPosition::default();
        world.zone.spawns.get_mut(&5).unwrap().state.position = WorldPosition::default();
        let result = fatal_hit(&mut world, source, 5, 250);
        if shown {
            assert!(matches!(result.notices.as_slice(), [
                Notice::OtherHazard { kind:250, target, .. },
                Notice::Slain { .. }
            ] if target == "a_rat"));
        } else {
            assert!(matches!(result.notices.as_slice(), [Notice::Slain { .. }]));
        }
    }
}
