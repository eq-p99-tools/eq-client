//! The coordinator records each proposal before returning it to its host.

use super::{Phase, Population, Ticket, invalid};
use crate::policy::{Decision, Outcome};
use serde_json::Value;
use std::{io::Result, time::Duration};

impl Population {
    /// Consult this resident only when confirmed and in its current routine.
    /// Recheck authorization and control at dispatch, including after the disk write.
    /// # Errors
    /// Rejects stale tickets, exhausted sessions, reversed clocks or failed saves.
    /// Do not dispatch anything on error.
    pub fn decide(
        &mut self,
        ticket: Ticket,
        view: &Value,
        observed_at: Duration,
        now: Duration,
        available: bool,
    ) -> Result<Decision> {
        self.advance(now)?;
        let e = self.owner(ticket)?;
        if e.status.phase != Phase::Running || !e.due(now) {
            return Err(invalid());
        }
        let decision = e.policy.consider(
            view,
            observed_at,
            now,
            available,
            e.plan.interest.preference(view),
        );
        if decision.action.is_some() {
            e.status.actions += 1;
            e.status.pending = Some(decision.revision);
            self.save()?;
        }
        Ok(decision)
    }

    /// Report only a matching outcome from the operation owner, even after restart.
    /// Unconfirmed work keeps the reservation until a definitive outcome arrives.
    /// # Errors
    /// Rejects stale tickets and revisions, reversed clocks or failed saves.
    pub fn settle(
        &mut self,
        ticket: Ticket,
        revision: u64,
        outcome: Outcome,
        now: Duration,
    ) -> Result<()> {
        self.advance(now)?;
        let e = self.owner(ticket)?;
        if e.status.pending != Some(revision) {
            return Err(invalid());
        }
        // Interrupted sessions have no surviving policy. They can only reconcile.
        if e.status.phase == Phase::Running && !e.policy.settle(revision, outcome, now) {
            return Err(invalid());
        }
        if outcome == Outcome::Unconfirmed {
            return Ok(());
        }
        e.status.pending = None;
        if outcome == Outcome::PlayerTakeover {
            e.status.paused = true;
        }
        if e.status.actions >= e.plan.routine.actions && e.status.phase == Phase::Running {
            e.status.phase = Phase::Stopping;
        }
        self.save()
    }

    /// Immediately block proposals for one ID. Stop owned input outside this worker.
    /// # Errors
    /// Returns an error on unknown ID or failure to checkpoint the pause.
    pub fn pause(&mut self, id: u64) -> Result<()> {
        let e = self.entries.get_mut(&id).ok_or_else(invalid)?;
        e.policy.takeover();
        e.status.paused = true;
        if e.status.phase == Phase::Starting {
            e.status.phase = Phase::Stopping;
        }
        self.save()
    }

    /// Explicit operator handback. This cannot clear a stop or outstanding work.
    /// # Errors
    /// Returns an error on unknown ID or failure to checkpoint the handback.
    pub fn resume(&mut self, id: u64) -> Result<()> {
        let e = self.entries.get_mut(&id).ok_or_else(invalid)?;
        e.policy.resume();
        e.status.paused = false;
        self.save()
    }

    /// Pause the entire roster and require existing sessions to drain. The host
    /// must verify each stop independently before calling finish.
    /// # Errors
    /// A checkpoint failure requires the operator to keep the host stopped.
    pub fn stop_all(&mut self) -> Result<()> {
        for e in self.entries.values_mut() {
            e.status.paused = true;
            e.policy.takeover();
            if e.status.ticket.is_some() {
                e.status.phase = Phase::Stopping;
            }
        }
        self.save()
    }
}
