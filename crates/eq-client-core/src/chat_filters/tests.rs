use super::*;

#[test]
fn titanium_hides_the_song_stop_line_only_while_bard_songs_is_hidden() {
    // The program's test is filter 9's value 1 (read R49-21), its last
    // option (read R49-48 e).
    let stopped = crate::world::Notice::SongStopped {
        spell_id: 42,
        string_id: 0x318f,
    };
    let mut filters = ChatFilters::default();
    for (mode, hidden) in [
        (FilterMode::Show, false),
        (FilterMode::MineOnly, false),
        (FilterMode::GroupOnly, false),
        (FilterMode::Hide, true),
    ] {
        filters.set(FilterCategory::BardSongs, mode);
        assert_eq!(
            hidden_locally(&filters, GameDialect::Titanium, &stopped),
            hidden,
            "{mode:?}"
        );
        // The unread programs hide nothing here.
        assert!(!hidden_locally(&filters, GameDialect::EqMac, &stopped));
    }
}

#[test]
fn titanium_hides_a_bards_own_interruption_as_the_song_stop_line() {
    // OP_InterruptCast's print tail (0x45e233, read R49-51) tests filter
    // 9 as the song stop does for the player a Bard (values R49-48 e).
    use crate::world::InterruptPrint;
    let line = |print| crate::world::Notice::CastInterrupted {
        string_id: 0x318e,
        print,
    };
    let mut filters = ChatFilters::default();
    for (mode, hidden) in [
        (FilterMode::Show, false),
        (FilterMode::MineOnly, false),
        (FilterMode::GroupOnly, false),
        (FilterMode::Hide, true),
    ] {
        filters.set(FilterCategory::BardSongs, mode);
        assert_eq!(
            hidden_locally(
                &filters,
                GameDialect::Titanium,
                &line(InterruptPrint::TitaniumBard)
            ),
            hidden,
            "{mode:?}"
        );
        // Another class's own line always shows (R49-51b).
        assert!(!hidden_locally(
            &filters,
            GameDialect::Titanium,
            &line(InterruptPrint::Titanium)
        ));
        assert!(!hidden_locally(
            &filters,
            GameDialect::EqMac,
            &line(InterruptPrint::TitaniumBard)
        ));
    }
}

#[test]
fn titanium_filters_another_casters_interruption_by_who_they_are() {
    // OP_InterruptCast's print tail (0x45e233, read R49-51b) by option,
    // from read R49-48 e's values: a group member's shows at show all
    // and group only, anyone else's at show all only.
    use crate::world::{InterruptPrint, Notice, OtherCaster};
    let line = |caster| Notice::OtherCastInterrupted {
        string_id: 0x318e,
        caster: "Examplar".into(),
        print: InterruptPrint::TitaniumOther(caster),
    };
    let shown = |category: FilterCategory, caster| {
        category
            .modes(GameDialect::Titanium)
            .into_iter()
            .filter(|mode| {
                let mut filters = ChatFilters::default();
                filters.set(category, *mode);
                !hidden_locally(&filters, GameDialect::Titanium, &line(caster))
            })
            .collect::<Vec<_>>()
    };
    let (show, group) = (FilterMode::Show, FilterMode::GroupOnly);
    let bards = FilterCategory::BardSongs;
    let players = FilterCategory::PcSpells;
    assert_eq!(
        shown(bards, OtherCaster::Bard { grouped: true }),
        [show, group]
    );
    assert_eq!(shown(bards, OtherCaster::Bard { grouped: false }), [show]);
    assert_eq!(
        shown(players, OtherCaster::Player { grouped: true }),
        [show, group]
    );
    assert_eq!(
        shown(players, OtherCaster::Player { grouped: false }),
        [show]
    );
    assert_eq!(shown(FilterCategory::NpcSpells, OtherCaster::Npc), [show]);
    // Each caster answers to their own row only.
    assert_eq!(
        shown(players, OtherCaster::Bard { grouped: false }).len(),
        players.modes(GameDialect::Titanium).len()
    );
    assert_eq!(
        shown(bards, OtherCaster::Npc).len(),
        bards.modes(GameDialect::Titanium).len()
    );
    // A spawn this client doesn't know, and the unread programs, show.
    let mut hidden = ChatFilters::default();
    for category in [bards, players, FilterCategory::NpcSpells] {
        hidden.set(category, FilterMode::Hide);
    }
    assert!(!hidden_locally(
        &hidden,
        GameDialect::Titanium,
        &line(OtherCaster::Unknown)
    ));
    assert!(!hidden_locally(
        &hidden,
        GameDialect::EqMac,
        &line(OtherCaster::Npc)
    ));
}

#[test]
fn titanium_hides_attacks_that_miss_the_player_while_missed_me_is_hidden() {
    use crate::combat::{Damage, DamageOutcome, SPELL_DAMAGE_KIND};
    use crate::world::Notice;
    let notice = |source_id, target_id, kind, outcome| Notice::Damage {
        generation: GameDialect::Titanium,
        damage: Damage {
            target_id,
            source_id,
            kind,
            spell_id: None,
            outcome,
            push: None,
        },
        own_id: 5,
        own_pet: false,
        reflexive: None,
        source: None,
        target: None,
    };
    let mut hidden = ChatFilters::default();
    hidden.set(FilterCategory::MissedMe, FilterMode::Hide);
    let shown = ChatFilters::default();
    for outcome in [
        DamageOutcome::Miss,
        DamageOutcome::Block,
        DamageOutcome::Parry,
        DamageOutcome::Riposte,
        DamageOutcome::Dodge,
        DamageOutcome::Invulnerable,
        DamageOutcome::Rune,
    ] {
        let missed = notice(9, 5, 1, outcome);
        assert!(
            hidden_locally(&hidden, GameDialect::Titanium, &missed),
            "{outcome:?}"
        );
        assert!(
            !hidden_locally(&shown, GameDialect::Titanium, &missed),
            "{outcome:?}"
        );
        // Unread programs hide nothing.
        assert!(!hidden_locally(&hidden, GameDialect::EqMac, &missed));
        assert!(!hidden_locally(&hidden, GameDialect::Rof2, &missed));
        // The player's own misses, and spells, are another row's.
        assert!(!hidden_locally(
            &hidden,
            GameDialect::Titanium,
            &notice(5, 9, 1, outcome)
        ));
        assert!(!hidden_locally(
            &hidden,
            GameDialect::Titanium,
            &notice(9, 5, SPELL_DAMAGE_KIND, outcome)
        ));
    }
    // A hit on the player always shows.
    assert!(!hidden_locally(
        &hidden,
        GameDialect::Titanium,
        &notice(9, 5, 1, DamageOutcome::Hit(4))
    ));
    assert!(!hidden_locally(
        &hidden,
        GameDialect::Titanium,
        &Notice::ItemRefused
    ));
}

#[test]
fn the_default_is_the_tables() {
    for dialect in [GameDialect::Titanium, GameDialect::EqMac] {
        assert_eq!(
            ChatFilters::default().for_session(dialect),
            ServerFilters::default()
        );
    }
    let text = ChatFilters::default().text();
    assert!(text.starts_with("Channel00 = 1\n"));
    assert!(text.contains("BadWord = 0\n"));
    assert!(text.contains("PCSpells = 0\n"));
    assert!(text.contains("Channel09 = 1\n"));
    assert!(text.ends_with("SwarmPetDeath = 0\n"));
    assert_eq!(text.lines().count(), 28);
}

#[test]
fn filters_keep_the_originals_keys_and_indices() {
    let mut filters = ChatFilters::default();
    filters.set(FilterCategory::Ooc, FilterMode::Hide);
    filters.set(FilterCategory::BardSongs, FilterMode::GroupOnly);
    filters.set(FilterCategory::BadWords, FilterMode::Show);
    filters.set(FilterCategory::Stuns, FilterMode::Hide);
    let text = filters.text();
    assert!(text.contains("Channel05 = 0\n"));
    assert!(text.contains("BardSongs = 2\n"));
    assert!(text.contains("BadWord = 1\n"));
    assert!(text.contains("Stun = 1\n"));
    let mut read = ChatFilters::default();
    for line in text.lines() {
        let (key, value) = line.split_once('=').unwrap();
        assert!(read.read(key.trim(), value));
    }
    assert_eq!(read, filters);
}

#[test]
fn an_index_outside_the_choices_gives_the_rows_default() {
    let mut bad = ChatFilters::default();
    bad.set(FilterCategory::Shouts, FilterMode::Hide);
    assert!(bad.read("Channel03", "7"));
    assert!(bad.read("CriticalMelee", "-1"));
    assert!(bad.read("BadWord", "loud"));
    assert!(!bad.read("filter_ooc", "hide"));
    assert!(!bad.read("show_helm", "true"));
    assert_eq!(bad, ChatFilters::default());
}

#[test]
fn each_generation_lists_its_rows_in_the_programs_order() {
    let titanium = ChatFilters::kinds(GameDialect::Titanium);
    // 28 kinds, less swarm pets' deaths, which has no row.
    assert_eq!(titanium.len(), 27);
    assert_eq!(titanium[0].0, FilterCategory::GuildChat);
    assert_eq!(titanium[6].0, FilterCategory::BadWords);
    assert_eq!(titanium[26].0, FilterCategory::Stuns);
    assert_eq!(
        titanium[9].1,
        [
            FilterMode::Show,
            FilterMode::MineOnly,
            FilterMode::GroupOnly,
            FilterMode::Hide
        ]
    );
    let eqmac = ChatFilters::kinds(GameDialect::EqMac);
    assert_eq!(eqmac.len(), 16);
    assert!(
        !eqmac
            .iter()
            .any(|(category, _)| *category == FilterCategory::DamageOverTime)
    );
    assert_eq!(ChatFilters::kinds(GameDialect::Rof2), Vec::new());
    let mut filters = ChatFilters::default();
    let mut seen = Vec::new();
    for _ in 0..4 {
        let next = filters
            .next(FilterCategory::BardSongs, GameDialect::Titanium)
            .unwrap();
        filters.set(FilterCategory::BardSongs, next);
        seen.push(next);
    }
    assert_eq!(
        seen,
        [
            FilterMode::MineOnly,
            FilterMode::GroupOnly,
            FilterMode::Hide,
            FilterMode::Show
        ]
    );
    assert_eq!(
        filters.next(FilterCategory::DamageOverTime, GameDialect::EqMac),
        None
    );
    // A channel row steps from its default, shown, to hidden.
    assert_eq!(
        ChatFilters::default().next(FilterCategory::Ooc, GameDialect::Titanium),
        Some(FilterMode::Hide)
    );
}

#[test]
fn every_mac_era_mode_is_one_of_the_rows_choices_so_it_saves_as_itself() {
    // The file keeps a mode as its place among the Titanium choices, so
    // a Mac-era page's mode must be one of them (reviewer M1).
    for category in FilterCategory::ALL {
        for mode in category.modes(GameDialect::EqMac) {
            assert!(choices(category).contains(&mode), "{category:?} {mode:?}");
            let mut filters = ChatFilters::default();
            filters.set(category, mode);
            let mut read = ChatFilters::default();
            for line in filters.text().lines() {
                let (key, value) = line.split_once('=').unwrap();
                read.read(key.trim(), value);
            }
            assert_eq!(read.get(category), mode, "{category:?}");
        }
    }
}

#[test]
fn a_mode_a_generation_cannot_say_goes_to_its_default_for_the_session() {
    let mut filters = ChatFilters::default();
    filters.set(FilterCategory::DamageOverTime, FilterMode::Hide);
    filters.set(FilterCategory::Shouts, FilterMode::Hide);
    let eqmac = filters.for_session(GameDialect::EqMac);
    assert_eq!(eqmac.get(FilterCategory::Shouts), FilterMode::Hide);
    assert!(eqmac.check(GameDialect::EqMac).is_ok());
    assert!(
        filters
            .for_session(GameDialect::Titanium)
            .check(GameDialect::Titanium)
            .is_ok()
    );
}
#[test]
fn native_spell_impact_filters_follow_the_main_buffer_role_table() {
    use crate::world::{Notice, SpellImpactFilter, SpellImpactLine};
    use FilterCategory::{BardSongs, NpcSpells, PcSpells};
    use FilterMode::{GroupOnly, Hide, MineOnly, Show};
    let notice = |filter| Notice::SpellImpact {
        line: SpellImpactLine::Other {
            target: "Target".into(),
            text: " synthetic impact".into(),
        },
        filter,
        message_type: Some(0x108),
    };
    let cases: [(SpellImpactFilter, FilterCategory, &[FilterMode]); 5] = [
        (
            SpellImpactFilter::OwnBard,
            BardSongs,
            &[Show, MineOnly, GroupOnly],
        ),
        (SpellImpactFilter::Bard, BardSongs, &[Show, GroupOnly]),
        (SpellImpactFilter::Grouped, PcSpells, &[Show, GroupOnly]),
        (SpellImpactFilter::Player, PcSpells, &[Show]),
        (SpellImpactFilter::Npc, NpcSpells, &[Show]),
    ];
    for (role, category, allowed) in cases {
        for mode in category.modes(GameDialect::Titanium) {
            let mut filters = ChatFilters::default();
            filters.set(category, mode);
            assert_eq!(
                !hidden_locally(&filters, GameDialect::Titanium, &notice(role)),
                allowed.contains(&mode),
                "{role:?} {mode:?}"
            );
        }
    }
    let mut hidden = ChatFilters::default();
    for category in [BardSongs, PcSpells, NpcSpells] {
        hidden.set(category, Hide);
    }
    assert!(!hidden_locally(
        &hidden,
        GameDialect::Titanium,
        &notice(SpellImpactFilter::Own)
    ));
    let server = Notice::ServerString {
        id: 9073,
        arguments: Vec::new(),
        message_type: Some(283),
    };
    assert!(!hidden_locally(&hidden, GameDialect::Titanium, &server));
}
