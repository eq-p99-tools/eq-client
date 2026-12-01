use super::*;
use crate::online::{OnlineState, testing};
use eq_client_core::SpellUpdate;
use eq_client_core::SpellbookCommand;
use eq_client_core::{CastAnswer, stamp::Admitted};

#[test]
fn titanium_cast_visual_counts_down_and_expires_without_settling_the_cast() {
    use eq_client_assets::ui::InstalledClient;
    let mut online = OnlineState::new(true);
    testing::admit(&mut online, 1, testing::player(7));
    let start = Instant::now();
    testing::news_at(
        &mut online,
        [eq_client_core::WorldEvent::Spell(SpellUpdate::Began {
            caster_id: 7,
            spell_id: 14,
            duration_ms: 1500,
        })],
        start,
    );
    for (ms, expected) in [
        (0, Some(1.0)),
        (750, Some(0.5)),
        (1499, Some(0.0)),
        (1500, Some(0.0)),
        (1501, None),
    ] {
        let now = start + Duration::from_millis(ms);
        assert_eq!(titanium_cast_remaining(online.world(), now), expected);
        assert_eq!(
            cast_window_visible(online.world(), InstalledClient::Titanium, now),
            expected.is_some()
        );
        assert!(online.world().casting().holds_actions());
        assert_eq!(cast_spell(online.world()), Some(14));
    }
    let after = start + Duration::from_millis(1547);
    assert!(cast_window_visible(
        online.world(),
        InstalledClient::Rof2,
        after
    ));
    assert_eq!(cast_progress(online.world(), after), Some(1.0));
    // A reported hit is separate from the authoritative cast completion.
    testing::news_at(
        &mut online,
        [eq_client_core::WorldEvent::Damage(
            eq_client_core::combat::Damage {
                source_id: 7,
                target_id: 7,
                kind: 1,
                spell_id: Some(14),
                outcome: eq_client_core::combat::DamageOutcome::Hit(10),
                push: None,
            },
        )],
        after,
    );
    assert!(online.world().casting().cast.is_some());
    testing::news_at(
        &mut online,
        [eq_client_core::WorldEvent::Spell(SpellUpdate::Mana {
            spell_id: 14,
            keep_casting: false,
        })],
        after,
    );
    assert!(!online.world().casting().holds_actions());
}

#[test]
fn interrupted_replaced_and_instant_casts_never_keep_an_old_visual_deadline() {
    let mut online = OnlineState::new(true);
    testing::admit(&mut online, 1, testing::player(7));
    let start = Instant::now();
    let began = |spell_id, duration_ms| {
        eq_client_core::WorldEvent::Spell(SpellUpdate::Began {
            caster_id: 7,
            spell_id,
            duration_ms,
        })
    };
    testing::news_at(&mut online, [began(14, 1500)], start);
    testing::news_at(
        &mut online,
        [eq_client_core::WorldEvent::Spell(
            SpellUpdate::Interrupted {
                caster_id: 7,
                message_id: 1,
                caster_name: None,
            },
        )],
        start + Duration::from_millis(500),
    );
    assert_eq!(
        titanium_cast_remaining(online.world(), start + Duration::from_millis(500)),
        None
    );
    testing::news_at(&mut online, [began(14, 1500)], start);
    testing::news_at(
        &mut online,
        [began(17, 3000)],
        start + Duration::from_millis(1000),
    );
    let now = start + Duration::from_millis(1501);
    assert!((titanium_cast_remaining(online.world(), now).unwrap() - 0.833).abs() < f32::EPSILON);
    assert_eq!(cast_spell(online.world()), Some(17));
    testing::news_at(&mut online, [began(14, 0)], now);
    assert_eq!(titanium_cast_remaining(online.world(), now), None);
    assert!(online.world().casting().holds_actions());
    testing::admit(&mut online, 2, testing::player(7));
    assert_eq!(titanium_cast_remaining(online.world(), now), None);
}

#[test]
fn memorization_gauge_uses_worker_points_and_labels_the_approximate_fallback() {
    use eq_client_core::{BookActionStatus, MemorizationProgress, WorldEvent};
    let mut online = OnlineState::new(true);
    testing::admit(&mut online, 1, testing::player(7));
    let (sender, _sent) = std::sync::mpsc::sync_channel(4);
    let outbox = crate::outbox::Outbox::new(Some(sender));
    let receipt = outbox
        .post_book_edit(online.world(), |stamp| {
            eq_client_core::ClientCommand::Spellbook(stamp.on(SpellbookCommand::Memorize {
                gem: 1,
                spell_id: 202,
                preparation: Some(eq_client_core::MemorizationInputs::default()),
            }))
        })
        .unwrap();
    testing::book_news(
        &mut online,
        &outbox,
        WorldEvent::BookAction(BookActionStatus::Preparing),
    );
    let now = Instant::now();
    let requests = ActionRequests {
        book: Some(BookRequest {
            since: now.checked_sub(Duration::from_secs(30)).unwrap(),
            label: "Memorizing Courage into gem 2".into(),
            change: BookChange::Memorize,
            spell: 202,
            receipt,
            began: false,
        }),
    };
    let names = crate::spellbook::SpellNames::default();
    let messages = super::super::messages::Messages::load(
        None,
        eq_client_assets::ui::InstalledClient::Titanium,
    );
    let qol = eq_client_core::qol::Settings::default();
    for approximate in [false, true] {
        testing::news(
            &mut online,
            [WorldEvent::CastAnswer(Admitted {
                session_id: 1,
                event: CastAnswer::Memorization {
                    progress: Some(MemorizationProgress {
                        gem: 1,
                        spell_id: 202,
                        remaining: 69,
                        approximate,
                    }),
                },
            })],
        );
        let shown = current(
            online.world(),
            &requests,
            (&names, &messages),
            now,
            false,
            &qol,
        )
        .unwrap();
        assert!((shown.progress.unwrap() - 0.25).abs() < f32::EPSILON);
        assert_eq!(shown.label.ends_with("(approximate)"), approximate);
        assert_eq!(
            book_progress(online.world(), &requests, BookChange::Memorize, now),
            Some(0.25)
        );
        assert_eq!(online.world().player().unwrap().memorized_spells[1], None);
    }
    testing::book_news(
        &mut online,
        &outbox,
        WorldEvent::BookAction(BookActionStatus::AwaitingReply),
    );
    let shown = current(
        online.world(),
        &requests,
        (&names, &messages),
        now,
        false,
        &qol,
    )
    .unwrap();
    assert!(shown.label.ends_with("(waiting for server)"));
    assert_eq!(shown.progress, None);
    assert!(online.world().memorization_progress().is_none());
    assert_eq!(online.world().player().unwrap().memorized_spells[1], None);
}

#[test]
fn the_skin_shows_casts_only_for_a_client_known_to_have_the_window() {
    use eq_client_assets::ui::InstalledClient;
    let settings = |directory: bool, client| {
        crate::ViewerSettings(crate::ViewerConfig {
            eq_directory: directory.then(|| "C:/EverQuest".into()),
            installed_client: client,
            ..crate::ViewerConfig::default()
        })
    };
    assert!(skin_shows_casts(&settings(true, InstalledClient::Titanium)));
    assert!(!skin_shows_casts(&settings(true, InstalledClient::EqMac)));
    assert!(!skin_shows_casts(&settings(
        false,
        InstalledClient::Titanium
    )));
}

#[test]
fn with_the_skin_showing_casts_only_the_books_changes_and_a_camp_stay() {
    let names = crate::spellbook::SpellNames::default();
    let messages = super::super::messages::Messages::load(
        None,
        eq_client_assets::ui::InstalledClient::Titanium,
    );
    let qol = eq_client_core::qol::Settings::default();
    let now = Instant::now();
    let mut online = OnlineState::new(true);
    testing::admit(&mut online, 1, testing::player(7));
    let requests = ActionRequests::default();
    testing::news_at(
        &mut online,
        [eq_client_core::WorldEvent::Spell(SpellUpdate::Began {
            caster_id: 7,
            spell_id: 202,
            duration_ms: 4000,
        })],
        now.checked_sub(Duration::from_secs(1)).unwrap(),
    );
    let shown = |online: &OnlineState, skin| {
        current(
            online.world(),
            &requests,
            (&names, &messages),
            now,
            skin,
            &qol,
        )
    };
    assert!(shown(&online, false).is_some());
    assert_eq!(shown(&online, true), None);
    assert!((cast_progress(online.world(), now).unwrap() - 0.25).abs() < 0.01);
    assert_eq!(cast_spell(online.world()), Some(202));
    // A camp counts down here with the skin too.
    testing::news_at(
        &mut online,
        [eq_client_core::WorldEvent::Camp(
            eq_client_core::CampStatus::Preparing,
        )],
        now.checked_sub(Duration::from_secs(10)).unwrap(),
    );
    assert_eq!(shown(&online, true).unwrap().label, "Camping (20s)");
}

#[test]
#[allow(
    clippy::too_many_lines,
    reason = "exercise cast, book receipt and camp in sequence"
)]
fn casting_wins_then_book_changes_then_camping() {
    let names = crate::spellbook::SpellNames::default();
    let messages = super::super::messages::Messages::load(
        None,
        eq_client_assets::ui::InstalledClient::Titanium,
    );
    let qol = eq_client_core::qol::Settings::default();
    let now = Instant::now();
    let mut online = OnlineState::new(true);
    testing::admit(&mut online, 1, testing::player(7));
    let mut requests = ActionRequests::default();
    let shown = |online: &OnlineState, requests: &ActionRequests| {
        current(
            online.world(),
            requests,
            (&names, &messages),
            now,
            false,
            &qol,
        )
    };
    assert_eq!(shown(&online, &requests), None);

    testing::news_at(
        &mut online,
        [eq_client_core::WorldEvent::Camp(
            eq_client_core::CampStatus::Preparing,
        )],
        now.checked_sub(Duration::from_secs(15)).unwrap(),
    );
    let camping = shown(&online, &requests).unwrap();
    assert_eq!(camping.label, "Camping (15s)");
    assert!((camping.progress.unwrap() - 0.5).abs() < 0.01);

    let (queue, _sent) = std::sync::mpsc::sync_channel(1);
    let outbox = crate::outbox::Outbox::new(Some(queue));
    let receipt = outbox
        .post_book_edit(online.world(), |stamp| {
            eq_client_core::ClientCommand::Spellbook(stamp.on(SpellbookCommand::Memorize {
                preparation: None,
                gem: 1,
                spell_id: 202,
            }))
        })
        .unwrap();
    testing::book_news(
        &mut online,
        &outbox,
        eq_client_core::WorldEvent::BookAction(BookActionStatus::Preparing),
    );
    requests.book = Some(BookRequest {
        since: now.checked_sub(Duration::from_secs(1)).unwrap(),
        label: "Memorizing Courage into gem 2".into(),
        change: BookChange::Memorize,
        spell: 202,
        receipt,
        began: false,
    });
    let book = shown(&online, &requests).unwrap();
    assert_eq!(book.label, "Memorizing Courage into gem 2");
    assert!((book.progress.unwrap() - 0.2).abs() < 0.01);
    // The skin's book fills the memorization's gauge, not the scribe's.
    let gauge = |change| book_progress(online.world(), &requests, change, now);
    assert!((gauge(BookChange::Memorize).unwrap() - 0.2).abs() < 0.01);
    assert_eq!(gauge(BookChange::Scribe), None);
    testing::book_news(
        &mut online,
        &outbox,
        eq_client_core::WorldEvent::BookAction(BookActionStatus::AwaitingReply),
    );
    assert_eq!(shown(&online, &requests).unwrap().progress, None);
    assert_eq!(
        book_progress(online.world(), &requests, BookChange::Memorize, now),
        Some(1.0)
    );

    // A cast that began a second ago and takes four.
    testing::news_at(
        &mut online,
        [eq_client_core::WorldEvent::Spell(SpellUpdate::Began {
            caster_id: 7,
            spell_id: 202,
            duration_ms: 4000,
        })],
        now.checked_sub(Duration::from_secs(1)).unwrap(),
    );
    let casting = shown(&online, &requests).unwrap();
    assert!(casting.label.starts_with("Casting "));
    assert!((casting.progress.unwrap() - 0.25).abs() < 0.01);

    testing::spell(
        &mut online,
        SpellUpdate::Mana {
            spell_id: 202,
            keep_casting: false,
        },
    );
    for event in [
        eq_client_core::WorldEvent::BookAction(BookActionStatus::Confirmed),
        eq_client_core::WorldEvent::Spell(SpellUpdate::Slot {
            slot: 1,
            spell_id: 202,
            mode: 1,
        }),
    ] {
        testing::book_news(&mut online, &outbox, event);
    }
    testing::news(
        &mut online,
        [eq_client_core::WorldEvent::Camp(
            eq_client_core::CampStatus::Abandoned {
                by: eq_client_core::CampEnd::Moving,
            },
        )],
    );
    assert_eq!(shown(&online, &requests), None);
}
