//! Diagnostics for the graphical client's single-agent IPC connection.
//! Only the transport and decision tracker decide what can be delivered.

use super::AgentController;
use crate::{ActionBatch, InferenceLink, IpcError, PolicyEvent, TickBatch, decision::DEADLINE};
use std::{collections::VecDeque, time::Instant};

struct Request {
    batch: u64,
    agent: u32,
    session: u64,
    epoch: u64,
    tick: u64,
    sent: Instant,
    state: State,
}

#[derive(PartialEq, Eq)]
enum State {
    Pending,
    TakenOver,
    Replaced,
    Answered,
}

#[derive(Default)]
pub(super) struct ReplyTrace(VecDeque<Request>);

impl ReplyTrace {
    pub(super) fn takeover(&mut self, epoch: u64) {
        if let Some(last) = self
            .0
            .back_mut()
            .filter(|r| r.epoch == epoch && r.state == State::Pending)
        {
            last.state = State::TakenOver;
        }
    }

    fn arrival(&mut self, now: Instant, epoch: u64, batch: &ActionBatch) {
        let Some(request) = self
            .0
            .iter_mut()
            .rev()
            .find(|r| r.batch == batch.batch_tick_id)
        else {
            return;
        };
        for _ in batch.actions.iter().filter(|reply| {
            reply.agent_id == request.agent
                && reply.session_id == request.session
                && reply.control_epoch == request.epoch
                && reply.tick_id == request.tick
        }) {
            let age = now.saturating_duration_since(request.sent);
            // Past the deadline a rejection cannot prove takeover on its own.
            let reason = match std::mem::replace(&mut request.state, State::Answered) {
                State::Answered => "duplicate",
                State::Replaced => "replaced",
                _ if age > DEADLINE => "expired",
                State::TakenOver => "taken_over",
                State::Pending => continue,
            };
            tracing::debug!(
                target: "eq_agent_control",
                tick = request.tick,
                request_epoch = request.epoch,
                current_epoch = epoch,
                reason,
                elapsed_us = age.as_micros(),
                elapsed_ms = age.as_millis(),
                "Agent reply rejected"
            );
        }
    }
}

impl AgentController {
    /// Send a single-agent beat, keeping only its identity and time for diagnostics.
    ///
    /// # Errors
    /// Propagates any failure from [`InferenceLink::send`].
    pub fn send_policy(
        &mut self,
        now: Instant,
        link: &mut InferenceLink,
        batch: &TickBatch,
    ) -> Result<(), IpcError> {
        link.send(now, batch)?;
        if !tracing::enabled!(target: "eq_agent_control", tracing::Level::DEBUG) {
            return Ok(());
        }
        let Some(step) = batch.steps.first().filter(|s| !s.is_terminal()) else {
            return Ok(());
        };
        tracing::debug!(target: "eq_agent_control", tick = step.tick_id, epoch = step.control_epoch, "Agent request");
        // At ten beats per second this includes repeats five seconds later.
        let recent = &mut self.trace.0;
        if let Some(last) = recent.back_mut().filter(|r| r.state == State::Pending) {
            last.state = State::Replaced;
        }
        if recent.len() == 64 {
            recent.pop_front();
        }
        recent.push_back(Request {
            batch: batch.batch_tick_id,
            agent: step.agent_id,
            session: step.session_id,
            epoch: step.control_epoch,
            tick: step.tick_id,
            sent: now,
            state: State::Pending,
        });
        Ok(())
    }

    /// Poll a dedicated policy link, tracing late replies even after takeover.
    pub fn poll_policy(&mut self, now: Instant, link: &mut InferenceLink) -> Option<PolicyEvent> {
        let epoch = self.timeline.control_epoch();
        link.poll_observing(now, |batch| self.trace.arrival(now, epoch, batch))
    }
}
