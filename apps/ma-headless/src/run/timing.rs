//! Built-in policy measurements. Keep the decision path free of file I/O.
use std::{
    collections::BTreeMap,
    fs::File,
    io::{self, BufWriter, Write},
    path::Path,
    time::Instant,
};

const MAX_ROWS: usize = 2_097_152;

#[derive(Clone, Copy)]
pub(crate) struct Dispatch {
    decided: Instant,
    queued: Option<Instant>,
    accepted: u32,
    refused: u32,
}

impl Dispatch {
    pub(crate) fn new(decided: Instant) -> Self {
        Self {
            decided,
            queued: None,
            accepted: 0,
            refused: 0,
        }
    }

    pub(crate) fn attempt(&mut self, accepted: bool, clock: impl FnOnce() -> Instant) {
        if accepted {
            self.queued = Some(clock());
            self.accepted += 1;
        } else {
            self.refused += 1;
        }
    }

    fn outcome(self) -> &'static str {
        match (self.accepted, self.refused) {
            (0, 0) => "no_command",
            (0, _) => "refused",
            (_, 0) => "queued",
            _ => "mixed",
        }
    }
}

/// World updates drained for one slot. `oldest` restarts at each decision.
#[derive(Clone, Copy, Default)]
struct Drained {
    oldest: Option<Instant>,
    last: Option<Instant>,
}

struct Row {
    slot: u32,
    tick: u64,
    drained: Drained,
    dispatch: Dispatch,
}

pub(crate) struct Decisions {
    file: File,
    start: Instant,
    drained: BTreeMap<u32, Drained>,
    rows: Vec<Row>,
    overflow: bool,
}

impl Decisions {
    pub(crate) fn open(path: &Path) -> Result<Self, &'static str> {
        let file = File::create_new(path).map_err(|_| "cannot create decision timing log")?;
        Ok(Self {
            file,
            start: Instant::now(),
            drained: BTreeMap::new(),
            rows: Vec::new(),
            overflow: false,
        })
    }

    pub(crate) fn drained(&mut self, slot: u32, when: Instant) {
        let drained = self.drained.entry(slot).or_default();
        drained.oldest.get_or_insert(when);
        drained.last = Some(when);
    }

    pub(crate) fn record(&mut self, slot: u32, tick: u64, dispatch: Dispatch) {
        if self.rows.len() == MAX_ROWS {
            self.overflow = true;
            return;
        }
        let waiting = self.drained.entry(slot).or_default();
        let drained = *waiting;
        waiting.oldest = None;
        self.rows.push(Row {
            slot,
            tick,
            drained,
            dispatch,
        });
    }

    pub(crate) fn finish(self) -> crate::Outcome {
        let mut out = BufWriter::new(self.file);
        write_rows(&mut out, self.start, &self.rows)
            .map_err(|_| "decision timing log incomplete")?;
        if self.overflow {
            return Err("decision timing log full");
        }
        Ok(())
    }
}

fn write_rows(mut out: impl Write, start: Instant, rows: &[Row]) -> io::Result<()> {
    let ns = |time: Instant| time.duration_since(start).as_nanos();
    writeln!(
        out,
        "slot,tick_id,oldest_ns,drained_ns,decided_ns,queued_ns,outcome,accepted,refused"
    )?;
    for row in rows {
        let d = row.dispatch;
        write!(out, "{},{},", row.slot, row.tick)?;
        for time in [row.drained.oldest, row.drained.last] {
            if let Some(time) = time {
                write!(out, "{}", ns(time))?;
            }
            write!(out, ",")?;
        }
        write!(out, "{},", ns(d.decided))?;
        if let Some(time) = d.queued {
            write!(out, "{}", ns(time))?;
        }
        writeln!(out, ",{},{},{}", d.outcome(), d.accepted, d.refused)?;
    }
    out.flush()
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::Duration;

    #[test]
    fn one_clock_per_run_with_separate_slot_history_and_only_successful_acceptances() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("times.csv");
        let mut log = Decisions::open(&path).unwrap();
        let start = log.start;
        let at = |n| start + Duration::from_millis(n);
        log.drained(1, at(1));
        log.drained(2, at(2));
        log.drained(1, at(3));
        let mut decision = Dispatch::new(at(4));
        decision.attempt(true, || at(5));
        decision.attempt(true, || at(6));
        decision.attempt(false, || panic!("refusal has no queue time"));
        log.record(1, 7, decision);
        log.record(2, 7, Dispatch::new(at(8)));
        let mut refused = Dispatch::new(at(9));
        refused.attempt(false, || unreachable!());
        log.record(3, 7, refused);
        let mut queued = Dispatch::new(at(10));
        queued.attempt(true, || at(11));
        log.record(1, 8, queued);
        log.finish().unwrap();
        assert!(Decisions::open(&path).is_err());
        assert_eq!(
            std::fs::read_to_string(path).unwrap(),
            concat!(
                "slot,tick_id,oldest_ns,drained_ns,decided_ns,queued_ns,outcome,accepted,refused\n",
                "1,7,1000000,3000000,4000000,6000000,mixed,2,1\n",
                "2,7,2000000,2000000,8000000,,no_command,0,0\n",
                "3,7,,,9000000,,refused,0,1\n",
                "1,8,,3000000,10000000,11000000,queued,1,0\n",
            )
        );
    }
}
