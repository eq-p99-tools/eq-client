//! Temporary class actions log, version 1. Retire this writer once a
//! converter folds its rows into trajectory v2.
use super::{Host, Instant, WorldEvent, WorldUpdate};
use eq_client_assets::spells::{BaseDuration, Definition};
use eq_client_core::abilities::AbilityAnswer;
use serde::Serialize;
use serde_json::{Value, json};
use std::{
    cell::{Cell, RefCell},
    collections::BTreeMap,
    fs::File,
    io::{self, Write},
    path::{Path, PathBuf},
    rc::Rc,
    sync::mpsc::{SyncSender, sync_channel},
    thread::{self, JoinHandle},
};

type Key = (u16, u64);
const LIMIT: usize = 16_384;

/// Shared only by hosts on the game thread. Roster positions can change.
#[derive(Clone, Default)]
pub(crate) struct Members {
    numbers: Rc<RefCell<BTreeMap<String, usize>>>,
    casts: Rc<Cell<u64>>,
}

impl Members {
    fn number(&self, name: &str) -> usize {
        let mut rows = self.numbers.borrow_mut();
        let next = rows.len() + 1;
        *rows.entry(name.to_ascii_lowercase()).or_insert(next)
    }
}

fn log_path(recording: &Path, slot: u32) -> PathBuf {
    let mut name = recording.as_os_str().to_owned();
    name.push(format!(".slot-{slot}.class-actions-v1.jsonl"));
    name.into()
}

/// Asked before anyone signs in. A log left by an earlier run must not
/// cost a whole recording.
pub(crate) fn unused(recording: &Path, slots: impl IntoIterator<Item = u32>) -> crate::Outcome {
    if slots
        .into_iter()
        .any(|slot| log_path(recording, slot).exists())
    {
        return Err("a class actions log already exists for this recording");
    }
    Ok(())
}

struct Writer {
    tx: SyncSender<Value>,
    worker: JoinHandle<io::Result<()>>,
    #[cfg(test)]
    written: std::sync::mpsc::Receiver<()>,
}

impl Writer {
    fn open(path: &Path, slot: u32) -> io::Result<Self> {
        // Never overwrites. Fails here, not at the end of the run.
        let mut out = File::create_new(log_path(path, slot))?;
        let (tx, rx) = sync_channel::<Value>(256);
        #[cfg(test)]
        let (ack, written) = std::sync::mpsc::channel();
        let worker = thread::Builder::new()
            .name("class-actions".into())
            .spawn(move || {
                // Write a complete line at once. No user-space buffer to lose on a crash.
                for row in rx {
                    let mut bytes = serde_json::to_vec(&row)?;
                    bytes.push(b'\n');
                    out.write_all(&bytes)?;
                    #[cfg(test)]
                    let _ = ack.send(());
                }
                out.flush()
            })?;
        Ok(Self {
            tx,
            worker,
            #[cfg(test)]
            written,
        })
    }
}

struct Effect {
    cast_id: u64,
    listed: bool,
}

#[derive(Default)]
pub(super) struct Journal {
    writer: Option<Writer>,
    members: Members,
    slot: u32,
    admission: u64,
    pub(super) tick: Option<(u64, u64)>,
    rows: usize,
    lost: bool,
    cast_id: u64,
    gems: Option<[Option<Input>; 8]>,
    active: BTreeMap<(Key, u32), Effect>,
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
    #[cfg(test)]
    pub(super) fn wait_for_prefix(&self) {
        let written = &self.writer.as_ref().unwrap().written;
        for _ in 0..self.rows {
            written
                .recv_timeout(std::time::Duration::from_secs(5))
                .unwrap();
        }
    }

    fn row(&self, at_ms: u64, event: Value) -> Value {
        let mut row = json!({"slot":self.slot,"admission_id":self.admission,
            "tick_id":self.tick.map(|t|t.0),"tick_ms":self.tick.map(|t|t.1),
            "at_ms":at_ms,"sequence":self.rows+1});
        row["event"] = event;
        row
    }

    fn push(&mut self, at_ms: u64, event: Value) {
        let Some(writer) = &self.writer else { return };
        if self.lost || self.rows >= LIMIT {
            self.lost = true;
            return;
        }
        self.lost = writer.tx.try_send(self.row(at_ms, event)).is_err();
        self.rows += 1;
    }

    fn ended(&mut self, key: Key, spell: u32, at: u64, reason: &str, source: &str) {
        if let Some(effect) = self.active.remove(&(key, spell)) {
            self.push(
                at,
                json!({"effect_end":reason,"cast_id":effect.cast_id,
                "end_ms":(reason!="unknown").then_some(at), "source":source}),
            );
        }
    }
}

impl Host {
    pub(super) fn open_actions(
        &mut self,
        now: Instant,
        admission: u64,
        members: &Members,
    ) -> crate::Outcome {
        let Some(path) = &self.options.record_trajectories else {
            return Ok(());
        };
        let ms = self.ms(now);
        let j = &mut self.journal;
        j.tick = None;
        j.admission = admission;
        if j.writer.is_none() {
            j.slot = self.slot;
            j.members = members.clone();
            j.writer = Some(Writer::open(path, self.slot).map_err(|_| "cannot start class log")?);
            j.push(
                ms,
                json!({"header":"class actions log","version":1,
                "recording":path.file_name().and_then(|n|n.to_str()),
                "client_commit":env!("CLASS_LOG_COMMIT"),
                "observation_revision":eq_client_agent::OBSERVATION_REVISION,
                "source":"seen"}),
            );
        } else {
            j.push(ms, json!({"admission_start":true,"source":"seen"}));
        }
        Ok(())
    }

    pub(crate) fn finish_actions(&mut self, now: Instant) -> io::Result<()> {
        self.check_effects(true, now);
        let ms = self.ms(now);
        let j = &mut self.journal;
        let Some(writer) = j.writer.take() else {
            return Ok(());
        };
        // All sessions have stopped. Only here may we wait on a full queue.
        if !j.lost {
            let close = j.row(ms, json!({"closed":true,"source":"seen"}));
            j.lost = writer.tx.send(close).is_err();
        }
        drop(writer.tx);
        writer
            .worker
            .join()
            .map_err(|_| io::Error::other("class log worker failed"))??;
        if j.lost {
            return Err(io::Error::other("class log incomplete"));
        }
        Ok(())
    }

    fn identity(&self, key: Key) -> Value {
        let Some(me) = self.world.player() else {
            return Value::Null;
        };
        let (incarnation, member) = if key.0 == me.spawn_id {
            (
                self.world.session_id(),
                Some(self.journal.members.number(&me.name)),
            )
        } else {
            let member = eq_client_agent::observed_roster(&self.world)
                .into_iter()
                .find(|m| m.spawn_id.zip(m.revision) == Some(key))
                .map(|m| self.journal.members.number(&m.name));
            (Some(key.1), member)
        };
        json!({"spawn_id":key.0,"incarnation":incarnation,"member":member,"source":"seen"})
    }

    pub(super) fn ms(&self, now: Instant) -> u64 {
        u64::try_from(self.elapsed(now).as_millis()).unwrap_or(u64::MAX)
    }

    pub(super) fn sample_gems(&mut self, now: Instant) {
        if self.journal.writer.is_none() {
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
            self.journal.push(self.ms(now),json!({"gems":inputs,"source":"seen","purpose_source":"guessed","ready_source":"guessed"}),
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
        if self.journal.writer.is_none() {
            return;
        }
        let Some(me) = self.world.player() else {
            return;
        };
        let level = if key.0 == me.spawn_id {
            Some(me.level)
        } else {
            self.world.spawn(key.0).map(|s| s.state.level)
        };
        let target = self.identity(key);
        let list = if target["member"].is_number() {
            "member"
        } else {
            "actor"
        };
        let bindings: Vec<_> = if list == "member" {
            let mut entries = vec![Value::Null; 7];
            entries[0] = self.identity((me.spawn_id, 0));
            for m in eq_client_agent::observed_roster(&self.world) {
                if let Some(pair) = m.spawn_id.zip(m.revision) {
                    entries[usize::from(m.roster_index) + 1] = self.identity(pair);
                }
            }
            entries
        } else {
            self.spell_enemies(now)
                .filter_map(|(id, _)| {
                    self.world
                        .spawn(id)
                        .map(|s| self.identity((id, s.revision)))
                })
                .collect()
        };
        let place = bindings.iter().position(|entry| *entry == target);
        let ids = &self.journal.members.casts;
        self.journal.cast_id = ids.get() + 1;
        ids.set(self.journal.cast_id);
        self.journal.push(self.ms(now),json!({"action":"cast_gem","cast_id":self.journal.cast_id,
            "request":request,"gem":slot,"spell":spell,"caster":self.identity((me.spawn_id,0)),
            "target":target,"list":list,"bindings":bindings,"place":place,"mana_before":self.world.vitals().mana,"caster_level":me.level,
            "target_level":level,"source":"own","levels_source":"seen","mana_source":"seen"}));
    }

    // Class rules stamp their own events at the point of observation.
    // Move that time into the same envelope as the worker receipts.
    pub(super) fn action_row(&mut self, mut event: Value) {
        let Some(fields) = event.as_object_mut() else {
            self.journal.lost = true;
            return;
        };
        let Some(at) = fields.remove("at_ms").and_then(|v| v.as_u64()) else {
            self.journal.lost = true;
            return;
        };
        if event["source"] == "estimate" {
            event["source"] = json!("guessed");
        }
        self.journal.push(at, event);
    }

    pub(super) fn record_cast_result(
        &mut self,
        now: Instant,
        result: &str,
        mana: Option<u32>,
        source: &str,
    ) {
        self.action_row(json!({
            "at_ms": self.ms(now), "cast_result": result,
            "cast_id": self.journal.cast_id, "mana_after": mana,
            "mana_source": "seen", "source": source
        }));
    }

    pub(super) fn landed(&mut self, key: Key, spell: u32, now: Instant) {
        if self.journal.writer.is_none() {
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
        self.journal.ended(key, spell, ms, "recast", "guessed");
        let cast_id = self.journal.cast_id;
        let listed =
            self.world.is_player(key.0) && self.world.buffs().spells().any(|id| id == spell);
        self.journal
            .active
            .insert((key, spell), Effect { cast_id, listed });
        self.journal.push(ms,json!({"effect_start":true,"cast_id":cast_id,"source":"own","expected_ticks":ticks,"duration_source":"guessed"}));
    }

    pub(super) fn skill_events(&mut self, update: Option<&WorldUpdate>, now: Instant) {
        if self.journal.writer.is_none() {
            return;
        }

        for (at, skill, id) in self.queue.take_skills() {
            let Some(me) = self.world.player() else {
                continue;
            };
            let id = id.unwrap_or(me.spawn_id);
            let target = if id == me.spawn_id {
                self.identity((id, 0))
            } else if let Some(s) = self.world.spawn(id) {
                self.identity((id, s.revision))
            } else {
                // Gone since the press. The press still counts.
                json!({"spawn_id":id,"incarnation":null,"member":null,"source":"unknown"})
            };
            self.journal.push(self.ms(at),json!({"action":"use_ability","skill":skill.skill(),
                "caster":self.identity((me.spawn_id,0)),"target":target,"place":0,"bindings":[target],
                "list":if target["member"].is_number() {"member"} else {"actor"},"source":"own"}));
        }
        if let Some(WorldUpdate::Game(WorldEvent::AbilityAnswer(answer))) = update
            && Some(answer.session_id) == self.world.session_id()
        {
            let (result, skill) = match &answer.event {
                AbilityAnswer::Used { ability, .. } => ("used", Some(ability.skill())),
                AbilityAnswer::PendingAsks { .. } => return,
                AbilityAnswer::Refused { .. } => ("refused", None),
            };
            self.journal.push(
                self.ms(now),
                json!({"ability_result":result,"skill":skill,"source":"own",
                    "caster":self.world.player().map(|me| self.identity((me.spawn_id,0)))}),
            );
        }
    }

    pub(super) fn check_effects(&mut self, reset: bool, now: Instant) {
        if reset {
            self.journal.gems = None;
        }
        if self.journal.active.is_empty() {
            return;
        }
        let ms = self.ms(now);
        for (key, spell) in self.journal.active.keys().copied().collect::<Vec<_>>() {
            if reset {
                self.journal.ended(key, spell, ms, "unknown", "unknown");
            } else if self.world.is_player(key.0) {
                // The landing may precede the first slot report. Only a
                // present-to-absent transition proves a fade.
                let present = self.world.buffs().spells().any(|id| id == spell);
                if let Some(effect) = self.journal.active.get_mut(&(key, spell)) {
                    if present {
                        effect.listed = true;
                    } else if effect.listed {
                        self.journal.ended(key, spell, ms, "worn_off", "seen");
                    }
                }
            } else if self
                .world
                .spawn(key.0)
                .is_some_and(eq_client_core::world::Spawn::is_corpse)
            {
                self.journal.ended(key, spell, ms, "death", "seen");
            } else if key.1 != 0 && self.world.spawn(key.0).is_none_or(|s| s.revision != key.1) {
                self.journal.ended(key, spell, ms, "unknown", "unknown");
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn numbers_belong_to_the_run_and_ignore_case() {
        let first = Members::default();
        let second = first.clone();
        let n = first.number("First");
        assert_ne!(second.number("Other"), n);
        assert_eq!(second.number("FIRST"), n);
    }

    #[test]
    fn overflow_leaves_only_a_recoverable_prefix() {
        let dir = tempfile::tempdir().unwrap();
        let host = &mut super::super::tests::offline_slot(1).host;
        host.options.record_trajectories = Some(dir.path().join("run"));
        let now = Instant::now();
        host.open_actions(now, 7, &Members::default()).unwrap();
        host.journal.rows = LIMIT;
        host.journal.push(1, json!({"extra":true}));
        assert!(host.finish_actions(now).is_err());
        let lines =
            std::fs::read_to_string(dir.path().join("run.slot-1.class-actions-v1.jsonl")).unwrap();
        assert_eq!(lines.lines().count(), 1);
        assert!(!lines.contains("closed"));
    }
}
