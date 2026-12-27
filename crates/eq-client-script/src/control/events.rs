//! Ordered changes for an attached private controller. Producers observe
//! accepted updates, never a diff between two status files.
use super::{observe::valid_text, play};
use eq_client_core::{
    SpellUpdate, WorldEvent, WorldUpdate,
    chat::{ChannelName, ChatLine, Source},
    combat::DamageOutcome,
    ground::{ObjectKind, ObjectUpdate, Objects},
    world::ClientWorld,
};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use std::collections::VecDeque;

/// The same fixed bound applies to retained history and a single reply.
pub const LIMIT: usize = 16;
const ROW_BYTES: usize = 512;
const BAD: &str = "invalid_status";
const GAP: &str = "resync_required";

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case", deny_unknown_fields)]
enum Event {
    Chat {
        channel: ChannelName,
        sender: Option<String>,
        text: String,
        truncated: bool,
    },
    Offer {
        id: u64,
        inviter: String,
    },
    OfferCleared,
    Health {
        spawn_id: u16,
        percent: u8,
    },
    Resources {
        mana: u32,
        endurance: Option<u32>,
    },
    Buffs {
        occupied: Vec<u32>,
        truncated: bool,
    },
    Buff {
        slot: u32,
        spell_id: u32,
        present: bool,
    },
    Selected {
        spawn_id: Option<u16>,
        revision: Option<u64>,
    },
    Cast {
        caster_id: u16,
        spell_id: u16,
        duration_ms: u32,
    },
    Interrupted {
        caster_id: u32,
        message_id: u32,
    },
    Damage {
        source_id: u16,
        target_id: u16,
        spell_id: Option<u16>,
        result: Strike,
        amount: Option<u32>,
    },
    Death {
        spawn_id: u32,
        killer_id: u32,
        corpse_id: u32,
    },
    Drop {
        drop_id: u32,
    },
    Removed {
        drop_id: u32,
        taken_by: Option<u32>,
    },
    GroundReset,
}

#[derive(Clone, Copy, Debug, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
enum Strike {
    Hit,
    Miss,
    Block,
    Parry,
    Riposte,
    Dodge,
    Invulnerable,
    Rune,
    Landed,
    Tapped,
    Other,
}

impl Event {
    fn valid(&self) -> bool {
        match self {
            Self::Chat { sender, text, .. } => {
                sender.as_deref().is_none_or(valid_text) && valid_text(text)
            }
            Self::Offer { id, inviter } => *id != 0 && !inviter.is_empty() && valid_text(inviter),
            Self::Health { spawn_id, percent } => *spawn_id != 0 && *percent <= 100,
            Self::Buffs { occupied, .. } => occupied.len() <= 32,
            Self::Selected { spawn_id, revision } => {
                spawn_id.is_some() == revision.is_some()
                    && *spawn_id != Some(0)
                    && *revision != Some(0)
            }
            Self::Damage { result, amount, .. } => {
                matches!(result, Strike::Hit | Strike::Tapped) == amount.is_some()
            }
            _ => true,
        }
    }
}

impl From<DamageOutcome> for Strike {
    fn from(outcome: DamageOutcome) -> Self {
        match outcome {
            DamageOutcome::Hit(_) => Self::Hit,
            DamageOutcome::Tapped(_) => Self::Tapped,
            DamageOutcome::Miss => Self::Miss,
            DamageOutcome::Block => Self::Block,
            DamageOutcome::Parry => Self::Parry,
            DamageOutcome::Riposte => Self::Riposte,
            DamageOutcome::Dodge => Self::Dodge,
            DamageOutcome::Invulnerable => Self::Invulnerable,
            DamageOutcome::Rune => Self::Rune,
            DamageOutcome::Landed => Self::Landed,
            DamageOutcome::Other(_) => Self::Other,
        }
    }
}

fn damage(d: &eq_client_core::combat::Damage) -> Event {
    Event::Damage {
        source_id: d.source_id,
        target_id: d.target_id,
        spell_id: d.spell_id,
        result: d.outcome.into(),
        amount: match d.outcome {
            DamageOutcome::Hit(n) | DamageOutcome::Tapped(n) => Some(n),
            _ => None,
        },
    }
}

fn chat(world: &ClientWorld, line: &ChatLine) -> Option<Event> {
    if line.source != Source::Server
        || !matches!(
            line.channel,
            ChannelName::Say
                | ChannelName::Group
                | ChannelName::Guild
                | ChannelName::Raid
                | ChannelName::Shout
                | ChannelName::Ooc
                | ChannelName::Auction
                | ChannelName::Tell
                | ChannelName::Emote
        )
    {
        return None;
    }
    // A host sees wire text before the client's language processing.
    // Withhold it whenever either garble stage could apply.
    if let Some(tongue) = line.tongue {
        let langs = world.player()?.languages.as_deref();
        let own = langs.map_or(100, |v| {
            v.get(usize::from(tongue.language)).copied().unwrap_or(0)
        });
        if tongue.skill < 100 || (world.listener_garble() && own < 100) {
            return None;
        }
    }
    let raw = &line.message.text;
    // Leave enough space for JSON escaping and a sender. Never copy
    // structured links, byte dumps or protocol metadata.
    let mut text = String::new();
    let mut chars = raw.chars().peekable();
    while let Some(&c) = chars.peek() {
        let printable = if c.is_ascii() {
            !c.is_control()
        } else {
            valid_text(c.encode_utf8(&mut [0; 4]))
        };
        let clean = if printable { c } else { ' ' };
        if text.len() + clean.len_utf8() > 128 {
            break;
        }
        text.push(clean);
        chars.next();
    }
    let truncated = chars.peek().is_some();
    let sender = line
        .sender
        .as_ref()
        .filter(|s| s.len() <= 64 && valid_text(s))
        .cloned();
    Some(Event::Chat {
        channel: line.channel,
        sender,
        text,
        truncated,
    })
}

/// A per-host ring. A new connection or admission owns a separate cursor.
#[derive(Clone, Debug, Default)]
pub struct Journal {
    scope: Option<(u64, u64)>,
    cursor: u64,
    entries: VecDeque<Value>,
    // Last sequence lost to an unknown gap or an evicted noncombat event.
    decision_floor: u64,
    offer: Option<u64>,
    target: Option<(u16, u64)>,
    drops: std::collections::BTreeSet<u32>,
}

impl Journal {
    /// Drop the unread prefix when the producer knows some input was lost.
    pub fn gap(&mut self) {
        self.entries.clear();
        self.cursor = self.cursor.saturating_add(1);
        self.decision_floor = self.cursor;
    }

    fn push(&mut self, event: &Event) {
        let Some(seq) = self.cursor.checked_add(1) else {
            self.gap();
            return;
        };
        let mut row = json!(event);
        row["seq"] = seq.into();
        if !event.valid() || row.to_string().len() > ROW_BYTES {
            self.gap();
            return;
        }
        if self.entries.len() == LIMIT
            && let Some(old) = self.entries.pop_front()
            && !matches!(
                old["kind"].as_str(),
                Some("health" | "damage" | "cast" | "interrupted" | "resources" | "buff" | "buffs")
            )
        {
            self.decision_floor = self.cursor + 1 - LIMIT as u64;
        }
        self.cursor = seq;
        self.entries.push_back(row);
    }

    /// Record a received update after the world has accepted it.
    pub fn record(&mut self, world: &ClientWorld, connection: u64, update: &WorldUpdate) {
        let scope = world.session_id().map(|id| (connection, id));
        if scope != self.scope {
            *self = Self {
                scope,
                ..Self::default()
            };
        }
        if scope.is_none() {
            return;
        }
        match update {
            WorldUpdate::Chat(line) => {
                if let Some(value) = chat(world, line) {
                    self.push(&value);
                }
            }
            WorldUpdate::Game(game) => self.game(world, game),
            _ => return,
        }
        let offer = world
            .group_invitation_id()
            .map(eq_client_core::group::InvitationId::get);
        if offer != self.offer {
            if self.offer.is_some() {
                self.push(&Event::OfferCleared);
            }
            self.offer = offer;
            if let (Some(id), Some(inviter)) = (offer, world.group_invitation()) {
                self.push(&Event::Offer {
                    id,
                    inviter: inviter.to_owned(),
                });
            }
        }
        let target = play::target(world);
        if self.target != target {
            self.target = target;
            self.push(&Event::Selected {
                spawn_id: target.map(|p| p.0),
                revision: target.map(|p| p.1),
            });
        }
    }

    fn game(&mut self, world: &ClientWorld, event: &WorldEvent) {
        let player = |id: u32| world.player().is_some_and(|p| u32::from(p.spawn_id) == id);
        let entry = match event {
            WorldEvent::HealthPercent { spawn_id, percent }
                if world.is_player(*spawn_id)
                    || world.spawn(*spawn_id).is_some_and(|s| {
                        world.can_see(&s.state) && !world.hides_by_body(&s.state)
                    }) =>
            {
                Event::Health {
                    spawn_id: *spawn_id,
                    percent: *percent,
                }
            }
            WorldEvent::Resources { mana, endurance } => Event::Resources {
                mana: *mana,
                endurance: Some(*endurance),
            },
            WorldEvent::Mana(mana) => Event::Resources {
                mana: *mana,
                endurance: None,
            },
            WorldEvent::BuffSnapshot(slots) => {
                let mut ids = slots.iter().flatten().map(|s| s.spell_id);
                let occupied = ids.by_ref().take(32).collect();
                Event::Buffs {
                    occupied,
                    truncated: ids.next().is_some(),
                }
            }
            WorldEvent::Buff(buff) if player(buff.entity_id) => Event::Buff {
                slot: buff.slot,
                spell_id: buff.spell_id,
                present: buff.buff.is_some(),
            },
            WorldEvent::Spell(SpellUpdate::Began {
                caster_id,
                spell_id,
                duration_ms,
            }) => Event::Cast {
                caster_id: *caster_id,
                spell_id: *spell_id,
                duration_ms: *duration_ms,
            },
            WorldEvent::Spell(SpellUpdate::Interrupted {
                caster_id,
                message_id,
                ..
            }) => Event::Interrupted {
                caster_id: *caster_id,
                message_id: *message_id,
            },
            WorldEvent::Damage(d) => damage(d),
            WorldEvent::Death(d) => Event::Death {
                spawn_id: d.spawn_id,
                killer_id: d.killer_id,
                corpse_id: d.corpse_id,
            },
            WorldEvent::Objects(ObjectUpdate::Snapshot(_)) => {
                self.drops.clear();
                Event::GroundReset
            }
            WorldEvent::Objects(ObjectUpdate::Spawn(item)) => {
                let Some(p) = world.player() else { return };
                let pos = item.position;
                let from = p.position;
                let near = (pos.x - from.x).hypot(pos.y - from.y).hypot(pos.z - from.z)
                    <= Objects::USE_DISTANCE;
                if !near || item.kind() != ObjectKind::Item {
                    if self.drops.remove(&item.drop_id) {
                        self.push(&Event::Removed {
                            drop_id: item.drop_id,
                            taken_by: None,
                        });
                    }
                    return;
                }
                if self.drops.len() >= 32 && !self.drops.contains(&item.drop_id) {
                    self.drops.clear();
                    self.gap();
                }
                self.drops.insert(item.drop_id);
                Event::Drop {
                    drop_id: item.drop_id,
                }
            }
            WorldEvent::Objects(ObjectUpdate::Remove { drop_id, taken_by })
                if self.drops.remove(drop_id) =>
            {
                Event::Removed {
                    drop_id: *drop_id,
                    taken_by: *taken_by,
                }
            }
            _ => return,
        };
        self.push(&entry);
    }

    /// Include the ring in the same publication as the observed world.
    #[must_use]
    pub fn snapshot(&self, world: &ClientWorld, connection: u64) -> Value {
        if self.scope.is_some() && self.scope == world.session_id().map(|id| (connection, id)) {
            self.json()
        } else {
            json!({"cursor":0,"entries":[]})
        }
    }

    fn json(&self) -> Value {
        let mut value = json!({"cursor":self.cursor,"entries":self.entries});
        if self.entries.len() == LIMIT && self.cursor > LIMIT as u64 {
            value["decision_floor"] = self.decision_floor.into();
        }
        value
    }
}

/// Validate the public fields before releasing a suffix. A fresh snapshot
/// adopts the latest cursor but never replays history from before that view.
///
/// # Errors
/// Reject malformed fields and discontinuities, including a future cursor.
pub fn read(value: &Value, after: Option<u64>) -> Result<Value, &'static str> {
    let cursor = value["cursor"].as_u64().ok_or(BAD)?;
    let entries = value["entries"]
        .as_array()
        .filter(|a| a.len() <= LIMIT)
        .ok_or(BAD)?;
    let mut last = after.unwrap_or(cursor);
    if last > cursor {
        return Err(GAP);
    }
    let mut output = Vec::new();
    for row in entries {
        let seq = row["seq"]
            .as_u64()
            .filter(|n| *n > 0 && *n <= cursor)
            .ok_or(BAD)?;
        if row.to_string().len() > ROW_BYTES {
            return Err(BAD);
        }
        let mut fields = row.clone();
        fields.as_object_mut().ok_or(BAD)?.remove("seq");
        let event: Event = serde_json::from_value(fields).map_err(|_| BAD)?;
        if !event.valid()
            || row.as_object().is_none_or(|o| {
                o.len() != json!(event).as_object().map_or(0, serde_json::Map::len) + 1
            })
        {
            return Err(BAD);
        }
        if seq <= after.unwrap_or(cursor) {
            continue;
        }
        if last.checked_add(1) != Some(seq) {
            return Err(GAP);
        }
        last = seq;
        let mut result = json!(event);
        result["seq"] = seq.into();
        output.push(result);
    }
    if last != cursor {
        return Err(GAP);
    }
    Ok(json!({"cursor":cursor,"entries":output}))
}

#[cfg(test)]
mod tests;
