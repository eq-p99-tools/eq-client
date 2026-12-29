//! Capture transport boundaries before reply filtering. A request and its
//! replies need separate rows because a reply can be missing or repeated.
use std::{
    io::{self, Write},
    time::Instant,
};

// Two events per 10 Hz beat for an hour, plus setup and extra replies.
const MAX_EVENTS: usize = 131_072;

struct Event {
    connection: u64,
    batch: u64,
    direction: &'static str,
    times: [Instant; 3],
}

pub(crate) struct IpcTimings {
    origin: Instant,
    connection: u64,
    sending: Option<(u64, Instant, Instant)>,
    received: Instant,
    events: Vec<Event>,
    overflow: bool,
}

impl Default for IpcTimings {
    fn default() -> Self {
        let origin = Instant::now();
        Self {
            origin,
            connection: 0,
            sending: None,
            received: origin,
            events: Vec::with_capacity(MAX_EVENTS),
            overflow: false,
        }
    }
}

impl IpcTimings {
    pub(crate) fn connected(&mut self) {
        self.connection += 1;
        self.sending = None;
    }

    pub(super) fn encoded(&mut self, batch: u64, start: Instant) {
        self.sending = Some((batch, start, Instant::now()));
    }

    pub(super) fn sent(&mut self) {
        if let Some((batch, start, encoded)) = self.sending.take() {
            self.push(batch, "send", [start, encoded, Instant::now()]);
        }
    }

    pub(super) fn received(&mut self) {
        // Coalesced frames share the read that delivered their final byte.
        self.received = Instant::now();
    }

    pub(super) fn decoded(&mut self, batch: u64, start: Instant) {
        self.push(batch, "receive", [self.received, start, Instant::now()]);
    }

    fn push(&mut self, batch: u64, direction: &'static str, times: [Instant; 3]) {
        if self.events.len() == MAX_EVENTS {
            self.overflow = true;
            return;
        }
        self.events.push(Event {
            connection: self.connection,
            batch,
            direction,
            times,
        });
    }

    pub(crate) fn write_csv(&self, mut out: impl Write) -> io::Result<()> {
        writeln!(
            out,
            "connection,batch_tick_id,event,start_ns,split_ns,end_ns"
        )?;
        for event in &self.events {
            let [a, b, c] = event
                .times
                .map(|stamp| stamp.duration_since(self.origin).as_nanos());
            writeln!(
                out,
                "{},{},{},{a},{b},{c}",
                event.connection, event.batch, event.direction
            )?;
        }
        out.flush()?;
        if self.overflow {
            return Err(io::Error::other("IPC timing log full"));
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::Duration;

    #[test]
    fn timing_reports_offsets_and_fails_on_truncation_or_output_error() {
        let mut log = IpcTimings::default();
        log.connected();
        let times = [100, 300, 900].map(|us| log.origin + Duration::from_micros(us));
        log.push(91, "send", times);
        let mut bytes = Vec::new();
        log.write_csv(&mut bytes).unwrap();
        assert_eq!(bytes, b"connection,batch_tick_id,event,start_ns,split_ns,end_ns\n1,91,send,100000,300000,900000\n");
        assert!(log.write_csv(&mut [0; 4][..]).is_err());
        for _ in 1..MAX_EVENTS {
            log.push(92, "receive", times);
        }
        log.write_csv(io::sink()).unwrap();
        log.push(93, "send", times);
        assert_eq!(log.events.len(), MAX_EVENTS);
        assert!(log.write_csv(io::sink()).is_err());
    }
}
