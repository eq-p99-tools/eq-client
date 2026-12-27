//! Bounded facts from one admission. A roster slot is aligned with the published
//! member list. Drop IDs, selection revisions and actor revisions are independent.
use super::PAGE_SIZE;
use eq_client_core::{
    WorldPosition,
    ground::{ObjectKind, Objects},
    world::ClientWorld,
};
use serde_json::{Value, json};
use std::cmp::Ordering;

const BUFF_LIMIT: usize = 32;
const MEMBERS: usize = 5;

/// The public part of the player's resources, group health, received buff
/// slots, nearby ground items and current selection authority. It grants no actions.
#[derive(Debug, PartialEq)]
pub struct Perception {
    admission_id: u64,
    mana: Option<u32>,
    endurance: Option<u32>,
    group_hp_percent: Vec<Option<u8>>,
    buffs: Option<Vec<Effect>>,
    buffs_truncated: bool,
    ground: Vec<GroundItem>,
    ground_truncated: bool,
    selection_revision: Option<u64>,
}

#[derive(Debug, PartialEq, Eq)]
struct Effect {
    slot: u32,
    spell_id: u32,
}

#[derive(Debug, PartialEq)]
struct GroundItem {
    drop_id: u32,
    revision: u64,
    distance: f64,
    position: [f64; 3],
}

fn number(value: &Value) -> Option<u32> {
    u32::try_from(value.as_u64()?).ok()
}

fn optional<T>(value: &Value, read: impl FnOnce(&Value) -> Option<T>) -> Result<Option<T>, ()> {
    if value.is_null() {
        Ok(None)
    } else {
        read(value).map(Some).ok_or(())
    }
}

impl GroundItem {
    fn order(&self, other: &Self) -> Ordering {
        self.distance
            .total_cmp(&other.distance)
            .then_with(|| self.drop_id.cmp(&other.drop_id))
    }

    fn read(value: &Value) -> Option<Self> {
        let position = &value["position"];
        let coordinate = |axis: &str| {
            position[axis]
                .as_f64()
                .filter(|n| n.abs() <= f64::from(f32::MAX))
        };
        Some(Self {
            drop_id: number(&value["drop_id"]).filter(|id| *id != 0)?,
            revision: value["revision"].as_u64().filter(|id| *id != 0)?,
            distance: value["distance"]
                .as_f64()
                .filter(|n| (0.0..=f64::from(Objects::USE_DISTANCE)).contains(n))?,
            position: [coordinate("x")?, coordinate("y")?, coordinate("z")?],
        })
    }

    fn json(&self) -> Value {
        let [x, y, z] = self.position;
        json!({"drop_id":self.drop_id, "revision":self.revision, "distance":self.distance,
               "position":{"x":x,"y":y,"z":z}})
    }
}

fn items(world: &ClientWorld, from: WorldPosition) -> (Vec<GroundItem>, bool) {
    let mut result = Vec::with_capacity(PAGE_SIZE + 1);
    let mut truncated = false;
    for object in world.objects().entries().values() {
        let drop_id = object.drop_id;
        if drop_id == 0 || object.kind() != ObjectKind::Item {
            continue;
        }
        let to = object.position;
        let distance = (to.x - from.x).hypot(to.y - from.y).hypot(to.z - from.z);
        if !distance.is_finite() || distance > Objects::USE_DISTANCE {
            continue;
        }
        let Some(revision) = world.object_revision(drop_id) else {
            continue;
        };
        let item = GroundItem {
            drop_id,
            revision,
            distance: f64::from(distance),
            position: [to.x, to.y, to.z].map(f64::from),
        };
        let index = result.partition_point(|row: &GroundItem| row.order(&item).is_lt());
        result.insert(index, item);
        if result.len() > PAGE_SIZE {
            truncated = true;
            result.pop();
        }
    }
    (result, truncated)
}

impl Perception {
    pub(super) fn capture(world: &ClientWorld) -> Option<Self> {
        let admission_id = world.session_id()?;
        let (ground, ground_truncated) = items(world, world.player()?.position);
        let slots = world.buffs().slots();
        let mut buffs = slots.map(|slots| {
            slots
                .iter()
                .filter(|(_, buff)| buff.spell_id != 0)
                .take(BUFF_LIMIT + 1)
                .map(|(&slot, buff)| Effect {
                    slot,
                    spell_id: buff.spell_id,
                })
                .collect::<Vec<_>>()
        });
        let buffs_truncated = buffs.as_ref().is_some_and(|rows| rows.len() > BUFF_LIMIT);
        if let Some(rows) = &mut buffs {
            rows.truncate(BUFF_LIMIT);
        }
        let count = world
            .group()
            .map_or(0, |group| group.members.len().min(MEMBERS));
        Some(Self {
            admission_id,
            mana: world.vitals().mana,
            endurance: world.vitals().endurance,
            group_hp_percent: (0..count).map(|i| world.observed_group_health(i)).collect(),
            buffs,
            buffs_truncated,
            ground,
            ground_truncated,
            selection_revision: world.target_intent().map(|selection| selection.revision),
        })
    }

    /// Check bounds, identity and order against the enclosing admission
    /// and the number of other members in the published roster.
    #[must_use]
    pub fn read(value: &Value, admission_id: u64, member_count: usize) -> Option<Self> {
        if admission_id == 0
            || value["admission_id"].as_u64()? != admission_id
            || member_count > MEMBERS
        {
            return None;
        }
        let group_hp_percent = value["group_hp_percent"]
            .as_array()
            .filter(|rows| rows.len() == member_count)?
            .iter()
            .map(|v| {
                optional(v, |n| {
                    u8::try_from(n.as_u64()?).ok().filter(|hp| *hp <= 100)
                })
            })
            .collect::<Result<Vec<_>, _>>()
            .ok()?;
        let buffs = optional(value.get("buffs")?, |v| {
            let rows = v.as_array().filter(|rows| rows.len() <= BUFF_LIMIT)?;
            let mut effects = Vec::with_capacity(rows.len());
            for row in rows {
                let slot = number(&row["slot"])?;
                let spell_id = number(&row["spell_id"]).filter(|id| *id != 0)?;
                if effects
                    .last()
                    .is_some_and(|prev: &Effect| prev.slot >= slot)
                {
                    return None;
                }
                effects.push(Effect { slot, spell_id });
            }
            Some(effects)
        })
        .ok()?;
        let buffs_truncated = value["buffs_truncated"].as_bool()?;
        if buffs_truncated && buffs.as_ref().is_none_or(|rows| rows.len() != BUFF_LIMIT) {
            return None;
        }
        let rows = value["ground"]
            .as_array()
            .filter(|rows| rows.len() <= PAGE_SIZE)?;
        let ground_truncated = value["ground_truncated"].as_bool()?;
        if ground_truncated && rows.len() != PAGE_SIZE {
            return None;
        }
        let mut ground = Vec::with_capacity(rows.len());
        for row in rows {
            let item = GroundItem::read(row)?;
            if ground
                .last()
                .is_some_and(|prev: &GroundItem| !prev.order(&item).is_lt())
                || ground.iter().any(|prior| prior.drop_id == item.drop_id)
            {
                return None;
            }
            ground.push(item);
        }
        Some(Self {
            admission_id,
            mana: optional(value.get("mana")?, number).ok()?,
            endurance: optional(value.get("endurance")?, number).ok()?,
            group_hp_percent,
            buffs,
            buffs_truncated,
            ground,
            ground_truncated,
            selection_revision: optional(value.get("selection_revision")?, Value::as_u64).ok()?,
        })
    }

    /// Serialize only the public fields. Buff slots are zero-based and are
    /// unknown until receipt. Endurance includes the ordinary client's local costs.
    #[must_use]
    pub fn json(&self) -> Value {
        let buffs = self.buffs.as_ref().map(|rows| {
            rows.iter()
                .map(|buff| json!({"slot":buff.slot,"spell_id":buff.spell_id}))
                .collect::<Vec<_>>()
        });
        json!({
            "admission_id":self.admission_id,
            "mana":self.mana, "endurance":self.endurance,
            "group_hp_percent": self.group_hp_percent,
            "selection_revision": self.selection_revision,
            "buffs":buffs, "buffs_truncated":self.buffs_truncated,
            "ground":self.ground.iter().map(GroundItem::json).collect::<Vec<_>>(),
            "ground_truncated":self.ground_truncated
        })
    }
}
