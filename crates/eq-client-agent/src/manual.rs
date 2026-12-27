//! Recover version-one human labels from ordinary player commands. Resolve
//! numeric actor IDs against this frame's world before any local changes.

use crate::{
    CaptureInterval, ChatChannel, CombatOverflowAction as Press, PostureChoice, SocialAction,
    TargetAction, observed_roster, receipts::visible, resources::unique_player,
};
use eq_client_core::{
    ClientCommand, Posture, PostureCommand, abilities::SkillCommand, combat::CombatCommand,
    group::GroupCommand, socials::SocialCommand, stamp::Stamped, targets::TargetCommand,
    world::ClientWorld,
};
use eq_network_game::chat::{ChatCommand, OutboundChat};

impl CaptureInterval {
    /// Record a genuine human request at the outbox, before local projection.
    /// The caller excludes script, policy and automatic follow-up commands.
    /// `accepted` means local queue acceptance, not a server result. Only the
    /// ability head uses it to distinguish primary and overflow presses.
    /// Returns false outside manual control, for stale or ambiguous identities,
    /// and for requests without a version-one label.
    #[must_use]
    pub fn human_command(
        &mut self,
        world: &ClientWorld,
        command: &ClientCommand,
        accepted: bool,
    ) -> bool {
        if !self.manual()
            || !world.in_world()
            || world.session_id() != Some(self.opening().admission_id)
            || !world.is_player(self.opening().self_state.spawn_id)
            || command
                .session_id()
                .is_some_and(|id| id != self.opening().admission_id)
        {
            return false;
        }
        match command {
            ClientCommand::Group(group) => {
                group_action(world, &group.command).is_some_and(|action| self.social(action))
            }
            ClientCommand::SendChat(message)
            | ClientCommand::Chat(Stamped {
                command: ChatCommand::InAdmission { message, .. },
                ..
            }) => chat(message).is_some_and(|action| self.social(action)),
            _ => combat(world, command).is_some_and(|action| self.press(action, accepted)),
        }
    }
}

fn combat(world: &ClientWorld, command: &ClientCommand) -> Option<Press> {
    match command {
        ClientCommand::Target(Stamped {
            command:
                TargetCommand::Select {
                    request_id,
                    spawn_id,
                    expected_pet: None,
                },
            ..
        }) if *request_id == world.next_target_request() => {
            let action = if let Some(id) = spawn_id {
                let (spawn_id, revision) = visible(world, *id)?;
                TargetAction::Select { spawn_id, revision }
            } else {
                TargetAction::Clear
            };
            Some(Press::Target(action))
        }
        ClientCommand::Social(Stamped {
            command: SocialCommand::Assist { spawn_id },
            ..
        }) => {
            let member = observed_roster(world)
                .into_iter()
                .find(|m| m.spawn_id == Some(*spawn_id))?;
            Some(Press::Target(TargetAction::Assist {
                member_spawn_id: *spawn_id,
                member_revision: member.revision?,
            }))
        }
        ClientCommand::Combat(Stamped {
            command: CombatCommand::Consider { own_id, target_id },
            ..
        }) if world.is_player(*own_id) => {
            let (spawn_id, revision) = visible(world, *target_id)?;
            Some(Press::Target(TargetAction::Consider { spawn_id, revision }))
        }
        ClientCommand::Combat(Stamped {
            command: CombatCommand::AutoAttack { enabled },
            ..
        }) => Some(Press::AutoAttack(*enabled)),
        ClientCommand::Skill(Stamped {
            command: SkillCommand::Use { ability, .. },
            ..
        }) => Some(Press::Ability(*ability)),
        ClientCommand::Posture(Stamped {
            command: PostureCommand::Set { spawn_id, posture },
            ..
        }) if world.is_player(*spawn_id) => Some(Press::Posture(match posture {
            Posture::Standing => PostureChoice::Stand,
            Posture::Sitting => PostureChoice::Sit,
            Posture::Ducking => return None,
        })),
        _ => None,
    }
}

fn group_action(world: &ClientWorld, command: &GroupCommand) -> Option<SocialAction> {
    match command {
        GroupCommand::Invite { name } => {
            let actor = unique_player(world, name)?;
            Some(SocialAction::GroupInvite {
                spawn_id: actor.state.spawn_id,
                revision: actor.revision,
            })
        }
        GroupCommand::Follow {
            inviter,
            invitation_id: Some(id),
        }
        | GroupCommand::Decline {
            inviter,
            invitation_id: Some(id),
        } if world.group_invitation_id() == Some(*id)
            && world.group_invitation()?.eq_ignore_ascii_case(inviter) =>
        {
            let invitation_id = id.get();
            Some(if matches!(command, GroupCommand::Follow { .. }) {
                SocialAction::GroupAccept { invitation_id }
            } else {
                SocialAction::GroupDecline { invitation_id }
            })
        }
        // Disband can implicitly decline an invitation. Never synthesize an
        // offer ID that the player command did not carry.
        GroupCommand::Disband if world.group_invitation().is_none() => {
            Some(SocialAction::GroupDisband)
        }
        _ => None,
    }
}

fn chat(message: &OutboundChat) -> Option<SocialAction> {
    let (channel, target, text) = match message {
        OutboundChat::Say(line) => (ChatChannel::Say, None, line),
        OutboundChat::Group(line) => (ChatChannel::Group, None, line),
        OutboundChat::Tell { recipient, message } => {
            (ChatChannel::Tell, Some(recipient.clone()), message)
        }
        _ => return None,
    };
    Some(SocialAction::Chat {
        channel,
        target,
        text: text.clone(),
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{
        Ability, CombatIntent, TickBatch, TrajectorySource,
        actors::tests::{admitted, npc},
    };
    use eq_client_core::{
        SpawnKind, WorldEvent, WorldUpdate,
        group::{GroupUpdate, InvitationId, InvitationKind},
        stamp::Stamp,
        world::NoSpells,
    };
    use eq_network_game::chat::Tongue;
    use std::time::Instant;

    fn capture(source: TrajectorySource) -> CaptureInterval {
        let batch: TickBatch =
            serde_json::from_str(include_str!("../fixtures/v1/ipc_tick_batch.json")).unwrap();
        let mut step = batch.steps.into_iter().next().unwrap();
        step.obs.admission_id = 1;
        step.obs.self_state.spawn_id = 7;
        CaptureInterval::begin(step, source, 240.0).unwrap()
    }

    fn game(world: &mut ClientWorld, event: WorldEvent) {
        world.apply(&WorldUpdate::Game(event), Instant::now(), &NoSpells);
    }

    #[test]
    fn takeover_uses_current_actor_revision_and_retains_refused_presses() {
        let mut world = admitted();
        let mut interval = capture(TrajectorySource::HumanTakeover);
        game(&mut world, WorldEvent::Spawns(vec![npc(42)]));
        let old = world.spawn(42).unwrap().revision;
        game(&mut world, WorldEvent::Spawns(vec![npc(42)]));
        let revision = world.spawn(42).unwrap().revision;
        assert_ne!(revision, old);
        let stamp = Stamp::now(1);
        let select = ClientCommand::Target(stamp.on(TargetCommand::Select {
            request_id: world.next_target_request(),
            spawn_id: Some(42),
            expected_pet: None,
        }));
        assert!(interval.human_command(&world, &select, true));
        world.select_target(Some(42));
        assert!(!interval.human_command(&world, &select, true));
        let skill = |ability| {
            ClientCommand::Skill(stamp.on(SkillCommand::Use {
                ability,
                target: world.target_intent(),
                in_liquid: false,
            }))
        };
        assert!(interval.human_command(&world, &skill(Ability::Bash), false));
        assert!(interval.human_command(&world, &skill(Ability::Kick), true));
        assert!(!interval.human_command(&world, &skill(Ability::Tracking), true));
        let posture = |posture| {
            ClientCommand::Posture(stamp.on(PostureCommand::Set {
                spawn_id: 7,
                posture,
            }))
        };
        assert!(interval.human_command(&world, &posture(Posture::Standing), true));
        assert!(!interval.human_command(&world, &posture(Posture::Ducking), true));
        let attack = ClientCommand::Combat(stamp.on(CombatCommand::AutoAttack { enabled: true }));
        assert!(interval.human_command(&world, &attack, true));
        let consider = ClientCommand::Combat(stamp.on(CombatCommand::Consider {
            own_id: 7,
            target_id: 42,
        }));
        assert!(interval.human_command(&world, &consider, true));
        let frame = interval.finish();
        assert_eq!(
            frame.intent.combat,
            CombatIntent {
                target: Some(TargetAction::Consider {
                    spawn_id: 42,
                    revision
                }),
                auto_attack: Some(true),
                ability: Some(Ability::Kick),
                posture: Some(PostureChoice::Stand),
            }
        );
        assert_eq!(
            frame.extra_human_actions,
            [
                Press::Target(TargetAction::Select {
                    spawn_id: 42,
                    revision
                }),
                Press::Ability(Ability::Bash),
            ]
        );
    }

    #[test]
    fn invite_and_assist_require_a_unique_player_and_assist_also_needs_membership() {
        let mut world = admitted();
        let mut interval = capture(TrajectorySource::Human);
        let mut actor = npc(22);
        actor.name = "Friend".into();
        actor.kind = SpawnKind::Player;
        game(&mut world, WorldEvent::Spawns(vec![actor.clone()]));
        let revision = world.spawn(22).unwrap().revision;
        let stamp = Stamp::now(1);
        let invite = ClientCommand::Group(stamp.on(world.group_invite("friend")));
        let assist = ClientCommand::Social(stamp.on(SocialCommand::Assist { spawn_id: 22 }));
        assert!(interval.human_command(&world, &invite, true));
        assert!(!interval.human_command(&world, &assist, true));
        game(
            &mut world,
            WorldEvent::Group(GroupUpdate::Members {
                leader: "Friend".into(),
                members: vec!["Friend".into()],
            }),
        );
        assert!(interval.human_command(&world, &assist, true));
        actor.spawn_id = 23;
        game(&mut world, WorldEvent::Spawns(vec![actor]));
        assert!(!interval.human_command(&world, &invite, true));
        assert!(!interval.human_command(&world, &assist, true));
        let frame = interval.finish();
        assert_eq!(
            frame.intent.combat.target,
            Some(TargetAction::Assist {
                member_spawn_id: 22,
                member_revision: revision
            })
        );
        assert_eq!(
            frame.intent.social,
            [SocialAction::GroupInvite {
                spawn_id: 22,
                revision
            }]
        );
    }

    #[test]
    fn offer_answers_are_bound_to_the_inviter_and_invitation() {
        let mut world = admitted();
        let mut interval = capture(TrajectorySource::Human);
        game(
            &mut world,
            WorldEvent::Group(GroupUpdate::Invited {
                inviter: "Leader".into(),
                player: "Example".into(),
                kind: InvitationKind::Initial,
                id: InvitationId::new(8),
            }),
        );
        let group = |action| ClientCommand::Group(Stamp::now(1).on(action));
        let decline = |id, name: &str| {
            group(GroupCommand::Decline {
                invitation_id: InvitationId::new(id),
                inviter: name.into(),
            })
        };
        assert!(!interval.human_command(&world, &decline(7, "Leader"), true));
        assert!(!interval.human_command(&world, &decline(8, "Other"), true));
        assert!(!interval.human_command(&world, &group(GroupCommand::Disband), true));
        assert!(interval.human_command(&world, &decline(8, "Leader"), true));
        assert!(interval.human_command(&world, &group(world.group_follow()), true));
        assert_eq!(
            interval.finish().intent.social,
            [
                SocialAction::GroupDecline { invitation_id: 8 },
                SocialAction::GroupAccept { invitation_id: 8 },
            ]
        );
    }

    #[test]
    fn literal_chat_requires_manual_control_and_the_correct_admission() {
        let world = admitted();
        let mut interval = capture(TrajectorySource::Human);
        let say = ClientCommand::SendChat(OutboundChat::Say("/sit".into()));
        let tell = |session| {
            ClientCommand::Chat(Stamp::now(session).on(ChatCommand::InAdmission {
                message: OutboundChat::Tell {
                    recipient: "Friend".into(),
                    message: "ready".into(),
                },
                tongue: Tongue::COMMON,
            }))
        };
        assert!(!capture(TrajectorySource::Heuristic).human_command(&world, &say, true));
        assert!(!interval.human_command(&world, &tell(2), true));
        assert!(interval.human_command(&world, &say, true));
        assert!(interval.human_command(&world, &tell(1), true));
        assert_eq!(
            interval.finish().intent.social,
            [
                SocialAction::Chat {
                    channel: ChatChannel::Say,
                    target: None,
                    text: "/sit".into()
                },
                SocialAction::Chat {
                    channel: ChatChannel::Tell,
                    target: Some("Friend".into()),
                    text: "ready".into()
                },
            ]
        );
    }
}
