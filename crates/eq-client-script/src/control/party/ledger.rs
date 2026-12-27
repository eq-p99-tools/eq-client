//! A local submission may outlive its script, its controller and manual takeover.
//! Remember one outstanding operation per admission. A timeout changes only
//! the strength of evidence, never permission to send the request again.
use super::{ClientWorld, GroupRequest, Value, json, member};
use std::{
    sync::{Arc, OnceLock},
    time::{Duration, Instant},
};

struct Submission {
    at: Instant,
    decline_revision: u64,
}

/// Only the command owner can mark this run as submitted.
#[derive(Clone, Default)]
pub struct Ticket(Arc<OnceLock<Submission>>);

impl Ticket {
    /// Called after the ordinary outbox accepted the command. An earlier
    /// decline may have arrived while the executor was waiting for input.
    pub fn submitted(&self, world: &ClientWorld, now: Instant) {
        self.0.get_or_init(|| Submission {
            at: now,
            decline_revision: world.group_decline_revision(),
        });
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Evidence {
    Waiting,
    Joined,
    Declined,
    Replaced,
}

struct Entry {
    run_id: u64,
    admission: Option<u64>,
    peer: String,
    request: GroupRequest,
    ticket: Ticket,
    evidence: Evidence,
}

/// Shared by graphical and windowless control. A dropped unsubmitted ticket
/// has no effect. Only a roster naming the intended peer confirms membership.
#[derive(Default)]
pub struct Ledger(Option<Entry>);

impl Ledger {
    /// Bind a local run to a checked request before handing it to the executor.
    pub fn prepare(&mut self, world: &ClientWorld, run_id: u64, request: GroupRequest) -> Ticket {
        let peer = match request {
            GroupRequest::Invite(..) => world.targeted_player(),
            GroupRequest::Accept(_) => world.group_invitation().unwrap_or_default().to_owned(),
        };
        let ticket = Ticket::default();
        self.0 = Some(Entry {
            run_id,
            admission: world.session_id(),
            peer,
            request,
            ticket: ticket.clone(),
            evidence: Evidence::Waiting,
        });
        ticket
    }

    /// A new offer supersedes an old acceptance, even for the same name.
    /// Losing the old offer alone is not sufficient.
    #[must_use]
    pub fn pending(&self, world: &ClientWorld) -> bool {
        self.0.as_ref().is_some_and(|entry| {
            entry.admission == world.session_id()
                && entry.ticket.0.get().is_some()
                && entry.evidence == Evidence::Waiting
                && !entry.superseded(world)
                && !member(world, &entry.peer)
        })
    }

    /// Observe the effect independently of the executor's terminal phase.
    /// The ten-second budget is a reporting threshold, not a server deadline.
    pub fn report(&mut self, world: &ClientWorld, now: Instant) -> Option<Value> {
        let entry = self.0.as_mut()?;
        let sent = entry.ticket.0.get()?;
        if entry.admission != world.session_id() {
            return None;
        }
        let late = now.saturating_duration_since(sent.at) >= Duration::from_secs(10);
        if entry.evidence == Evidence::Waiting {
            if entry.superseded(world) {
                entry.evidence = Evidence::Replaced;
            } else if member(world, &entry.peer) {
                entry.evidence = Evidence::Joined;
            } else if !late
                && matches!(entry.request, GroupRequest::Invite(..))
                && world.group_declined_since(sent.decline_revision, &entry.peer)
            {
                // Declined names a member but carries no request ID. A
                // delayed decline from another offer to the same peer is
                // indistinguishable. Never use it to resolve a timeout.
                entry.evidence = Evidence::Declined;
            }
        }
        let outcome = match entry.evidence {
            Evidence::Joined => "observed",
            Evidence::Declined => "failed",
            Evidence::Waiting if !late => "submitted",
            Evidence::Waiting | Evidence::Replaced => "uncertain",
        };
        Some(json!({"run_id":entry.run_id,"outcome":outcome}))
    }
}

impl Entry {
    fn superseded(&self, world: &ClientWorld) -> bool {
        matches!(self.request,GroupRequest::Accept(id) if world.group_invitation_id().is_some_and(|next|next.get()!=id))
    }
}
