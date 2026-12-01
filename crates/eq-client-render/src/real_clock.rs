//! The one place this crate's systems read the real clock.
//!
//! This is the machine's clock, not the game's (the hour in Norrath is
//! [`crate::daylight`]'s). A system that needs the time takes a
//! [`RealClock`] and asks it, and hands the answer on to what it calls, so
//! the read is in one place and a test can set it: a world that holds a
//! [`TestNow`] gives its systems that time instead. Outside a test nothing
//! changes by reading here: [`RealClock::now`] is the clock's time at the
//! moment it is asked.
//!
//! What stays on `Instant::now()` on purpose: a measurement of how long some
//! work took, the frame limiter's own pacing, work on another thread, and
//! the few owners that keep a test clock of their own
//! ([`crate::outbox::Outbox`], the movement controller).
use bevy::ecs::system::SystemParam;
#[cfg(test)]
use bevy::prelude::*;
use std::time::Instant;

/// The time a test put in place of the clock's for the systems of its world.
#[cfg(test)]
#[derive(Resource, Clone, Copy, Debug)]
pub(crate) struct TestNow(pub(crate) Instant);

/// The real clock, for a system.
#[derive(SystemParam)]
pub(crate) struct RealClock<'w> {
    #[cfg(test)]
    test: Option<Res<'w, TestNow>>,
    #[cfg(not(test))]
    world: std::marker::PhantomData<&'w ()>,
}

impl RealClock<'_> {
    /// The time now: the clock's, or the one the test's world holds.
    #[cfg_attr(
        not(test),
        allow(clippy::unused_self, reason = "a test's world can hold the time")
    )]
    pub(crate) fn now(&self) -> Instant {
        #[cfg(test)]
        if let Some(now) = self.test.as_deref() {
            return now.0;
        }
        Instant::now()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use bevy::ecs::system::RunSystemOnce;
    use std::time::Duration;

    #[test]
    fn a_system_reads_the_clock_unless_its_world_holds_a_time() {
        let mut world = World::new();
        let before = Instant::now();
        let read = world.run_system_once(|real: RealClock| real.now()).unwrap();
        assert!(read >= before && read <= Instant::now());
        let set = before + Duration::from_secs(3600);
        world.insert_resource(TestNow(set));
        assert_eq!(
            world.run_system_once(|real: RealClock| real.now()).unwrap(),
            set
        );
    }
}
