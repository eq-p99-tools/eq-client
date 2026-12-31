//! Optional headless class actions. Each row is independent of the v1 wire.
use super::{Host, Instant, WorldEvent, WorldUpdate};
use eq_client_assets::spells::{BaseDuration, Definition};
use eq_client_core::abilities::AbilityAnswer;
use serde::Serialize;
use serde_json::{Value, json};
use std::{collections::BTreeMap, io::Write};

type Key = (u16, u64);
const LIMIT: usize = 16_384;

#[derive(Default)]
pub(super) struct Journal {
    rows: Vec<Value>,
    lost: bool,
    gems: Option<[Option<Input>; 8]>,
    active: BTreeMap<(Key, u32), u64>,
}

#[derive(Serialize, PartialEq)]
struct Input {
    spell: u32,
    purpose: &'static str,
    mana: Option<u32>,
    cast_ms: Option<u32>,
    range: Option<f32>,
    ready: bool,
}

pub(super) fn purpose(data: &Definition) -> &'static str {
    let Some(m) = &data.mechanics else {
        return "unknown";
    };
    let has = |id| m.effects.iter().any(|effect| effect.id == id);
    match data.beneficial {
        Some(true) if has(20) => "cure_blind",
        Some(true) if m.instant() && m.effects.iter().any(|e| e.id == 0 && e.base > 0) => "heal",
        Some(true) if !m.instant() => "buff",
        Some(false) if has(99) => "root",
        Some(false) => "harmful",
        _ => "unknown",
    }
}

impl Journal {
    fn push(&mut self, row: Value) {
        if self.rows.len() < LIMIT {
            self.rows.push(row);
        } else {
            self.lost = true;
        }
    }

    fn ended(&mut self, key: Key, spell: u32, now: Option<u64>, reason: &str, source: &str) {
        if let Some(request) = self.active.remove(&(key, spell)) {
            self.push(
                json!({"effect_end":request, "end_ms":now, "reason":reason, "source":source}),
            );
        }
    }
}

impl Host {
    pub(crate) fn write_actions(&mut self, out: &mut impl Write) -> std::io::Result<()> {
        let j = &mut self.journal;
        for key in j.active.keys().copied().collect::<Vec<_>>() {
            j.ended(key.0, key.1, None, "unknown", "unknown");
        }
        for row in j.rows.drain(..) {
            serde_json::to_writer(
                &mut *out,
                &json!({"version":2,"slot":self.slot,"event":row}),
            )?;
            writeln!(out)?;
        }
        if j.lost {
            return Err(std::io::Error::other("class action limit reached"));
        }
        Ok(())
    }

    pub(super) fn ms(&self, now: Instant) -> u64 {
        u64::try_from(self.elapsed(now).as_millis()).unwrap_or(u64::MAX)
    }

    pub(super) fn action_row(&mut self, row: Value) {
        if self.options.record_trajectories.is_some() {
            self.journal.push(row);
        }
    }

    pub(super) fn sample_gems(&mut self, now: Instant) {
        if self.options.record_trajectories.is_none() {
            return;
        }
        let Some(me) = self.world.player() else {
            return;
        };
        let inputs = std::array::from_fn(|i| {
            let spell = me.memorized_spells[i]?;
            let data = self.motion.spells.definition(spell);
            let ready = data.is_some_and(|d| {
                d.mana
                    .zip(self.world.vitals().mana)
                    .is_some_and(|(cost, pool)| cost <= pool)
                    && !self.world.casting().holds_item_use()
                    && !self.world.ability_reply_pending()
                    && !self.world.is_stunned()
                    && !self.world.is_unconscious()
                    && self
                        .world
                        .casting()
                        .gem_cast_wait(u8::try_from(i).unwrap(), spell, d.linked_timer, now)
                        .is_some_and(|t| t.is_zero())
            });
            Some(Input {
                spell,
                purpose: data.map_or("unknown", purpose),
                mana: data.and_then(|d| d.mana),
                cast_ms: data.and_then(|d| d.cast_ms),
                range: data.and_then(|d| d.range),
                ready,
            })
        });
        if self.journal.gems.as_ref() != Some(&inputs) {
            self.journal.push(
                json!({"at_ms":self.ms(now),"admission":self.world.session_id(),"gems":inputs}),
            );
            self.journal.gems = Some(inputs);
        }
    }

    pub(super) fn record_start(
        &mut self,
        request: u64,
        slot: u8,
        spell: u32,
        key: Key,
        now: Instant,
    ) {
        if self.options.record_trajectories.is_none() {
            return;
        }
        let Some(me) = self.world.player() else {
            return;
        };
        let (list, place, level) = if key.0 == me.spawn_id {
            ("member", 0, Some(me.level))
        } else {
            let member = eq_client_agent::observed_roster(&self.world)
                .into_iter()
                .find(|m| m.spawn_id == Some(key.0) && m.revision == Some(key.1));
            let level = self.world.spawn(key.0).map(|s| s.state.level);
            if let Some(m) = member {
                ("member", usize::from(m.roster_index) + 1, level)
            } else {
                let Some(place) = self.camp_threats(now).position(|(id, _)| id == key.0) else {
                    self.journal.lost = true;
                    return;
                };
                ("actor", place, level)
            }
        };
        let bindings: Vec<_> = if list == "actor" {
            self.camp_threats(now)
                .map(|(id, _)| self.world.spawn(id).map(|s| (id, s.revision)))
                .collect()
        } else {
            let mut rows = vec![Some((me.spawn_id, 0)); 7];
            rows[1..].fill(None);
            for m in eq_client_agent::observed_roster(&self.world) {
                rows[usize::from(m.roster_index) + 1] = m.spawn_id.zip(m.revision);
            }
            rows
        };
        self.journal.push(json!({"action":"cast_gem","bindings":bindings,"request":request,"gem":slot,"spell":spell,
            "caster":me.spawn_id,"admission":self.world.session_id(),"target":key,"list":list,"place":place,
            "start_ms":self.ms(now),"mana_before":self.world.vitals().mana,"caster_level":me.level,
            "target_level":level,"source":"own"}));
    }

    pub(super) fn landed(&mut self, request: u64, key: Key, spell: u32, now: Instant) {
        if self.options.record_trajectories.is_none() {
            return;
        }
        let Some(me) = self.world.player() else {
            return;
        };
        let Some(m) = self
            .motion
            .spells
            .definition(spell)
            .and_then(|d| d.mechanics.as_ref())
        else {
            return;
        };
        if m.instant() {
            return;
        }
        let ticks = match m.base_duration(u16::from(me.level)) {
            Some(BaseDuration::Ticks(t)) => Some(t),
            _ => None,
        };
        let ms = self.ms(now);
        self.journal.ended(key, spell, Some(ms), "recast", "seen");
        self.journal.active.insert((key, spell), request);
        self.journal.push(json!({"effect_start":request,"landed_ms":ms,"source":"own","expected_ticks":ticks,"duration_source":"estimate"}));
    }

    pub(super) fn skill_events(&mut self, update: Option<&WorldUpdate>, now: Instant) {
        if self.options.record_trajectories.is_none() {
            return;
        }

        for (at, skill, id) in self.queue.take_skills() {
            let Some(me) = self.world.player() else {
                continue;
            };
            let id = id.unwrap_or(me.spawn_id);
            let target = if id == me.spawn_id {
                (id, 0)
            } else if let Some(s) = self.world.spawn(id) {
                (id, s.revision)
            } else {
                self.journal.lost = true;
                continue;
            };
            self.journal.push(json!({"action":"use_ability","skill":skill.skill(),"start_ms":self.ms(at),"admission":self.world.session_id(),
            "caster":me.spawn_id,"list":if id==me.spawn_id {"member"} else {"actor"},"place":0,"bindings":[target],"source":"own"}));
        }
        if let Some(WorldUpdate::Game(WorldEvent::AbilityAnswer(answer))) = update
            && Some(answer.session_id) == self.world.session_id()
        {
            let (result, skill) = match &answer.event {
                AbilityAnswer::Used { ability, .. } => ("used", Some(ability.skill())),
                AbilityAnswer::PendingAsks { .. } => return,
                AbilityAnswer::Refused { .. } => ("refused", None),
            };
            self.journal.push(json!({"ability_result":result,"skill":skill,"admission":answer.session_id,"end_ms":self.ms(now),"source":"own"}));
        }
    }

    pub(super) fn check_effects(&mut self, reset: bool, now: Instant) {
        if reset {
            self.journal.gems = None;
        }
        let ms = self.ms(now);
        for (key, spell) in self.journal.active.keys().copied().collect::<Vec<_>>() {
            if reset {
                self.journal.ended(key, spell, None, "unknown", "unknown");
            } else if self
                .world
                .spawn(key.0)
                .is_some_and(eq_client_core::world::Spawn::is_corpse)
            {
                self.journal.ended(key, spell, Some(ms), "death", "seen");
            } else if key.1 != 0 && self.world.spawn(key.0).is_none_or(|s| s.revision != key.1) {
                self.journal.ended(key, spell, None, "unknown", "unknown");
            }
        }
    }
}
