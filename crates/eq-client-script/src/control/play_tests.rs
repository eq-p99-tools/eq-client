//! The same admissions, decisions, post-observation changes and outbox
//! expectations for both local executors. No server echo or hit is implied.
use eq_client_core::{
    CampStatus, Capability, ClientCommand, OutboundChat, PlayerState, PostureState, SpawnKind,
    SpawnState, Tongue, WorldEvent,
    chat::ChatCommand,
    combat::CombatCommand,
    stamp::{Admitted, Stamp},
    targets::{TargetAnswer, TargetState},
};
use serde_json::{Value, json};
use std::{
    sync::mpsc::Receiver,
    time::{Duration, Instant},
};

const LINE: &str = "Meet at the gate, please.";

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Action {
    Say,
    On,
    Off,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Change {
    None,
    Unsupported,
    Expired,
    Saturated,
    Seated,
    Cleared,
    WrongRevision,
}

/// One request and its expected disposition on a fresh admission.
#[derive(Clone, Copy, Debug)]
pub struct Case(Action, Change, Option<&'static str>);

/// Each queue failure occurs after all input guards have passed.
#[must_use]
pub fn cases() -> Vec<Case> {
    use Action::{Off, On, Say};
    vec![
        Case(Say, Change::None, None),
        Case(Say, Change::Cleared, None),
        Case(Say, Change::Unsupported, Some("command_unavailable")),
        Case(Say, Change::Expired, Some("observation_expired")),
        Case(Say, Change::Saturated, None),
        Case(On, Change::None, None),
        Case(On, Change::Unsupported, Some("capability_unavailable")),
        Case(On, Change::Expired, Some("observation_expired")),
        Case(On, Change::Cleared, Some("target_changed")),
        Case(On, Change::WrongRevision, Some("target_changed")),
        Case(On, Change::Seated, Some("not_standing")),
        Case(On, Change::Saturated, None),
        Case(Off, Change::None, Some("attack_unchanged")),
    ]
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

impl Case {
    /// Shared admission with the capabilities varied for this case.
    #[must_use]
    pub fn entry(self, player: PlayerState) -> WorldEvent {
        entry(player, self.1 != Change::Unsupported)
    }

    /// The same actor and the same received selection for both hosts.
    #[must_use]
    pub fn selection(spawn: SpawnState) -> [WorldEvent; 2] {
        [actor(spawn), select(Some(42), 902)]
    }

    /// Events between receiving the observation and dispatch.
    #[must_use]
    pub fn change(self) -> Option<WorldEvent> {
        match self.1 {
            Change::Cleared => Some(select(None, 903)),
            Change::Seated => Some(WorldEvent::Posture {
                spawn_id: 9,
                posture: PostureState::Sitting,
            }),
            _ => None,
        }
    }

    /// Age of the observation at dispatch.
    #[must_use]
    pub fn age(self) -> Duration {
        Duration::from_millis(if self.1 == Change::Expired { 2001 } else { 50 })
    }

    /// Make the receiving worker unable to take even the first send.
    #[must_use]
    pub fn saturated(self) -> bool {
        self.1 == Change::Saturated
    }

    /// Build from the published target, including its actual revision.
    ///
    /// # Panics
    /// The fixture failed to publish its selection.
    #[must_use]
    pub fn action(self, agent: &Value) -> Value {
        let selected = &agent["target"];
        assert_eq!(selected["spawn_id"], 42);
        let revision = selected["revision"].as_u64().unwrap();
        match self.0 {
            Action::Say => json!({"kind":"say","text":LINE}),
            Action::On => json!({"kind":"attack_on","spawn_id":42,
                "revision":revision+u64::from(self.1 == Change::WrongRevision)}),
            Action::Off => json!({"kind":"attack_off"}),
        }
    }

    /// Validate the actual command including its stamp, the attack latch and
    /// the strongest evidence available when the host has settled.
    ///
    /// # Panics
    /// A host sends the wrong command, claims success or misses a refusal.
    pub fn check(self, status: &Value, sent: &Receiver<ClientCommand>, now: Instant) {
        let receipt = &status["last_request"];
        let run = &status["run"];
        let attack = &status["agent"]["combat"]["attack_on"];
        if let Some(code) = self.2 {
            assert_eq!(receipt["outcome"], "rejected", "{self:?}");
            assert_eq!(receipt["code"], code, "{self:?}");
            assert!(run.is_null(), "{self:?}");
            assert_eq!(attack, false);
        } else if self.saturated() {
            // The graphical executor can fail after accepting a script.
            // The windowless executor reports the same failure at receipt.
            if receipt["outcome"] == "accepted" {
                assert_eq!(run["phase"], "failed", "{self:?}");
                assert!(run["evidence"].is_null());
            } else {
                assert_eq!(receipt["outcome"], "rejected");
                assert_eq!(receipt["code"], "command_unavailable");
                assert!(run.is_null());
            }
            assert_eq!(attack, false);
        } else {
            assert_eq!(receipt["code"], "start_queued");
            assert_eq!(run["phase"], "completed", "{self:?}");
            assert_eq!(run["evidence"], "local_queue", "{self:?}");
            let stamp = Stamp {
                session_id: 7,
                created: now,
            };
            let command = match self.0 {
                Action::Say => ClientCommand::Chat(stamp.on(ChatCommand::InAdmission {
                    message: OutboundChat::Say(LINE.into()),
                    tongue: Tongue::COMMON,
                })),
                Action::On | Action::Off => {
                    ClientCommand::Combat(stamp.on(CombatCommand::AutoAttack {
                        enabled: self.0 == Action::On,
                    }))
                }
            };
            assert_eq!(sent.try_recv().unwrap(), command, "{self:?}");
            assert_eq!(attack, self.0 == Action::On, "{self:?}");
        }
        assert!(sent.try_recv().is_err(), "{self:?}");
    }

    /// Stop explicitly after losing the selected actor, without inventing
    /// a second selection or another attack-on.
    #[must_use]
    pub fn stop(self) -> Option<(WorldEvent, Self)> {
        (self.0 == Action::On && self.1 == Change::None)
            .then(|| (select(None, 903), Self(Action::Off, Change::Cleared, None)))
    }
}

/// Start from the same player and offered commands in both fixtures.
#[must_use]
pub fn entry(mut player: PlayerState, supported: bool) -> WorldEvent {
    player.size = 6.0;
    let mut capabilities = vec![
        Capability::Targeting,
        Capability::Camping,
        Capability::Posture,
    ];
    if supported {
        capabilities.extend([Capability::Talking, Capability::Combat]);
    }
    WorldEvent::Entered {
        capabilities,
        choices: vec![],
        session_id: 7,
        zone: "samplezone".into(),
        player: Box::new(player),
        far_clip: Some(40.0),
        server: eq_client_core::server_rules::Server::EqEmu,
        zone_id: 0,
    }
}

/// The same NPC in the two admitted worlds.
#[must_use]
pub fn actor(mut actor: SpawnState) -> WorldEvent {
    actor.name = "a_rat".into();
    actor.class = None;
    actor.race = 1;
    actor.gender = 0;
    actor.pet_owner = None;
    actor.kind = SpawnKind::Npc;
    actor.level = 1;
    actor.hp_percent = Some(100);
    WorldEvent::Spawns(vec![actor])
}

/// Known empty cursor before an actor enters the observation.
#[must_use]
pub fn cursor() -> [WorldEvent; 2] {
    use eq_client_core::{Coins, inventory::InventoryUpdate};
    [
        WorldEvent::Inventory(InventoryUpdate::Snapshot(vec![])),
        WorldEvent::CoinsElsewhere {
            cursor: Coins::default(),
            bank: Coins::default(),
            given: Coins::default(),
            offered: Coins::default(),
        },
    ]
}

/// Try the new actor against an old observation, then a guessed actor revision,
/// and finally the actual observed pair. The execution methods differ by host.
///
/// # Panics
/// The fixture failed to publish the new actor.
#[must_use]
pub fn targets(agent: &Value, previous: u64, current: u64) -> [(u64, Value, &'static str); 3] {
    let actor = &agent["nearby"][0];
    assert_eq!(actor["spawn_id"], 42);
    let revision = actor["revision"].as_u64().unwrap();
    let action = |id: u64| json!({"kind":"target","spawn_id":42,"revision":id});
    [
        (previous, action(revision), "actor_not_observed"),
        (current, action(revision + 1), "actor_not_observed"),
        (current, action(revision), "start_queued"),
    ]
}

/// Logout acknowledgement and the distinct unconfirmed exits.
#[must_use]
pub fn departures() -> [(CampStatus, &'static str); 3] {
    [
        (CampStatus::Camped, "logout_reply"),
        (
            CampStatus::ClosedWithoutReply,
            "local_deadline_without_reply",
        ),
        (
            CampStatus::ServerClosedWithoutReply,
            "server_closed_without_reply",
        ),
    ]
}

/// Require an ordinary admission-bound sit, then camp. Both commands must
/// have been produced at the injected dispatch time.
///
/// # Panics
/// The worker queue differs in commands, order, stamp or count.
pub fn check_camp(sent: &Receiver<ClientCommand>, now: Instant) {
    use eq_client_core::{LeaveCommand, Posture, PostureCommand};
    let stamp = Stamp {
        session_id: 7,
        created: now,
    };
    assert_eq!(
        sent.try_iter().collect::<Vec<_>>(),
        [
            ClientCommand::Posture(stamp.on(PostureCommand::Set {
                spawn_id: 9,
                posture: Posture::Sitting,
            })),
            ClientCommand::Leave(stamp.on(LeaveCommand::Camp)),
        ]
    );
}
