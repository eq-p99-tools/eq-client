//! One private client, one outstanding receipt and only the runs we started.
use std::{path::Path, time::Duration};

use eq_client_script::{
    control::protocol::{MAX_MESSAGE_BYTES, VERSION},
    execution::PLAYER_TAKEOVER,
};
use serde_json::{Value, json};

use crate::{
    exchange::Exchange,
    observation::{Snapshot, observation, paged_observation, session_state, snapshot},
};

const TIMEOUT: Duration = Duration::from_secs(2);
const MISMATCH: &str = "receipt_mismatch";
type Reply = Result<Value, String>;
pub(super) struct Tick<'a> {
    pub now: &'a dyn Fn() -> Duration,
    pub pause: &'a mut dyn FnMut(Duration) -> bool,
}

// Bind diagnostics to the action we actually submitted, even when the
// receipt was late or the result has moved into the history.
#[derive(Clone, Copy)]
struct OwnedRun {
    id: u64,
    target: bool,
    party: bool,
    camp: bool,
    connection: Option<u64>,
}

struct Continuation {
    page: Value,
    since: Duration,
    delivered: bool,
}

// Consumption of an action or a group wait cannot move the event cursor.
// Remember its original admission and control state independently.
struct ChangeCursor {
    cursor: u64,
    scope: Value,
}

impl ChangeCursor {
    fn from_view(view: &Value) -> Option<Self> {
        Some(Self {
            cursor: view["event_cursor"].as_u64()?,
            scope: json!({
                "world":view["world"], "connection_revision":view["connection_revision"],
                "player_input_revision":view["player_input_revision"], "player_active":view["player_active"]
            }),
        })
    }
}

pub(super) struct Control {
    files: Exchange,
    instance: Option<String>,
    revision: u64,
    processed: u64,
    session: Option<Value>,
    seen: Option<Value>,
    continuation: Option<Continuation>,
    stream: Option<ChangeCursor>,
    // A comparison survives dispatch. It cannot authorize another action.
    watched: Option<Value>,
    pending: Option<(Value, Option<u64>)>,
    owned: Option<OwnedRun>,
}

impl Control {
    pub(super) fn attach(root: &Path) -> Result<Self, &'static str> {
        let mut control = Self {
            files: Exchange::attach(root)?,
            instance: None,
            revision: 0,
            processed: 0,
            session: None,
            seen: None,
            continuation: None,
            stream: None,
            watched: None,
            pending: None,
            owned: None,
        };
        control.status()?;
        Ok(control)
    }

    fn status(&mut self) -> Result<Value, &'static str> {
        self.status_for(false)
    }

    // Only read final evidence from the headless process we already attached to.
    fn status_for(&mut self, read_final: bool) -> Result<Value, &'static str> {
        let doc = self.files.status()?;
        let instance = doc["instance"]
            .as_str()
            .filter(|id| {
                (1..=64).contains(&id.len())
                    && id
                        .bytes()
                        .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_'))
            })
            .ok_or("invalid_status")?;
        if self.instance.as_deref().is_some_and(|old| old != instance) {
            return Err("instance_changed");
        }
        let closed = read_final
            && self.instance.is_some()
            && doc["client_state"] == "closed"
            && doc["session"]["host"] == "headless";
        if doc["version"].as_u64() != Some(VERSION) || (!closed && doc["client_state"] != "open") {
            return Err("client_unavailable");
        }
        let counter = |key: &str, min| {
            doc[key]
                .as_u64()
                .filter(|&n| n >= min)
                .ok_or("status_regressed")
        };
        let revision = counter("revision", self.revision)?;
        self.processed = counter("last_processed_id", self.processed)?;
        self.revision = revision;
        self.instance.get_or_insert_with(|| instance.to_owned());
        Ok(doc)
    }

    fn wait(
        &mut self,
        tick: &mut Tick<'_>,
        limit: Duration,
        read_final: bool,
        ready: impl Fn(&Value) -> Result<bool, &'static str>,
    ) -> Result<Option<Value>, &'static str> {
        let deadline = (tick.now)() + limit;
        loop {
            let status = self.status_for(read_final)?;
            if ready(&status)? {
                return Ok(Some(status));
            }
            let pause = deadline
                .saturating_sub((tick.now)())
                .min(Duration::from_millis(25));
            if pause.is_zero() || !(tick.pause)(pause) {
                return Ok(None);
            }
        }
    }

    pub(super) fn call(&mut self, name: &str, args: &Value, tick: &mut Tick<'_>) -> Reply {
        match name {
            "session_state" => {
                self.session = None;
                self.seen = None;
                self.stream = None;
                let view = session_state(&self.status_for(true)?)?;
                self.session = Some(view.clone());
                Ok(view)
            }
            "observe" => {
                self.session = None;
                self.stream = None;
                self.seen = None;
                self.watched = None;
                let (view, page) = paged_observation(&self.status()?)?;
                self.stream = ChangeCursor::from_view(&view);
                // Reopening a stalled status cannot refresh its page. The
                // revision counter is monotonic for the attached process.
                self.continuation = page.map(|page| {
                    let since = self
                        .continuation
                        .as_ref()
                        .filter(|old| old.page["revision"] == page["revision"])
                        .map_or_else(tick.now, |old| old.since);
                    Continuation {
                        page,
                        since,
                        delivered: false,
                    }
                });
                self.seen = Some(view.clone());
                Ok(view)
            }
            "nearby_page" => self.nearby_page(
                args["revision"].as_u64().ok_or("invalid_arguments")?,
                tick.now,
            ),
            "changes_since" => {
                self.changes_since(args["cursor"].as_u64().ok_or("invalid_arguments")?)
            }
            "operation" if self.pending.is_some() => self.receipt(tick),
            "operation" => self.operation(args["wait_ms"].as_u64().unwrap_or(0), tick),
            _ if self.pending.is_some() => Err("check_pending_receipt".into()),
            "camp" | "enter_world" => self.lifecycle(name, args, tick),
            "wait_group" => self.wait_group(args["wait_ms"].as_u64().unwrap_or(0), tick),
            "stop" => {
                let status = self.status()?;
                let id = self.owned.ok_or("not_active_owner")?.id;
                let run = &status["run"];
                if args["run_id"] != id || !owned_run(run, id) || terminal(run) != Ok(false) {
                    return Err("not_active_owner".into());
                }
                self.publish(&status, json!({"op":"stop","run_id":id}), tick)
            }
            kind if eq_client_script::control::protocol::DIRECT_ACTIONS.contains(&kind) => {
                self.action(name, args, tick, |_, _| Ok(()))
            }
            _ => Err("invalid_arguments".into()),
        }
    }

    fn checked_snapshot(&mut self, status: &Value) -> Result<Snapshot, &'static str> {
        let Some(stream) = &self.stream else {
            return snapshot(status, None);
        };
        let result = snapshot(status, Some(stream.cursor)).and_then(|current| {
            same_control(&stream.scope, &current.view)?;
            Ok(current)
        });
        if result.is_err() {
            // Only a fresh observation may authorize another action or page.
            // Preserve the page's original clock, run ownership and receipts.
            self.seen = None;
            self.watched = None;
            self.stream = None;
        }
        result
    }

    fn changes_since(&mut self, cursor: u64) -> Reply {
        let Some(stream) = &self.stream else {
            return Err(if self.seen.is_some() {
                "changes_unavailable"
            } else {
                "observe_first"
            }
            .into());
        };
        if stream.cursor != cursor {
            return Err("cursor_changed".into());
        }
        let status = self.status()?;
        let changes = self
            .checked_snapshot(&status)?
            .changes
            .ok_or("resync_required")?;
        self.stream.as_mut().ok_or("observe_first")?.cursor =
            changes["cursor"].as_u64().ok_or("invalid_status")?;
        Ok(changes)
    }

    // The cursor names a frozen page from this attachment. Checking a
    // heartbeat must never extend its age or splice in newer actors.
    fn nearby_page(&mut self, revision: u64, now: &dyn Fn() -> Duration) -> Reply {
        let status = self.status()?;
        let Snapshot {
            view: current,
            page: more,
            ..
        } = self.checked_snapshot(&status)?;
        let seen = self.seen.as_ref().ok_or("observe_first")?;
        let continuation = self.continuation.as_mut().ok_or("page_unavailable")?;
        let page = &continuation.page;
        if seen["nearby_next"] != revision || page["revision"] != revision {
            return Err("page_changed".into());
        }
        if now().saturating_sub(continuation.since) > TIMEOUT {
            return Err("observation_expired".into());
        }
        same_control(seen, &current)?;
        let actors = page["nearby"].as_array().ok_or("invalid_status")?;
        for actor in actors {
            if !contains_actor(&current, actor)
                && !more.as_ref().is_some_and(|p| contains_actor(p, actor))
            {
                return Err("actor_changed".into());
            }
        }
        continuation.delivered = true;
        Ok(page.clone())
    }

    fn lifecycle(&mut self, name: &str, args: &Value, tick: &mut Tick<'_>) -> Reply {
        let seen = self.session.take().ok_or("session_state_first")?;
        self.status()?;
        let revision = self.revision;
        let status = self
            .wait(tick, TIMEOUT, false, |doc| {
                Ok(doc["revision"].as_u64() > Some(revision))
            })?
            .ok_or("stale_status")?;
        let current = session_state(&status)?;
        for view in [&seen, &current] {
            if !view["capabilities"]
                .as_array()
                .is_some_and(|verbs| verbs.iter().any(|verb| verb == name))
            {
                return Err("unsupported_action".into());
            }
        }
        if seen["host"] != current["host"] {
            return Err("host_changed".into());
        }
        let request = if name == "camp" {
            same_world(&seen, &current)?;
            if seen["phase"] != "world" || current["phase"] != "world" {
                return Err("character_unavailable".into());
            }
            json!({"op":"act","action":{"kind":"camp"},"expected_world":current["world"],"observed_revision":seen["revision"]})
        } else {
            if current["connection_revision"] != seen["connection_revision"]
                || current["selection"] != seen["selection"]
                || !current["selection"]["choices"]
                    .as_array()
                    .is_some_and(|choices| {
                        choices.iter().any(|entry| entry["slot"] == args["slot"])
                    })
            {
                return Err("selection_changed".into());
            }
            json!({"op":"enter_world","selection_id":current["selection"]["id"],"slot":args["slot"],"observed_revision":seen["revision"]})
        };
        self.publish(&status, request, tick)
    }

    fn action(
        &mut self,
        name: &str,
        args: &Value,
        tick: &mut Tick<'_>,
        guard: impl FnOnce(&Value, &Value) -> Result<(), &'static str>,
    ) -> Reply {
        if self.seen.is_none() {
            return Err("observe_first".into());
        }
        self.status()?;
        let previous = self.revision;
        let status = self
            .wait(tick, TIMEOUT, false, |doc| {
                Ok(doc["revision"].as_u64() > Some(previous))
            })?
            .ok_or("stale_status")?;
        let Snapshot {
            view: current,
            page: more,
            ..
        } = self.checked_snapshot(&status)?;
        let seen = self.seen.as_ref().ok_or("observe_first")?;
        guard(&status, &current)?;
        let action = checked_action(name, args, seen, &current)?;
        if name == "target" {
            let delivered = self
                .continuation
                .as_ref()
                .filter(|p| p.delivered && p.page["revision"] == seen["revision"])
                .map(|p| &p.page);
            for (view, extra) in [(seen, delivered), (&current, more.as_ref())] {
                if !contains_actor(view, args) && !extra.is_some_and(|p| contains_actor(p, args)) {
                    return Err("actor_changed".into());
                }
            }
        }
        // A newer heartbeat verifies liveness. It must not renew an old
        // observation or let the caller borrow a newer player's authority.
        let revision = seen["revision"].clone();
        self.watched = self.seen.take();
        self.publish(
            &status,
            json!({
                "op":"act","action":action,"expected_world":current["world"],
                "observed_revision":revision
            }),
            tick,
        )
    }

    /// Time spent serving a neighbour cannot count as a current heartbeat.
    pub(super) fn fresh_view(&mut self, tick: &mut Tick<'_>) -> Reply {
        self.status()?;
        self.next_view(tick)
    }

    pub(super) fn turn(
        &mut self,
        heading: u16,
        tick: &mut Tick<'_>,
        guard: impl FnOnce(&Value) -> Result<(), &'static str>,
    ) -> Reply {
        self.action("face", &json!({"heading":heading}), tick, |status, view| {
            idle(status)?;
            guard(view)
        })
    }

    pub(super) fn receipt_pending(&self) -> bool {
        self.pending.is_some()
    }

    /// A watcher must see a heartbeat after attaching and between decisions.
    pub(super) fn next_view(&mut self, tick: &mut Tick<'_>) -> Reply {
        self.continuation = None;
        self.stream = None;
        self.seen = None;
        let revision = self.revision;
        let status = self
            .wait(tick, TIMEOUT, false, |doc| {
                Ok(doc["revision"].as_u64() > Some(revision))
            })?
            .ok_or("stale_status")?;
        idle(&status)?;
        if self.pending.is_some() {
            return Err("control_busy".into());
        }
        let view = observation(&status)?;
        self.stream = ChangeCursor::from_view(&view);
        self.seen = Some(view.clone());
        Ok(view)
    }

    fn wait_group(&mut self, millis: u64, tick: &mut Tick<'_>) -> Reply {
        let baseline = self
            .seen
            .take()
            .or_else(|| self.watched.take())
            .ok_or("observe_first")?;
        require_group(&baseline)?;
        let change = self.wait(tick, Duration::from_millis(millis), false, |doc| {
            let view = observation(doc)?;
            same_world(&baseline, &view)?;
            require_group(&view)?;
            Ok(view["group_operation"] != baseline["group_operation"]
                || view["group"] != baseline["group"]
                || view["group_invitation"] != baseline["group_invitation"])
        })?;
        let Some(doc) = change else {
            self.watched = Some(baseline);
            let mut result = json!({"changed":false});
            if let Some(report) = self
                .watched
                .as_ref()
                .and_then(|view| view.get("group_operation"))
            {
                result["group_operation"] = report.clone();
            }
            return Ok(result);
        };
        let view = observation(&doc)?;
        let mut result = json!({
            "changed": true, "revision": view["revision"],
            "group": view["group"], "group_invitation": view["group_invitation"]
        });
        if let Some(report) = view.get("group_operation") {
            result["group_operation"] = report.clone();
        }
        self.watched = Some(view);
        Ok(result)
    }

    fn publish(&mut self, status: &Value, mut request: Value, tick: &mut Tick<'_>) -> Reply {
        let id = self
            .processed
            .checked_add(1)
            .ok_or("request_ids_exhausted")?;
        if status["control_health"] != "ready" {
            return Err("control_unavailable".into());
        }
        request["version"] = json!(VERSION);
        request["instance"] = json!(self.instance);
        request["id"] = json!(id);
        self.files.publish(&request, self.processed)?;
        self.pending = Some((request, status["agent"]["connection_revision"].as_u64()));
        self.receipt(tick)
    }

    fn receipt(&mut self, tick: &mut Tick<'_>) -> Reply {
        let id = self
            .pending
            .as_ref()
            .and_then(|(r, _)| r["id"].as_u64())
            .ok_or(MISMATCH)?;
        let status = self
            .wait(tick, TIMEOUT, true, |doc| {
                Ok(doc["last_processed_id"].as_u64() >= Some(id))
            })?
            .ok_or("receipt_unconfirmed")?;
        let reply = &status["last_request"];
        let (request, connection) = self.pending.as_ref().ok_or(MISMATCH)?;
        // A racing writer can pick the same number. Never adopt its receipt.
        if self.processed != id
            || reply["id"] != id
            || self.files.inbox()?.as_ref() != Some(request)
        {
            return Err(MISMATCH.into());
        }
        if reply["outcome"] == "rejected" {
            let code = reply["code"]
                .as_str()
                .filter(|text| {
                    (1..=64).contains(&text.len())
                        && text
                            .bytes()
                            .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'_')
                })
                .ok_or("invalid_status")?;
            self.pending = None;
            return Err(code.to_owned());
        }
        let run = reply["run_id"]
            .as_u64()
            .filter(|&n| n > 0)
            .ok_or(MISMATCH)?;
        if request["op"] == "act" || request["op"] == "enter_world" {
            if reply["outcome"] != "accepted"
                || reply["code"] != "start_queued"
                || find(&status, run)?["expected_world"] != request["expected_world"]
            {
                return Err(MISMATCH.into());
            }
            self.owned = Some(OwnedRun {
                id: run,
                target: request["action"]["kind"] == "target",
                party: matches!(
                    request["action"]["kind"].as_str(),
                    Some("group_accept" | "group_invite")
                ),
                camp: request["action"]["kind"] == "camp",
                connection: *connection,
            });
        } else if reply["outcome"] != "stop_requested"
            || self.owned.map(|owned| owned.id) != Some(run)
        {
            return Err(MISMATCH.into());
        }
        self.pending = None;
        Ok(json!({"request_id":id,"run_id":run,"receipt":reply["outcome"]}))
    }

    fn operation(&mut self, wait_ms: u64, tick: &mut Tick<'_>) -> Reply {
        let owned = self.owned.ok_or("no_owned_run")?;
        let OwnedRun { id, target, .. } = owned;
        let status = match self.wait(tick, Duration::from_millis(wait_ms), true, |doc| {
            terminal(find(doc, id)?)
        })? {
            Some(status) => status,
            None => self.status_for(true)?,
        };
        let run = find(&status, id)?;
        let mut answer = json!({"run_id":id,"phase":run["phase"],"terminal":terminal(run)?,
            "scope_refused":run["scope_refused"] == true});
        let (outcome, evidence) = owned.outcome(&status, run)?;
        answer["outcome"] = json!(outcome);
        if let Some(proof) = evidence {
            answer["evidence"] = json!(proof);
        }
        if run["phase"] == "failed"
            && let Some(why) = run["message"].as_str()
            && (1..=MAX_MESSAGE_BYTES).contains(&why.len())
            && !why.chars().any(char::is_control)
        {
            if why == PLAYER_TAKEOVER {
                answer["player_takeover"] = json!(true);
                answer["reason"] = json!(why);
            } else if target {
                answer["reason"] = json!(why);
            }
        }
        Ok(answer)
    }
}

// A terminal executor phase ends local work. It says nothing by itself
// about a server effect, or even whether a partially executed step was sent.
impl OwnedRun {
    fn outcome(
        self,
        status: &Value,
        run: &Value,
    ) -> Result<(&'static str, Option<&'static str>), &'static str> {
        if run["evidence"] == "partial_submission" {
            return Ok(("uncertain", Some("partial_submission")));
        }
        let same_admission = run["expected_world"] == status["world"];
        if self.party
            && same_admission
            && self.connection == status["agent"]["connection_revision"].as_u64()
            && let Some(report) = crate::observation::group_operation(&status["agent"])?
            && report["run_id"] == self.id
        {
            return Ok(match report["outcome"].as_str() {
                Some("observed") => ("observed", Some("roster_member")),
                Some("failed") => ("failed", Some("peer_declined")),
                Some("submitted") => ("submitted", Some("local_queue")),
                _ => ("uncertain", Some("local_queue")),
            });
        }
        let session = &status["session"];
        let camp = &session["camp"];
        // Headless owns exactly one departure. In a graphical session a
        // later manual camp in the same admission must not finish this run.
        let graphical_camp = self.camp && session["host"] == "graphical";
        if graphical_camp && run["camp_attempt"].as_u64().is_some() {
            if session["camp_refused"] == run["camp_attempt"] {
                return Ok(("failed", Some("camp_refused")));
            }
            if session["camp_attempt"] != run["camp_attempt"] {
                return Ok(("uncertain", Some("local_queue")));
            }
        }
        if self.camp
            && (session["host"] == "headless"
                || graphical_camp && run["camp_attempt"].as_u64().is_some())
            && camp["admission_id"].as_u64().is_some()
            && camp["admission_id"] == run["expected_world"]["admission_id"]
        {
            match camp["evidence"].as_str() {
                Some("logout_reply") => return Ok(("observed", Some("logout_reply"))),
                Some("local_deadline_without_reply" | "server_closed_without_reply") => {
                    return Ok(("uncertain", None));
                }
                _ => {}
            }
        }
        if run["evidence"] == "local_queue" {
            let uncertain = self.party || (self.camp && !same_admission);
            return Ok((
                if uncertain { "uncertain" } else { "submitted" },
                Some("local_queue"),
            ));
        }
        if !terminal(run)? {
            return Ok(("pending", None));
        }
        Ok(match run["phase"].as_str() {
            Some("failed") if run["uncertain"] != true => ("failed", None),
            Some("completed") if !self.party => match run["evidence"].as_str() {
                Some("transport_submission") => ("submitted", Some("transport_submission")),
                Some("local_worker_motion") => ("submitted", Some("local_worker_motion")),
                Some("observed_range") => ("observed", Some("observed_range")),
                Some("observed_heading") => ("observed", Some("observed_heading")),
                _ => ("uncertain", None),
            },
            _ => ("uncertain", None),
        })
    }
}

fn idle(status: &Value) -> Result<(), &'static str> {
    if status["control_health"] != "ready"
        || (!status["run"].is_null() && !terminal(&status["run"])?)
    {
        return Err("control_busy");
    }
    Ok(())
}
fn owned_run(run: &Value, id: u64) -> bool {
    run["id"] == id && run["origin"] == "agent"
}

fn find(status: &Value, id: u64) -> Result<&Value, &'static str> {
    std::iter::once(&status["run"])
        .chain(status["recent_runs"].as_array().into_iter().flatten())
        .find(|run| owned_run(run, id))
        .ok_or("run_unavailable")
}

fn terminal(run: &Value) -> Result<bool, &'static str> {
    match run["phase"].as_str() {
        Some("completed" | "failed" | "stopped") => Ok(true),
        Some("running" | "queued" | "waiting_for_input" | "pausing" | "paused" | "following") => {
            Ok(false)
        }
        _ => Err("invalid_status"),
    }
}

fn same_actor(left: &Value, right: &Value) -> bool {
    left["spawn_id"] == right["spawn_id"] && left["revision"] == right["revision"]
}

fn require_group(view: &Value) -> Result<(), &'static str> {
    if view.get("group").is_none() || view.get("group_invitation").is_none() {
        return Err("group_unavailable");
    }
    Ok(())
}

fn same_world(seen: &Value, current: &Value) -> Result<(), &'static str> {
    if seen["world"] != current["world"]
        || seen["connection_revision"] != current["connection_revision"]
    {
        return Err("world_changed");
    }
    Ok(())
}

fn check_combat(name: &str, args: &Value, view: &Value) -> Result<(), &'static str> {
    let battle = &view["combat"];
    let need = match name {
        "cast" => "can_cast",
        "interrupt" => "can_interrupt",
        _ => "can_attack",
    };
    if battle[need] != true {
        return Err("capability_unavailable");
    }
    if matches!(name, "attack_on" | "cast") && !same_actor(&view["target"], args) {
        return Err("target_changed");
    }
    if name == "cast" {
        if battle["cast_held"] == true {
            return Err("cast_busy");
        }
        let slot = battle["gems"]
            .as_array()
            .and_then(|gems| {
                gems.iter()
                    .find(|gem| gem["gem"] == args["gem"] && gem["spell_id"] == args["spell_id"])
            })
            .ok_or("gem_changed")?;
        if slot["wait_ms"].as_u64().is_some_and(|wait| wait > 0) {
            return Err("gem_recovering");
        }
    }
    if name == "interrupt"
        && (battle["active"]["spell_id"] != args["spell_id"]
            || battle["active"]["cast_revision"] != args["cast_revision"])
    {
        return Err("cast_changed");
    }
    Ok(())
}

fn contains_actor(view: &Value, actor: &Value) -> bool {
    view["nearby"]
        .as_array()
        .is_some_and(|actors| actors.iter().any(|item| same_actor(item, actor)))
}

fn same_control(seen: &Value, current: &Value) -> Result<(), &'static str> {
    same_world(seen, current)?;
    if seen["player_input_revision"] != current["player_input_revision"]
        || seen["player_active"] == true
        || current["player_active"] == true
    {
        return Err("player_takeover");
    }
    Ok(())
}

fn checked_action(
    name: &str,
    args: &Value,
    seen: &Value,
    current: &Value,
) -> Result<Value, &'static str> {
    same_control(seen, current)?;
    if name == "assist"
        && (!same_actor(&seen["target"], args) || !same_actor(&current["target"], args))
    {
        return Err("target_changed");
    }
    if matches!(name, "group_leave" | "group_disband" | "group_chat")
        && (seen["group"].is_null() || seen["group"] != current["group"])
    {
        return Err("group_changed");
    }
    let mut action = args.clone();
    action["kind"] = json!(name);
    if matches!(name, "attack_on" | "attack_off" | "cast" | "interrupt") {
        for view in [seen, current] {
            check_combat(name, args, view)?;
        }
    } else if matches!(name, "group_accept" | "group_decline") {
        let offer = &seen["group_invitation"];
        if offer.is_null()
            || offer["id"] != args["invitation_id"]
            || *offer != current["group_invitation"]
        {
            return Err("invitation_changed");
        }
    } else if name == "group_invite" {
        for view in [seen, current] {
            if view.get("group_invitation") != Some(&Value::Null) {
                return Err("invitation_changed");
            }
            if !same_actor(&view["target"], args) {
                return Err("target_changed");
            }
        }
    } else if name == "approach" {
        let target = &current["target"];
        if seen["target"].is_null() || target.is_null() {
            return Err("target_required");
        }
        if !same_actor(&seen["target"], target) {
            return Err("target_changed");
        }
        action["spawn_id"] = target["spawn_id"].clone();
        action["revision"] = target["revision"].clone();
    }
    Ok(action)
}

#[cfg(test)]
mod tests;
