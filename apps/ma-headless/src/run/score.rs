//! Host-only measurements. Never copy these into observations or rewards.
use eq_client_agent::{AgentEvent, TrajectoryFrame, TrajectorySource};
use eq_client_core::{
    SpawnKind, WorldEvent, WorldUpdate,
    combat::DamageOutcome,
    world::{Changes, ClientWorld, Reset},
};
use serde_json::json;
use std::{collections::BTreeMap, time::Instant};

#[derive(Default)]
pub(crate) struct Scores {
    slots: BTreeMap<u32, Slot>,
    expected: u32,
    wipes: u64,
}

#[derive(Default)]
struct Slot {
    start: Option<Instant>,
    end: Option<Instant>,
    last: Option<u32>,
    rises: Option<u64>,
    deaths: Vec<(Instant, Option<u128>)>,
    dead: bool,
    uncounted_death: bool,
    kills: u64,
    decisions: u64,
    model: u64,
}

impl Slot {
    fn active(&self) -> bool {
        self.start.is_some() && self.end.is_none()
    }

    fn experience(&mut self, id: u32, level: u8, bar: u32) {
        if bar > 330 {
            eprintln!("slot {id} level {level} experience {bar} out of range");
            return;
        }
        let position = u32::from(level) * 330 + bar;
        let delta = self
            .last
            .replace(position)
            .map(|old| i64::from(position) - i64::from(old));
        if self.active()
            && let Some(change) = delta
        {
            *self.rises.get_or_insert(0) += change.max(0).unsigned_abs();
        }
        eprintln!(
            "slot {id} level {level} experience {bar} change {delta:?} rises {:?}",
            self.rises
        );
    }

    fn hit(&mut self, now: Instant) {
        self.uncounted_death = false;
        for (at, delay) in self.deaths.iter_mut().rev() {
            if delay.is_some() {
                break;
            }
            *delay = Some(now.saturating_duration_since(*at).as_millis());
        }
    }
}

impl Scores {
    pub(crate) fn new(expected: u32) -> Self {
        Self {
            expected,
            ..Self::default()
        }
    }

    pub(crate) fn start(&mut self, id: u32, now: Instant) {
        self.slots.entry(id).or_default().start.get_or_insert(now);
    }

    pub(crate) fn stop(&mut self, id: u32, now: Instant) {
        self.slots.entry(id).or_default().end.get_or_insert(now);
    }

    pub(crate) fn decision(&mut self, frame: &TrajectoryFrame) {
        let slot = self.slots.entry(frame.agent_id).or_default();
        if slot.active() && !frame.obs.events.contains(&AgentEvent::SelfDied) {
            slot.decisions += 1;
            slot.model += u64::from(
                !frame.fallback_tick && matches!(frame.source, TrajectorySource::Model(_)),
            );
        }
    }

    pub(crate) fn killing_blow(world: &ClientWorld, update: &WorldUpdate) -> bool {
        // Only the killer counts a visible NPC, before the corpse replaces it.
        matches!(update, WorldUpdate::Game(WorldEvent::Death(death))
            if world.player().is_some_and(|me| u32::from(me.spawn_id) == death.killer_id)
                && u16::try_from(death.spawn_id).ok().and_then(|victim| world.spawn(victim))
                    .is_some_and(|s| !s.is_corpse() && world.displayed_spawn_kind(&s.state) == SpawnKind::Npc))
    }

    pub(crate) fn observe(
        &mut self,
        id: u32,
        world: &ClientWorld,
        update: &WorldUpdate,
        changes: &Changes,
        now: Instant,
        kill: bool,
    ) {
        let slot = self.slots.entry(id).or_default();
        if let WorldUpdate::Game(
            WorldEvent::Experience(bar)
            | WorldEvent::Level {
                experience: bar, ..
            },
        ) = update
            && let Some(me) = world.player()
        {
            slot.experience(id, me.level, *bar);
        }
        if !slot.active() {
            return;
        }
        if changes.entered {
            slot.dead = false;
        }
        if !changes.ignored() && kill {
            slot.kills += 1;
        }
        if changes.reset == Some(Reset::Died) {
            slot.deaths.push((now, None));
            slot.dead = true;
            // Binding alone never returns a character to the fight. Consume
            // each death once without closing its recovery measurement.
            slot.uncounted_death = true;
            if self.expected > 1
                && self.slots.len() == self.expected as usize
                && self.slots.values().all(|s| s.uncounted_death)
            {
                self.wipes += 1;
                for member in self.slots.values_mut() {
                    member.uncounted_death = false;
                }
            }
        } else if !slot.dead
            && changes.damage.iter().any(|hit| {
                world.is_player(hit.source_id)
                    && matches!(hit.outcome, DamageOutcome::Hit(n) if n > 0)
                    && eq_client_agent::melee_opponent(world, hit).is_some()
            })
        {
            slot.hit(now);
        }
    }

    pub(crate) fn report(&self) -> serde_json::Value {
        let mut slots = Vec::new();
        let mut start = None;
        let mut end = None;
        for (&id, s) in &self.slots {
            let Some(at) = s.start else { continue };
            start = Some(start.map_or(at, |old: Instant| old.min(at)));
            if let Some(stop) = s.end {
                end = Some(end.map_or(stop, |old: Instant| old.max(stop)));
            }
            let deaths = s.deaths.iter().map(|(when, delay)| json!({
                "at_ms": when.saturating_duration_since(at).as_millis(), "next_blow_ms": delay
            })).collect::<Vec<_>>();
            slots.push(
                json!({"slot":id, "experience_rises":s.rises, "deaths":deaths,
                "kills":s.kills, "decisions":s.decisions, "model_decisions":s.model}),
            );
        }
        let duration = start
            .zip(end)
            .map(|(a, b)| b.saturating_duration_since(a).as_millis());
        json!({"version":1,"duration_ms":duration,"expected_slots":self.expected,
            "wipes":self.wipes,"slots":slots})
    }
}

// The final name signals completion to the trainer. Never replace a
// previous run, even if another writer wins the race at shutdown.
pub(super) struct Report<'a> {
    path: &'a std::path::Path,
    temp: tempfile::NamedTempFile,
}

impl<'a> Report<'a> {
    pub(super) fn new(path: &'a std::path::Path) -> std::io::Result<Self> {
        if path.try_exists()? {
            return Err(std::io::ErrorKind::AlreadyExists.into());
        }
        let dir = path.parent().ok_or(std::io::ErrorKind::InvalidInput)?;
        Ok(Self {
            path,
            temp: tempfile::NamedTempFile::new_in(dir)?,
        })
    }

    pub(super) fn publish(mut self, scores: &Scores) -> std::io::Result<()> {
        serde_json::to_writer_pretty(&mut self.temp, &scores.report())?;
        self.temp.as_file().sync_all()?;
        self.temp
            .into_temp_path()
            .persist_noclobber(self.path)
            .map_err(|e| e.error)
    }
}

#[test]
fn run_report_only_appears_when_complete_and_cannot_replace_another_run() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("report.json");
    let first = Report::new(&path).unwrap();
    let second = Report::new(&path).unwrap();
    assert!(!path.exists());
    first.publish(&Scores::new(2)).unwrap();
    assert!(second.publish(&Scores::new(3)).is_err());
    assert!(Report::new(&path).is_err());
    let data: serde_json::Value = serde_json::from_slice(&std::fs::read(path).unwrap()).unwrap();
    assert_eq!(data, Scores::new(2).report());
}
