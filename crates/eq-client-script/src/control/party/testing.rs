//! Feed these same events to each host on either side of a real observation.
use eq_client_core::{
    WorldEvent,
    group::{GroupCommand, GroupUpdate, InvitationId, InvitationKind},
};
use serde_json::{Value, json};

/// A single action against a fresh, admitted player with no group.
pub struct Case {
    /// Diagnostic label.
    pub name: &'static str,
    /// Deliver before publishing the chosen revision.
    pub before: Vec<WorldEvent>,
    /// Deliver after publication, before dispatch.
    pub after: Vec<WorldEvent>,
    /// The controller's request body.
    pub action: Value,
    /// Exactly one queued command or a refusal without a send.
    pub expected: Result<GroupCommand, &'static str>,
}

/// These offers deliberately reuse the same name.
#[must_use]
pub fn cases(player: &str) -> Vec<Case> {
    let offer = |id| {
        WorldEvent::Group(GroupUpdate::Invited {
            inviter: "Rin".into(),
            player: player.into(),
            kind: InvitationKind::Existing,
            id: InvitationId::new(id),
        })
    };
    let clear = || {
        WorldEvent::Group(GroupUpdate::Declining {
            inviter: "Rin".into(),
        })
    };
    let accept = |id: u64| json!({"kind":"group_accept","invitation_id":id});
    let stale = Err("invitation_changed");
    vec![
        Case {
            name: "accepted offer",
            before: vec![offer(4)],
            after: vec![],
            action: accept(4),
            expected: Ok(GroupCommand::Follow {
                inviter: "Rin".into(),
                invitation_id: InvitationId::new(4),
            }),
        },
        Case {
            name: "withdrawn",
            before: vec![offer(4)],
            after: vec![clear()],
            action: accept(4),
            expected: stale.clone(),
        },
        Case {
            name: "same inviter again",
            before: vec![offer(4)],
            after: vec![clear(), offer(5)],
            action: accept(4),
            expected: stale.clone(),
        },
        Case {
            name: "first seen too late",
            before: vec![],
            after: vec![offer(4)],
            action: accept(4),
            expected: stale.clone(),
        },
        Case {
            name: "guessed replacement",
            before: vec![offer(4)],
            after: vec![clear(), offer(5)],
            action: accept(5),
            expected: stale,
        },
    ]
}
