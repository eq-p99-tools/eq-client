//! Optional direct play in an existing local test inbox. Only the executor
//! owns input. An old observation can never authorize a later admission.

use super::lifecycle::{self, List};
use super::{Duration, Instant, Value, VecDeque, protocol};
use crate::online::OnlineState;
use eq_client_script::{
    ExpectedWorld,
    control::{party, play, social},
};
use std::sync::{Arc, OnceLock};

/// The normal combat owner applies this setting when the server answers.
pub(in crate::script) fn automatic_attack(
    client: eq_client_assets::ui::InstalledClient,
    options: Option<&crate::options::OptionsState>,
) -> bool {
    client.runs_r46_forms() && options.is_some_and(|o| o.options.attack_on_assist)
}

struct Published {
    revision: u64,
    at: Instant,
    target: Option<(u16, u64)>,
    social: social::Observed,
    party: party::Observed,
    actors: Vec<(u16, u64)>,
}

pub(super) const POLL: Duration = Duration::from_millis(50);
const MAX_AGE: Duration = Duration::from_secs(2);
// At 50 ms per snapshot the two-second window includes both endpoints.
const MAX_SNAPSHOTS: usize = 41;
// The longest individual movement or turn takes five seconds. Bound
// waiting for input too, even if the controller or its process goes away.
const LIMIT: Duration = Duration::from_secs(7);

#[derive(Default)]
pub(super) struct Observations {
    published: VecDeque<Published>,
    pub(super) attack_on_assist: bool,
    pub(super) groups: party::Ledger,
    camp_submission: Option<Arc<OnceLock<&'static str>>>,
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
    pub(super) fn bind_camp(&mut self, guard: &Guard) {
        if guard.camp {
            self.camp_submission = Some(guard.submission.clone());
        }
    }

    // A queued sit followed by a refused Leave is not an outstanding logout.
    // Keep the agent from repeating the partial action in this admission.
    fn partial_camp(&self) -> bool {
        self.camp_submission
            .as_ref()
            .and_then(|sent| sent.get())
            .copied()
            == Some("partial_submission")
    }

    /// A press and release may fit between two 50 ms observations. Remember
    /// it even when the player gives control back before the next poll.
    pub(super) fn input(&mut self, active: bool) {
        if active && !self.player_active {
            self.player_input_revision = self.player_input_revision.saturating_add(1);
            if let Some(&Published { revision, .. }) = self.published.back() {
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
            self.groups = party::Ledger::default();
            self.camp_submission = None;
            self.connection = online.connection_revision;
            self.world = world;
        }
        let mut actors = Vec::new();
        self.latest = if online.in_world() {
            super::observe::snapshot_with_actors(online, &mut actors)
        } else {
            Value::Null
        };
        if self.latest.is_null() {
            self.history = super::battle::History::default();
        } else {
            if let Some(report) = self.groups.report(online.world(), now) {
                self.latest["group_operation"] = report;
            }
            self.latest["combat"] = self.history.snapshot(online.world(), names, now, revision);
        }
        let partial = self.partial_camp();
        if let Some(actions) = self.session["capabilities"].as_array_mut() {
            let pending = self.groups.pending(online.world());
            actions.retain(|action| {
                !self.player_active
                    && match action.as_str() {
                        Some("camp") => !partial,
                        Some("assist") => !self.attack_on_assist,
                        Some(
                            "group_invite" | "group_accept" | "group_decline" | "group_leave"
                            | "group_disband" | "group_chat",
                        ) => !pending,
                        Some("target") => !actors.is_empty(),
                        _ => true,
                    }
            });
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
                .is_some_and(|item| now.saturating_duration_since(item.at) > MAX_AGE)
        {
            self.published.pop_front();
        }
        let mut social = social::Observed::capture(online.world());
        if self.attack_on_assist {
            social.disable_assist();
        }
        self.published.push_back(Published {
            social,
            revision,
            at: now,
            target: play::target(online.world()),
            party: party::Observed::capture(online.world()),
            actors,
        });
    }

    fn observation(&self, revision: u64, now: Instant) -> Option<&Published> {
        self.published.iter().find(|item| {
            item.revision == revision
                && now
                    .checked_duration_since(item.at)
                    .is_some_and(|age| age <= MAX_AGE)
        })
    }

    pub(super) fn saw_actor(&self, action: &protocol::Action, now: Instant) -> bool {
        action.selection().is_none_or(|(_, id, rev)| {
            self.observation(action.observed_revision(), now)
                .is_some_and(|seen| seen.actors.contains(&(id, rev)))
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
        if self.observation(request.observed_revision, now).is_none() {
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
            social: None,
            party: None,
            ticket: None,
            submission: Arc::default(),
            camp_attempt: Arc::default(),
            empty_cursor: false,
            battle: None,
            camp: false,
            speaking: false,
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
        if action.is_camp() {
            if online.world().camp_requested() {
                return Err("already_camping");
            }
            if self.partial_camp() {
                return Err("partial_submission");
            }
            if !play::offered(online.world(), "camp") {
                return Err("command_unavailable");
            }
        }
        if self.player_active
            || self
                .reclaimed_through
                .is_some_and(|last| action.observed_revision() <= last)
        {
            return Err("player_takeover");
        }
        let observed = self
            .observation(action.observed_revision(), now)
            .ok_or("observation_expired")?;
        if let Some(request) = action.social() {
            if request.kind() == "assist" && self.attack_on_assist {
                return Err("attack_on_assist");
            }
            request.check(online.world(), &observed.social)?;
        }
        if (action.group_request().is_some()
            || action
                .social()
                .is_some_and(|request| request.kind().starts_with("group_")))
            && self.groups.pending(online.world())
        {
            return Err("group_pending");
        }
        let guard = Guard {
            submission: Arc::default(),
            camp_attempt: Arc::default(),
            ticket: None,
            connection: self.connection,
            started: now,
            target: action.required_target(),
            entry: None,
            battle: action
                .combat()
                .map(|command| self.history.guard(command))
                .transpose()?,
            camp: action.is_camp(),
            speaking: action.speech().is_some(),
            social: action
                .social()
                .map(|request| (request.clone(), observed.social.clone())),
            party: action
                .group_request()
                .map(|request| (request, observed.party)),
            empty_cursor: action.requires_empty_cursor(),
        };
        if guard.speaking && !play::offered(online.world(), "say") {
            return Err("command_unavailable");
        }
        if guard.battle.is_some() && guard.target.is_some() && guard.target != observed.target {
            return Err("target_changed");
        }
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
    speaking: bool,
    target: Option<(u16, u64)>,
    social: Option<(social::Social, social::Observed)>,
    party: Option<(party::GroupRequest, party::Observed)>,
    ticket: Option<party::Ticket>,
    pub(in crate::script) empty_cursor: bool,
    pub(super) camp_attempt: Arc<OnceLock<u64>>,
    pub(in crate::script) submission: Arc<OnceLock<&'static str>>,
}

impl Guard {
    pub(super) fn bind_party(&mut self, ledger: &mut party::Ledger, online: &OnlineState, id: u64) {
        if let Some((request, _)) = self.party {
            self.ticket = Some(ledger.prepare(online.world(), id, request));
        }
    }

    pub(in crate::script) fn chat_submitted(&mut self) {
        self.social = None;
        let _ = self.submission.set("local_queue");
    }

    // The player's plain slash is deferred and reads the selection when
    // the slash system runs. This request already names its observed actor.
    pub(in crate::script) fn submit_assist(
        &mut self,
        online: &OnlineState,
        now: Instant,
        outbox: &crate::outbox::Outbox,
    ) -> Result<(), &'static str> {
        if let Some(reason) = self.refusal(online, now) {
            return Err(reason);
        }
        let (request, _) = self
            .social
            .as_ref()
            .filter(|(request, _)| request.kind() == "assist")
            .ok_or("command_unavailable")?;
        let world = online.world();
        let stamp = outbox.stamp(world).map_err(|_| "command_unavailable")?;
        outbox
            .send(world, request.command(world, stamp)?)
            .map_err(|_| "command_unavailable")?;
        self.slash_submitted(online, now);
        Ok(())
    }

    pub(in crate::script) fn slash_failed(&self, outbox: &crate::outbox::Outbox) {
        if self.camp && outbox.sent_sit() {
            let _ = self.submission.set("partial_submission");
        }
    }

    // Once submitted, a cleared invitation or a camp in progress can
    // be the response. Keep checking the connection and deadline.
    pub(in crate::script) fn slash_submitted(&mut self, online: &OnlineState, now: Instant) {
        if self.camp {
            let _ = self.camp_attempt.set(online.world().camp_attempts().0);
        }
        if self.social.take().is_some() || self.camp || self.party.is_some() {
            let _ = self.submission.set("local_queue");
        }
        if let Some(ticket) = self.ticket.take() {
            ticket.submitted(online.world(), now);
        }
        if self.party.take().is_some() {
            self.target = None;
        }
        self.speaking = false;
        self.camp = false;
    }

    // The same typed command invites a target or accepts an invitation.
    // Check both at receipt and again before it reaches the command owner.
    fn group_refusal(&self, online: &OnlineState) -> Option<&'static str> {
        let (request, seen) = self.party?;
        request.check(online.world(), seen).err()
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
        if let Some((request, seen)) = &self.social {
            return request.check(online.world(), seen).err();
        }
        if self.speaking && !play::offered(online.world(), "say") {
            return Some("command_unavailable");
        }
        if self.camp && !play::offered(online.world(), "camp") {
            return Some(if online.world().camp_requested() {
                "already_camping"
            } else {
                "command_unavailable"
            });
        }
        if self.party.is_some() {
            return self.group_refusal(online);
        }
        if let Some((id, revision)) = self.target {
            let world = online.world();
            if play::target(world) != Some((id, revision)) {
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
