//! Capture transport boundaries before reply filtering. A request and its
//! replies need separate rows because a reply can be missing or repeated.
use crate::{ActionBatch, TickBatch};
use std::{
    collections::BTreeMap,
    io::{self, Write},
    time::Instant,
};

// Two events per 10 Hz beat for an hour, plus setup and extra replies.
const MAX_EVENTS: usize = 131_072;
// A full hour at 10 Hz with 32 slots leaves room for duplicate replies.
const MAX_ANSWERS: usize = 2_097_152;

enum Frame {
    Send(u64),
    Receive(Vec<(u32, bool)>),
}

struct Event {
    connection: u64,
    batch: u64,
    frame: Frame,
    times: [Instant; 3],
}

pub(crate) struct IpcTimings {
    origin: Instant,
    connection: u64,
    sending: Option<(u64, u64, Instant, Instant)>,
    // Original wire positions of the answers that survived link filtering.
    matched: Vec<usize>,
    answers: usize,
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
            matched: Vec::new(),
            answers: 0,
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

    pub(super) fn encoded(&mut self, batch: &TickBatch, start: Instant) {
        let end = Instant::now();
        self.sending = batch
            .steps
            .iter()
            .min_by_key(|step| step.agent_id)
            .map(|step| (batch.batch_tick_id, step.session_id, start, end));
    }

    pub(super) fn sent(&mut self) {
        if let Some((batch, session, start, encoded)) = self.sending.take() {
            self.push(
                batch,
                Frame::Send(session),
                [start, encoded, Instant::now()],
            );
        }
    }

    pub(super) fn received(&mut self) {
        // Coalesced frames share the read that delivered their final byte.
        self.received = Instant::now();
    }

    pub(super) fn decoded(&mut self, batch: &ActionBatch, start: Instant) {
        let end = Instant::now();
        self.matched.clear();
        // Bound answer storage independently of the number of frames.
        if self.overflow || self.answers + batch.actions.len() > MAX_ANSWERS {
            self.overflow = true;
            return;
        }
        self.answers += batch.actions.len();
        let answers = batch.actions.iter().map(|r| (r.agent_id, false)).collect();
        self.push(
            batch.batch_tick_id,
            Frame::Receive(answers),
            [self.received, start, end],
        );
    }

    pub(crate) fn matched(&mut self, index: usize) {
        if !self.overflow {
            self.matched.push(index);
        }
    }

    pub(crate) fn used(&mut self, index: usize) {
        if let Some(&wire) = self.matched.get(index)
            && let Some(Event {
                frame: Frame::Receive(answers),
                ..
            }) = self.events.last_mut()
        {
            answers[wire].1 = true;
        }
    }

    fn push(&mut self, batch: u64, frame: Frame, times: [Instant; 3]) {
        if self.overflow || self.events.len() == MAX_EVENTS {
            self.overflow = true;
            return;
        }
        self.events.push(Event {
            connection: self.connection,
            batch,
            frame,
            times,
        });
    }

    pub(crate) fn write_csv(&self, mut out: impl Write) -> io::Result<()> {
        writeln!(
            out,
            "connection,batch_tick_id,event,start_ns,split_ns,end_ns,session_id,answers"
        )?;
        // Join after shutdown. A stale-session fault can change the reply's
        // identity, and terminal slots may be omitted from the reply entirely.
        let mut sessions = BTreeMap::new();
        for event in &self.events {
            let [a, b, c] = event
                .times
                .map(|stamp| stamp.duration_since(self.origin).as_nanos());
            let key = (event.connection, event.batch);
            let direction = match event.frame {
                Frame::Send(session) => {
                    sessions.insert(key, session);
                    "send"
                }
                Frame::Receive(_) => "receive",
            };
            write!(
                out,
                "{},{},{direction},{a},{b},{c},",
                event.connection, event.batch
            )?;
            if let Some(session) = sessions.get(&key) {
                write!(out, "{session}")?;
            }
            write!(out, ",")?;
            if let Frame::Receive(answers) = &event.frame {
                for (index, (slot, used)) in answers.iter().enumerate() {
                    if index != 0 {
                        write!(out, "|")?;
                    }
                    write!(out, "{slot}={}", if *used { "used" } else { "dropped" })?;
                }
            }
            writeln!(out)?;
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
    fn answer_limit_cannot_assign_a_later_result_to_an_earlier_frame() {
        let reply: ActionBatch =
            serde_json::from_str(include_str!("../../fixtures/v1/ipc_action_batch.json")).unwrap();
        let mut log = IpcTimings {
            answers: MAX_ANSWERS - reply.actions.len(),
            ..IpcTimings::default()
        };
        log.decoded(&reply, log.origin);
        log.matched(0);
        log.write_csv(io::sink()).unwrap();
        log.decoded(&reply, log.origin);
        log.matched(0);
        log.used(0);
        let mut out = Vec::new();
        assert!(log.write_csv(&mut out).is_err());
        assert_eq!(log.events.len(), 1);
        assert!(out.ends_with(b",,1=dropped|2=dropped\n"));
    }

    #[test]
    fn timing_reports_offsets_and_fails_on_truncation_or_output_error() {
        let mut log = IpcTimings::default();
        log.connected();
        let times = [100, 300, 900].map(|us| log.origin + Duration::from_micros(us));
        log.push(91, Frame::Send(123), times);
        let mut bytes = Vec::new();
        log.write_csv(&mut bytes).unwrap();
        assert_eq!(bytes, b"connection,batch_tick_id,event,start_ns,split_ns,end_ns,session_id,answers\n1,91,send,100000,300000,900000,123,\n");
        assert!(log.write_csv(&mut [0; 4][..]).is_err());
        for _ in 1..MAX_EVENTS {
            log.push(92, Frame::Receive(Vec::new()), times);
        }
        log.write_csv(io::sink()).unwrap();
        log.push(93, Frame::Send(123), times);
        assert_eq!(log.events.len(), MAX_EVENTS);
        assert!(log.write_csv(io::sink()).is_err());
    }
}
