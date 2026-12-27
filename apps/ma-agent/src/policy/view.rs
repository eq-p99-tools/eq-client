//! Read only facts used by the policy from the bridge's validated observation.

use serde_json::Value;

fn id(value: &Value) -> Option<u64> {
    value.as_u64().filter(|n| *n > 0)
}

fn position(value: &Value) -> Option<[f64; 3]> {
    let pos = &value["position"];
    Some([pos["x"].as_f64()?, pos["y"].as_f64()?, pos["z"].as_f64()?])
}

pub(super) fn player_state(view: &Value) -> Option<(u64, f64)> {
    id(&view["world"]["admission_id"])?;
    view["connection_revision"].as_u64()?;
    view["world"]["zone"]
        .as_str()
        .filter(|zone| !zone.is_empty())?;
    let player = &view["player"];
    position(player)?;
    let heading = player["heading"].as_f64()?;
    let hp = id(&player["hp_percent"]).filter(|hp| *hp <= 100)?;
    Some((hp, heading))
}

pub(super) fn in_party(view: &Value) -> bool {
    let group = &view["group"];
    group["truncated"] == false
        && group["members"]
            .as_array()
            .is_some_and(|members| !members.is_empty())
}

/// Bind a one-use authorization to one snapshot, world and target incarnation.
/// A visible NPC is not evidence of suitable terrain or safe passage.
#[derive(PartialEq)]
pub(super) struct Guide {
    revision: u64,
    connection: u64,
    admission: u64,
    zone: String,
    spawn: u16,
    incarnation: u64,
    origin: [f64; 3],
    destination: [f64; 3],
}

impl Guide {
    pub(super) fn read(view: &Value) -> Option<Self> {
        player_state(view)?;
        let target = &view["target"];
        let spawn = id(&target["spawn_id"])?;
        let actors = view["nearby"].as_array().filter(|a| a.len() <= 12)?;
        let mut matches = actors.iter().filter(|a| a["spawn_id"] == spawn);
        let npc = matches.next()?;
        if matches.next().is_some() || npc["revision"] != target["revision"] || npc["kind"] != "npc"
        {
            return None;
        }
        let origin = position(&view["player"])?;
        let destination = position(npc)?;
        let [x, y, z] = destination;
        let distance = (x - origin[0]).hypot(y - origin[1]);
        if !(12.0..=30.0).contains(&npc["distance"].as_f64()?)
            || !(12.0..=30.0).contains(&distance)
            || (z - origin[2]).abs() > 1.0
        {
            return None;
        }
        Some(Self {
            revision: id(&view["revision"])?,
            connection: view["connection_revision"].as_u64()?,
            admission: id(&view["world"]["admission_id"])?,
            zone: view["world"]["zone"].as_str()?.to_owned(),
            spawn: u16::try_from(spawn).ok()?,
            incarnation: id(&target["revision"])?,
            origin,
            destination,
        })
    }
}
