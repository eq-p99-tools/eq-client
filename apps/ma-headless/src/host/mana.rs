//! Local estimates for the built-in rules. Never substitute a partial HUD sum.
use super::{ClientWorld, spells::Spells};
use eq_client_core::resources::ManaAttribute;
use eq_client_movement::attributes::{Maxima, maxima};
use std::time::{Duration, Instant};

/// `EQEmu` restores mana every six seconds, standing or sitting, and reports
/// it whenever it changed. After five ticks without a change it is full,
/// whatever the calculation says.
const FULL_AFTER: Duration = Duration::from_secs(30);

/// The calculation may be too high, but not by this much. A caster whose
/// mana stands still below a quarter of it is empty: it rests on, and says
/// so to its group.
const FULL_FROM: u32 = 4;

#[derive(Default)]
pub(super) struct Mana {
    /// The latest value, its admission and when it last changed.
    seen: Option<(u64, u32, Instant)>,
    /// Where the server stopped restoring mana, until it reports more.
    full: Option<u32>,
    told: bool,
    pub(super) percent: Option<u8>,
}

impl Mana {
    pub(super) fn sample(&mut self, slot: u32, world: &ClientWorld, spells: &Spells, now: Instant) {
        self.percent = None;
        let class = world.player().and_then(|player| player.class);
        if matches!(
            class.and_then(ManaAttribute::for_class),
            None | Some(ManaAttribute::None)
        ) {
            return;
        }
        let (Some(session), Some(current)) = (world.session_id(), world.vitals().mana) else {
            return;
        };
        self.settle((session, current), now);
        // Leadership mana and tribute are assumed zero for these low-level,
        // classic characters.
        self.percent = self.read(slot, current, maxima(world, spells));
    }

    fn settle(&mut self, latest: (u64, u32), now: Instant) {
        let current = latest.1;
        match self.seen {
            Some((session, mana, since)) if (session, mana) == latest => {
                if now.saturating_duration_since(since) >= FULL_AFTER {
                    self.full = Some(current);
                }
            }
            _ => self.seen = Some((latest.0, current, now)),
        }
        self.full = self.full.filter(|full| current <= *full);
    }

    /// The calculation is only a guess at the server's maximum. Never wait
    /// for more than the server gives.
    fn read(&mut self, slot: u32, current: u32, limit: Option<Maxima>) -> Option<u8> {
        let calculated = limit.filter(|m| m.known && m.mana > 0)?.mana;
        let full = self
            .full
            .filter(|full| *full < calculated && *full >= calculated.div_ceil(FULL_FROM));
        if !self.told && (current > calculated || full.is_some()) {
            self.told = true;
            let server = full.unwrap_or(current);
            eprintln!("slot {slot} calculated maximum mana {calculated}, server {server}");
        }
        let maximum = full.unwrap_or(calculated);
        if current >= maximum {
            return Some(100);
        }
        u8::try_from(u64::from(current) * 100 / u64::from(maximum)).ok()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const fn known(mana: u32) -> Maxima {
        Maxima {
            mana,
            endurance: 0,
            known: true,
        }
    }

    struct Reports {
        mana: Mana,
        start: Instant,
    }

    impl Reports {
        fn new() -> Self {
            Self {
                mana: Mana::default(),
                start: Instant::now(),
            }
        }

        fn at(&mut self, second: u64, current: u32, calculated: u32) -> u8 {
            self.mana
                .settle((1, current), self.start + Duration::from_secs(second));
            self.mana.read(1, current, Some(known(calculated))).unwrap()
        }
    }

    #[test]
    fn missing_partial_and_non_caster_maxima_never_trigger_rest() {
        let mut mana = Mana::default();
        let partial = Maxima {
            known: false,
            ..known(100)
        };
        assert_eq!(mana.read(1, 0, None), None);
        assert_eq!(mana.read(1, 0, Some(partial)), None);
        assert_eq!(mana.read(1, 0, Some(known(0))), None);
    }

    #[test]
    fn a_passing_excess_does_not_raise_the_maximum_for_good() {
        let mut reports = Reports::new();
        assert_eq!(reports.at(0, 120, 100), 100);
        assert_eq!(reports.at(6, 60, 100), 60);
        assert_eq!(reports.at(12, 95, 100), 95);
    }

    #[test]
    fn mana_that_stopped_rising_is_full_below_the_calculated_maximum() {
        let mut reports = Reports::new();
        // One point a tick is slow, but it rises.
        for tick in 0..20 {
            let current = 40 + u32::try_from(tick).unwrap();
            assert!(reports.at(tick * 6, current, 100) < 90);
        }
        assert_eq!(reports.at(120, 60, 100), 60);
        assert_eq!(reports.at(149, 60, 100), 60);
        assert_eq!(reports.at(150, 60, 100), 100);
        // A cast is measured against the server's maximum.
        assert_eq!(reports.at(151, 30, 100), 50);
        assert_eq!(reports.at(157, 54, 100), 90);
        // More than that shows that the stop was no maximum.
        assert_eq!(reports.at(163, 61, 100), 61);
    }

    #[test]
    fn time_between_admissions_is_no_standstill() {
        let mut reports = Reports::new();
        assert_eq!(reports.at(0, 40, 100), 40);
        let later = reports.start + Duration::from_secs(60);
        reports.mana.settle((2, 40), later);
        assert_eq!(reports.mana.read(1, 40, Some(known(100))), Some(40));
    }

    #[test]
    fn standing_still_is_full_from_a_quarter_up_and_empty_below() {
        for (mana, first, later) in [(0, 0, 0), (24, 24, 24), (25, 25, 100), (40, 40, 100)] {
            let mut reports = Reports::new();
            assert_eq!(reports.at(0, mana, 100), first);
            assert_eq!(reports.at(600, mana, 100), later);
        }
    }
}
