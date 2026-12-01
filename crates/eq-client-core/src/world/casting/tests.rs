use super::*;

#[test]
fn exact_class_refresh_settles_the_cast_without_creating_reuse() {
    let now = Instant::now();
    let mut casting = Casting::default();
    let gems = [None; 8];
    casting.pend(Some(88));
    casting.observe(
        7,
        &gems,
        &SpellUpdate::Began {
            caster_id: 7,
            spell_id: 2821,
            duration_ms: 10,
        },
        now,
    );
    let refresh = |slot, spell_id| SpellUpdate::BarRefresh {
        slot,
        spell_id,
        reduction_ms: 0,
    };
    assert_eq!(casting.observe(7, &gems, &refresh(8, 2821), now), None);
    assert_eq!(casting.observe(7, &gems, &refresh(9, 87), now), None);
    assert_eq!(
        casting.observe(7, &gems, &refresh(9, 88), now),
        Some(CastNews::Ended)
    );
    assert_eq!(casting.knight_wait(now), None);
    assert!(casting.cast.is_none());
}

#[test]
fn a_pre_begin_class_refresh_cannot_leak_its_alias_into_another_cast() {
    let now = Instant::now();
    let gems = [None; 8];
    for (requested, slot, resolved) in [
        (88, 9, 88),
        (88, 9, 2821),
        (88, 10, 88),
        (88, 10, 2821),
        (4499, 10, 4499),
    ] {
        let mut casting = Casting::default();
        casting.pend(Some(requested));
        casting.pend(None);
        let refresh = SpellUpdate::BarRefresh {
            slot,
            spell_id: resolved,
            reduction_ms: 0,
        };
        assert_eq!(casting.observe(7, &gems, &refresh, now), None);
        assert_eq!(casting.next_requested, None);
        let unrelated = SpellUpdate::Began {
            caster_id: 7,
            spell_id: 200,
            duration_ms: 500,
        };
        assert_eq!(
            casting.observe(7, &gems, &unrelated, now),
            Some(CastNews::Began)
        );
        assert_eq!(casting.observe(7, &gems, &refresh, now), None);
        let repeated_base = SpellUpdate::BarRefresh {
            slot,
            spell_id: requested,
            reduction_ms: 0,
        };
        assert_eq!(casting.observe(7, &gems, &repeated_base, now), None);
        assert!(matches!(casting.cast, Some((200, _, _))));
    }
}

#[test]
fn only_the_exact_class_refresh_consumes_the_pre_begin_alias() {
    let now = Instant::now();
    let gems = [None; 8];
    for (requested, wrong_slot, wrong_spell) in [
        (88, 8, 88),
        (88, 9, 87),
        (4499, 9, 4499),
        (4499, 10, 4503),
        (200, 9, 88),
    ] {
        let mut casting = Casting::default();
        casting.pend(Some(requested));
        casting.pend(None);
        let refresh = SpellUpdate::BarRefresh {
            slot: wrong_slot,
            spell_id: wrong_spell,
            reduction_ms: 0,
        };
        assert_eq!(casting.observe(7, &gems, &refresh, now), None);
        assert_eq!(casting.next_requested, Some(requested));
    }
}

#[test]
fn releasing_an_old_cast_keeps_the_new_begin_alias() {
    let now = Instant::now();
    let gems = [None; 8];
    let begin = |spell_id| SpellUpdate::Began {
        caster_id: 7,
        spell_id,
        duration_ms: 3000,
    };
    let end = |spell_id| SpellUpdate::Mana {
        spell_id,
        keep_casting: false,
    };
    let mut casting = Casting::default();
    casting.pend(Some(42));
    casting.pend(None);
    casting.observe(7, &gems, &begin(2935), now);

    casting.pend(Some(43));
    casting.pend(None);
    assert!(casting.release_hold(2935));
    assert!(casting.cast.is_none());

    casting.observe(7, &gems, &begin(2936), now);
    assert_eq!(casting.observe(7, &gems, &end(42), now), None);
    assert_eq!(casting.cast.map(|(spell, ..)| spell), Some(2936));
    casting.observe(7, &gems, &begin(2936), now);
    assert_eq!(
        casting.observe(7, &gems, &end(43), now),
        Some(CastNews::Ended)
    );
    assert!(casting.cast.is_none());
}

struct Catalog;

impl SpellCatalog for Catalog {
    fn timing(&self, spell: u32) -> Option<SpellTiming> {
        (spell == 42).then_some(SpellTiming {
            recovery_ms: 1500,
            recast_ms: 6000,
        })
    }

    fn instant_effect(&self, _spell: u32) -> bool {
        false
    }

    fn feigns(&self, _spell: u32) -> bool {
        false
    }
}

#[test]
fn admission_replaces_old_timers_and_restores_only_populated_gems() {
    let start = Instant::now();
    let mut timers = Cooldowns::default();
    timers.refresh(99, 0, start);
    let gems = [Some(42), None, Some(42), Some(73), None, None, None, None];
    timers.restore(&gems, Some([1200, 9000, 3000, 0, 0, 0, 0, 0]), start);
    assert_eq!(timers.pending, []);
    assert_eq!(timers.remaining(42, start), Duration::from_secs(3));
    assert_eq!(timers.remaining(73, start), Duration::ZERO);
    assert_eq!(timers.remaining(99, start), Duration::ZERO);
    assert_eq!(
        timers.remaining(42, start + Duration::from_secs(2)),
        Duration::from_secs(1)
    );
    timers.restore(&gems, None, start);
    assert_eq!(timers.remaining(42, start), Duration::ZERO);
}

#[test]
fn server_refresh_applies_reduction_and_shared_recovery_without_guessing_missing_data() {
    let start = Instant::now();
    let mut timers = Cooldowns::default();
    timers.refresh(42, 2000, start);
    timers.resolve(&Catalog, start);
    assert_eq!(timers.remaining(42, start), Duration::from_secs(4));
    assert_eq!(timers.remaining(99, start), Duration::from_millis(1500));
    assert_eq!(
        timers.remaining(42, start + Duration::from_secs(4)),
        Duration::ZERO
    );
    timers.refresh(42, u32::MAX, start);
    timers.resolve(&Catalog, start);
    assert_eq!(timers.remaining(42, start), Duration::from_millis(1500));
    let mut unknown = Cooldowns::default();
    unknown.refresh(99, 0, start);
    unknown.resolve(&NoSpells, start);
    assert_eq!(unknown.remaining(99, start), Duration::ZERO);
}

/// Song 73 has no recast, spell 42 has one; both have a recovery.
struct Songs;

impl SpellCatalog for Songs {
    fn timing(&self, spell: u32) -> Option<SpellTiming> {
        match spell {
            73 => Some(SpellTiming {
                recovery_ms: 1500,
                recast_ms: 0,
            }),
            42 => Catalog.timing(42),
            _ => None,
        }
    }

    fn instant_effect(&self, _spell: u32) -> bool {
        false
    }

    fn feigns(&self, _spell: u32) -> bool {
        false
    }
}

#[test]
fn a_song_stop_resets_only_the_timers_of_spells_with_no_recast() {
    let start = Instant::now();
    let gems = [Some(73), Some(42), Some(99), None, None, None, None, None];
    let mut timers = Cooldowns::default();
    // The profile's timers at admission.
    timers.restore(&gems, Some([4000, 9000, 9000, 0, 0, 0, 0, 0]), start);
    assert_eq!(timers.remaining(73, start), Duration::from_secs(4));
    timers.song_stopped(&gems);
    timers.resolve(&Songs, start);
    // No recast: ready at once, as the program's stop leaves it.
    assert_eq!(timers.remaining(73, start), Duration::ZERO);
    // A recast keeps its end; unknown timing is kept, not guessed.
    assert_eq!(timers.remaining(42, start), Duration::from_secs(9));
    assert_eq!(timers.remaining(99, start), Duration::from_secs(9));
}

#[test]
fn a_song_stop_applies_in_order_with_the_refreshes_around_it() {
    let start = Instant::now();
    let gems = [Some(73), None, None, None, None, None, None, None];
    // A refresh before the stop, both waiting for the timing: the stop
    // clears what the refresh started.
    let mut timers = Cooldowns::default();
    timers.refresh(73, 0, start);
    timers.song_stopped(&gems);
    timers.resolve(&Songs, start);
    assert_eq!(timers.remaining(73, start), Duration::ZERO);
    // A refresh after the stop starts its recovery again.
    timers.song_stopped(&gems);
    timers.refresh(73, 0, start);
    timers.resolve(&Songs, start);
    assert_eq!(timers.remaining(73, start), Duration::from_millis(1500));
    // A stop with unknown timing still clears the shared recovery.
    timers.song_stopped(&[None; 8]);
    timers.resolve(&NoSpells, start);
    assert_eq!(timers.remaining(73, start), Duration::ZERO);
}

#[test]
fn a_bards_refresh_starts_its_spells_timer_but_no_recovery() {
    let start = Instant::now();
    let mut timers = Cooldowns::default();
    // Anyone else's refresh starts the recovery; a Bard's, under the
    // Titanium program's rule, sets it to the refresh's time.
    timers.refresh(73, 0, start);
    timers.resolve(&Songs, start);
    assert_eq!(timers.remaining(99, start), Duration::from_millis(1500));
    timers.refresh_without_recovery(73, 0, start);
    timers.resolve(&Songs, start);
    assert_eq!(timers.remaining(99, start), Duration::ZERO);
    assert_eq!(timers.remaining(73, start), Duration::ZERO);
    // The spell's own recast still runs.
    timers.refresh_without_recovery(42, 2000, start);
    timers.resolve(&Songs, start);
    assert_eq!(timers.remaining(42, start), Duration::from_secs(4));
    assert_eq!(timers.remaining(73, start), Duration::ZERO);
}

#[test]
fn only_the_players_own_casts_and_gems_change_their_casting() {
    let now = Instant::now();
    let mut casting = Casting::default();
    let gems = [Some(42), None, None, None, None, None, None, None];
    let began = |caster_id| SpellUpdate::Began {
        caster_id,
        spell_id: 42,
        duration_ms: 3000,
    };
    assert_eq!(casting.observe(7, &gems, &began(8), now), None);
    assert_eq!(
        casting.observe(7, &gems, &began(7), now),
        Some(CastNews::Began)
    );
    assert!(casting.cast.is_some());
    // A refresh for a spell in no gem is someone else's business.
    let refresh = |slot| SpellUpdate::BarRefresh {
        slot,
        spell_id: 42,
        reduction_ms: 0,
    };
    assert_eq!(casting.observe(7, &gems, &refresh(1), now), None);
    assert_eq!(
        casting.observe(7, &gems, &refresh(0), now),
        Some(CastNews::Refreshed)
    );
    assert!(casting.cast.is_none());
    casting.observe(7, &gems, &began(7), now);
    let interrupted = SpellUpdate::Interrupted {
        caster_id: 7,
        message_id: 199,
        caster_name: None,
    };
    assert_eq!(
        casting.observe(7, &gems, &interrupted, now),
        Some(CastNews::Interrupted)
    );
    assert_eq!(casting.interrupted, Some((now, 199)));
}

#[test]
fn a_cast_begun_under_another_spell_ends_with_the_requested_ones_result() {
    let now = Instant::now();
    let gems = [Some(42), None, None, None, None, None, None, None];
    // TAKP begins a Luclin port as spell 2935 and ends it naming the
    // port; the session answers the request before the beginning arrives.
    let began = SpellUpdate::Began {
        caster_id: 7,
        spell_id: 2935,
        duration_ms: 10_000,
    };
    let ended = |spell_id| SpellUpdate::Mana {
        spell_id,
        keep_casting: false,
    };
    let refreshed = SpellUpdate::BarRefresh {
        slot: 0,
        spell_id: 42,
        reduction_ms: 0,
    };
    for end in [ended(42), refreshed] {
        let mut casting = Casting::default();
        casting.pend(Some(42));
        casting.pend(None);
        assert_eq!(casting.pending, None);
        casting.observe(7, &gems, &began, now);
        assert_eq!(casting.observe(7, &gems, &ended(43), now), None);
        assert!(casting.cast.is_some());
        assert!(casting.observe(7, &gems, &end, now).is_some());
        assert!(casting.cast.is_none());
    }
    // A request that ends before anything began is forgotten.
    let mut casting = Casting::default();
    casting.pend(Some(42));
    casting.pend(None);
    assert_eq!(casting.observe(7, &gems, &ended(42), now), None);
    casting.observe(7, &gems, &began, now);
    assert_eq!(casting.observe(7, &gems, &ended(42), now), None);
    assert!(casting.cast.is_some());
    // A new request forgets the last one's spell.
    let mut casting = Casting::default();
    casting.pend(Some(42));
    casting.pend(None);
    casting.pend(Some(43));
    casting.pend(None);
    casting.observe(7, &gems, &began, now);
    assert_eq!(casting.observe(7, &gems, &ended(42), now), None);
    assert!(casting.cast.is_some());
}
