//! Group observations and controls shared by the two local test hosts.
#[cfg(feature = "testing")]
pub mod testing;
use eq_client_core::{Capability, SpawnKind, group::GroupCommand, world::ClientWorld};
use serde_json::{Value, json};

/// Identities exposed in one observation. A bare invitation without an ID
/// blocks an outgoing invite but cannot itself be accepted by a controller.
#[derive(Clone, Copy, Debug, Default)]
pub struct Observed {
    offered: bool,
    invitation: Option<u64>,
    selected: Option<(u16, u64)>,
}

impl Observed {
    /// Retain only the facts needed to check an invitation later.
    #[must_use]
    pub fn capture(world: &ClientWorld) -> Self {
        Self {
            offered: world.group_invitation().is_some(),
            invitation: world
                .group_invitation_id()
                .map(eq_client_core::group::InvitationId::get),
            selected: world
                .target_intent()
                .and_then(|t| t.spawn_id)
                .and_then(|id| {
                    let actor = world.spawn(id)?;
                    (!world.is_player(id)
                        && actor.state.kind == SpawnKind::Player
                        && !actor.state.invisible
                        && !world.hides_by_body(&actor.state))
                    .then_some((id, actor.revision))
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
