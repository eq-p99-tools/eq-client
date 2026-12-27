//! Feed these same events to each host on either side of a real observation.
use eq_client_core::{
    SpawnKind, SpawnState, WorldEvent, WorldPosition,
    group::{GroupCommand, GroupUpdate, InvitationId, InvitationKind},
    stamp::Admitted,
    targets::{TargetAnswer, TargetState},
};
use serde_json::{Value, json};
use std::time::Duration;

/// A single action against a fresh, admitted player with no group.
pub struct Case {
    /// Diagnostic label.
    pub name: &'static str,
    /// Deliver before publishing the chosen revision.
    pub before: Vec<WorldEvent>,
    /// Deliver after publication, before dispatch.
    pub after: Vec<WorldEvent>,
    /// Age of the published revision at dispatch.
    pub age: Duration,
    admission: u64,
    invitation: Option<u64>,
    /// Exactly one queued command or a refusal without a send.
    pub expected: Result<GroupCommand, &'static str>,
}

impl Case {
    /// Bind the action to the host's actual published identity. Never read
    /// a newer target from the world to fill in a missing observation.
    ///
    /// # Panics
    /// The host did not publish the fixture's selected actor.
    pub fn prepare(&self, doc: &mut Value, agent: &Value) {
        doc["expected_world"]["admission_id"] = json!(self.admission);
        doc["action"] = if let Some(id) = self.invitation {
            json!({"kind":"group_accept","invitation_id":id})
        } else {
            let target = &agent["target"];
            assert_eq!(target["spawn_id"], 5, "{}", self.name);
            assert!(target["revision"].as_u64().is_some_and(|n| n > 0));
            json!({"kind":"group_invite","spawn_id":5,"revision":target["revision"]})
        };
    }
}

fn actor(spawn_id: u16) -> WorldEvent {
    WorldEvent::Spawns(vec![SpawnState {
        body_type: None,
        class: None,
        spawn_id,
        name: "Rin".into(),
        kind: SpawnKind::Player,
        race: 1,
        gender: 0,
        position: WorldPosition::default(),
        velocity: [0.0; 3],
        forward: 0.0,
        walk_speed: 0.0,
        run_speed: 0.0,
        size: 6.0,
        invisible: false,
        appearance: eq_client_core::appearance::Appearance::default(),
        level: 1,
        listing: eq_client_core::listing::Listing::default(),
        name_parts: eq_client_core::names::NameParts::default(),
        pet_owner: None,
        hp_percent: None,
        posture: None,
    }])
}

fn select(spawn_id: Option<u16>, revision: u64) -> WorldEvent {
    WorldEvent::TargetAnswer(Admitted {
        session_id: 7,
        event: TargetAnswer::Changed {
            request_id: 0,
            state: TargetState {
                revision,
                spawn_id,
                available: true,
            },
        },
    })
}

/// These offers and actor replacements deliberately reuse the same name.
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
    let accept = |name, id, after| Case {
        name,
        before: vec![offer(4)],
        after,
        age: Duration::ZERO,
        admission: 7,
        invitation: Some(id),
        expected: Err("invitation_changed"),
    };
    let invite = |name, after| Case {
        name,
        before: vec![actor(5), select(Some(5), 1)],
        after,
        age: Duration::ZERO,
        admission: 7,
        invitation: None,
        expected: Err("target_changed"),
    };
    vec![
        Case {
            expected: Ok(GroupCommand::Follow {
                inviter: "Rin".into(),
                invitation_id: InvitationId::new(4),
            }),
            ..accept("accepted offer", 4, vec![])
        },
        accept("withdrawn", 4, vec![clear()]),
        accept("same inviter again", 4, vec![clear(), offer(5)]),
        Case {
            before: vec![],
            ..accept("first seen too late", 4, vec![offer(4)])
        },
        accept("guessed replacement", 5, vec![clear(), offer(5)]),
        Case {
            age: Duration::from_secs(2),
            expected: Ok(GroupCommand::Invite { name: "Rin".into() }),
            ..invite("last valid instant", vec![])
        },
        Case {
            age: Duration::from_millis(2001),
            expected: Err("observation_expired"),
            ..invite("expired selection", vec![])
        },
        Case {
            admission: 8,
            expected: Err("world_changed"),
            ..accept("wrong admission", 4, vec![])
        },
        invite("same id replaced", vec![actor(5)]),
        invite(
            "other player with same name",
            vec![actor(6), select(Some(6), 2)],
        ),
        invite("target cleared", vec![select(None, 2)]),
        Case {
            expected: Err("invitation_changed"),
            ..invite("late incoming offer", vec![offer(4)])
        },
        Case {
            before: vec![actor(5), select(Some(5), 1), offer(4)],
            expected: Err("invitation_changed"),
            ..invite("offer present only when observed", vec![clear()])
        },
    ]
}
