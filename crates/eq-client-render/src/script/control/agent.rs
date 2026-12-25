//! Optional direct play in an existing local test inbox. Only the executor
//! owns input. An old observation can never authorize a later admission.

use super::{Duration, Instant, Value, VecDeque, protocol};
use crate::online::OnlineState;
use eq_client_script::ExpectedWorld;

pub(super) const POLL: Duration = Duration::from_millis(50);
const MAX_AGE: Duration = Duration::from_secs(2);
// At 50 ms per snapshot the two-second window includes both endpoints.
const MAX_SNAPSHOTS: usize = 41;
// The longest individual movement or turn takes five seconds. Bound
// waiting for input too, even if the controller or its process goes away.
const LIMIT: Duration = Duration::from_secs(7);

#[derive(Default)]
pub(super) struct Observations {
    published: VecDeque<(u64, Instant)>,
    connection: u64,
    world: Option<ExpectedWorld>,
    pub(super) latest: Value,
}

impl Observations {
    pub(super) fn record(&mut self, online: &OnlineState, revision: u64, now: Instant) {
        let world = online.script_world();
        if self.world != world || self.connection != online.connection_revision {
            self.published.clear();
            self.connection = online.connection_revision;
            self.world = world;
        }
        self.latest = if online.in_world() {
            super::observe::snapshot(online)
        } else {
            Value::Null
        };
        if self.latest.is_null() {
            self.published.clear();
            return;
        }
        while self.published.len() >= MAX_SNAPSHOTS
            || self
                .published
                .front()
                .is_some_and(|(_, at)| now.saturating_duration_since(*at) > MAX_AGE)
        {
            self.published.pop_front();
        }
        self.published.push_back((revision, now));
    }

    pub(super) fn authorize(
        &self,
        action: &protocol::Action,
        expected: Option<&ExpectedWorld>,
        online: &OnlineState,
        now: Instant,
    ) -> Result<Guard, &'static str> {
        if expected.is_none()
            || expected != self.world.as_ref()
            || expected != online.script_world().as_ref()
            || self.connection != online.connection_revision
        {
            return Err("world_changed");
        }
        if !online.in_world() {
            return Err("character_unavailable");
        }
        if !self.published.iter().any(|(revision, at)| {
            *revision == action.observed_revision()
                && now
                    .checked_duration_since(*at)
                    .is_some_and(|age| age <= MAX_AGE)
        }) {
            return Err("observation_expired");
        }
        Ok(Guard {
            connection: self.connection,
            started: now,
            target: action.approach_target(),
            empty_cursor: action.requires_empty_cursor(),
        })
    }
}

/// Rechecked by the same guards that withdraw stale script input.
pub(in crate::script) struct Guard {
    connection: u64,
    started: Instant,
    target: Option<(u16, u64)>,
    pub(in crate::script) empty_cursor: bool,
}

impl Guard {
    pub(in crate::script) fn refusal(
        &self,
        online: &OnlineState,
        now: Instant,
    ) -> Option<&'static str> {
        if self.connection != online.connection_revision {
            return Some("Agent connection changed");
        }
        if !online.in_world() {
            return Some("Agent character unavailable");
        }
        if now.saturating_duration_since(self.started) >= LIMIT {
            return Some("Agent action expired");
        }
        if let Some((id, revision)) = self.target {
            let world = online.world();
            if world.target_intent().and_then(|target| target.spawn_id) != Some(id)
                || !world
                    .spawn(id)
                    .is_some_and(|actor| actor.revision == revision)
            {
                return Some("Agent target changed");
            }
        }
        None
    }
}
