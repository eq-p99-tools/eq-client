//! Admission-scoped inspection of the worker inventory. A submitted prediction
//! can change this view. A queued frontend move cannot.

use crate::language::{BAG_CELLS, PACKS, Place};
use eq_client_core::{
    Capability,
    inventory::{Inventory, InventoryItem, InventorySlot},
    world::ClientWorld,
};
use serde_json::{Value, json};

#[cfg(test)]
mod tests;

/// One worker observation. Only the surrounding status establishes freshness.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Snapshot {
    /// Must match the enclosing world.
    pub admission_id: u64,
    /// Provenance of the worker replica.
    pub worker: Worker,
    /// Local inventory move replies are outstanding.
    pub moves_pending: bool,
    /// The world allows inventory operations. No item action is authorized here.
    pub inventory_capability: bool,
    /// Whether a known cursor coin balance is nonzero. Independent of items.
    pub cursor_coins: Option<bool>,
    /// Absent before receipt, while stale or during correction.
    pub contents: Option<Contents>,
}

/// Receipt and projection are independent facts, even during a correction.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Worker {
    /// Worker inventory revision, independent of locally queued moves.
    pub revision: u64,
    /// Independent outstanding conditions reported by the worker.
    pub outstanding: Outstanding,
    /// Whether the inventory owner has received a report.
    pub received: bool,
    /// A correction is owed. Contents are unavailable.
    pub stale: bool,
    /// Worker data includes predictions. This is not a server acknowledgement.
    pub predicted: bool,
}

/// Distinct causes of incomplete or predicted worker data.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Outstanding {
    /// Remaining slots from a correction have not arrived.
    pub correction: bool,
    /// A ground drop is projected.
    pub ground_drop: bool,
    /// A bandage stock update is pending.
    pub bandages: bool,
}

/// No bank, equipment, trade, container window or cursor item details.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Contents {
    /// A worker cursor entry exists.
    pub cursor_item: bool,
    /// At least one queued cursor entry exists.
    pub cursor_queue: bool,
    /// Eight carried places in script order. Index zero is pack one.
    pub packs: Vec<Pack>,
}

/// Positions are stable within the observation, including holes.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Pack {
    /// Entry at the pack root, if present.
    pub item: Option<Item>,
    /// Reported bag capacity in script order, limited to addressable cells.
    pub cells: Vec<Option<Item>>,
    /// Some capacity or child-only data was not representable.
    pub partial: bool,
}

/// Item metadata, never a unique instance token.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Item {
    /// Positive item definition number, if known.
    pub id: Option<u32>,
    /// Short display name, omitting overlong and nonprinting text.
    pub name: Option<String>,
    /// Only a reported positive stack count. Charges are unrelated.
    pub stack_count: Option<u32>,
    /// Raw reported capacity, even if greater than the supported cell count.
    pub bag_slots: u8,
}

fn name(text: &str) -> Option<String> {
    if text.len() > 48 || text.trim().is_empty() {
        return None;
    }
    // Match the bridge's observation text policy, including invisible format controls.
    let sample = format!(" {text}").replace(['\'', '"', '\\'], " ");
    sample
        .escape_debug()
        .eq(sample.chars())
        .then(|| text.to_owned())
}

impl Item {
    fn capture(item: &InventoryItem) -> Self {
        Self {
            id: (item.details.id > 0).then_some(item.details.id),
            name: name(&item.details.name),
            stack_count: item.stack_count.filter(|n| *n > 0),
            bag_slots: item.bag_slots,
        }
    }

    fn json(&self) -> Value {
        json!({"id":self.id,"name":self.name,"stack_count":self.stack_count,"bag_slots":self.bag_slots})
    }
}

impl Pack {
    fn capture(bag: &Inventory, root: InventorySlot) -> Self {
        let item = bag.items().get(&root).map(Item::capture);
        let capacity = item.as_ref().map_or(0, |i| i.bag_slots);
        let mut cells = Vec::new();
        let mut partial = capacity > BAG_CELLS;
        for index in 0..BAG_CELLS {
            let Some(slot) = root.child(index) else {
                partial |= index < capacity;
                break;
            };
            let child = bag.items().get(&slot);
            if index < capacity {
                cells.push(child.map(Item::capture));
            } else {
                partial |= child.is_some();
            }
        }
        Self {
            item,
            cells,
            partial,
        }
    }

    fn json(&self) -> Value {
        let cells = self
            .cells
            .iter()
            .map(|entry| entry.as_ref().map(Item::json))
            .collect::<Vec<_>>();
        json!({"item":self.item.as_ref().map(Item::json),"cells":cells,"partial":self.partial})
    }
}

impl Snapshot {
    /// Capture admitted data before any frontend overlay. No slot is actionable
    /// from this reading. Even a recent worker prediction may still change.
    pub fn capture(world: &ClientWorld) -> Option<Self> {
        if !world.in_world() || world.player().is_none() {
            return None;
        }
        let admission_id = world.session_id().filter(|id| *id > 0)?;
        let bag = world.worker_inventory();
        let contents = if bag.received() && !bag.stale() && !bag.awaiting_correction() {
            let packs = (1..=PACKS)
                .map(|n| {
                    let place = Place::numbered(i64::from(n), None).ok()?;
                    Some(Pack::capture(bag, InventorySlot(place.slot())))
                })
                .collect::<Option<_>>()?;
            Some(Contents {
                cursor_item: bag.items().contains_key(&InventorySlot::CURSOR),
                cursor_queue: bag.queued().next().is_some(),
                packs,
            })
        } else {
            None
        };
        Some(Self {
            admission_id,
            worker: Worker {
                revision: bag.revision(),
                outstanding: Outstanding {
                    correction: bag.awaiting_correction(),
                    ground_drop: bag.ground_drop_projected(),
                    bandages: bag.bandage_stock_pending(),
                },
                received: bag.received(),
                stale: bag.stale(),
                predicted: bag.predicted(),
            },
            moves_pending: world.inventory_moves_pending(),
            inventory_capability: world.can(Capability::Inventory),
            cursor_coins: world.known_cursor_coins().map(|coins| !coins.is_empty()),
            contents,
        })
    }

    /// Encode only these public fields for local status and bridge observations.
    pub fn json(&self) -> Value {
        let contents = self.contents.as_ref().map(|c| {
            json!({
                "cursor_item":c.cursor_item, "cursor_queue":c.cursor_queue,
                "packs":c.packs.iter().map(Pack::json).collect::<Vec<_>>()
            })
        });
        json!({
            "admission_id":self.admission_id,"worker_revision":self.worker.revision,
            "correction_pending":self.worker.outstanding.correction,
            "ground_drop_projected":self.worker.outstanding.ground_drop,"bandage_stock_pending":self.worker.outstanding.bandages,
            "received":self.worker.received,"stale":self.worker.stale,"predicted":self.worker.predicted,
            "moves_pending":self.moves_pending,"inventory_capability":self.inventory_capability,
            "cursor_coins":self.cursor_coins,"contents":contents
        })
    }
}

fn optional<T>(value: &Value, read: impl FnOnce(&Value) -> Option<T>) -> Result<Option<T>, ()> {
    if value.is_null() {
        Ok(None)
    } else {
        read(value).map(Some).ok_or(())
    }
}

fn positive(value: &Value) -> Option<u32> {
    u32::try_from(value.as_u64()?).ok().filter(|n| *n > 0)
}

fn item(value: &Value) -> Option<Item> {
    Some(Item {
        id: optional(value.get("id")?, positive).ok()?,
        name: optional(value.get("name")?, |v| name(v.as_str()?)).ok()?,
        stack_count: optional(value.get("stack_count")?, positive).ok()?,
        bag_slots: u8::try_from(value["bag_slots"].as_u64()?).ok()?,
    })
}

fn pack(value: &Value) -> Option<Pack> {
    let root = optional(value.get("item")?, item).ok()?;
    let capacity = usize::from(root.as_ref().map_or(0, |i| i.bag_slots));
    let cells = value["cells"].as_array()?;
    let partial = value["partial"].as_bool()?;
    if cells.len() > capacity.min(usize::from(BAG_CELLS)) || (cells.len() != capacity && !partial) {
        return None;
    }
    Some(Pack {
        item: root,
        partial,
        cells: cells
            .iter()
            .map(|cell| optional(cell, item))
            .collect::<Result<_, _>>()
            .ok()?,
    })
}

impl Snapshot {
    /// Rebuild a bounded inventory from the untrusted status. Unknown fields
    /// never reach the bridge, even within a bag or a child item.
    pub fn read(value: &Value, admission_id: u64) -> Option<Self> {
        if admission_id == 0 || value["admission_id"].as_u64()? != admission_id {
            return None;
        }
        let received = value["received"].as_bool()?;
        let stale = value["stale"].as_bool()?;
        let outstanding = Outstanding {
            correction: value["correction_pending"].as_bool()?,
            ground_drop: value["ground_drop_projected"].as_bool()?,
            bandages: value["bandage_stock_pending"].as_bool()?,
        };
        let data = value.get("contents")?;
        let contents = if received && !stale && !outstanding.correction {
            let packs = data["packs"]
                .as_array()
                .filter(|p| p.len() == usize::from(PACKS))?;
            Some(Contents {
                cursor_item: data["cursor_item"].as_bool()?,
                cursor_queue: data["cursor_queue"].as_bool()?,
                packs: packs.iter().map(pack).collect::<Option<_>>()?,
            })
        } else if data.is_null() {
            None
        } else {
            return None;
        };
        let coins = value.get("cursor_coins")?;
        Some(Self {
            admission_id,
            worker: Worker {
                outstanding,
                revision: value["worker_revision"].as_u64()?,
                received,
                stale,
                predicted: value["predicted"].as_bool()?,
            },
            moves_pending: value["moves_pending"].as_bool()?,
            inventory_capability: value["inventory_capability"].as_bool()?,
            cursor_coins: optional(coins, Value::as_bool).ok()?,
            contents,
        })
    }
}
