//! Scheduling around the loopback transport. No thread waits in a host update.
//! The caller fans connection transitions out to its decision trackers before
//! building the next batch, and submits only fresh observations after reconnect.

use crate::ipc::IpcTimings;
use crate::{ActionBatch, BatchWatchdog, Connecting, IpcError, PolicySocket, TickBatch};
use std::{
    collections::BTreeMap,
    net::SocketAddr,
    time::{Duration, Instant},
};

const FIRST_RETRY: Duration = Duration::from_millis(100);
const MAX_RETRY: Duration = Duration::from_secs(5);

/// Transport transitions. Closing a connection invalidates every pending tick.
#[derive(Debug)]
pub enum PolicyEvent {
    /// Fresh connection. Reinitialize each affected agent's episode.
    Connected,
    /// Stop agent input and invalidate all control epochs immediately.
    Disconnected(IpcError),
    /// Batch envelope matches. Check identity and freshness per agent too.
    Replies(ActionBatch),
}

struct Outstanding {
    batch: u64,
    agents: BTreeMap<u32, (u64, u64, u64)>,
}

impl Outstanding {
    // The trainer keys recurrent state by connection and agent number.
    // Different sessions cannot share one number in a single batch.
    fn send(
        batch: &TickBatch,
        write: impl FnOnce(&TickBatch) -> Result<(), IpcError>,
    ) -> Result<Self, IpcError> {
        let mut agents = BTreeMap::new();
        for step in &batch.steps {
            let identity = (step.session_id, step.control_epoch, step.tick_id);
            if agents.insert(step.agent_id, identity).is_some() {
                return Err(IpcError::DuplicateAgent(step.agent_id));
            }
        }
        // Check uniqueness across all rows first. A death closes the prior
        // transition and must neither qualify a reply nor mask a silent peer.
        for step in &batch.steps {
            if step.is_terminal() {
                agents.remove(&step.agent_id);
            }
        }
        write(batch)?;
        Ok(Self {
            batch: batch.batch_tick_id,
            agents,
        })
    }

    // Keep only the first answer per exact request, even across multiple
    // frames. One valid peer must never qualify the rest of the batch.
    fn take_matches(
        &mut self,
        reply: &mut ActionBatch,
        mut timings: Option<&mut IpcTimings>,
    ) -> bool {
        if reply.batch_tick_id != self.batch {
            return false;
        }
        let mut index = 0;
        reply.actions.retain(|r| {
            let wire = index;
            index += 1;
            if self.agents.get(&r.agent_id) != Some(&(r.session_id, r.control_epoch, r.tick_id)) {
                return false;
            }
            self.agents.remove(&r.agent_id);
            if let Some(log) = &mut timings {
                log.matched(wire);
            }
            true
        });
        !reply.actions.is_empty()
    }
}

struct Running {
    socket: PolicySocket,
    delivery: Delivery,
}

#[derive(Default)]
struct Delivery {
    pending: Option<Outstanding>,
    watchdog: Option<BatchWatchdog>,
}

impl Delivery {
    fn send(
        &mut self,
        now: Instant,
        batch: &TickBatch,
        write: impl FnOnce(&TickBatch) -> Result<(), IpcError>,
    ) -> Result<(), IpcError> {
        if batch.steps.is_empty() {
            self.pending = None;
            self.watchdog = None;
            return Ok(());
        }
        // Handback may find a partial write from before takeover. Start the
        // deadline even when busy and never refresh it on a failed attempt.
        self.watchdog.get_or_insert_with(|| BatchWatchdog::new(now));
        let pending = Outstanding::send(batch, write)?;
        if pending.agents.is_empty() {
            self.pending = None;
            self.watchdog = None;
        } else {
            self.pending = Some(pending);
        }
        Ok(())
    }
}

enum State {
    Waiting(Instant),
    Opening(Connecting),
    Ready(Running),
}

/// A single local inference connection shared across many characters.
pub struct InferenceLink {
    // While connected the socket owns the log, including partial writes.
    timings: Option<Box<IpcTimings>>,
    address: SocketAddr,
    state: State,
    delay: Duration,
}

impl InferenceLink {
    /// Start connecting to a numeric loopback endpoint.
    ///
    /// # Errors
    /// Rejects invalid endpoints or failure to start the connection worker.
    pub fn new(address: SocketAddr) -> Result<Self, IpcError> {
        let opening = Connecting::start(address)?;
        Ok(Self {
            address,
            timings: None,
            state: State::Opening(opening),
            delay: FIRST_RETRY,
        })
    }

    /// True once a connection has been established.
    pub fn ready(&self) -> bool {
        matches!(self.state, State::Ready(_))
    }

    /// Enable bounded, payload-free transport measurements for this link.
    pub fn enable_timings(&mut self) {
        let connected = self.ready();
        self.timings().get_or_insert_with(|| {
            let mut log = Box::<IpcTimings>::default();
            if connected {
                log.connected();
            }
            log
        });
    }

    fn timings(&mut self) -> &mut Option<Box<IpcTimings>> {
        match &mut self.state {
            State::Ready(active) => active.socket.timings(),
            _ => &mut self.timings,
        }
    }

    /// Write the collected transport events after the simulation stops.
    ///
    /// # Errors
    /// Reports missing instrumentation, a full log or a failed write.
    pub fn write_timings(&mut self, out: impl std::io::Write) -> std::io::Result<()> {
        self.timings()
            .as_ref()
            .ok_or_else(|| std::io::Error::other("timings disabled"))?
            .write_csv(out)
    }

    fn retry(&mut self, now: Instant) {
        self.timings = self.timings().take();
        self.state = State::Waiting(now + self.delay);
        self.delay = (self.delay * 2).min(MAX_RETRY);
    }

    /// Submit one new policy beat, including empty beats during manual takeover.
    /// On busy, call [`crate::DecisionTracker::send_failed`] for each unsent
    /// step. A pending write retains the previous frame's tail.
    ///
    /// # Errors
    /// Reject duplicate agent numbers before writing any bytes. On any
    /// error except busy, notify all agents of a disconnect.
    pub fn send(&mut self, now: Instant, batch: &TickBatch) -> Result<(), IpcError> {
        let State::Ready(active) = &mut self.state else {
            return Err(IpcError::Closed);
        };
        match active
            .delivery
            .send(now, batch, |input| active.socket.send(input))
        {
            Ok(()) => Ok(()),
            Err(IpcError::Busy) => Err(IpcError::Busy),
            Err(e) => {
                self.retry(now);
                Err(e)
            }
        }
    }

    /// Poll independently of the decision timer. Only the latest matched
    /// reply is eligible for delivery. An idle server owes no response
    /// while every connected agent is under human control.
    pub fn poll(&mut self, now: Instant) -> Option<PolicyEvent> {
        self.poll_observing(now, |_| {})
    }

    /// Dispatch the replies just returned by poll, before polling again.
    /// Mark a reply used only when the host controller accepted the decision.
    pub fn dispatch_replies(
        &mut self,
        batch: ActionBatch,
        mut apply: impl FnMut(crate::AgentActionReply) -> bool,
    ) {
        for (index, reply) in batch.actions.into_iter().enumerate() {
            if apply(reply)
                && let Some(log) = self.timings()
            {
                log.used(index);
            }
        }
    }

    /// Observe arrivals before transport filtering. A manual beat clears the
    /// pending batch, so its late reply need never reach the controller.
    pub(crate) fn poll_observing(
        &mut self,
        now: Instant,
        observe: impl FnMut(&ActionBatch),
    ) -> Option<PolicyEvent> {
        match self.advance(now, observe) {
            Ok(event) => event,
            Err(error) => {
                let established = self.ready();
                self.retry(now);
                established.then_some(PolicyEvent::Disconnected(error))
            }
        }
    }

    fn advance(
        &mut self,
        now: Instant,
        mut observe: impl FnMut(&ActionBatch),
    ) -> Result<Option<PolicyEvent>, IpcError> {
        match &mut self.state {
            State::Waiting(after) => {
                if now >= *after {
                    self.state = State::Opening(Connecting::start(self.address)?);
                }
            }
            State::Opening(opening) => {
                if let Some(mut socket) = opening.poll()? {
                    if let Some(mut log) = self.timings.take() {
                        log.connected();
                        *socket.timings() = Some(log);
                    }
                    self.state = State::Ready(Running {
                        socket,
                        delivery: Delivery::default(),
                    });
                    return Ok(Some(PolicyEvent::Connected));
                }
            }
            State::Ready(active) => {
                if active
                    .delivery
                    .watchdog
                    .as_ref()
                    .is_some_and(|watch| watch.expired(now))
                {
                    return Err(IpcError::Closed);
                }
                for _ in 0..8 {
                    let Some(mut batch) = active.socket.poll()? else {
                        break;
                    };
                    observe(&batch);
                    if active.delivery.pending.as_mut().is_some_and(|sent| {
                        sent.take_matches(&mut batch, active.socket.timings().as_deref_mut())
                    }) {
                        active.delivery.watchdog = None;
                        self.delay = FIRST_RETRY;
                        return Ok(Some(PolicyEvent::Replies(batch)));
                    }
                }
            }
        }
        Ok(None)
    }
}
#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn timing_survives_reconnect_and_includes_rejected_replies() {
        use std::{
            io::{Read, Write},
            net::TcpListener,
        };
        let listener = TcpListener::bind(("127.0.0.1", 0)).unwrap();
        let mut link = InferenceLink::new(listener.local_addr().unwrap()).unwrap();
        assert!(link.write_timings(Vec::new()).is_err());
        link.enable_timings();
        let mut tick: TickBatch =
            serde_json::from_str(include_str!("../fixtures/v1/ipc_tick_batch.json")).unwrap();
        let mut reply: ActionBatch =
            serde_json::from_str(include_str!("../fixtures/v1/ipc_action_batch.json")).unwrap();
        tick.steps.reverse();
        let mut stale = reply.actions[0].clone();
        stale.session_id += 100;
        reply.actions.insert(0, stale);
        reply.actions.push(reply.actions[1].clone());
        let mut now = Instant::now();
        for id in [905, 906] {
            let poll = |link: &mut InferenceLink| {
                let deadline = Instant::now() + Duration::from_secs(5);
                loop {
                    if let Some(event) = link.poll(now) {
                        break event;
                    }
                    assert!(Instant::now() < deadline);
                    std::thread::yield_now();
                }
            };
            assert!(matches!(poll(&mut link), PolicyEvent::Connected));
            let (mut peer, _) = listener.accept().unwrap();
            peer.set_read_timeout(Some(Duration::from_secs(5))).unwrap();
            tick.batch_tick_id = id;
            link.send(now, &tick).unwrap();
            let mut wire = crate::encode_frame(&tick).unwrap();
            peer.read_exact(&mut wire).unwrap();
            reply.batch_tick_id = id - 1;
            peer.write_all(&crate::encode_frame(&reply).unwrap())
                .unwrap();
            reply.batch_tick_id = id;
            peer.write_all(&crate::encode_frame(&reply).unwrap())
                .unwrap();
            let PolicyEvent::Replies(batch) = poll(&mut link) else {
                panic!("missing replies")
            };
            link.dispatch_replies(batch, |reply| reply.agent_id == 1);
            drop(peer);
            assert!(matches!(poll(&mut link), PolicyEvent::Disconnected(_)));
            now += FIRST_RETRY;
        }
        let mut bytes = Vec::new();
        link.write_timings(&mut bytes).unwrap();
        let csv = String::from_utf8(bytes).unwrap();
        for (index, row) in csv.lines().skip(1).enumerate() {
            let suffix = match index % 3 {
                0 => ",4294967301,",
                1 => ",,1=dropped|1=dropped|2=dropped|1=dropped",
                _ => ",4294967301,1=dropped|1=used|2=dropped|1=dropped",
            };
            assert!(row.ends_with(suffix), "{row}");
        }
        let keys: Vec<_> = csv
            .lines()
            .skip(1)
            .map(|row| row.split(',').take(3).collect::<Vec<_>>().join(","))
            .collect();
        assert_eq!(
            keys,
            [
                "1,905,send",
                "1,904,receive",
                "1,905,receive",
                "2,906,send",
                "2,905,receive",
                "2,906,receive"
            ]
        );
    }

    #[test]
    fn blocked_tail_after_takeover_cannot_disable_handback_timeout() {
        let mut tick: TickBatch =
            serde_json::from_str(include_str!("../fixtures/v1/ipc_tick_batch.json")).unwrap();
        let mut active = Delivery::default();
        let t = Instant::now();
        active.send(t, &tick, |_| Ok(())).unwrap();
        let steps = std::mem::take(&mut tick.steps);
        active.send(t, &tick, |_| panic!("empty batch")).unwrap();
        assert!(active.watchdog.is_none() && active.pending.is_none());
        tick.steps = steps;
        let resume = t + Duration::from_secs(10);
        for ms in [0, 100, 1_999] {
            let now = resume + Duration::from_millis(ms);
            assert!(matches!(
                active.send(now, &tick, |_| Err(IpcError::Busy)),
                Err(IpcError::Busy)
            ));
            assert!(active.pending.is_none());
            assert!(active.watchdog.as_ref().is_some_and(|w| !w.expired(now)));
        }
        assert!(
            active
                .watchdog
                .unwrap()
                .expired(resume + Duration::from_secs(2))
        );
    }

    #[test]
    fn death_is_written_but_never_matches_a_reply_or_keeps_a_watchdog_alive() {
        let mut tick: TickBatch =
            serde_json::from_str(include_str!("../fixtures/v1/ipc_tick_batch.json")).unwrap();
        let mut reply: ActionBatch =
            serde_json::from_str(include_str!("../fixtures/v1/ipc_action_batch.json")).unwrap();
        tick.steps[0].obs.events.push(crate::AgentEvent::SelfDied);
        let mut delivery = Delivery::default();
        let now = Instant::now();
        let mut writes = 0;
        let mut write = |batch: &TickBatch| {
            assert!(batch.steps[0].is_terminal());
            writes += 1;
            Ok(())
        };
        delivery.send(now, &tick, &mut write).unwrap();
        let sent = delivery.pending.as_mut().unwrap();
        let mut only_death = reply.clone();
        only_death
            .actions
            .retain(|r| r.agent_id == tick.steps[0].agent_id);
        assert!(!sent.take_matches(&mut only_death, None));
        assert!(delivery.watchdog.is_some());
        assert!(sent.take_matches(&mut reply, None));
        assert_eq!(reply.actions.len(), 1);
        assert_eq!(reply.actions[0].agent_id, tick.steps[1].agent_id);
        tick.steps.truncate(1);
        tick.batch_tick_id += 1;
        delivery.send(now, &tick, write).unwrap();
        assert!(delivery.pending.is_none() && delivery.watchdog.is_none());
        assert_eq!(writes, 2);
    }

    #[test]
    fn duplicate_agent_numbers_never_reach_the_same_socket() {
        let mut tick: TickBatch =
            serde_json::from_str(include_str!("../fixtures/v1/ipc_tick_batch.json")).unwrap();
        let first = tick.steps[0].clone();
        assert_ne!(first.session_id, tick.steps[1].session_id);
        tick.steps[1].agent_id = first.agent_id;
        tick.steps[1].obs.events.push(crate::AgentEvent::SelfDied);
        for second in [tick.steps[1].clone(), first.clone()] {
            tick.steps[1] = second;
            assert!(matches!(
                Outstanding::send(&tick, |_| panic!("wrote a duplicate agent")),
                Err(IpcError::DuplicateAgent(id)) if id == first.agent_id
            ));
        }
        // Reuse on another connection or a later beat is independent.
        tick.steps.truncate(1);
        assert!(Outstanding::send(&tick, |_| Ok(())).is_ok());
        tick.steps[0].session_id += 1;
        assert!(Outstanding::send(&tick, |_| Ok(())).is_ok());
    }

    #[test]
    fn watchdog_needs_a_correlated_reply() {
        let tick: TickBatch =
            serde_json::from_str(include_str!("../fixtures/v1/ipc_tick_batch.json")).unwrap();
        let mut reply: ActionBatch =
            serde_json::from_str(include_str!("../fixtures/v1/ipc_action_batch.json")).unwrap();
        let mut sent = Outstanding::send(&tick, |_| Ok(())).unwrap();
        reply.actions.reverse();
        reply.batch_tick_id += 1;
        assert!(!sent.take_matches(&mut reply, None));
        reply.batch_tick_id = tick.batch_tick_id;
        let mut stale = reply.clone();
        for action in &mut stale.actions {
            action.control_epoch += 1;
        }
        assert!(!sent.take_matches(&mut stale, None));
        assert_eq!(stale.actions, [] as [crate::AgentActionReply; 0]);
        assert!(sent.take_matches(&mut reply, None));
        assert_eq!(reply.actions.len(), tick.steps.len());
        assert!(!sent.take_matches(&mut reply, None));
        assert_eq!(reply.actions, [] as [crate::AgentActionReply; 0]);
    }

    #[test]
    fn a_valid_peer_never_forwards_foreign_or_duplicate_rows() {
        let tick: TickBatch =
            serde_json::from_str(include_str!("../fixtures/v1/ipc_tick_batch.json")).unwrap();
        let mut reply: ActionBatch =
            serde_json::from_str(include_str!("../fixtures/v1/ipc_action_batch.json")).unwrap();
        let mut sent = Outstanding::send(&tick, |_| Ok(())).unwrap();
        let expected = reply.actions[0].clone();
        let mut wrong = expected.clone();
        wrong.session_id += 1;
        let mut duplicate = expected.clone();
        duplicate.policy_version += 1;
        let mut peer = reply.clone();
        reply.actions = vec![wrong, expected.clone(), duplicate];
        assert!(sent.take_matches(&mut reply, None));
        assert_eq!(reply.actions.as_slice(), std::slice::from_ref(&expected));
        // A later frame can answer another member but never the same one.
        assert!(sent.take_matches(&mut peer, None));
        assert_eq!(peer.actions.len(), tick.steps.len() - 1);
        assert!(!peer.actions.contains(&expected));
    }
}
