//! Optional direct play in an existing local test inbox. Only the executor
//! owns input. An old observation can never authorize a later admission.

use super::lifecycle::{self, List};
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
    pub(super) session: Value,
    player_input_revision: u64,
    player_active: bool,
    reclaimed_through: Option<u64>,
    history: super::battle::History,
    list: Option<List>,
}

impl Observations {
    /// A press and release may fit between two 50 ms observations. Remember
    /// it even when the player gives control back before the next poll.
    pub(super) fn input(&mut self, active: bool) {
        if active && !self.player_active {
            self.player_input_revision = self.player_input_revision.saturating_add(1);
            if let Some(&(revision, _)) = self.published.back() {
                self.reclaimed_through = Some(revision);
            }
            self.published.clear();
        }
        self.player_active = active;
    }

    pub(super) fn record(
        &mut self,
        online: &OnlineState,
        revision: u64,
        now: Instant,
        screen: Option<crate::login::Screen>,
        names: Option<&crate::spellbook::SpellNames>,
    ) {
        let list = if screen == Some(crate::login::Screen::Characters) {
            List::current(online)
        } else {
            None
        };
        if self.list != list {
            self.published.clear();
            self.list = list;
        }
        self.session = lifecycle::snapshot(online, screen, self.list.as_ref());
        let world = online.script_world();
        if self.world != world || self.connection != online.connection_revision {
            self.published.clear();
            self.history = super::battle::History::default();
            self.connection = online.connection_revision;
            self.world = world;
        }
        self.latest = if online.in_world() {
            super::observe::snapshot(online)
        } else {
            Value::Null
        };
        if self.latest.is_null() {
            self.history = super::battle::History::default();
        } else {
            self.latest["combat"] = self.history.snapshot(online.world(), names, now, revision);
        }
        if self.latest.is_null() && self.list.is_none() {
            self.published.clear();
            return;
        }
        if !self.latest.is_null() {
            self.latest["player_input_revision"] = self.player_input_revision.into();
            self.latest["player_active"] = self.player_active.into();
        }
        if self.player_active {
            self.reclaimed_through = Some(revision);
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

    fn fresh(&self, revision: u64, now: Instant) -> bool {
        self.published.iter().any(|(id, at)| {
            *id == revision
                && now
                    .checked_duration_since(*at)
                    .is_some_and(|age| age <= MAX_AGE)
        })
    }

    pub(super) fn enter(
        &self,
        request: protocol::EnterWorld,
        online: &OnlineState,
        now: Instant,
    ) -> Result<Guard, &'static str> {
        if self.player_active
            || self
                .reclaimed_through
                .is_some_and(|last| request.observed_revision <= last)
        {
            return Err("player_takeover");
        }
        if !self.fresh(request.observed_revision, now) {
            return Err("observation_expired");
        }
        let list = self
            .list
            .as_ref()
            .filter(|list| {
                self.connection == online.connection_revision
                    && List::current(online).as_ref() == Some(*list)
            })
            .ok_or("selection_changed")?;
        let name = list
            .resolve(request.selection_id, request.slot)
            .ok_or("selection_changed")?;
        Ok(Guard {
            connection: self.connection,
            started: now,
            target: None,
            inviting: false,
            accepting: None,
            empty_cursor: false,
            battle: None,
            camp: false,
            entry: Some(Entry {
                list: list.clone(),
                name,
                stage: Stage::Waiting,
            }),
        })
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
        if action.is_camp() && online.world().camp().is_some() {
            return Err("already_camping");
        }
        if self.player_active
            || self
                .reclaimed_through
                .is_some_and(|last| action.observed_revision() <= last)
        {
            return Err("player_takeover");
        }
        if !self.fresh(action.observed_revision(), now) {
            return Err("observation_expired");
        }
        let guard = Guard {
            connection: self.connection,
            started: now,
            target: action.required_target(),
            entry: None,
            battle: action
                .combat()
                .map(|command| self.history.guard(command))
                .transpose()?,
            camp: action.is_camp(),
            inviting: action.invites_target(),
            accepting: action.accepted_invitation(),
            empty_cursor: action.requires_empty_cursor(),
        };
        if guard.battle.is_some()
            && let Some(reason) = guard.refusal(online, now)
        {
            return Err(reason);
        }
        if let Some(reason) = guard.group_refusal(online) {
            return Err(reason);
        }
        Ok(guard)
    }
}

/// Rechecked by the same guards that withdraw stale script input.
pub(in crate::script) struct Guard {
    connection: u64,
    started: Instant,
    pub(in crate::script) battle: Option<super::battle::Battle>,
    entry: Option<Entry>,
    camp: bool,
    target: Option<(u16, u64)>,
    inviting: bool,
    accepting: Option<u64>,
    pub(in crate::script) empty_cursor: bool,
}

impl Guard {
    // Once submitted, a cleared invitation or a camp in progress can
    // be the response. Keep checking the connection and deadline.
    pub(in crate::script) fn slash_submitted(&mut self) {
        if self.inviting {
            self.target = None;
            self.inviting = false;
        }
        self.accepting = None;
        self.camp = false;
    }

    // The same typed command invites a target or accepts an invitation.
    // Check both at receipt and again before it reaches the command owner.
    fn group_refusal(&self, online: &OnlineState) -> Option<&'static str> {
        let world = online.world();
        if let Some(expected) = self.accepting {
            if world
                .group_invitation_id()
                .map(eq_client_core::group::InvitationId::get)
                != Some(expected)
            {
                return Some("invitation_changed");
            }
        } else if self.inviting {
            if world.group_invitation().is_some() {
                return Some("invitation_changed");
            }
            let selected = world.target_intent().and_then(|target| target.spawn_id);
            if !self.target.is_some_and(|(id, revision)| {
                selected == Some(id)
                    && !world.is_player(id)
                    && world.spawn(id).is_some_and(|actor| {
                        actor.revision == revision
                            && actor.state.kind == eq_client_core::SpawnKind::Player
                    })
            }) {
                return Some("target_changed");
            }
        }
        None
    }

    pub(in crate::script) fn refusal(
        &self,
        online: &OnlineState,
        now: Instant,
    ) -> Option<&'static str> {
        if self.connection != online.connection_revision {
            return Some("Agent connection changed");
        }
        if now.saturating_duration_since(self.started) >= LIMIT {
            return Some("Agent action expired");
        }
        if let Some(entry) = &self.entry {
            return entry.refusal(online);
        }
        if !online.in_world() {
            return Some("Agent character unavailable");
        }
        if let Some(battle) = &self.battle {
            let reason = battle.refusal(online.world());
            if reason.is_some() || battle.finished() {
                return reason;
            }
        }
        if self.camp && online.world().camp().is_some() {
            return Some("Already camping");
        }
        if self.inviting || self.accepting.is_some() {
            return self.group_refusal(online);
        }
        if let Some((id, revision)) = self.target {
            let world = online.world();
            if world.target_intent().and_then(|target| target.spawn_id) != Some(id)
                || world.spawn(id).map(|actor| actor.revision) != Some(revision)
            {
                return Some(if self.battle.is_some() {
                    "target_changed"
                } else {
                    "Agent target changed"
                });
            }
        }
        None
    }
}

struct Entry {
    list: List,
    name: String,
    stage: Stage,
}

enum Stage {
    Waiting,
    Ready(std::sync::OnceLock<bool>),
}

impl Entry {
    fn refusal(&self, online: &OnlineState) -> Option<&'static str> {
        if let Stage::Ready(result) = &self.stage
            && let Some(sent) = result.get()
        {
            return (!sent).then_some("Character entry unavailable");
        }
        (List::current(online).as_ref() != Some(&self.list))
            .then_some("Agent character list changed")
    }
}

impl Guard {
    pub(super) fn listed_name(&self) -> Option<String> {
        self.entry.as_ref().map(|entry| entry.name.clone())
    }

    pub(in crate::script) fn request_entry(&mut self) {
        if let Some(entry) = &mut self.entry {
            entry.stage = Stage::Ready(std::sync::OnceLock::new());
        }
    }

    pub(super) fn take_entry(
        &self,
        online: &OnlineState,
        now: Instant,
    ) -> Option<(&str, &std::sync::OnceLock<bool>)> {
        let entry = self.entry.as_ref()?;
        if let Stage::Ready(result) = &entry.stage
            && result.get().is_none()
            && self.refusal(online, now).is_none()
        {
            Some((&entry.name, result))
        } else {
            None
        }
    }
}
