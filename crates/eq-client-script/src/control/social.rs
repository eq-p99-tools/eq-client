//! Private direct controls for ordinary chat, group decisions and assisting.
//! The worker and server still own the result of each submitted request.
use super::{action::Action, play};
use eq_client_core::{
    Capability, ClientCommand, OutboundChat, SpawnKind, Tongue,
    chat::ChatCommand,
    group::GroupCommand,
    socials::SocialCommand,
    stamp::Stamp,
    world::{ClientWorld, Group},
};
use serde_json::Value;

/// A bounded line of plain speech, constructed only by the parser.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Text(String);

/// An ordinary character name, never an expression or a selected target.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Recipient(String);

/// One action. Group leadership transfer has no group command in the SDK.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Social {
    /// Refuse this displayed invitation.
    GroupDecline(u64),
    /// Leave another player's group.
    GroupLeave,
    /// Ask to disband one's own group without a selected member.
    GroupDisband,
    /// Ask for the selected player's target.
    Assist {
        /// Selected player.
        spawn_id: u16,
        /// Observed spawn incarnation.
        revision: u64,
    },
    /// Address one character by name.
    Tell(Recipient, Text),
    /// Speak to the observed group.
    GroupChat(Text),
    /// Speak to the observed guild.
    GuildChat(Text),
    /// Speak to the observed raid.
    RaidChat(Text),
}

fn name(value: &str) -> bool {
    (1..64).contains(&value.len()) && value.bytes().all(|b| b.is_ascii_alphabetic())
}

fn words(value: &Value) -> Result<Text, &'static str> {
    value["text"]
        .as_str()
        .filter(|s| Action::valid_say(s))
        .map(|s| Text(s.to_owned()))
        .ok_or("Expected a short plain message")
}

fn positive(value: &Value) -> Result<u64, &'static str> {
    value
        .as_u64()
        .filter(|n| *n > 0)
        .ok_or("Expected a positive identity")
}

impl Social {
    /// Parse the action object, including its exact field count.
    ///
    /// # Errors
    /// Rejects unknown actions, extra fields, invalid identities and nonliteral speech.
    pub fn parse(value: &Value) -> Result<Self, &'static str> {
        let fields = value.as_object().ok_or("Expected an action object")?;
        let (action, count) = match value["kind"].as_str() {
            Some("group_decline") => (Self::GroupDecline(positive(&value["invitation_id"])?), 2),
            Some("group_leave") => (Self::GroupLeave, 1),
            Some("group_disband") => (Self::GroupDisband, 1),
            Some("assist") => (
                Self::Assist {
                    spawn_id: u16::try_from(positive(&value["spawn_id"])?)
                        .map_err(|_| "Invalid assist spawn_id")?,
                    revision: positive(&value["revision"])?,
                },
                3,
            ),
            Some("tell") => {
                let recipient = value["recipient"]
                    .as_str()
                    .filter(|s| name(s))
                    .ok_or("Expected a character name")?;
                (
                    Self::Tell(Recipient(recipient.to_owned()), words(value)?),
                    3,
                )
            }
            Some("group_chat") => (Self::GroupChat(words(value)?), 2),
            Some("guild_chat") => (Self::GuildChat(words(value)?), 2),
            Some("raid_chat") => (Self::RaidChat(words(value)?), 2),
            _ => return Err("Unknown social action"),
        };
        if fields.len() != count {
            return Err("Unexpected social action fields");
        }
        Ok(action)
    }

    /// Name used in the supported and available action lists.
    #[must_use]
    pub const fn kind(&self) -> &'static str {
        match self {
            Self::GroupDecline(_) => "group_decline",
            Self::GroupLeave => "group_leave",
            Self::GroupDisband => "group_disband",
            Self::Assist { .. } => "assist",
            Self::Tell(..) => "tell",
            Self::GroupChat(_) => "group_chat",
            Self::GuildChat(_) => "guild_chat",
            Self::RaidChat(_) => "raid_chat",
        }
    }

    /// The typed chat step for speech. The words never become script source.
    #[must_use]
    pub fn chat(&self) -> Option<OutboundChat> {
        Some(match self {
            Self::Tell(recipient, text) => OutboundChat::Tell {
                recipient: recipient.0.clone(),
                message: text.0.clone(),
            },
            Self::GroupChat(text) => OutboundChat::Group(text.0.clone()),
            Self::GuildChat(text) => OutboundChat::Guild(text.0.clone()),
            Self::RaidChat(text) => OutboundChat::Raid(text.0.clone()),
            _ => return None,
        })
    }

    /// The corresponding ordinary player line. Prefer the typed step for chat.
    #[must_use]
    pub fn slash(&self) -> String {
        match self {
            Self::GroupDecline(_) | Self::GroupLeave | Self::GroupDisband => "/disband".into(),
            Self::Assist { .. } => "/assist".into(),
            Self::Tell(recipient, text) => format!("/tell {} {}", recipient.0, text.0),
            Self::GroupChat(text) => format!("/gsay {}", text.0),
            Self::GuildChat(text) => format!("/guildsay {}", text.0),
            Self::RaidChat(text) => format!("/rsay {}", text.0),
        }
    }

    /// Check the published revision and the current world immediately before dispatch.
    ///
    /// # Errors
    /// The action is unavailable or would address a different subject or audience.
    pub fn check(&self, world: &ClientWorld, seen: &Observed) -> Result<(), &'static str> {
        self.compare(seen, &Observed::capture(world))
    }

    fn compare(&self, seen: &Observed, now: &Observed) -> Result<(), &'static str> {
        if seen.admission != now.admission {
            return Err("world_changed");
        }
        match self {
            Self::GroupDecline(id)
                if seen.offer != now.offer || now.offer.as_ref().map(|o| o.0) != Some(*id) =>
            {
                return Err("invitation_changed");
            }
            Self::GroupLeave | Self::GroupDisband | Self::GroupChat(_)
                if seen.group != now.group =>
            {
                return Err("group_changed");
            }
            Self::GroupDisband if seen.clear != now.clear => return Err("target_changed"),
            Self::Assist { spawn_id, revision }
                if seen.assist != now.assist
                    || now.assist.map(|(id, rev, _)| (id, rev)) != Some((*spawn_id, *revision)) =>
            {
                return Err("target_changed");
            }
            Self::GuildChat(_) if seen.guild != now.guild => return Err("guild_changed"),
            Self::RaidChat(_) if seen.raid != now.raid => return Err("raid_changed"),
            _ => {}
        }
        if !seen.available(self.kind()) || !now.available(self.kind()) {
            return Err("command_unavailable");
        }
        Ok(())
    }

    /// Build a stamped request after the host has checked its retained observation.
    ///
    /// # Errors
    /// The stamp or requested subject is no longer valid in this admission.
    pub fn command(
        &self,
        world: &ClientWorld,
        stamp: Stamp,
    ) -> Result<ClientCommand, &'static str> {
        if world.session_id() != Some(stamp.session_id) {
            return Err("world_changed");
        }
        let current = Observed::capture(world);
        self.compare(&current, &current)?;
        match self {
            Self::GroupDecline(_) => Ok(ClientCommand::Group(
                stamp.on(GroupCommand::Decline {
                    inviter: world
                        .group_invitation()
                        .ok_or("invitation_changed")?
                        .to_owned(),
                    invitation_id: world.group_invitation_id(),
                }),
            )),
            Self::GroupLeave | Self::GroupDisband => {
                Ok(ClientCommand::Group(stamp.on(GroupCommand::Disband)))
            }
            Self::Assist { spawn_id, .. } => {
                Ok(ClientCommand::Social(stamp.on(SocialCommand::Assist {
                    spawn_id: *spawn_id,
                })))
            }
            _ => Ok(ClientCommand::Chat(stamp.on(ChatCommand::InAdmission {
                message: self.chat().ok_or("command_unavailable")?,
                tongue: Tongue::COMMON,
            }))),
        }
    }
}

/// Only identities that can authorize one of the actions are retained.
#[derive(Clone, Debug, Default)]
pub struct Observed {
    admission: Option<u64>,
    talking: bool,
    grouping: bool,
    offer: Option<(u64, String)>,
    group: Option<(Group, bool)>,
    clear: Option<u64>,
    assist: Option<(u16, u64, u64)>,
    guild: Option<(u32, u64)>,
    raid: Option<u64>,
}

impl Observed {
    /// Capture with the same world as the published status.
    #[must_use]
    pub fn capture(world: &ClientWorld) -> Self {
        let Some(player) = world
            .player()
            .filter(|_| world.in_world() && !world.camp_requested())
        else {
            return Self::default();
        };
        let offer = world
            .group_invitation_id()
            .zip(world.group_invitation())
            .filter(|(_, inviter)| name(inviter) && world.group().is_none())
            .map(|(id, inviter)| (id.get(), inviter.to_owned()));
        let group = world
            .group()
            .filter(|group| {
                world.group_invitation().is_none()
                    && world.raid().is_none()
                    && (1..=5).contains(&group.members.len())
                    && group.members.iter().all(|s| name(s))
                    && group.leader.as_deref().is_some_and(|leader| {
                        name(leader)
                            && (world.leads_group()
                                || group.members.iter().any(|s| s.eq_ignore_ascii_case(leader)))
                    })
            })
            .map(|group| (group.clone(), world.leads_group()));
        let clear = world
            .target_intent()
            .filter(|s| s.spawn_id.is_none())
            .map(|s| s.revision);
        let assist = play::target(world).and_then(|(id, revision)| {
            let actor = world.spawn(id)?;
            (world.can(Capability::Assisting)
                && world.can(Capability::Targeting)
                && !world.is_player(id)
                && actor.state.kind == SpawnKind::Player
                && !world.attack().on()
                && !world.attack_off_waits()
                && !world.is_unconscious()
                && play::empty_cursor(world).is_ok())
            .then_some((id, revision, world.target_intent()?.revision))
        });
        Self {
            admission: world.session_id(),
            talking: world.can(Capability::Talking),
            grouping: world.can(Capability::Grouping),
            offer,
            group,
            clear,
            assist,
            guild: player
                .listing
                .guild
                .map(|id| (id, world.guild_membership_revision())),
            raid: world
                .raid()
                .filter(|raid| {
                    raid.members
                        .iter()
                        .any(|member| member.name.eq_ignore_ascii_case(&player.name))
                })
                .map(|_| world.raid_revision()),
        }
    }

    /// Retain the fact that the graphical host would automatically attack.
    pub const fn disable_assist(&mut self) {
        self.assist = None;
    }

    /// Host-specific restrictions, including graphical Attack On Assist, still apply.
    #[must_use]
    pub fn available(&self, kind: &str) -> bool {
        match kind {
            "group_decline" => self.grouping && self.offer.is_some(),
            "group_leave" => self.grouping && matches!(self.group, Some((_, false))),
            "group_disband" => {
                self.grouping && matches!(self.group, Some((_, true))) && self.clear.is_some()
            }
            "assist" => self.assist.is_some(),
            "tell" => self.talking,
            "group_chat" => self.talking && self.group.is_some(),
            "guild_chat" => self.talking && self.guild.is_some(),
            "raid_chat" => self.talking && self.raid.is_some(),
            _ => false,
        }
    }
}

/// Whether the current admission offers the action before host restrictions.
#[must_use]
pub fn offered(world: &ClientWorld, kind: &str) -> bool {
    Observed::capture(world).available(kind)
}

#[cfg(test)]
mod tests;
