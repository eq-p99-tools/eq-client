//! The script language's fields, read from what the player's windows show.

use eq_client_core::world::ClientWorld;

use super::language::{Coin, Field, Observe, TimePart, Value};

/// What the player's windows draw on: the world, the installation's spell
/// names and linked timers, the installed client's clock and the moment.
pub(in crate::script) struct Sight<'a> {
    pub world: &'a ClientWorld,
    pub spells: Option<&'a crate::spellbook::SpellNames>,
    pub clock: eq_client_assets::clock::ClientClock,
    pub now: std::time::Instant,
    /// The chat window's history, for the tells it shows.
    pub chat: Option<&'a crate::chat::ChatState>,
    /// The Options window's Filters page, for the mode each row shows.
    pub filters: Option<&'a eq_client_core::chat_filters::ChatFilters>,
    /// Local controller status from its last input frame, never server outcomes.
    pub motion: Option<&'a crate::motion::Controls>,
}

impl Observe for Sight<'_> {
    fn read(&self, field: Field) -> Value {
        let sight = self;
        let world = sight.world;
        if !matches!(
            field,
            Field::Ready
                | Field::MeleeState
                | Field::MeleeReason
                | Field::MeleeFacing
                | Field::MeleeProposed
        ) && !world.in_world()
        {
            return if world.session_id().is_some() {
                Value::Stale
            } else {
                Value::Unknown
            };
        }
        let number = |value: Option<i64>| value.map_or(Value::Unknown, Value::Int);
        let vitals = world.vitals();
        match field {
            Field::MeleeState => sight.motion.map_or(Value::Unknown, |motion| {
                Value::Text(motion.melee_status().0.into())
            }),
            Field::MeleeReason => sight.motion.map_or(Value::Unknown, |motion| {
                Value::Text(motion.melee_status().1.into())
            }),
            Field::MeleeFacing => sight.motion.map_or(Value::Unknown, |motion| {
                Value::Text(motion.melee_facing_owner().into())
            }),
            Field::MeleeProposed => sight.motion.map_or(Value::Unknown, |motion| {
                Value::Bool(motion.melee_proposed())
            }),
            Field::MeleeAdmission => sight
                .motion
                .and_then(crate::motion::Controls::melee_admission)
                .map_or(Value::Unknown, |id| Value::Text(id.to_string().into())),
            Field::MeleeTarget => number(
                sight
                    .motion
                    .and_then(|motion| motion.melee_status().2)
                    .map(i64::from),
            ),
            Field::Ready => Value::Bool(world.in_world()),
            Field::Zone if world.zone().is_empty() => Value::Unknown,
            Field::Zone => Value::Text(world.zone().into()),
            Field::Level => number(world.player().map(|player| i64::from(player.level))),
            Field::ReportedHp => number(vitals.reported_hp.map(|hp| i64::from(hp.current))),
            Field::ReportedHpMax => number(vitals.reported_hp.map(|hp| i64::from(hp.maximum))),
            Field::Mana => number(vitals.mana.map(i64::from)),
            Field::Endurance => number(vitals.endurance.map(i64::from)),
            Field::TargetSelected
            | Field::TargetName
            | Field::TargetHpPercent
            | Field::TargetCon
            | Field::TargetKind => target(field, world),
            Field::PetPresent | Field::PetName | Field::PetHpPercent => pet(field, world),
            Field::HpPercent
            | Field::Posture
            | Field::Casting
            | Field::Stunned
            | Field::LocX
            | Field::LocY
            | Field::LocZ
            | Field::ExpPercent
            | Field::Coin(_) => player(field, world),
            Field::GemSpell(_) | Field::GemReady(_) => gem_of(field, sight),
            Field::Time(part) => time(part, sight),
            Field::GroupPresent
            | Field::GroupCount
            | Field::GroupName(_)
            | Field::GroupHpPercent(_) => group(field, world),
            Field::BuffCount | Field::BuffSpell(_) => buff_of(field, sight),
            Field::LastTell | Field::LastTellFrom => tell(field, sight),
            Field::Filter(category) => filter_mode(category, sight),
        }
    }
}

/// A gem as the gem bar shows it: its spell's name, unknown when empty,
/// and whether it is lit, which is the gem bar's own rule: nothing being
/// cast or awaiting the server, and the spell's reuse and any linked
/// timer run out. An empty gem is never ready.
fn gem_of(field: Field, sight: &Sight) -> Value {
    let (Field::GemSpell(gem) | Field::GemReady(gem)) = field else {
        return Value::Unknown;
    };
    let spell = sight.world.gems().get(usize::from(gem)).copied().flatten();
    if matches!(field, Field::GemSpell(_)) {
        return match (spell, sight.spells) {
            (Some(spell), Some(names)) => Value::Text(names.label(spell).into()),
            _ => Value::Unknown,
        };
    }
    let casting = sight.world.casting();
    let Some(spell) = spell else {
        return Value::Bool(false);
    };
    if casting.cast.is_some() || casting.pending.is_some() || sight.world.book_request_pending() {
        return Value::Bool(false);
    }
    let linked = sight.spells.and_then(|names| names.linked_timer(spell));
    casting
        .gem_wait(gem, spell, linked, sight.now)
        .map_or(Value::Unknown, |wait| Value::Bool(wait.is_zero()))
}

/// The time in Norrath as `/time` tells it: the hour as the installed
/// client names it, from 0 for 12 AM to 23 for 11 PM, then the minute, day,
/// month and year. Unknown before the server gives the time, and in a zone
/// where the client says the time can't be told.
fn time(part: TimePart, sight: &Sight) -> Value {
    let timeless = eq_client_core::zones::number(sight.world.zone())
        .and_then(|zone| sight.clock.timeless(zone))
        .is_some();
    let Some(time) = sight.world.game_time(sight.now).filter(|_| !timeless) else {
        return Value::Unknown;
    };
    Value::Int(match part {
        TimePart::Hour => i64::from(sight.clock.shown_hour(time.hour)),
        TimePart::Minute => i64::from(time.minute),
        TimePart::Day => i64::from(time.day),
        TimePart::Month => i64::from(time.month),
        TimePart::Year => i64::from(time.year),
    })
}

/// The group window: whether the player is in a group, how many others
/// it holds, and each other's name and health, unknown while they are
/// out of view.
fn group(field: Field, world: &ClientWorld) -> Value {
    let group = world.group();
    match field {
        Field::GroupPresent => Value::Bool(group.is_some()),
        Field::GroupCount => Value::Int(group.map_or(0, |group| {
            i64::try_from(group.members.len()).unwrap_or(i64::MAX)
        })),
        Field::GroupName(place) => world
            .group_place(usize::from(place))
            .map_or(Value::Unknown, |name| Value::Text(name.into())),
        Field::GroupHpPercent(place) => world
            .group_health(usize::from(place))
            .map_or(Value::Unknown, |percent| Value::Int(i64::from(percent))),
        _ => Value::Unknown,
    }
}

/// The effects window: how many icons it draws, and each one's spell in
/// the order it draws them. Unknown before the server lists them.
fn buff_of(field: Field, sight: &Sight) -> Value {
    let tracker = sight.world.buffs();
    let Some(slots) = tracker.slots() else {
        return Value::Unknown;
    };
    let (slotted, unslotted) = crate::buffs::drawn_order(slots, tracker);
    let spells = slotted
        .iter()
        .filter_map(|(slot, modelled)| {
            modelled
                .map(u32::from)
                .or_else(|| slots.get(slot).map(|buff| buff.spell_id))
        })
        .chain(unslotted.iter().map(|spell| u32::from(*spell)));
    match field {
        Field::BuffSpell(place) => match (spells.clone().nth(usize::from(place)), sight.spells) {
            (Some(spell), Some(names)) => Value::Text(names.label(spell).into()),
            _ => Value::Unknown,
        },
        _ => Value::Int(i64::try_from(spells.count()).unwrap_or(i64::MAX)),
    }
}

/// The last tell the chat window shows, and who sent it; unknown before
/// one arrives.
fn tell(field: Field, sight: &Sight) -> Value {
    let Some(chat) = sight.chat else {
        return Value::Unknown;
    };
    let lines = chat.history.lines(eq_client_core::chat::ChatTab::All);
    let last = lines.iter().rev().find_map(|(_, line)| {
        (line.channel == eq_client_core::chat::ChannelName::Tell
            && line.source == eq_client_core::chat::Source::Server)
            .then_some(line)
            .zip(line.sender.as_deref().filter(|sender| !sender.is_empty()))
    });
    match (field, last) {
        (Field::LastTell, Some((line, _))) => Value::Text(line.message.text.as_str().into()),
        (_, Some((_, sender))) => Value::Text(sender.into()),
        _ => Value::Unknown,
    }
}

/// The player's own fields, as the HUD and windows show them.
fn player(field: Field, world: &ClientWorld) -> Value {
    use eq_client_core::money::CoinPlace;
    let number = |value: Option<i64>| value.map_or(Value::Unknown, Value::Int);
    let Some(player) = world.player() else {
        return Value::Unknown;
    };
    let id = player.spawn_id;
    // `/loc` shows each to two places; a script reads the nearest whole
    // number, never more than the line gives.
    #[expect(
        clippy::cast_possible_truncation,
        reason = "a zone's coordinates are far inside i64"
    )]
    let loc = |value: f32| Value::Int(value.round() as i64);
    match field {
        Field::HpPercent => number(world.health(id).map(i64::from)),
        Field::Posture => world.posture(id).map_or(Value::Unknown, |posture| {
            posture_word(posture).map_or(Value::Unknown, |word| Value::Text(word.into()))
        }),
        Field::Casting => Value::Bool(world.casting_of(id).is_some()),
        Field::Stunned => Value::Bool(world.is_stunned()),
        Field::LocX => loc(player.position.x),
        Field::LocY => loc(player.position.y),
        Field::LocZ => loc(player.position.z),
        // The experience bar's fill, in whole percent, rounded down.
        #[expect(
            clippy::cast_possible_truncation,
            reason = "a ratio from 0 to 1 times 100"
        )]
        Field::ExpPercent => number(
            world
                .vitals()
                .experience_ratio()
                .map(|ratio| (ratio.clamp(0.0, 1.0) * 100.0).floor() as i64),
        ),
        Field::Coin(coin) => number(world.coins_in(CoinPlace::Purse).map(|coins| {
            i64::from(match coin {
                Coin::Platinum => coins.platinum,
                Coin::Gold => coins.gold,
                Coin::Silver => coins.silver,
                Coin::Copper => coins.copper,
            })
        })),
        _ => Value::Unknown,
    }
}

/// The pet window's fields. No pet is `pet.present` false; its name and
/// health are then unknown.
fn pet(field: Field, world: &ClientWorld) -> Value {
    let pet = world.pet();
    match field {
        Field::PetPresent => Value::Bool(pet.is_some()),
        Field::PetName => pet.map_or(Value::Unknown, |pet| {
            Value::Text(eq_client_core::entities::display_name(&pet.state.name).into())
        }),
        Field::PetHpPercent => pet
            .and_then(|pet| world.health(pet.state.spawn_id))
            .map_or(Value::Unknown, |percent| Value::Int(i64::from(percent))),
        _ => Value::Unknown,
    }
}

fn target(field: Field, world: &ClientWorld) -> Value {
    if world.target_stale() {
        return Value::Stale;
    }
    let Some(intent) = world.target_intent() else {
        return Value::Unknown;
    };
    if field == Field::TargetSelected {
        return Value::Bool(intent.spawn_id.is_some());
    }
    let Some(id) = intent.spawn_id else {
        return Value::Unknown;
    };
    let Some(spawn) = world.spawn(id) else {
        return Value::Unknown;
    };
    match field {
        Field::TargetHpPercent => world
            .health(id)
            .map_or(Value::Unknown, |percent| Value::Int(i64::from(percent))),
        // The color a consider gave, as the target's name shows it; none
        // before the player considers it.
        Field::TargetCon => world
            .consider_color(id)
            .and_then(con_word)
            .map_or(Value::Unknown, |word| Value::Text(word.into())),
        Field::TargetKind => {
            kind_word(spawn.state.kind).map_or(Value::Unknown, |word| Value::Text(word.into()))
        }
        _ => Value::Text(eq_client_core::entities::display_name(&spawn.state.name).into()),
    }
}

/// A Filters page row's mode, as its label says it: `show`, `hide`, `mine`
/// or `group`; unknown where the playing generation's page has no such row.
fn filter_mode(category: eq_client_core::filters::FilterCategory, sight: &Sight) -> Value {
    let Some(filters) = sight.filters else {
        return Value::Unknown;
    };
    if category.modes(sight.world.generation()).is_empty() {
        return Value::Unknown;
    }
    Value::Text(filters.get(category).key().into())
}

/// A posture as a script reads it; none for one the client can't name.
const fn posture_word(posture: eq_client_core::PostureState) -> Option<&'static str> {
    use eq_client_core::PostureState;
    Some(match posture {
        PostureState::Standing => "standing",
        PostureState::Frozen => "frozen",
        PostureState::Looting => "looting",
        PostureState::Sitting => "sitting",
        PostureState::Ducking => "ducking",
        PostureState::Lying => "lying",
        PostureState::Unknown(_) => return None,
    })
}

/// A consider's color as a script reads it.
const fn con_word(color: eq_client_core::combat::ConColor) -> Option<&'static str> {
    use eq_client_core::combat::ConColor;
    Some(match color {
        ConColor::Gray => "gray",
        ConColor::Green => "green",
        ConColor::LightBlue => "light_blue",
        ConColor::Blue => "blue",
        ConColor::White => "white",
        ConColor::Yellow => "yellow",
        ConColor::Red => "red",
        ConColor::Other(_) => return None,
    })
}

/// What a spawn is, as its name's color and the target window tell it.
const fn kind_word(kind: eq_client_core::SpawnKind) -> Option<&'static str> {
    use eq_client_core::SpawnKind;
    Some(match kind {
        SpawnKind::Player => "player",
        SpawnKind::Npc => "npc",
        SpawnKind::PlayerCorpse | SpawnKind::NpcCorpse => "corpse",
        SpawnKind::Unknown(_) => return None,
    })
}

#[cfg(test)]
mod tests {
    use super::{Field, Observe, Sight, Value};
    use crate::online::{OnlineState, testing as session};
    use eq_client_assets::clock::{ClientClock, EQMAC, TITANIUM};
    use eq_client_core::{
        Coins, SpawnKind, WorldEvent,
        combat::{ConColor, Consideration},
        targets::TargetState,
    };
    use eq_client_core::{stamp::Admitted, targets::TargetAnswer};

    const PLAYER: u16 = 7;
    const TARGET: u16 = 42;

    #[test]
    fn p99_script_gem_readiness_matches_the_inclusive_early_start_boundary() {
        use std::time::{Duration, Instant};
        let start = Instant::now();
        let at = start + Duration::from_secs(4);
        let names = crate::hud::p99_tests::names();
        let mut online = crate::hud::p99_tests::admitted(start, &names);
        crate::hud::p99_tests::completed(&mut online, at, &names);
        for (millis, ready) in [(5999, false), (6000, true), (6001, true)] {
            let sight = Sight {
                world: online.world(),
                spells: Some(&names),
                clock: TITANIUM,
                now: at + Duration::from_millis(millis),
                motion: None,
                chat: None,
                filters: None,
            };
            assert_eq!(see(&sight, "gem1.ready"), Value::Bool(ready));
            assert_eq!(see(&sight, "gem2.ready"), Value::Bool(true));
            assert_eq!(see(&sight, "gem3.ready"), Value::Bool(ready));
        }
    }

    /// A field by its name, as the reader gives it.
    fn see(sight: &Sight, name: &str) -> Value {
        sight.read(Field::parse(name).unwrap_or_else(|| panic!("{name} is a field")))
    }

    fn read(online: &OnlineState, name: &str) -> Value {
        read_with(online, name, None, TITANIUM)
    }

    fn read_with(
        online: &OnlineState,
        name: &str,
        spells: Option<&crate::spellbook::SpellNames>,
        clock: ClientClock,
    ) -> Value {
        see(
            &Sight {
                motion: None,
                world: online.world(),
                spells,
                clock,
                now: std::time::Instant::now(),
                chat: None,
                filters: None,
            },
            name,
        )
    }

    fn read_chat(online: &OnlineState, name: &str, chat: &crate::chat::ChatState) -> Value {
        see(
            &Sight {
                motion: None,
                world: online.world(),
                spells: None,
                clock: TITANIUM,
                now: std::time::Instant::now(),
                chat: Some(chat),
                filters: None,
            },
            name,
        )
    }

    fn text(word: &str) -> Value {
        Value::Text(word.into())
    }

    #[test]
    fn melee_queries_are_typed_local_state_and_do_not_invent_an_admission_or_target() {
        let online = OnlineState::new(true);
        let controls = crate::motion::Controls::default();
        let sight = Sight {
            motion: Some(&controls),
            world: online.world(),
            spells: None,
            clock: TITANIUM,
            now: std::time::Instant::now(),
            chat: None,
            filters: None,
        };
        for (name, expected) in [
            ("melee.state", text("disabled")),
            ("melee.reason", text("inactive")),
            ("melee.facing_owner", text("ordinary")),
            ("melee.motion_proposed", Value::Bool(false)),
            ("melee.target_id", Value::Unknown),
            ("melee.admission_id", Value::Unknown),
        ] {
            assert_eq!(see(&sight, name), expected);
        }
        let absent = Sight {
            motion: None,
            ..sight
        };
        assert_eq!(see(&absent, "melee.state"), Value::Unknown);
    }

    #[test]
    fn filter_fields_read_what_the_filters_page_shows() {
        use eq_client_core::filters::{FilterCategory, FilterMode};
        let mut online = OnlineState::new(true);
        session::admit(&mut online, 1, session::player(PLAYER));
        let mut filters = eq_client_core::chat_filters::ChatFilters::default();
        filters.set(FilterCategory::Ooc, FilterMode::Hide);
        filters.set(FilterCategory::BardSongs, FilterMode::GroupOnly);
        let read = |name: &str, filters| {
            see(
                &Sight {
                    motion: None,
                    world: online.world(),
                    spells: None,
                    clock: TITANIUM,
                    now: std::time::Instant::now(),
                    chat: None,
                    filters,
                },
                name,
            )
        };
        assert_eq!(read("filter.ooc", Some(&filters)), text("hide"));
        assert_eq!(read("filter.bard_songs", Some(&filters)), text("group"));
        assert_eq!(read("filter.shouts", Some(&filters)), text("show"));
        // The bad-word filter starts on, as the original's does.
        assert_eq!(read("filter.bad_words", Some(&filters)), text("hide"));
        assert_eq!(read("filter.ooc", None), Value::Unknown);
    }

    #[test]
    fn player_fields_read_what_the_hud_loc_and_purse_show() {
        let mut online = OnlineState::new(true);
        // Before admission each is unknown, as the existing fields are.
        for name in ["player.hp_percent", "player.posture", "player.platinum"] {
            assert_eq!(read(&online, name), Value::Unknown, "{name}");
        }
        let mut player = session::player(PLAYER);
        player.hp_percent = Some(64);
        player.position.x = 12.4;
        player.position.y = -300.6;
        player.position.z = 3.5;
        session::admit(&mut online, 1, player);
        assert_eq!(read(&online, "player.hp_percent"), Value::Int(64));
        assert_eq!(read(&online, "player.loc_x"), Value::Int(12));
        assert_eq!(read(&online, "player.loc_y"), Value::Int(-301));
        assert_eq!(read(&online, "player.loc_z"), Value::Int(4));
        assert_eq!(read(&online, "player.casting"), Value::Bool(false));
        assert_eq!(read(&online, "player.stunned"), Value::Bool(false));
        // No purse or experience reported yet: unknown, never zero.
        assert_eq!(read(&online, "player.gold"), Value::Unknown);
        assert_eq!(read(&online, "player.exp_percent"), Value::Unknown);
        session::news(
            &mut online,
            [
                WorldEvent::Posture {
                    spawn_id: PLAYER,
                    posture: eq_client_core::PostureState::Sitting,
                },
                WorldEvent::Coins(Coins {
                    platinum: 3,
                    gold: 2,
                    silver: 1,
                    copper: 9,
                }),
                WorldEvent::Experience(165),
            ],
        );
        assert_eq!(read(&online, "player.posture"), text("sitting"));
        assert_eq!(read(&online, "player.platinum"), Value::Int(3));
        assert_eq!(read(&online, "player.gold"), Value::Int(2));
        assert_eq!(read(&online, "player.silver"), Value::Int(1));
        assert_eq!(read(&online, "player.copper"), Value::Int(9));
        // 165 of 330 is half the bar.
        assert_eq!(read(&online, "player.exp_percent"), Value::Int(50));
    }

    #[test]
    fn target_fields_read_its_window_and_a_consider() {
        let mut online = OnlineState::new(true);
        session::admit(&mut online, 1, session::player(PLAYER));
        let mut spawn = session::pet(TARGET, 99);
        spawn.kind = SpawnKind::Npc;
        spawn.pet_owner = None;
        session::spawn_entry(&mut online, TARGET, spawn);
        // No target: unknown.
        assert_eq!(read(&online, "target.hp_percent"), Value::Unknown);
        // The server's answer to a selection, as the target window takes it.
        session::news(
            &mut online,
            [WorldEvent::TargetAnswer(Admitted {
                session_id: 1,
                event: TargetAnswer::Changed {
                    request_id: 0,
                    state: TargetState {
                        revision: 1,
                        spawn_id: Some(TARGET),
                        available: true,
                    },
                },
            })],
        );
        session::news(
            &mut online,
            [WorldEvent::HealthPercent {
                spawn_id: TARGET,
                percent: 30,
            }],
        );
        assert_eq!(read(&online, "target.hp_percent"), Value::Int(30));
        assert_eq!(read(&online, "target.kind"), text("npc"));
        // Its con is unknown until the player considers it.
        assert_eq!(read(&online, "target.con"), Value::Unknown);
        session::news(
            &mut online,
            [WorldEvent::Consideration(Consideration {
                target_id: TARGET,
                faction: 5,
                color: ConColor::Red,
                hit_points: None,
            })],
        );
        assert!(matches!(read(&online, "target.con"), Value::Text(_)));
    }

    #[test]
    fn pet_fields_read_the_pet_window() {
        let mut online = OnlineState::new(true);
        session::admit(&mut online, 1, session::player(PLAYER));
        assert_eq!(read(&online, "pet.present"), Value::Bool(false));
        assert_eq!(read(&online, "pet.name"), Value::Unknown);
        assert_eq!(read(&online, "pet.hp_percent"), Value::Unknown);
        session::spawn_entry(&mut online, TARGET, session::pet(TARGET, PLAYER));
        session::news(
            &mut online,
            [WorldEvent::HealthPercent {
                spawn_id: TARGET,
                percent: 80,
            }],
        );
        assert_eq!(read(&online, "pet.present"), Value::Bool(true));
        assert!(matches!(read(&online, "pet.name"), Value::Text(_)));
        assert_eq!(read(&online, "pet.hp_percent"), Value::Int(80));
    }

    #[test]
    fn each_field_is_stale_in_a_retained_admission() {
        let mut online = OnlineState::new(true);
        session::admit(&mut online, 1, session::player(PLAYER));
        // A dropped connection keeps the admission, so its fields are stale.
        session::connect(&mut online, false);
        for name in [
            "player.hp_percent",
            "player.posture",
            "player.casting",
            "player.loc_x",
            "player.exp_percent",
            "player.copper",
            "target.con",
            "pet.present",
            "gem1.spell",
            "gem1.ready",
            "time.hour",
        ] {
            assert_eq!(read(&online, name), Value::Stale, "{name}");
        }
    }

    #[test]
    fn gem_fields_read_the_gem_bar() {
        let mut online = OnlineState::new(true);
        let mut player = session::player(PLAYER);
        player.memorized_spells[0] = Some(202);
        session::admit(&mut online, 1, player);
        let names = crate::spellbook::SpellNames::default();
        assert_eq!(
            read_with(&online, "gem1.spell", Some(&names), TITANIUM),
            text("Spell 202")
        );
        // Without the installation's spell names the gem's name is unknown.
        assert_eq!(read(&online, "gem1.spell"), Value::Unknown);
        assert_eq!(read(&online, "gem1.ready"), Value::Bool(true));
        // An empty gem has no spell and is never lit.
        assert_eq!(read(&online, "gem8.spell"), Value::Unknown);
        assert_eq!(read(&online, "gem8.ready"), Value::Bool(false));
    }

    #[test]
    fn gem_ready_observes_post_memorize_unknown_timing_and_the_same_local_refresh() {
        struct Catalog;
        impl eq_client_core::world::SpellCatalog for Catalog {
            fn timing(&self, _: u32) -> Option<eq_client_core::world::SpellTiming> {
                Some(eq_client_core::world::SpellTiming {
                    recast_ms: 6000,
                    recovery_ms: 1500,
                })
            }
            fn instant_effect(&self, _: u32) -> bool {
                false
            }
            fn feigns(&self, _: u32) -> bool {
                false
            }
        }
        let mut online = OnlineState::new(true);
        let mut player = session::player(PLAYER);
        player.memorized_spells[0] = Some(202);
        player.memorized_spells[1] = Some(203);
        session::admit(&mut online, 1, player);
        let now = std::time::Instant::now();
        let confirmation = || {
            WorldEvent::Spell(eq_client_core::SpellUpdate::Slot {
                slot: 0,
                spell_id: 202,
                mode: 1,
            })
        };
        session::news_at(&mut online, [confirmation()], now);
        assert_eq!(read(&online, "gem1.ready"), Value::Unknown);
        online.tick(now, &Catalog);
        assert_eq!(read(&online, "gem1.ready"), Value::Bool(false));
        assert_eq!(read(&online, "gem2.ready"), Value::Bool(true));
        session::news_at(
            &mut online,
            [confirmation()],
            now.checked_sub(std::time::Duration::from_secs(8)).unwrap(),
        );
        online.tick(now, &Catalog);
        assert_eq!(read(&online, "gem1.ready"), Value::Bool(true));
    }

    #[test]
    fn time_fields_read_what_time_tells() {
        let mut online = OnlineState::new(true);
        session::admit(&mut online, 1, session::player(PLAYER));
        assert_eq!(read(&online, "time.hour"), Value::Unknown);
        session::news(
            &mut online,
            [WorldEvent::TimeOfDay(eq_client_core::clock::GameTime {
                hour: 12,
                minute: 30,
                day: 3,
                month: 2,
                year: 3200,
            })],
        );
        // The Mac client names the calendar's hour 12 as 1 PM, Titanium as 12.
        assert_eq!(read(&online, "time.hour"), Value::Int(12));
        assert_eq!(read_with(&online, "time.hour", None, EQMAC), Value::Int(13));
        assert_eq!(read(&online, "time.day"), Value::Int(3));
        assert_eq!(read(&online, "time.month"), Value::Int(2));
        assert_eq!(read(&online, "time.year"), Value::Int(3200));
        // Where `/time` says the time can't be told, a script can't read it.
        session::news(
            &mut online,
            [WorldEvent::Entered {
                capabilities: eq_client_core::Capability::ALL.to_vec(),
                choices: Vec::new(),
                session_id: 1,
                zone: "potimea".into(),
                player: Box::new(session::player(PLAYER)),
                far_clip: None,
                spell_landing_flag: None,
                zone_id: 0,
            }],
        );
        assert_eq!(read(&online, "time.hour"), Value::Unknown);
        assert_eq!(read(&online, "time.minute"), Value::Unknown);
    }

    fn tell(sender: &str, text: &str) -> eq_client_core::chat::ChatLine {
        use eq_client_core::chat::{ChannelName, ChatLine, Message, Source};
        ChatLine {
            channel: ChannelName::Tell,
            message_type: None,
            tongue: None,
            sender: Some(sender.into()),
            target: None,
            message: Message {
                message: None,
                message_hex: None,
                text: text.into(),
                item_links: Vec::new(),
            },
            source: Source::Server,
        }
    }

    #[test]
    fn group_fields_read_the_group_window() {
        use eq_client_core::group::GroupUpdate;
        let mut online = OnlineState::new(true);
        session::admit(&mut online, 1, session::player(PLAYER));
        assert_eq!(read(&online, "group.present"), Value::Bool(false));
        assert_eq!(read(&online, "group.count"), Value::Int(0));
        assert_eq!(read(&online, "group.member1.name"), Value::Unknown);
        let mut friend = session::pet(TARGET, 99);
        friend.kind = SpawnKind::Player;
        friend.pet_owner = None;
        friend.name = "Friend".into();
        session::spawn_entry(&mut online, TARGET, friend);
        session::news(
            &mut online,
            [
                WorldEvent::Group(GroupUpdate::Members {
                    leader: "Friend".into(),
                    members: vec!["Friend".into(), "Faraway".into()],
                }),
                WorldEvent::HealthPercent {
                    spawn_id: TARGET,
                    percent: 64,
                },
            ],
        );
        assert_eq!(read(&online, "group.present"), Value::Bool(true));
        assert_eq!(read(&online, "group.count"), Value::Int(2));
        assert_eq!(read(&online, "group.member1.name"), text("Friend"));
        assert_eq!(read(&online, "group.member1.hp_percent"), Value::Int(64));
        // A member out of view has a name but no health bar.
        assert_eq!(read(&online, "group.member2.name"), text("Faraway"));
        assert_eq!(read(&online, "group.member2.hp_percent"), Value::Unknown);
        assert_eq!(read(&online, "group.member3.name"), Value::Unknown);
    }

    #[test]
    fn buff_fields_read_the_effects_window_in_its_order() {
        use eq_client_core::Buff;
        let buff = |spell_id| Buff {
            spell_id,
            caster_level: 1,
            effect_type: 2,
            bard_modifier: 10,
            duration_ticks: 30,
            counters: 0,
            caster_id: u32::from(PLAYER),
        };
        let mut online = OnlineState::new(true);
        session::admit(&mut online, 1, session::player(PLAYER));
        // Before the server lists the player's buffs, there is no count.
        let names = crate::spellbook::SpellNames::default();
        assert_eq!(read(&online, "buffs.count"), Value::Unknown);
        session::buffs(
            &mut online,
            std::collections::BTreeMap::from([(0, buff(202)), (3, buff(278))]),
        );
        assert_eq!(read(&online, "buffs.count"), Value::Int(2));
        // The window's icons in order: a hole in the slots is not a buff.
        assert_eq!(
            read_with(&online, "buff1.spell", Some(&names), TITANIUM),
            text("Spell 202")
        );
        assert_eq!(
            read_with(&online, "buff2.spell", Some(&names), TITANIUM),
            text("Spell 278")
        );
        assert_eq!(
            read_with(&online, "buff3.spell", Some(&names), TITANIUM),
            Value::Unknown
        );
        assert_eq!(read(&online, "buff1.spell"), Value::Unknown);
    }

    #[test]
    fn tell_fields_read_the_last_tell_the_chat_window_shows() {
        use eq_client_core::chat::ChannelName;
        let mut online = OnlineState::new(true);
        session::admit(&mut online, 1, session::player(PLAYER));
        let mut chat = crate::chat::ChatState::default();
        assert_eq!(read_chat(&online, "chat.last_tell", &chat), Value::Unknown);
        chat.history.push(tell("Friend", "first words"));
        chat.history.push(tell("Other", "later words"));
        // A say is no tell, and the echo of the player's own tell is not one
        // sent to them.
        let mut say = tell("Third", "said aloud");
        say.channel = ChannelName::Say;
        chat.history.push(say);
        let mut echo = tell("Third", "sent away");
        echo.channel = ChannelName::TellEcho;
        chat.history.push(echo);
        assert_eq!(
            read_chat(&online, "chat.last_tell", &chat),
            text("later words")
        );
        assert_eq!(
            read_chat(&online, "chat.last_tell_from", &chat),
            text("Other")
        );
    }
}
