//! The part of the client status an agent may read. Construct each object
//! from its public fields so additions to client diagnostics stay private.

use serde_json::{Value, json};

const INVALID: &str = "invalid_status";
const UNAVAILABLE: &str = "agent_unavailable";
type Checked<T> = Result<T, &'static str>;

/// Validate the current admission and return a bounded observation.
pub(crate) fn observation(status: &Value) -> Result<Value, &'static str> {
    let world = world_of(status)?;
    let agent = &status["agent"];
    if agent["version"].as_u64() != Some(1) {
        return Err(UNAVAILABLE);
    }
    let player = &agent["player"];
    let candidates = agent["nearby"]
        .as_array()
        .filter(|actors| actors.len() <= 12)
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
    if let Some(value) = agent.get("group") {
        observed["group"] = group(value)?;
    }
    if let Some(invitation) = agent.get("group_invitation") {
        observed["group_invitation"] = if invitation.is_null() {
            Value::Null
        } else {
            json!({"id":id(&invitation["id"])?, "inviter":group_name(&invitation["inviter"])?})
        };
    }
    Ok(observed)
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
    if text.chars().count() > 128 {
        return Err(INVALID);
    }
    // Rust escapes nonprinting characters, quotes, backslashes and a
    // leading combining mark. Only the first group is forbidden here.
    let sample = format!(" {text}").replace(['\'', '"', '\\'], " ");
    if sample.escape_debug().eq(sample.chars()) {
        Ok(text)
    } else {
        Err(INVALID)
    }
}

#[cfg(test)]
mod tests;
