//! The part of the client status an agent may read. Construct each object
//! from its public fields so additions to client diagnostics stay private.

use eq_client_script::control::observe::{PAGE_SIZE, valid_text};
use serde_json::{Value, json};

const INVALID: &str = "invalid_status";
const UNAVAILABLE: &str = "agent_unavailable";
type Checked<T> = Result<T, &'static str>;

/// Validate the current admission and return a bounded observation.
pub(crate) fn observation(status: &Value) -> Result<Value, &'static str> {
    Ok(paged_observation(status)?.0)
}

/// Validate the continuation together with the first page. Only return the
/// projected fields, even if a host publishes extra diagnostics.
pub(super) fn paged_observation(status: &Value) -> Checked<(Value, Option<Value>)> {
    let snapshot = snapshot(status, None)?;
    Ok((snapshot.view, snapshot.page))
}

pub(super) struct Snapshot {
    pub(super) view: Value,
    pub(super) page: Option<Value>,
    pub(super) changes: Option<Value>,
}

/// Read the cursor and observation from the same publication. Only the
/// changes tool may release the event rows to the controller's caller.
pub(super) fn snapshot(status: &Value, after: Option<u64>) -> Checked<Snapshot> {
    let world = world_of(status)?;
    let agent = &status["agent"];
    if agent["version"].as_u64() != Some(1) {
        return Err(UNAVAILABLE);
    }
    let player = &agent["player"];
    let candidates = agent["nearby"]
        .as_array()
        .filter(|actors| actors.len() <= PAGE_SIZE)
        .ok_or(INVALID)?;
    let nearby = candidates
        .iter()
        .map(candidate)
        .collect::<Checked<Vec<_>>>()?;
    let target = &agent["target"];
    let target = if target.is_null() {
        Value::Null
    } else {
        let (spawn_id, revision) = actor(target)?;
        json!({"spawn_id": spawn_id, "revision": revision, "hp_percent": health(target)?})
    };
    let mut observed = json!({
        "revision": status["revision"].as_u64().ok_or(INVALID)?,
        "connection_revision": agent["connection_revision"].as_u64().ok_or(INVALID)?,
        "world": world,
        "player": {
            "position": position(&player["position"])?,
            "heading": number(&player["heading"])?,
            "hp_percent": health(player)?
        },
        "target": target,
        "nearby": nearby
    });
    match (
        agent.get("player_input_revision"),
        agent.get("player_active"),
    ) {
        (None, None) => {}
        (Some(revision), Some(active)) => {
            observed["player_input_revision"] = revision.as_u64().ok_or(INVALID)?.into();
            observed["player_active"] = active.as_bool().ok_or(INVALID)?.into();
        }
        _ => return Err(INVALID),
    }
    // A client without roster support has no opinion about membership.
    if let Some(report) = group_operation(agent)? {
        observed["group_operation"] = report;
    }
    if let Some(value) = agent.get("group") {
        observed["group"] = group(value)?;
    }
    if let Some(value) = agent.get("perception") {
        let count = observed["group"]["members"].as_array().map_or(0, Vec::len);
        observed["perception"] = eq_client_script::control::observe::Perception::read(
            value,
            id(&world["admission_id"])?,
            count,
        )
        .ok_or(INVALID)?
        .json();
    }
    if let Some(inventory) = agent.get("inventory") {
        let admission = id(&world["admission_id"])?;
        observed["inventory"] =
            eq_client_script::control::packs::Snapshot::read(inventory, admission)
                .ok_or(INVALID)?
                .json();
    }
    if let Some(invitation) = agent.get("group_invitation") {
        observed["group_invitation"] = if invitation.is_null() {
            Value::Null
        } else {
            json!({"id":id(&invitation["id"])?, "inviter":group_name(&invitation["inviter"])?})
        };
    }
    if let Some(state) = agent.get("combat") {
        observed["combat"] = combat(state)?;
    }
    let page = second_page(agent, candidates, &mut observed)?;
    let changes = match agent.get("events") {
        Some(value) => {
            let news = change_list(value, after)?;
            observed["event_cursor"] = value["cursor"].clone();
            news
        }
        None if after.is_some() => return Err("resync_required"),
        None => None,
    };
    Ok(Snapshot {
        view: observed,
        page,
        changes,
    })
}

// Event completeness and the validity of an observed action are different.
// If only combat reports fell off a full ring, validate the retained suffix
// without returning it as a complete answer to changes_since. Every other
// observation and command guard still runs, including the original expiry.
fn change_list(value: &Value, after: Option<u64>) -> Checked<Option<Value>> {
    use eq_client_script::control::events::{LIMIT, read};
    match read(value, after) {
        Ok(news) => Ok(Some(news)),
        Err("resync_required")
            if let (Some(after), Some(floor), Some(prefix)) = (
                after,
                value["decision_floor"].as_u64(),
                value["cursor"]
                    .as_u64()
                    .and_then(|n| n.checked_sub(LIMIT as u64)),
            ) && floor <= after
                && after < prefix =>
        {
            read(value, Some(prefix))?;
            Ok(None)
        }
        Err(reason) => Err(reason),
    }
}

fn second_page(
    agent: &Value,
    candidates: &[Value],
    observed: &mut Value,
) -> Checked<Option<Value>> {
    let page = match (agent.get("nearby_more"), agent.get("nearby_truncated")) {
        (None, None) => None,
        (Some(more), Some(truncated)) => {
            let truncated = truncated.as_bool().ok_or(INVALID)?;
            let more = more
                .as_array()
                .filter(|a| a.len() <= PAGE_SIZE)
                .ok_or(INVALID)?;
            if (!more.is_empty() && candidates.len() != PAGE_SIZE)
                || (truncated && more.len() != PAGE_SIZE)
            {
                return Err(INVALID);
            }
            let mut ids = std::collections::BTreeSet::new();
            for item in candidates.iter().chain(more) {
                if !ids.insert(actor(item)?.0) {
                    return Err(INVALID);
                }
            }
            if more.is_empty() {
                observed["nearby_next"] = Value::Null;
                None
            } else {
                let revision = id(&observed["revision"])?;
                let nearby = more.iter().map(candidate).collect::<Checked<Vec<_>>>()?;
                observed["nearby_next"] = revision.into();
                Some(json!({"revision":revision, "nearby":nearby, "truncated":truncated}))
            }
        }
        _ => return Err(INVALID),
    };
    Ok(page)
}

pub(super) fn group_operation(agent: &Value) -> Checked<Option<Value>> {
    let Some(report) = agent.get("group_operation") else {
        return Ok(None);
    };
    let outcome = report["outcome"]
        .as_str()
        .filter(|state| matches!(*state, "submitted" | "observed" | "failed" | "uncertain"))
        .ok_or(INVALID)?;
    Ok(Some(
        json!({"run_id":id(&report["run_id"])?,"outcome":outcome}),
    ))
}

fn group(value: &Value) -> Checked<Value> {
    if value.is_null() {
        return Ok(Value::Null);
    }
    let members = value["members"]
        .as_array()
        .filter(|names| names.len() <= 5)
        .ok_or(INVALID)?;
    let members = members
        .iter()
        .map(group_name)
        .collect::<Checked<Vec<_>>>()?;
    let truncated = value["truncated"].as_bool().ok_or(INVALID)?;
    let leader = value.get("leader").ok_or(INVALID)?;
    let leader = match leader["kind"].as_str() {
        Some("self") => json!({"kind": "self"}),
        Some("other") => json!({"kind": "other", "name": group_name(&leader["name"])?}),
        None if leader.is_null() => Value::Null,
        _ => return Err(INVALID),
    };
    Ok(json!({"members": members, "truncated": truncated, "leader": leader}))
}

fn group_name(value: &Value) -> Checked<&str> {
    let name = text(value)?;
    if name.is_empty() {
        return Err(INVALID);
    }
    Ok(name)
}

fn world_of(status: &Value) -> Checked<Value> {
    let world = &status["world"];
    if world.is_null() {
        return Err(UNAVAILABLE);
    }
    let admission = id(&world["admission_id"])?;
    let zone = text(&world["zone"])?;
    if status["admission_id"].as_u64() != Some(admission) || zone.is_empty() {
        return Err(INVALID);
    }
    Ok(json!({"zone": zone, "admission_id": admission}))
}

fn candidate(value: &Value) -> Checked<Value> {
    let (spawn_id, revision) = actor(value)?;
    Ok(json!({
        "spawn_id": spawn_id,
        "revision": revision,
        "name": text(&value["name"])?,
        "kind": text(&value["kind"])?,
        "distance": number(&value["distance"])?,
        "position": position(&value["position"])?
    }))
}

fn actor(value: &Value) -> Checked<(u16, u64)> {
    let spawn = u16::try_from(id(&value["spawn_id"])?).map_err(|_| INVALID)?;
    Ok((spawn, id(&value["revision"])?))
}

fn id(value: &Value) -> Checked<u64> {
    value.as_u64().filter(|id| *id != 0).ok_or(INVALID)
}

fn health(value: &Value) -> Checked<Option<u64>> {
    let hp = &value["hp_percent"];
    if hp.is_null() {
        Ok(None)
    } else {
        hp.as_u64().filter(|p| *p <= 100).map(Some).ok_or(INVALID)
    }
}

fn position(point: &Value) -> Checked<Value> {
    Ok(json!({
        "x": number(&point["x"])?,
        "y": number(&point["y"])?,
        "z": number(&point["z"])?
    }))
}

fn number(value: &Value) -> Checked<&Value> {
    // Check the magnitude without turning exact integers into floats.
    if value.as_f64().is_some_and(|n| n.abs() < 1e40) {
        Ok(value)
    } else {
        Err(INVALID)
    }
}

fn text(value: &Value) -> Checked<&str> {
    let text = value.as_str().ok_or(INVALID)?;
    valid_text(text).then_some(text).ok_or(INVALID)
}

#[cfg(test)]
mod tests;

/// Build a public lifecycle view without exposing the login form or diagnostics.
pub(crate) fn session_state(status: &Value) -> Checked<Value> {
    let session = &status["session"];
    if session["version"] != 1 {
        return Err(UNAVAILABLE);
    }
    let host = session["host"]
        .as_str()
        .filter(|host| matches!(*host, "graphical" | "headless"))
        .ok_or(INVALID)?;
    let phase = session["phase"]
        .as_str()
        .filter(|phase| {
            matches!(
                *phase,
                "login"
                    | "servers"
                    | "characters"
                    | "entering"
                    | "world"
                    | "camping"
                    | "disconnected"
                    | "unavailable"
            )
        })
        .ok_or(INVALID)?;
    let connection = session["connection_revision"].as_u64().ok_or(INVALID)?;
    let capabilities = session["capabilities"]
        .as_array()
        .ok_or(INVALID)?
        .iter()
        .filter_map(Value::as_str)
        .filter(|name| eq_client_script::control::protocol::DIRECT_ACTIONS.contains(name))
        .collect::<Vec<_>>();
    let supported = session["supported"].as_array().map(|names| {
        names
            .iter()
            .filter_map(Value::as_str)
            .filter(|name| eq_client_script::control::protocol::DIRECT_ACTIONS.contains(name))
            .collect::<Vec<_>>()
    });
    let target_method = match (host, session["target_method"].as_str()) {
        ("headless", Some("nearest_name")) => Some("nearest_name"),
        ("graphical", Some("scene_click")) => Some("scene_click"),
        _ => None,
    };
    let world = if phase == "world" || !status["world"].is_null() {
        world_of(status)?
    } else {
        Value::Null
    };
    if !status["agent"].is_null() && status["agent"]["connection_revision"] != connection {
        return Err(INVALID);
    }
    let selection = if session["selection"].is_null() {
        Value::Null
    } else {
        if host != "graphical"
            || phase != "characters"
            || !world.is_null()
            || !status["admission_id"].is_null()
        {
            return Err(INVALID);
        }
        choices(&session["selection"])?
    };
    let camp = &session["camp"];
    let evidence = if camp.is_null() {
        Value::Null
    } else {
        let destination = camp["destination"]
            .as_str()
            .filter(|v| matches!(*v, "character_select" | "desktop"))
            .ok_or(INVALID)?;
        let evidence = camp["evidence"]
            .as_str()
            .filter(|v| {
                matches!(
                    *v,
                    "logout_reply" | "local_deadline_without_reply" | "server_closed_without_reply"
                )
            })
            .ok_or(INVALID)?;
        json!({"admission_id":id(&camp["admission_id"])?,"destination":destination,"evidence":evidence})
    };
    Ok(
        json!({"host":host,"phase":phase,"connection_revision":connection,"revision":id(&status["revision"])?,
        "world":world,"selection":selection,"camp":evidence,"capabilities":capabilities,"supported":supported,"target_method":target_method}),
    )
}

fn choices(list: &Value) -> Checked<Value> {
    let mut entries: Vec<Value> = Vec::new();
    for entry in list["choices"]
        .as_array()
        .filter(|choices| choices.len() <= 16)
        .ok_or(INVALID)?
    {
        let slot = entry["slot"]
            .as_u64()
            .filter(|n| *n <= 255)
            .ok_or(INVALID)?;
        let name = group_name(&entry["name"])?;
        if name.len() > 63
            || entries.iter().any(|e| {
                e["slot"] == slot
                    || e["name"]
                        .as_str()
                        .is_some_and(|n| n.eq_ignore_ascii_case(name))
            })
        {
            return Err(INVALID);
        }
        entries.push(json!({"slot":slot,"name":name}));
    }
    Ok(json!({"id":list["id"].as_u64().ok_or(INVALID)?,"choices":entries}))
}

fn combat(state: &Value) -> Checked<Value> {
    let mut view = json!({});
    for key in [
        "can_attack",
        "attack_on",
        "off_pending",
        "can_cast",
        "can_interrupt",
        "cast_held",
    ] {
        view[key] = json!(state[key].as_bool().ok_or(INVALID)?);
    }
    let gems = state["gems"]
        .as_array()
        .filter(|gems| gems.len() <= 8)
        .ok_or(INVALID)?;
    let mut slots = [false; 8];
    let mut list = Vec::new();
    for item in gems {
        let gem = id(&item["gem"])?;
        let index = usize::try_from(gem - 1).map_err(|_| INVALID)?;
        let busy = slots.get_mut(index).ok_or(INVALID)?;
        if *busy {
            return Err(INVALID);
        }
        *busy = true;
        let spell = u32::try_from(id(&item["spell_id"])?).map_err(|_| INVALID)?;
        let wait = &item["wait_ms"];
        if !(wait.is_null() || wait.is_u64()) {
            return Err(INVALID);
        }
        list.push(json!({"gem":gem,"spell_id":spell,"wait_ms":wait}));
    }
    view["gems"] = Value::Array(list);
    for key in ["pending_spell", "interruption_revision"] {
        let value = &state[key];
        view[key] = if value.is_null() {
            Value::Null
        } else {
            json!(id(value)?)
        };
    }
    for (field, counter) in [("active", "cast_revision"), ("last_landing", "count")] {
        let event = &state[field];
        view[field] = if event.is_null() {
            Value::Null
        } else {
            let spell = u16::try_from(id(&event["spell_id"])?).map_err(|_| INVALID)?;
            json!({"spell_id":spell,(counter):id(&event[counter])?})
        };
    }
    Ok(view)
}
