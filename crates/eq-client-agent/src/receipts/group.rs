//! The worker reports submissions by operation and name, not by sequence.
//! Outgoing invitations are independent by peer. The single incoming offer
//! has a separate response lane. A receipt never asserts membership, and a
//! timeout never authorizes a retry.

use super::{ClientWorld, Duration, Instant, Key};
use crate::resources::unique_player;
use eq_client_core::group::{GroupCommand, GroupUpdate, InvitationId};
use std::collections::BTreeMap;

#[derive(Debug, Default)]
pub(super) struct Groups {
    invites: BTreeMap<String, Lane>,
    response: Lane,
}

#[derive(Debug, Default)]
enum Lane {
    #[default]
    Idle,
    Waiting(Request),
    // Unnumbered replies after overlapping native input cannot be attributed.
    // Only a fresh admission resets this state. Native input stays available.
    Ambiguous,
}

#[derive(Debug)]
struct Request {
    peer: String,
    actor: Option<Key>,
    operation: Operation,
    sent: Instant,
    stage: Stage,
}

#[derive(Debug)]
enum Stage {
    Queued(Option<u64>),
    Submitted { decline_revision: u64 },
    Expired,
}

#[derive(Debug, Clone, Copy)]
enum Operation {
    Invite,
    Follow(InvitationId),
    Decline(InvitationId),
}

fn identity(world: &ClientWorld, name: &str) -> Option<Key> {
    unique_player(world, name).map(|spawn| (spawn.state.spawn_id, spawn.revision))
}

impl Groups {
    #[cfg(test)]
    pub(super) fn idle(&self) -> bool {
        self.invites.is_empty() && matches!(self.response, Lane::Idle)
    }

    pub(super) fn available(&self, command: &GroupCommand) -> bool {
        match command {
            GroupCommand::Invite { name } => !self.invites.contains_key(&name.to_ascii_lowercase()),
            GroupCommand::Follow { .. } | GroupCommand::Decline { .. } => {
                matches!(self.response, Lane::Idle)
            }
            GroupCommand::Disband => false,
        }
    }

    pub(super) fn sent(
        &mut self,
        world: &ClientWorld,
        command: &GroupCommand,
        seq: Option<u64>,
        sent: Instant,
    ) {
        let (lane, peer, operation) = match command {
            GroupCommand::Invite { name } => (
                self.invites.entry(name.to_ascii_lowercase()).or_default(),
                name.as_str(),
                Operation::Invite,
            ),
            GroupCommand::Follow {
                inviter,
                invitation_id: Some(id),
            } => (&mut self.response, inviter.as_str(), Operation::Follow(*id)),
            GroupCommand::Decline {
                inviter,
                invitation_id: Some(id),
            } => (
                &mut self.response,
                inviter.as_str(),
                Operation::Decline(*id),
            ),
            // Native disband can answer an offer that arrives in transit.
            GroupCommand::Disband if !matches!(self.response, Lane::Idle) => {
                self.response = Lane::Ambiguous;
                return;
            }
            _ => return,
        };
        *lane = if matches!(lane, Lane::Idle) {
            Lane::Waiting(Request {
                peer: peer.to_owned(),
                actor: identity(world, peer),
                operation,
                sent,
                stage: Stage::Queued(seq),
            })
        } else {
            Lane::Ambiguous
        };
    }

    pub(super) fn expire(&mut self, now: Instant, timeout: Duration) {
        self.response.expire(now, timeout);
        for lane in self.invites.values_mut() {
            lane.expire(now, timeout);
        }
    }

    pub(super) fn observe(&mut self, world: &ClientWorld, update: &GroupUpdate) -> Option<u64> {
        let response = self.response.observe(world, update);
        match update {
            GroupUpdate::Inviting { player } | GroupUpdate::Declined { member: player, .. } => {
                let name = player.to_ascii_lowercase();
                let lane = self.invites.get_mut(&name)?;
                let receipt = lane.observe(world, update);
                if matches!(lane, Lane::Idle) {
                    self.invites.remove(&name);
                }
                receipt
            }
            GroupUpdate::Members { .. } | GroupUpdate::Joined { .. } => {
                // A single roster snapshot can resolve several names. It
                // cannot establish any command's worker submission.
                self.invites.retain(|_, lane| {
                    let _ = lane.observe(world, update);
                    !matches!(lane, Lane::Idle)
                });
                None
            }
            _ => response,
        }
    }
}

impl Lane {
    fn expire(&mut self, now: Instant, timeout: Duration) {
        if let Self::Waiting(request) = self
            && now.saturating_duration_since(request.sent) >= timeout
        {
            request.stage = Stage::Expired;
        }
    }

    /// Only the worker's own progress event proves submission. Roster
    /// changes and refusals independently determine the duplicate guard.
    fn observe(&mut self, world: &ClientWorld, update: &GroupUpdate) -> Option<u64> {
        let Self::Waiting(request) = self else {
            return None;
        };
        if request.replaced(world) {
            *self = Self::Idle;
            return None;
        }
        if request.actor.is_some() && identity(world, &request.peer) != request.actor {
            request.stage = Stage::Expired;
            return None;
        }
        if let Stage::Queued(seq) = request.stage
            && request.worker_sent(update)
        {
            if matches!(request.operation, Operation::Decline(_)) {
                *self = Self::Idle;
            } else {
                request.stage = Stage::Submitted {
                    decline_revision: world.group_decline_revision(),
                };
            }
            return seq;
        }
        if request.resolved(world, update) {
            *self = Self::Idle;
        }
        None
    }
}

impl Request {
    fn replaced(&self, world: &ClientWorld) -> bool {
        match self.operation {
            Operation::Follow(id) | Operation::Decline(id) => {
                world.group_invitation_id().is_some_and(|next| next != id)
            }
            Operation::Invite => false,
        }
    }

    fn worker_sent(&self, update: &GroupUpdate) -> bool {
        match (self.operation, update) {
            (Operation::Invite, GroupUpdate::Inviting { player: peer })
            | (Operation::Follow(_), GroupUpdate::Following { inviter: peer })
            | (Operation::Decline(_), GroupUpdate::Declining { inviter: peer }) => {
                self.peer.eq_ignore_ascii_case(peer)
            }
            _ => false,
        }
    }

    fn resolved(&self, world: &ClientWorld, update: &GroupUpdate) -> bool {
        match (self.operation, update, &self.stage) {
            // Declines are unnumbered. Never use a late decline, a cached
            // decline before actual worker submission or another name.
            (
                Operation::Invite,
                GroupUpdate::Declined { member, .. },
                Stage::Submitted { decline_revision },
            ) => {
                self.peer.eq_ignore_ascii_case(member)
                    && world.group_declined_since(*decline_revision, &self.peer)
            }
            (Operation::Decline(_), _, _) => self.worker_sent(update),
            (_, GroupUpdate::Members { .. } | GroupUpdate::Joined { .. }, _) => {
                world.group().is_some_and(|group| {
                    group
                        .members
                        .iter()
                        .any(|name| name.eq_ignore_ascii_case(&self.peer))
                })
            }
            _ => false,
        }
    }
}
