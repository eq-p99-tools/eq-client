//! One atomic checkpoint, independent stable lock. A restart never turns an
//! occupied ticket into permission to reissue a start or action.

use super::{
    DAY, Error, Interest, Limits, MAX_RESIDENTS, Path, Phase, Plan, Population, Profile, Result,
    Routine, Ticket, Value, invalid, roster,
};
use same_file::Handle;
use serde_json::json;
use std::{
    fs::{self, File},
    io::{Read, Write},
    path::PathBuf,
};

const LIMIT: u64 = 128 * 1024;

pub(super) struct Registry {
    root: PathBuf,
    directory: Handle,
    lock: Handle,
    failed: bool,
}

impl Registry {
    pub(super) fn create(path: &Path) -> Result<Self> {
        fs::create_dir(path)?;
        Self::acquire(path, true)
    }

    fn acquire(path: &Path, new: bool) -> Result<Self> {
        if !fs::symlink_metadata(path)?.is_dir() {
            return Err(invalid());
        }
        let lock = path.join("residents.lock");
        if !new && !fs::symlink_metadata(&lock)?.is_file() {
            return Err(invalid());
        }
        let file = File::options()
            .read(true)
            .write(true)
            .create_new(new)
            .open(lock)?;
        file.try_lock().map_err(|_| Error::other("registry busy"))?;
        let registry = Self {
            root: path.to_owned(),
            directory: Handle::from_path(path)?,
            lock: Handle::from_file(file)?,
            failed: false,
        };
        registry.check()?;
        Ok(registry)
    }

    pub(super) fn check(&self) -> Result<()> {
        if self.failed
            || self.directory != Handle::from_path(&self.root)?
            || self.lock != Handle::from_path(self.root.join("residents.lock"))?
        {
            return Err(Error::other("registry unavailable"));
        }
        Ok(())
    }

    pub(super) fn open(path: &Path) -> Result<Population> {
        let registry = Self::acquire(path, false)?;
        let checkpoint = path.join("residents.json");
        if !fs::symlink_metadata(&checkpoint)?.is_file() {
            return Err(invalid());
        }
        let mut data = Vec::new();
        File::open(checkpoint)?
            .take(LIMIT + 1)
            .read_to_end(&mut data)?;
        if data.len() as u64 > LIMIT {
            return Err(invalid());
        }
        let doc: Value = serde_json::from_slice(&data)?;
        let limits = Limits {
            active: serde_json::from_value(doc["active"].clone())?,
            gap_seconds: serde_json::from_value(doc["gap"].clone())?,
        };
        let rows = doc["rows"]
            .as_array()
            .filter(|r| r.len() <= MAX_RESIDENTS)
            .ok_or_else(invalid)?;
        let plans = rows.iter().map(read_plan).collect::<Result<_>>()?;
        let mut pop = Population {
            registry,
            limits,
            entries: roster(plans, limits)?,
            clock: serde_json::from_value(doc["clock"].clone())?,
            next: serde_json::from_value(doc["next"].clone())?,
        };
        let mut occupied = 0;
        for (e, row) in pop.entries.values_mut().zip(rows) {
            e.last_day = serde_json::from_value(row["day"].clone())?;
            if row["occupied"].as_bool().ok_or_else(invalid)? {
                occupied += 1;
                e.status.phase = Phase::Interrupted;
                e.status.ticket = Some(Ticket {
                    id: e.plan.id,
                    day: e.last_day.ok_or_else(invalid)?,
                });
            }
            e.status.paused = serde_json::from_value(row["paused"].clone())?;
            e.status.actions = serde_json::from_value(row["actions"].clone())?;
            e.status.pending = serde_json::from_value(row["pending"].clone())?;
            if e.last_day.is_some_and(|d| d > pop.clock.as_secs() / DAY)
                || e.status.actions > e.plan.routine.actions
                || e.status.pending.is_some()
                    && (e.status.ticket.is_none()
                        || e.status.actions == 0
                        || e.status.pending == Some(0))
            {
                return Err(invalid());
            }
        }
        if occupied > limits.active || pop.document() != doc {
            return Err(invalid());
        }
        Ok(pop)
    }

    fn publish(&mut self, doc: &Value) -> Result<()> {
        let check = self.check();
        self.failed = true;
        check?;
        let mut temp = tempfile::NamedTempFile::new_in(&self.root)?;
        let data = serde_json::to_vec(doc)?;
        if data.len() as u64 > LIMIT {
            return Err(invalid());
        }
        temp.write_all(&data)?;
        temp.as_file().sync_all()?;
        temp.persist(self.root.join("residents.json"))?;
        self.failed = false;
        Ok(())
    }
}

fn read_plan(row: &Value) -> Result<Plan> {
    Ok(Plan {
        id: serde_json::from_value(row["id"].clone())?,
        seed: serde_json::from_value(row["seed"].clone())?,
        profile: match row["profile"].as_str() {
            Some("Scout") => Profile::Scout,
            Some("Companion") => Profile::Companion,
            Some("Homebody") => Profile::Homebody,
            _ => return Err(invalid()),
        },
        interest: match row["interest"].as_str() {
            Some("Scenery") => Interest::Scenery,
            Some("Company") => Interest::Company,
            Some("Quiet") => Interest::Quiet,
            _ => return Err(invalid()),
        },
        routine: Routine {
            start: serde_json::from_value(row["start"].clone())?,
            length: serde_json::from_value(row["length"].clone())?,
            drift: serde_json::from_value(row["drift"].clone())?,
            actions: serde_json::from_value(row["limit"].clone())?,
        },
    })
}

impl Population {
    fn document(&self) -> Value {
        let rows = self
            .entries
            .values()
            .map(|entry| {
                let p = entry.plan;
                let profile = match p.profile {
                    Profile::Scout => "Scout",
                    Profile::Companion => "Companion",
                    Profile::Homebody => "Homebody",
                };
                let interest = match p.interest {
                    Interest::Scenery => "Scenery",
                    Interest::Company => "Company",
                    Interest::Quiet => "Quiet",
                };
                json!({
                    "id": p.id, "seed": p.seed, "profile": profile, "interest": interest,
                    "start": p.routine.start, "length": p.routine.length,
                    "drift": p.routine.drift, "limit": p.routine.actions,
                    "day": entry.last_day, "occupied": entry.status.ticket.is_some(),
                    "paused": entry.status.paused, "actions": entry.status.actions,
                    "pending": entry.status.pending
                })
            })
            .collect::<Vec<_>>();
        json!({
            "schema": 1, "active": self.limits.active, "gap": self.limits.gap_seconds,
            "rows": rows, "clock": self.clock, "next": self.next
        })
    }
    pub(super) fn save(&mut self) -> Result<()> {
        self.registry.publish(&self.document())
    }
}
