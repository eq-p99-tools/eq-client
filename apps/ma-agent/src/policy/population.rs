//! Single-host scheduling for private test residents. No network or client handles.

use std::time::Duration;

use serde_json::Value;

use super::{Goal, Profile, view};

#[cfg(test)]
mod tests;

const DAY: u64 = 86_400;

/// A daily window in the operator's fixed time base. Avoids civil clock transitions.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Routine {
    /// Seconds after midnight, before drift.
    pub start: u32,
    /// Seconds of planned activity.
    pub length: u32,
    /// Maximum additional delay in seconds.
    pub drift: u32,
    /// Count proposals, including refused and unconfirmed ones.
    pub actions: u16,
}

/// Additional preference when otherwise free to look around.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Interest {
    /// Follow the profile without an extra break.
    Scenery,
    /// Spend time with an established group.
    Company,
    /// Wait in a crowded area instead of drawing attention to other players.
    Quiet,
}

impl Interest {
    /// An optional break. Health, human input and pending operations take priority.
    pub fn preference(self, view: &Value) -> Option<Goal> {
        match self {
            Self::Company if view::in_party(view) => Some(Goal::Social),
            Self::Quiet if view["nearby"].as_array().is_some_and(|a| a.len() >= 6) => {
                Some(Goal::Idle)
            }
            _ => None,
        }
    }
}

/// Persistent synthetic identity. An ID is scoped to one operator-owned registry.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Plan {
    /// Stable nonzero number, unrelated to character or account names.
    pub id: u64,
    /// Stable input for independent daily timing.
    pub seed: u64,
    /// Drives health and cadence choices.
    pub profile: Profile,
    /// Drives optional breaks.
    pub interest: Interest,
    /// One opportunity per day, never spilling into the next day.
    pub routine: Routine,
}

impl Plan {
    /// Validate the plan and compute the half-open daily window in seconds from midnight.
    pub fn window(self, day: u64) -> Option<std::ops::Range<u64>> {
        let Routine {
            start,
            length,
            drift,
            actions,
        } = self.routine;
        let (start, length, drift) = (u64::from(start), u64::from(length), u64::from(drift));
        if self.id == 0 || length == 0 || actions == 0 || start + length + drift > DAY {
            return None;
        }
        let offset = start + self.daily_seed(day) % (drift + 1);
        Some(offset..offset + length)
    }

    // Decorrelate adjacent IDs and days, independently of roster order and polling.
    fn daily_seed(self, day: u64) -> u64 {
        let value = self
            .seed
            .wrapping_add(self.id.wrapping_mul(0x9e37_79b9_7f4a_7c15))
            .wrapping_add(day.wrapping_mul(0xbf58_476d_1ce4_e5b9));
        let mixed = (value ^ (value >> 30)).wrapping_mul(0x94d0_49bb_1331_11eb);
        mixed ^ (mixed >> 31)
    }

    /// Whether the routine includes this instant in the configured time base.
    pub fn due(self, now: Duration) -> bool {
        self.window(now.as_secs() / DAY)
            .is_some_and(|w| w.contains(&(now.as_secs() % DAY)))
    }
}
