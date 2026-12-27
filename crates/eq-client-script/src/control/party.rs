//! Group observations and controls shared by the two local test hosts.
#[cfg(feature = "testing")]
pub mod testing;
use eq_client_core::{Capability, SpawnKind, group::GroupCommand, world::ClientWorld};
mod ledger;
pub use ledger::{Ledger, Ticket};
use serde_json::{Value, json};

/// Identities exposed in one observation. A bare invitation without an ID
/// blocks an outgoing invite but cannot itself be accepted by a controller.
#[derive(Clone, Copy, Debug, Default)]
pub struct Observed {
    offered: bool,
    member: bool,
    invitation: Option<u64>,
    selected: Option<(u16, u64)>,
}

impl Observed {
    /// Whether this observation supplies the subject of the given action.
    #[must_use]
    pub fn available(&self, action: &str) -> bool {
        match action {
            "group_invite" => !self.offered && self.selected.is_some() && !self.member,
            "group_accept" => self.invitation.is_some(),
            _ => false,
        }
    }

    /// Retain only the facts needed to check an invitation later.
    #[must_use]
    pub fn capture(world: &ClientWorld) -> Self {
        Self {
            member: member(world, &world.targeted_player()),
            offered: world.group_invitation().is_some(),
            invitation: world
                .group_invitation_id()
                .map(eq_client_core::group::InvitationId::get),
            selected: super::play::target(world).filter(|(id, _)| {
                !world.is_player(*id)
                    && world
                        .spawn(*id)
                        .is_some_and(|actor| actor.state.kind == SpawnKind::Player)
            }),
        }
    }
}

/// The intent of a bare `/invite` must not change while input is queued.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum GroupRequest {
    /// Invite the selected player seen in this admission.
    Invite(u16, u64),
    /// Accept only the invitation that was displayed.
    Accept(u64),
}

impl GroupRequest {
    /// Check both ends of the observation-to-dispatch interval.
    ///
    /// # Errors
    /// The action is unavailable or its subject has changed.
    pub fn check(self, world: &ClientWorld, seen: Observed) -> Result<(), &'static str> {
        if !world.can(Capability::Grouping) {
            return Err("command_unavailable");
        }
        for at in [seen, Observed::capture(world)] {
            match self {
                Self::Accept(id) if at.invitation != Some(id) => return Err("invitation_changed"),
                Self::Invite(..) if at.offered => return Err("invitation_changed"),
                Self::Invite(id, revision) if at.selected != Some((id, revision)) => {
                    return Err("target_changed");
                }
                Self::Invite(..) if at.member => return Err("already_grouped"),
                _ => {}
            }
        }
        Ok(())
    }

    /// Resolve exactly the same command as the player's bare `/invite`.
    ///
    /// # Errors
    /// The observed offer or player is no longer usable.
    pub fn command(
        self,
        world: &ClientWorld,
        seen: Observed,
    ) -> Result<GroupCommand, &'static str> {
        self.check(world, seen)?;
        Ok(world.group_invite(""))
    }
}

/// A pending offer is actionable only with its admission-local identity.
#[must_use]
pub fn invitation(world: &ClientWorld) -> Option<Value> {
    world
        .group_invitation()
        .zip(world.group_invitation_id())
        .map(|(inviter, id)| json!({"id":id.get(),"inviter":inviter}))
}
/// Roster news can precede both the leader's name and nearby spawns.
/// Keep the player's own name out of the observation even when leading.
#[must_use]
pub fn roster(world: &ClientWorld) -> Option<Value> {
    const OTHER_MEMBERS: usize = 5;
    let roster = world.group()?;
    let leader = roster
        .leader
        .as_deref()
        .filter(|name| !name.is_empty())
        .map(|name| {
            if world.leads_group() {
                json!({"kind": "self"})
            } else {
                json!({"kind": "other", "name": name})
            }
        });
    let members = roster
        .members
        .iter()
        .take(OTHER_MEMBERS)
        .collect::<Vec<_>>();
    Some(json!({
        "members": members,
        "truncated": roster.members.len() > OTHER_MEMBERS,
        "leader": leader
    }))
}

fn member(world: &ClientWorld, peer: &str) -> bool {
    !peer.is_empty()
        && world.group().is_some_and(|roster| {
            roster
                .members
                .iter()
                .any(|name| name.eq_ignore_ascii_case(peer))
        })
}
