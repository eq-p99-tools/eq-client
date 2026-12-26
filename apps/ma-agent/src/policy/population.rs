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

mod controls;
mod store;
use std::{
    collections::BTreeMap,
    io::{self, Error, Result},
    path::Path,
};

use super::Resident;
use store::Registry;

/// Hard ceiling on registry size. It does not represent measured server capacity.
pub const MAX_RESIDENTS: usize = 100;

/// Bound all reservations, including unfinished stops and interrupted sessions.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Limits {
    /// Concurrent reservations, at most the roster size.
    pub active: usize,
    /// Minimum whole seconds between start requests. Must be positive.
    pub gap_seconds: u16,
}

/// One start opportunity per registry ID and day.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Ticket {
    /// Resident ID.
    pub id: u64,
    /// Epoch day when authority was reserved.
    pub day: u64,
}

/// Recovery never guesses whether a session is still live.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Phase {
    /// No owner.
    Offline,
    /// A start request awaits confirmation.
    Starting,
    /// The host confirmed a start.
    Running,
    /// The host must stop and reconcile.
    Stopping,
    /// Recovered an occupied reservation. Only reconciliation is allowed.
    Interrupted,
}

/// Current operator view of one resident.
#[derive(Clone, Copy, Debug)]
pub struct Status {
    /// Session identity to use with control requests.
    pub ticket: Option<Ticket>,
    /// Lifecycle state.
    pub phase: Phase,
    /// Explicit pause survives restart.
    pub paused: bool,
    /// Consumed daily action budget.
    pub actions: u16,
    /// Decision revision still awaiting definitive resolution.
    pub pending: Option<u64>,
}

struct Entry {
    plan: Plan,
    last_day: Option<u64>,
    status: Status,
    policy: Resident,
}

impl Entry {
    fn new(plan: Plan) -> Self {
        Self {
            plan,
            status: Status {
                ticket: None,
                phase: Phase::Offline,
                paused: false,
                actions: 0,
                pending: None,
            },
            last_day: None,
            policy: Resident::new(plan.profile, plan.seed),
        }
    }
    fn due(&self, now: Duration) -> bool {
        self.last_day == Some(now.as_secs() / DAY) && self.plan.due(now)
    }
}

/// Exclusive coordinator for one private registry. Run on a worker thread.
/// Checkpoint errors disable further writes until recovery via open.
pub struct Population {
    registry: Registry,
    limits: Limits,
    entries: BTreeMap<u64, Entry>,
    clock: Duration,
    next: Duration,
}

fn invalid() -> Error {
    Error::new(
        io::ErrorKind::InvalidData,
        "invalid resident plan, time or transition",
    )
}

fn roster(plans: Vec<Plan>, limits: Limits) -> Result<BTreeMap<u64, Entry>> {
    if plans.len() > MAX_RESIDENTS
        || !(1..=plans.len()).contains(&limits.active)
        || limits.gap_seconds == 0
    {
        return Err(invalid());
    }
    let mut entries = BTreeMap::new();
    for plan in plans {
        if plan.window(0).is_none() || entries.insert(plan.id, Entry::new(plan)).is_some() {
            return Err(invalid());
        }
    }
    Ok(entries)
}

impl Population {
    /// Create an exclusive registry in a new child of a trusted private directory.
    /// # Errors
    /// Rejects existing directories, invalid plans, duplicate IDs and storage errors.
    pub fn create(path: &Path, plans: Vec<Plan>, limits: Limits) -> Result<Self> {
        let entries = roster(plans, limits)?;
        let mut result = Self {
            registry: Registry::create(path)?,
            limits,
            entries,
            clock: Duration::ZERO,
            next: Duration::ZERO,
        };
        result.save()?;
        Ok(result)
    }

    /// Reopen exclusively. Every unclosed ticket returns as interrupted.
    /// # Errors
    /// Rejects competing writers and missing, invalid or unreadable records.
    pub fn open(path: &Path) -> Result<Self> {
        Registry::open(path)
    }

    /// Stable roster order for dispatch and recovery.
    pub fn plans(&self) -> impl Iterator<Item = Plan> + '_ {
        self.entries.values().map(|entry| entry.plan)
    }

    /// Operator status. Only an explicit finish releases the reservation.
    pub fn status(&self, id: u64) -> Option<Status> {
        self.entries.get(&id).map(|entry| entry.status)
    }

    /// Most recent reserved epoch day, including a finished visit.
    pub fn last_reservation_day(&self, id: u64) -> Option<u64> {
        self.entries.get(&id)?.last_day
    }

    fn advance(&mut self, now: Duration) -> Result<()> {
        self.registry.check()?;
        if now < self.clock {
            return Err(invalid());
        }
        self.clock = now;
        Ok(())
    }

    fn owner(&mut self, ticket: Ticket) -> Result<&mut Entry> {
        self.registry.check()?;
        self.entries
            .get_mut(&ticket.id)
            .filter(|e| e.status.ticket == Some(ticket))
            .ok_or_else(invalid)
    }

    /// Mark expired sessions for stopping and reserve at most one new session.
    /// Supply elapsed time since a fixed epoch shared across restarts.
    /// # Errors
    /// Rejects clock reversal and storage failures. Never launch on error.
    pub fn tick(&mut self, now: Duration) -> Result<Option<Ticket>> {
        self.advance(now)?;
        let mut busy = 0;
        for entry in self.entries.values_mut() {
            if entry.status.ticket.is_some() {
                busy += 1;
                if !entry.due(now) && matches!(entry.status.phase, Phase::Starting | Phase::Running)
                {
                    entry.status.phase = Phase::Stopping;
                }
            }
        }
        if busy >= self.limits.active || now < self.next {
            return Ok(None);
        }
        let day = now.as_secs() / DAY;
        let Some(entry) = self
            .entries
            .values_mut()
            .filter(|e| {
                !e.status.paused
                    && e.status.ticket.is_none()
                    && e.last_day.is_none_or(|last| last < day)
                    && e.plan.due(now)
            })
            .min_by_key(|e| (e.last_day, e.plan.daily_seed(day)))
        else {
            return Ok(None);
        };
        let ticket = Ticket {
            id: entry.plan.id,
            day,
        };
        entry.last_day = Some(day);
        entry.status.phase = Phase::Starting;
        entry.status.ticket = Some(ticket);
        entry.status.actions = 0;
        entry.policy = Resident::new(entry.plan.profile, entry.plan.daily_seed(day));
        self.next = now.saturating_add(Duration::from_secs(u64::from(self.limits.gap_seconds)));
        self.save()?;
        Ok(Some(ticket))
    }

    /// Record an actual host confirmation after rechecking the current tick.
    /// # Errors
    /// Requires an unpaused starting ticket and current ownership.
    pub fn confirm_start(&mut self, ticket: Ticket) -> Result<()> {
        let now = self.clock;
        let e = self.owner(ticket)?;
        if e.status.phase != Phase::Starting || e.status.paused || !e.due(now) {
            return Err(invalid());
        }
        e.status.phase = Phase::Running;
        Ok(())
    }

    /// Request a stop. The host handles actual cancellation independently.
    /// # Errors
    /// Rejects an unknown ticket or lost writer.
    pub fn stop(&mut self, ticket: Ticket) -> Result<()> {
        self.owner(ticket)?.status.phase = Phase::Stopping;
        Ok(())
    }

    /// After the host has confirmed the session is gone, release its reservation.
    /// # Errors
    /// Refuses stale tickets, running sessions, unresolved work or storage failures.
    pub fn finish(&mut self, ticket: Ticket) -> Result<()> {
        let e = self.owner(ticket)?;
        if !matches!(e.status.phase, Phase::Interrupted | Phase::Stopping)
            || e.status.pending.is_some()
        {
            return Err(invalid());
        }
        e.status.ticket = None;
        e.status.phase = Phase::Offline;
        self.save()
    }
}
