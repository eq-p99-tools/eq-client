//! One bounded instruction from a controller that has already observed a world.
use std::time::Duration;

use serde_json::Value;

use crate::{ClickTarget, ExpectedWorld, Program, Step, parse::MoveCommand};

/// A validated direct request. The executor still owns input, scope and completion.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Action {
    observed_revision: u64,
    command: Command,
}

#[derive(Clone, Debug, PartialEq, Eq)]
enum Command {
    Combat(Combat, Option<Spawn>),
    Camp,
    Say(String),
    Social(super::social::Social),
    Move(MoveCommand, Duration),
    Face(u16),
    GroupInvite(Spawn),
    GroupAccept(u64),
    Target {
        admission: u64,
        spawn: Spawn,
    },
    Approach {
        spawn: Spawn,
        distance: u16,
        duration: Duration,
    },
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct Spawn {
    id: u16,
    revision: u64,
}

impl Spawn {
    fn parse(action: &Value) -> Result<Self, &'static str> {
        let id = action["spawn_id"]
            .as_u64()
            .and_then(|n| u16::try_from(n).ok())
            .filter(|&n| n != 0)
            .ok_or("spawn_id must be an integer from 1 to 65535")?;
        let revision = action["revision"]
            .as_u64()
            .filter(|&n| n != 0)
            .ok_or("revision must be a positive spawn revision")?;
        Ok(Self { id, revision })
    }
}

/// A single request for the combat or spell owner. A targeted request also
/// requires the actor returned by [`Action::required_target`].
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Combat {
    /// Request an explicit auto-attack state, never toggle.
    Attack(bool),
    /// Press an occupied gem.
    Cast {
        /// Zero-based gem index.
        gem: u8,
        /// Spell observed in that gem.
        spell_id: u32,
    },
    /// Request interruption of the same observed cast.
    Interrupt {
        /// Spell the cast began with.
        spell_id: u16,
        /// First observation of this cast.
        cast_revision: u64,
    },
}

fn combat(action: &Value, kind: &str) -> Result<(Command, usize), &'static str> {
    let spell = || {
        action["spell_id"]
            .as_u64()
            .filter(|n| *n > 0)
            .ok_or("Missing positive spell_id")
    };
    let (command, target, count) = match kind {
        "attack_on" => (Combat::Attack(true), Some(Spawn::parse(action)?), 3),
        "attack_off" => (Combat::Attack(false), None, 1),
        "cast" => {
            let gem = action["gem"]
                .as_u64()
                .and_then(|n| u8::try_from(n).ok())
                .filter(|n| (1..=8).contains(n))
                .ok_or("Choose gem 1 to 8")?;
            let spell_id = u32::try_from(spell()?).map_err(|_| "Invalid spell_id")?;
            (
                Combat::Cast {
                    gem: gem - 1,
                    spell_id,
                },
                Some(Spawn::parse(action)?),
                5,
            )
        }
        _ => {
            let spell_id = u16::try_from(spell()?).map_err(|_| "Invalid spell_id")?;
            let cast_revision = action["cast_revision"]
                .as_u64()
                .filter(|n| *n > 0)
                .ok_or("Missing cast_revision")?;
            (
                Combat::Interrupt {
                    spell_id,
                    cast_revision,
                },
                None,
                3,
            )
        }
    };
    Ok((Command::Combat(command, target), count))
}

fn direction(action: &Value) -> Result<MoveCommand, &'static str> {
    action["direction"]
        .as_str()
        .and_then(MoveCommand::named)
        .filter(|direction| {
            matches!(
                direction,
                MoveCommand::Forward
                    | MoveCommand::Back
                    | MoveCommand::StrafeLeft
                    | MoveCommand::StrafeRight
                    | MoveCommand::TurnLeft
                    | MoveCommand::TurnRight
            )
        })
        .ok_or("Move requires a forward, back, strafe or turn direction")
}

fn duration(action: &Value) -> Result<Duration, &'static str> {
    action["duration_ms"]
        .as_u64()
        .filter(|n| (1..=5_000).contains(n))
        .map(Duration::from_millis)
        .ok_or("duration_ms must be an integer from 1 to 5000")
}

impl Action {
    pub(super) fn parse(request: &Value, world: &ExpectedWorld) -> Result<Self, &'static str> {
        let observed_revision = request["observed_revision"]
            .as_u64()
            .filter(|&n| n != 0)
            .ok_or("Act requires a positive observed_revision from status")?;
        let action = &request["action"];
        let fields = action.as_object().ok_or("Act requires an action object")?;
        // Every field is mandatory. After looking up each by name, an exact
        // count also rules out extras, including fields of another command.
        let (command, count) = match action["kind"].as_str() {
            Some(kind @ ("attack_on" | "attack_off" | "cast" | "interrupt")) => {
                combat(action, kind)?
            }
            Some("camp") => (Command::Camp, 1),
            Some(
                "group_decline" | "group_leave" | "group_disband" | "assist" | "tell"
                | "group_chat" | "guild_chat" | "raid_chat",
            ) => (
                Command::Social(super::social::Social::parse(action)?),
                fields.len(),
            ),
            Some("say") => {
                let text = action["text"]
                    .as_str()
                    .filter(|s| Self::valid_say(s))
                    .ok_or("Expected a short plain say message")?;
                (Command::Say(text.to_owned()), 2)
            }
            Some("move") => (Command::Move(direction(action)?, duration(action)?), 3),
            Some("group_invite") => (Command::GroupInvite(Spawn::parse(action)?), 3),
            Some("group_accept") => {
                let id = action["invitation_id"]
                    .as_u64()
                    .filter(|&id| id != 0)
                    .ok_or("group_accept requires a positive invitation_id")?;
                (Command::GroupAccept(id), 2)
            }
            Some("face") => {
                let heading = action["heading"]
                    .as_u64()
                    .and_then(|n| u16::try_from(n).ok())
                    .filter(|&n| n < 512)
                    .ok_or("heading must be an integer from 0 to 511")?;
                (Command::Face(heading), 2)
            }
            Some("target") => (
                Command::Target {
                    admission: world.admission_id,
                    spawn: Spawn::parse(action)?,
                },
                3,
            ),
            Some("approach") => {
                let distance = action["distance"]
                    .as_u64()
                    .and_then(|n| u16::try_from(n).ok())
                    .filter(|n| (1..=100).contains(n))
                    .ok_or("distance must be an integer from 1 to 100")?;
                (
                    Command::Approach {
                        spawn: Spawn::parse(action)?,
                        distance,
                        duration: duration(action)?,
                    },
                    5,
                )
            }
            _ => return Err("Unknown direct action kind"),
        };
        if fields.len() != count {
            return Err("Action contains an unexpected field");
        }
        Ok(Self {
            observed_revision,
            command,
        })
    }

    /// Only plain local speech, never a slash line, server command or item link.
    #[must_use]
    pub fn valid_say(text: &str) -> bool {
        (1..=120).contains(&text.len())
            && text.trim() == text
            && !text.starts_with(['/', '#'])
            && text.bytes().all(|b| (32..=126).contains(&b))
    }

    /// A typed social request, to be checked against its retained observation.
    #[must_use]
    pub const fn social(&self) -> Option<&super::social::Social> {
        match &self.command {
            Command::Social(request) => Some(request),
            _ => None,
        }
    }

    /// Plain words validated at the direct action boundary.
    #[must_use]
    pub fn speech(&self) -> Option<&str> {
        match &self.command {
            Command::Say(words) => Some(words),
            _ => None,
        }
    }

    /// The status revision the controller used to choose this action.
    #[must_use]
    pub const fn observed_revision(&self) -> u64 {
        self.observed_revision
    }

    /// The request to recheck at the combat or spell owner.
    #[must_use]
    pub const fn combat(&self) -> Option<Combat> {
        if let Command::Combat(combat, _) = self.command {
            Some(combat)
        } else {
            None
        }
    }

    /// Whether this requests a normal camp back to character selection.
    #[must_use]
    pub const fn is_camp(&self) -> bool {
        matches!(self.command, Command::Camp)
    }

    /// Clicking a spawn with an item in hand could give it away.
    #[must_use]
    pub const fn requires_empty_cursor(&self) -> bool {
        matches!(
            self.command,
            Command::Target { .. } | Command::Social(super::social::Social::Assist { .. })
        )
    }

    /// The exact selected spawn the executor must still be approaching or inviting.
    #[must_use]
    pub const fn required_target(&self) -> Option<(u16, u64)> {
        match self.command {
            Command::Combat(_, Some(spawn))
            | Command::Approach { spawn, .. }
            | Command::GroupInvite(spawn) => Some((spawn.id, spawn.revision)),
            _ => None,
        }
    }

    /// The observed group intent, before the shared slash command can change meaning.
    #[must_use]
    pub const fn group_request(&self) -> Option<super::party::GroupRequest> {
        use super::party::GroupRequest;
        match self.command {
            Command::GroupInvite(spawn) => Some(GroupRequest::Invite(spawn.id, spawn.revision)),
            Command::GroupAccept(id) => Some(GroupRequest::Accept(id)),
            _ => None,
        }
    }

    /// Semantic request to select an observed actor. A host chooses its input
    /// mechanism. Only the graphical executor can demonstrate a scene click.
    #[must_use]
    pub const fn selection(&self) -> Option<(u64, u16, u64)> {
        match self.command {
            Command::Target { admission, spawn } => Some((admission, spawn.id, spawn.revision)),
            _ => None,
        }
    }

    /// Build the same single step a player can run in the workbench.
    #[must_use]
    pub fn program(&self) -> Program {
        Program::single(match self.command {
            Command::Combat(command, _) => Step::Slash(match command {
                Combat::Attack(true) => "/attack on".into(),
                Combat::Attack(false) => "/attack off".into(),
                Combat::Cast { gem, .. } => format!("/cast {}", gem + 1),
                Combat::Interrupt { .. } => "/stopcast".into(),
            }),
            Command::Camp => Step::Slash("/camp".into()),
            Command::Social(ref social) => social
                .chat()
                .map_or_else(|| Step::Slash(social.slash()), Step::Chat),
            Command::Say(ref text) => Step::Chat(eq_client_core::OutboundChat::Say(text.clone())),
            Command::Move(direction, duration) => Step::Move(direction, duration),
            // As at the keyboard, /invite with a pending invitation accepts
            // it. The executor checks which meaning was requested before input.
            Command::GroupInvite(_) | Command::GroupAccept(_) => Step::Slash("/invite".into()),
            Command::Face(heading) => Step::FaceHeading(f32::from(heading)),
            Command::Target { admission, spawn } => Step::Click(ClickTarget::Spawn {
                admission,
                id: spawn.id,
                revision: spawn.revision,
            }),
            Command::Approach {
                distance, duration, ..
            } => Step::Approach(f32::from(distance), duration),
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::control::protocol::{Envelope, Operation, parse};
    use serde_json::json;

    fn request(action: Value) -> Value {
        let mut request = json!({
            "version": 1, "instance": "test", "id": 17, "op": "act",
            "expected_world": {"admission_id": 47, "zone": "samplezone"},
            "observed_revision": 91
        });
        request["action"] = action;
        request
    }

    fn decode(value: &Value) -> Result<Envelope, &'static str> {
        parse(&serde_json::to_vec(value).unwrap())
    }

    fn check(action: Value, step: Step) -> Action {
        let request = request(action);
        let envelope = decode(&request).unwrap();
        assert_eq!(envelope, decode(&request).unwrap());
        assert_eq!(envelope.expected_world.unwrap().zone, "samplezone");
        let Operation::Act(action) = envelope.operation else {
            panic!("expected a direct action");
        };
        assert_eq!(action.observed_revision(), 91);
        let before = crate::program::COMPILES.get();
        let program = action.program();
        assert_eq!(crate::program::COMPILES.get(), before);
        assert_eq!(program.source(), "");
        assert_eq!(program.statement_count(), 1);
        assert_eq!(program.action_count(), 1);
        assert_eq!(program.instructions()[0].line(), 1);
        assert_eq!(program.into_steps().unwrap(), [step]);
        action
    }

    #[test]
    fn say_is_one_local_chat_step_and_never_a_command() {
        for text in [
            "",
            " ",
            "#help",
            " /camp",
            " #zone",
            "hi\n/quit",
            "a\0b",
            "a\tb",
            "a\u{12}b",
            "こんにちは",
            &"x".repeat(121),
        ] {
            assert!(
                decode(&request(json!({"kind":"say","text":text}))).is_err(),
                "{text:?}"
            );
        }
        assert!(
            decode(&request(
                json!({"kind":"say","text":"hello","channel":"guild"})
            ))
            .is_err()
        );
        for text in ["Hail, friend!", &"x".repeat(120)] {
            check(
                json!({"kind":"say","text":text}),
                Step::Chat(eq_client_core::OutboundChat::Say(text.into())),
            );
        }
    }

    #[test]
    fn combat_requires_pinned_identities_explicit_states_and_a_real_gem() {
        let attack = check(
            json!({"kind":"attack_on","spawn_id":42,"revision":2}),
            Step::Slash("/attack on".into()),
        );
        assert_eq!(attack.required_target(), Some((42, 2)));
        check(
            json!({"kind":"attack_off"}),
            Step::Slash("/attack off".into()),
        );
        let cast = check(
            json!({"kind":"cast","spawn_id":42,"revision":2,"gem":8,"spell_id":14}),
            Step::Slash("/cast 8".into()),
        );
        assert_eq!(cast.required_target(), Some((42, 2)));
        check(
            json!({"kind":"interrupt","spell_id":14,"cast_revision":17}),
            Step::Slash("/stopcast".into()),
        );
        for action in [
            json!({"kind":"attack_on"}),
            json!({"kind":"attack"}),
            json!({"kind":"attack_off","enabled":true}),
            json!({"kind":"cast","spawn_id":42,"revision":2,"gem":0,"spell_id":14}),
            json!({"kind":"cast","spawn_id":42,"revision":2,"gem":9,"spell_id":14}),
            json!({"kind":"cast","spawn_id":42,"revision":2,"gem":8,"spell_id":0}),
            json!({"kind":"interrupt","spell_id":14}),
            json!({"kind":"interrupt","cast_revision":1,"spell_id":65536}),
        ] {
            assert!(decode(&request(action)).is_err());
        }
    }

    #[test]
    fn entry_accepts_only_a_list_revision_and_server_slot() {
        let valid = json!({"version":1,"instance":"test","id":8,"op":"enter_world",
            "observed_revision":14,"selection_id":2,"slot":0});
        let Operation::EnterWorld(entry) = decode(&valid).unwrap().operation else {
            panic!("missing entry")
        };
        assert_eq!(
            entry.program("Name".into()).into_steps().unwrap(),
            [Step::Select("Name".into())]
        );
        for (field, value) in [
            ("observed_revision", json!(0)),
            ("selection_id", Value::Null),
            ("slot", json!(256)),
            ("source", json!("quit()")),
            ("expected_world", json!({"zone":"test","admission_id":7})),
        ] {
            let mut invalid = valid.clone();
            invalid[field] = value;
            assert!(decode(&invalid).is_err());
        }
    }

    #[test]
    fn camp_requires_the_observed_world_and_cannot_choose_an_exit_destination() {
        assert!(check(json!({"kind":"camp"}), Step::Slash("/camp".into())).is_camp());
        for key in ["expected_world", "observed_revision"] {
            let mut invalid = request(json!({"kind":"camp"}));
            invalid[key] = Value::Null;
            assert!(decode(&invalid).is_err());
        }
        assert!(decode(&request(json!({"kind":"camp","destination":"desktop"}))).is_err());
    }

    #[test]
    fn each_direct_motion_is_one_ordinary_step_without_compiling_source() {
        for (name, direction) in [
            ("forward", MoveCommand::Forward),
            ("back", MoveCommand::Back),
            ("strafe_left", MoveCommand::StrafeLeft),
            ("strafe_right", MoveCommand::StrafeRight),
            ("turn_left", MoveCommand::TurnLeft),
            ("turn_right", MoveCommand::TurnRight),
        ] {
            for ms in [1, 5000] {
                let action = check(
                    json!({"kind":"move","direction":name,"duration_ms":ms}),
                    Step::Move(direction, Duration::from_millis(ms)),
                );
                assert!(!action.requires_empty_cursor());
                assert_eq!(action.required_target(), None);
            }
        }
        for heading in [0_u16, 511] {
            check(
                json!({"kind":"face","heading":heading}),
                Step::FaceHeading(f32::from(heading)),
            );
        }
    }

    #[test]
    fn direct_target_and_approach_keep_the_observed_spawn_and_cursor_rules() {
        let target = json!({"kind":"target","spawn_id":65535,"revision":u64::MAX});
        let click = check(
            target.clone(),
            Step::Click(ClickTarget::Spawn {
                admission: 47,
                id: u16::MAX,
                revision: u64::MAX,
            }),
        );
        assert!(click.requires_empty_cursor());
        assert_eq!(click.required_target(), None);
        let mut scoped = request(target);
        scoped["require_empty_cursor"] = json!(false);
        assert!(decode(&scoped).is_err());
        scoped["require_empty_cursor"] = json!(true);
        assert_eq!(decode(&scoped).unwrap().require_empty_cursor, Some(true));
        for (distance, ms) in [(1_u16, 5000), (100, 1)] {
            let approach = check(
                json!({"kind":"approach","spawn_id":1,"revision":36,"distance":distance,"duration_ms":ms}),
                Step::Approach(f32::from(distance), Duration::from_millis(ms)),
            );
            assert!(!approach.requires_empty_cursor());
            assert_eq!(approach.required_target(), Some((1, 36)));
        }
    }

    #[test]
    fn direct_actions_require_the_observation_and_disallow_other_operations_fields() {
        let valid = request(json!({"kind":"face","heading":0}));
        for key in ["action", "observed_revision", "expected_world"] {
            let mut changed = valid.clone();
            changed.as_object_mut().unwrap().remove(key);
            assert!(decode(&changed).is_err(), "{changed}");
        }
        for (key, value) in [
            ("observed_revision", json!(0)),
            ("observed_revision", json!(0.25)),
            (
                "expected_world",
                json!({"zone":"samplezone","admission_id":0}),
            ),
            ("source", json!("wait(1000)")),
            ("run_id", json!(17)),
            ("require_empty_cursor", json!("true")),
            ("action", json!([])),
        ] {
            let mut changed = valid.clone();
            changed[key] = value;
            assert!(decode(&changed).is_err(), "{changed}");
        }
        let mut changed = valid.clone();
        changed["observed_revision"] = json!(92);
        assert_ne!(decode(&changed).unwrap(), decode(&valid).unwrap());
        changed["require_empty_cursor"] = json!(false);
        assert_eq!(decode(&changed).unwrap().require_empty_cursor, Some(false));
        let start = json!({"version":1,"instance":"test","id":3,"op":"start","source":"wait(10)","observed_revision":1});
        assert!(decode(&start).is_err());
    }

    #[test]
    fn group_actions_can_only_run_the_ordinary_invite_command() {
        for input in [
            json!({"kind":"group_invite","spawn_id":8,"revision":15}),
            json!({"kind":"group_accept","invitation_id":41}),
        ] {
            check(input, Step::Slash("/invite".into()));
        }
        for bad in [
            json!({"kind":"group_invite","spawn_id":8,"revision":0}),
            json!({"kind":"group_accept","invitation_id":0}),
            json!({"kind":"group_accept","invitation_id":1,"name":"someone"}),
        ] {
            assert!(decode(&request(bad)).is_err());
        }
    }

    #[test]
    fn direct_commands_only_accept_complete_bounded_arguments() {
        for action in [
            json!({"kind":"group_invite","spawn_id":8,"revision":15}),
            json!({"kind":"group_accept","invitation_id":41}),
            json!({"kind":"move","direction":"forward","duration_ms":2}),
            json!({"kind":"face","heading":511}),
            json!({"kind":"target","spawn_id":1,"revision":1}),
            json!({"kind":"approach","spawn_id":1,"revision":1,"duration_ms":2,"distance":42}),
        ] {
            assert!(decode(&request(action.clone())).is_ok());
            for key in action.as_object().unwrap().keys() {
                let mut missing = action.clone();
                missing.as_object_mut().unwrap().remove(key);
                assert!(decode(&request(missing)).is_err(), "{key}");
                for value in [json!(true), json!(1.5), json!(-1), json!("1"), json!(null)] {
                    let mut changed = action.clone();
                    changed[key] = value;
                    assert!(decode(&request(changed)).is_err(), "{key}");
                }
            }
            let mut extra = action;
            extra["keys"] = json!("other");
            assert!(decode(&request(extra)).is_err());
        }
        for action in [
            json!({"kind":"press","keys":"other"}),
            json!({"kind":"move","direction":"camera_forward","duration_ms":1}),
            json!({"kind":"move","direction":"camera_back","duration_ms":1}),
            json!({"kind":"move","direction":"forward","duration_ms":0}),
            json!({"kind":"move","direction":"forward","duration_ms":5001}),
            json!({"kind":"face","heading":512}),
            json!({"kind":"face","heading":65536}),
            json!({"kind":"target","spawn_id":65536,"revision":1}),
            json!({"kind":"target","spawn_id":1,"revision":0}),
            json!({"kind":"approach","spawn_id":0,"revision":1,"duration_ms":1,"distance":1}),
            json!({"kind":"approach","spawn_id":1,"revision":1,"duration_ms":1,"distance":0}),
            json!({"kind":"approach","spawn_id":1,"revision":1,"duration_ms":1,"distance":101}),
        ] {
            assert!(decode(&request(action.clone())).is_err(), "{action}");
        }
    }
}
