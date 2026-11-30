//! One always-visible place for the action in progress, with a progress bar.
//!
//! Casting, spellbook changes and camping each report elsewhere too; this bar
//! only mirrors their state so timing is visible in the same spot every time.
//! Where the skin is installed, its casting window shows casts instead, and
//! this bar keeps the spellbook's changes, which no skin window shows that
//! is known yet, and a camp's countdown, which the official client says in
//! the chat alone ([`Fix::CampCountdown`]).

use crate::theme::{self, Size};
use bevy::prelude::*;
use eq_client_core::{BookActionStatus, qol::Fix};
use std::time::{Duration, Instant};

/// Legacy preparation estimate for callers without a worker gauge. Native
/// memorization uses received points; this does not model Titanium scribing.
const BOOK_PREPARATION: Duration = Duration::from_secs(5);
/// Matches the server's camp preparation time.
const CAMP_PREPARATION: Duration = Duration::from_secs(30);
/// How long an interrupted cast stays on the bar once nothing is in progress.
const INTERRUPTED: Duration = Duration::from_secs(3);

/// Labels for requests whose progress is reported only as a generic status.
#[derive(Resource, Default)]
pub(crate) struct ActionRequests {
    /// The latest spellbook request.
    pub(crate) book: Option<BookRequest>,
}

/// What a spellbook request does: memorize a spell or scribe a scroll.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum BookChange {
    Memorize,
    Scribe,
}

/// A spellbook request: when it was queued, its words for the bar, what it
/// does and the spell it does it to.
#[derive(Clone, Debug)]
pub(crate) struct BookRequest {
    pub(crate) since: Instant,
    pub(crate) label: String,
    pub(crate) change: BookChange,
    pub(crate) spell: u32,
    pub(crate) receipt: crate::outbox::BookEditReceipt,
    pub(crate) began: bool,
}

impl BookRequest {
    fn active_status(
        &self,
        world: &eq_client_core::world::ClientWorld,
    ) -> Option<BookActionStatus> {
        (world.in_world() && self.receipt.belongs_to(world.session_id())).then_some(())?;
        self.receipt.status()
    }
}

#[derive(Component)]
pub(crate) struct ActionBar;
#[derive(Component)]
pub(crate) struct ActionLabel;
#[derive(Component)]
pub(crate) struct ActionFill;

/// What the bar shows: a label and a completed fraction, or None while waiting.
#[derive(Debug, PartialEq)]
pub(super) struct Shown {
    pub(super) label: String,
    pub(super) progress: Option<f32>,
}

/// Builds the hidden bar, centered above the bottom HUD.
pub(crate) fn spawn(commands: &mut Commands) {
    commands
        .spawn((
            Node {
                position_type: PositionType::Absolute,
                left: px(0),
                right: px(0),
                bottom: px(232),
                justify_content: JustifyContent::Center,
                ..default()
            },
            GlobalZIndex(12),
            // Rebuilt with the rest of the HUD at each zone entry.
            super::HudRoot,
        ))
        .with_children(|root| {
            root.spawn((
                Node {
                    width: px(300),
                    padding: UiRect::all(px(6)),
                    border: UiRect::all(px(1)),
                    flex_direction: FlexDirection::Column,
                    row_gap: px(4),
                    display: Display::None,
                    ..default()
                },
                theme::surface(),
                ActionBar,
                // Clicks on the bar stay off the world beneath it.
                crate::windows::Frame::default(),
            ))
            .with_children(|panel| {
                panel.spawn((
                    Text::new(""),
                    theme::font(Size::Label),
                    TextColor(theme::INK),
                    ActionLabel,
                ));
                panel
                    .spawn((
                        Node {
                            width: percent(100),
                            height: px(8),
                            border_radius: BorderRadius::all(px(2)),
                            ..default()
                        },
                        BackgroundColor(theme::WELL),
                    ))
                    .with_child((
                        Node {
                            width: percent(0),
                            height: percent(100),
                            border_radius: BorderRadius::all(px(2)),
                            ..default()
                        },
                        BackgroundColor(theme::CAST),
                        ActionFill,
                    ));
            });
        });
}

/// How far `since` has come towards `total` by `now`, from 0 to 1.
fn fraction(since: Instant, total: Duration, now: Instant) -> f32 {
    (now.saturating_duration_since(since).as_secs_f32() / total.as_secs_f32()).min(1.0)
}

/// How far the spellbook's memorization or scribe has come, from 0 to 1,
/// for the gauge that shows that change: the sitting before it goes out,
/// then all of it while the server answers. None while none is under way.
pub(crate) fn book_progress(
    world: &eq_client_core::world::ClientWorld,
    requests: &ActionRequests,
    change: BookChange,
    now: Instant,
) -> Option<f32> {
    let request = requests
        .book
        .as_ref()
        .filter(|request| request.change == change)?;
    match request.active_status(world)? {
        BookActionStatus::Preparing => Some(preparation_progress(world, request, now)),
        BookActionStatus::AwaitingReply => Some(1.0),
        _ => None,
    }
}

fn preparation_progress(
    world: &eq_client_core::world::ClientWorld,
    request: &BookRequest,
    now: Instant,
) -> f32 {
    if request.change == BookChange::Memorize
        && let Some(progress) = world
            .memorization_progress()
            .filter(|progress| progress.spell_id == request.spell)
    {
        return progress.fraction();
    }
    fraction(request.since, BOOK_PREPARATION, now)
}

/// How far the player's cast has come, from 0 to 1: nothing while the
/// server has not begun it.
pub(crate) fn cast_progress(
    world: &eq_client_core::world::ClientWorld,
    now: Instant,
) -> Option<f32> {
    let (_, started, duration) = world.casting().cast?;
    Some(fraction(
        started,
        duration.max(Duration::from_millis(1)),
        now,
    ))
}

/// Titanium's cast gauge reads remaining integer thousandths on its millisecond
/// clock. A visual deadline never settles the authoritative cast or its hold.
pub(crate) fn titanium_cast_remaining(
    world: &eq_client_core::world::ClientWorld,
    now: Instant,
) -> Option<f32> {
    let (_, started, duration) = world.casting().cast?;
    let duration = duration.as_millis();
    let elapsed = now.saturating_duration_since(started).as_millis();
    if duration == 0 || elapsed > duration {
        return None;
    }
    let value = u16::try_from((duration - elapsed) * 1000 / duration).expect("gauge thousandths");
    Some(f32::from(value) / 1000.0)
}

fn cast_window_visible(
    world: &eq_client_core::world::ClientWorld,
    client: eq_client_assets::ui::InstalledClient,
    now: Instant,
) -> bool {
    match client {
        eq_client_assets::ui::InstalledClient::Titanium => {
            titanium_cast_remaining(world, now).is_some()
        }
        eq_client_assets::ui::InstalledClient::EqMac
        | eq_client_assets::ui::InstalledClient::Rof2 => cast_spell(world).is_some(),
    }
}

/// The spell the player casts, begun or waiting for the server.
pub(crate) fn cast_spell(world: &eq_client_core::world::ClientWorld) -> Option<u32> {
    let casting = world.casting();
    casting
        .cast
        .map(|(spell, ..)| u32::from(spell))
        .or(casting.pending)
}

/// Whether the skin's casting window shows casts: wherever the skin is
/// installed, for a client generation known to have that window.
pub(crate) fn skin_shows_casts(settings: &crate::ViewerSettings) -> bool {
    settings.0.eq_directory.is_some() && settings.0.installed_client.casting_window()
}

/// Chooses the most specific action in progress, then a cast just
/// interrupted. Where the skin's casting window shows casts, only the
/// spellbook's changes and a camp stay here. A camp counts down here as a
/// quality-of-life fix ([`Fix::CampCountdown`]).
pub(super) fn current(
    world: &eq_client_core::world::ClientWorld,
    requests: &ActionRequests,
    (names, messages): (&crate::spellbook::SpellNames, &super::messages::Messages),
    now: Instant,
    skin_shows_casts: bool,
    qol: &eq_client_core::qol::Settings,
) -> Option<Shown> {
    let cast = || {
        if let Some(progress) = cast_progress(world, now) {
            let spell = cast_spell(world).unwrap_or_default();
            return Some(Shown {
                label: format!("Casting {}", names.label(spell)),
                progress: Some(progress),
            });
        }
        world.casting().pending.map(|spell| Shown {
            label: format!("Casting {} (waiting for server)", names.label(spell)),
            progress: None,
        })
    };
    let book = || {
        let status = world.book_action();
        let book = requests
            .book
            .as_ref()
            .filter(|request| request.active_status(world).as_ref() == status);
        let book_label = || book.map_or("Changing spells", |request| request.label.as_str());
        match status {
            Some(BookActionStatus::Preparing) => Some(Shown {
                label: if world
                    .memorization_progress()
                    .is_some_and(|progress| progress.approximate)
                {
                    format!("{} (approximate)", book_label())
                } else {
                    book_label().into()
                },
                progress: book.map(|request| preparation_progress(world, request, now)),
            }),
            Some(BookActionStatus::Submitted | BookActionStatus::AwaitingReply) => Some(Shown {
                label: format!("{} (waiting for server)", book_label()),
                progress: None,
            }),
            _ => None,
        }
    };
    let camp = || {
        if !qol.on(Fix::CampCountdown) {
            return None;
        }
        let eq_client_core::world::Camp {
            since, logging_out, ..
        } = world.camp()?;
        Some(if logging_out {
            Shown {
                label: "Logging out".into(),
                progress: None,
            }
        } else {
            let left = CAMP_PREPARATION.saturating_sub(now.saturating_duration_since(since));
            Shown {
                label: format!("Camping ({}s)", left.as_secs()),
                progress: Some(fraction(since, CAMP_PREPARATION, now)),
            }
        })
    };
    let interrupted = || {
        let recent = |at: Instant| now.saturating_duration_since(at) < INTERRUPTED;
        world
            .casting()
            .interrupted
            .filter(|(at, _)| recent(*at))
            .map(|(_, reason)| Shown {
                label: messages.interruption(reason).words.text,
                progress: Some(0.0),
            })
    };
    if skin_shows_casts {
        return book().or_else(camp);
    }
    cast().or_else(book).or_else(camp).or_else(interrupted)
}

/// Opens the skin's casting window while the player casts, and closes it
/// when the cast ends, as the official client shows its own.
#[allow(clippy::needless_pass_by_value)] // Bevy system parameters are value wrappers.
pub(crate) fn cast_window(
    settings: Res<crate::ViewerSettings>,
    online: Res<crate::online::OnlineState>,
    mut shown: ResMut<crate::windows::Shown>,
) {
    let id = crate::windows::WindowId::CastBar;
    let wanted = skin_shows_casts(&settings)
        && cast_window_visible(online.world(), settings.0.installed_client, Instant::now());
    if wanted != shown.is_open(id) {
        if wanted {
            shown.open(id);
        } else {
            shown.close(id);
        }
    }
}

/// Shows or hides the bar and moves its fill; waiting states pulse at full width.
#[allow(clippy::needless_pass_by_value)]
pub(crate) fn update(
    state: (
        Res<crate::online::OnlineState>,
        Res<ActionRequests>,
        Res<crate::ViewerSettings>,
        Res<crate::options::OptionsState>,
    ),
    definitions: (
        Res<crate::spellbook::SpellNames>,
        Res<super::messages::Messages>,
    ),
    time: Res<Time<Real>>,
    mut bars: Query<&mut Node, (With<ActionBar>, Without<ActionFill>)>,
    mut labels: Query<&mut Text, With<ActionLabel>>,
    mut fills: Query<(&mut Node, &mut BackgroundColor), With<ActionFill>>,
) {
    let (online, requests, settings, options) = state;
    let (names, messages) = definitions;
    let shown = current(
        online.world(),
        &requests,
        (&names, &messages),
        Instant::now(),
        skin_shows_casts(&settings),
        &options.options.qol,
    );
    for mut node in &mut bars {
        let display = if shown.is_some() {
            Display::Flex
        } else {
            Display::None
        };
        if node.display != display {
            node.display = display;
        }
    }
    let Some(shown) = shown else {
        return;
    };
    for mut text in &mut labels {
        if text.0 != shown.label {
            text.0.clone_from(&shown.label);
        }
    }
    for (mut node, mut color) in &mut fills {
        let (width, tint) = shown.progress.map_or_else(
            || {
                let pulse = 0.35 + 0.25 * (time.elapsed_secs() * 4.0).sin().abs();
                (100.0, theme::awaiting(pulse))
            },
            |progress| (progress * 100.0, theme::CAST),
        );
        node.width = percent(width);
        color.0 = tint;
    }
}

#[cfg(test)]
mod tests {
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
        assert!(
            (titanium_cast_remaining(online.world(), now).unwrap() - 0.833).abs() < f32::EPSILON
        );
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
}
