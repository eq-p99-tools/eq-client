//! Local estimates for the built-in rules. Never substitute a partial HUD sum.
use super::{ClientWorld, spells::Spells};
use eq_client_core::{PostureState, resources::ManaAttribute};
use eq_client_movement::attributes::{Maxima, maxima};
use std::time::{Duration, Instant};

/// Inferred from local camp runs: mana can stay flat indefinitely while
/// standing. Only five quiet seated ticks can establish a lower ceiling.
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
    fn resting(world: &ClientWorld) -> bool {
        world.player().is_some_and(|me| {
            world.posture(me.spawn_id).or(me.posture) == Some(PostureState::Sitting)
        }) && !world.casting().holds_item_use()
    }

    // A stand, cast or mana change can begin and end between policy beats.
    pub(super) fn observe(&mut self, world: &ClientWorld) {
        if let Some((_, mana, _)) = self.seen
            && (world.vitals().mana != Some(mana) || !Self::resting(world))
        {
            self.seen = None;
        }
        if let Some(current) = world.vitals().mana {
            self.full = self.full.filter(|full| current <= *full);
        }
    }

    pub(super) fn sample(&mut self, slot: u32, world: &ClientWorld, spells: &Spells, now: Instant) {
        // Leadership mana and tribute are assumed zero for these low-level,
        // classic characters.
        self.sample_with(slot, world, now, || maxima(world, spells));
    }

    pub(super) fn sample_with(
        &mut self,
        slot: u32,
        world: &ClientWorld,
        now: Instant,
        limit: impl FnOnce() -> Option<Maxima>,
    ) {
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
        self.settle((session, current), Self::resting(world), now);
        self.percent = self.read(slot, current, limit());
    }

    fn settle(&mut self, latest: (u64, u32), resting: bool, now: Instant) {
        let current = latest.1;
        self.full = self.full.filter(|full| current <= *full);
        if !resting {
            self.seen = None;
            return;
        }
        match self.seen {
            Some((session, mana, since)) if (session, mana) == latest => {
                if now.saturating_duration_since(since) >= FULL_AFTER {
                    self.full = Some(current);
                }
            }
            _ => self.seen = Some((latest.0, current, now)),
        }
    }

    /// The calculation is only a guess at the server's maximum. Never wait
    /// for more than the server gives.
    fn read(&mut self, slot: u32, current: u32, limit: Option<Maxima>) -> Option<u8> {
        let Some(calculated) = limit.filter(|m| m.known && m.mana > 0).map(|m| m.mana) else {
            // A partial sum is never a denominator. Without a usable estimate,
            // only the observed nonzero ceiling itself can establish full.
            return (current > 0 && self.full == Some(current)).then_some(100);
        };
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
            self.report(second, current, calculated, true)
        }

        fn report(&mut self, second: u64, current: u32, calculated: u32, resting: bool) -> u8 {
            self.mana.settle(
                (1, current),
                resting,
                self.start + Duration::from_secs(second),
            );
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
        reports.mana.settle((2, 40), true, later);
        assert_eq!(reports.mana.read(1, 40, Some(known(100))), Some(40));
    }

    #[test]
    fn standing_is_not_evidence_of_full_mana() {
        for (mana, seconds, percent) in [(334, 300, 52), (227, 60, 35), (631, 0, 100)] {
            let mut reports = Reports::new();
            for second in 0..=seconds {
                assert_eq!(reports.report(second, mana, 631, false), percent);
            }
        }
    }

    #[test]
    fn standing_or_casting_interrupts_the_entire_seated_window() {
        let mut reports = Reports::new();
        assert_eq!(reports.at(0, 334, 631), 52);
        assert_eq!(reports.report(29, 334, 631, false), 52);
        assert_eq!(reports.at(30, 334, 631), 52);
        assert_eq!(reports.at(59, 334, 631), 52);
        assert_eq!(reports.at(60, 334, 631), 100);
    }

    #[test]
    fn an_unknown_maximum_needs_a_nonzero_seated_ceiling() {
        for current in [0, 227] {
            let mut mana = Mana::default();
            let now = Instant::now();
            mana.settle((1, current), true, now);
            assert_eq!(mana.read(1, current, None), None);
            mana.settle((1, current), true, now + FULL_AFTER);
            assert_eq!(mana.read(1, current, None), (current > 0).then_some(100));
        }
    }

    #[test]
    fn seated_plateau_only_counts_from_a_quarter_up() {
        for (mana, first, later) in [(0, 0, 0), (24, 24, 24), (25, 25, 100), (40, 40, 100)] {
            let mut reports = Reports::new();
            assert_eq!(reports.at(0, mana, 100), first);
            assert_eq!(reports.at(600, mana, 100), later);
        }
    }
}
