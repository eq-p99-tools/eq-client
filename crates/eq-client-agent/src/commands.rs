//! Construct ordinary client commands at the submission boundary. The caller
//! has just arbitrated against this same world and owns its control epoch.
//! Never retain the converted command for later dispatch. Several SDK commands
//! carry only a spawn ID, a name, or a toggle rather than an actor revision.

use crate::{
    Ability, ChatChannel, CombatRequest, PostureChoice, RejectionReason as Why, SocialAction,
    TargetAction, observed_roster,
};
use eq_client_core::{
    ClientCommand, Posture, PostureCommand, PostureState, SpawnKind,
    abilities::SkillCommand,
    combat::CombatCommand,
    group::GroupCommand,
    outbox::{self, Ready, Refusal},
    services::Service,
    socials::SocialCommand,
    stamp::{Stamp, Stamped},
    targeting,
    targets::TargetCommand,
    world::{ClientWorld, Spawn},
};
use eq_network_game::{
    abilities::{self, Body},
    chat::{ChatCommand, OutboundChat, Tongue, encode_outbound_for},
};

type Key = (u16, u64);

/// Facts from the owner of the current simulation frame. Use a fresh stamp
/// pinned to the original observation's admission.
#[derive(Clone, Copy, Debug)]
pub struct CommandContext {
    /// Current time and expected admission.
    pub stamp: Stamp,
    /// The same local prerequisites used by the ordinary outbox.
    pub ready: Ready,
    /// Measured EQ-axis velocity for stationary abilities.
    pub velocity: [f32; 3],
    /// Liquid state supplied to the ordinary skill command.
    pub in_liquid: bool,
    /// Whether the local body would swim at this position.
    pub swimming: bool,
    /// Whether an assist reply could automatically enable attack. An agent
    /// may only assist while that behavior is disabled for its replies.
    pub attack_on_assist: bool,
}

pub(crate) fn refusal(error: Refusal) -> Why {
    match error {
        Refusal::Busy => Why::QueueFull,
        _ => Why::ControlRevoked,
    }
}

impl CommandContext {
    /// Convert one freshly arbitrated request. Goal, attack permission and the
    /// pending selection barrier remain the arbiter's responsibility.
    ///
    /// # Errors
    /// Refuses stale bindings, changed prerequisites and ordinary outbox gates.
    pub fn command(
        &self,
        world: &ClientWorld,
        request: CombatRequest,
    ) -> Result<ClientCommand, Why> {
        let stamp = self.stamp;
        if !world.in_world()
            || world.session_id() != Some(stamp.session_id)
            || (world.camp().is_some() && request != CombatRequest::AttackOff)
        {
            return Err(Why::ControlRevoked);
        }
        let me = world.player().ok_or(Why::ControlRevoked)?;
        let command = match request {
            CombatRequest::AttackOff => {
                ClientCommand::Combat(stamp.on(CombatCommand::AutoAttack { enabled: false }))
            }
            CombatRequest::AttackOn(key) => {
                if world.attack_off_waits() {
                    return Err(Why::ControlRevoked);
                }
                if world.posture(me.spawn_id).or(me.posture) != Some(PostureState::Standing)
                    || world.feign_held()
                    || world.is_unconscious()
                {
                    return Err(Why::NotStanding);
                }
                opponent(world, key, None)?;
                ClientCommand::Combat(stamp.on(CombatCommand::AutoAttack { enabled: true }))
            }
            CombatRequest::Posture(choice) => {
                let posture = match choice {
                    PostureChoice::Stand => Posture::Standing,
                    PostureChoice::Sit if world.attack().on() => return Err(Why::InCombat),
                    PostureChoice::Sit if self.swimming => return Err(Why::PostureConflict),
                    PostureChoice::Sit => Posture::Sitting,
                };
                ClientCommand::Posture(stamp.on(PostureCommand::Set {
                    spawn_id: me.spawn_id,
                    posture,
                }))
            }
            CombatRequest::Ability(skill, key) => self.skill(world, skill, key)?,
            CombatRequest::Target(action) => self.target(world, me.spawn_id, action)?,
            CombatRequest::Social(action) => social(world, stamp, action)?,
        };
        outbox::check(world, &command, self.ready).map_err(refusal)?;
        Ok(command)
    }

    /// Convert and deliver immediately. The host enforces local input gates,
    /// captures any selection request ID, and returns a unique sequence only
    /// once its real outbox accepts the command. Then apply the ordinary local
    /// projection. No effect or server acceptance is inferred.
    ///
    /// # Errors
    /// Conversion and queue failures leave the local world untouched.
    pub fn submit(
        &self,
        world: &mut ClientWorld,
        request: CombatRequest,
        send: impl FnOnce(&ClientWorld, ClientCommand) -> Result<u64, Refusal>,
    ) -> Result<u64, Why> {
        let command = self.command(world, request)?;
        let select = match &command {
            ClientCommand::Target(Stamped {
                command: TargetCommand::Select { spawn_id, .. },
                ..
            }) => Some(*spawn_id),
            _ => None,
        };
        let attack = match &command {
            ClientCommand::Combat(Stamped {
                command: CombatCommand::AutoAttack { enabled },
                ..
            }) => Some(*enabled),
            _ => None,
        };
        let seq = send(world, command).map_err(refusal)?;
        if let Some(id) = select {
            world.select_target(id);
        }
        if let Some(enabled) = attack {
            world.attack_sent(enabled);
            if enabled {
                world.attack_meant();
            } else if world.attack_off_waits() {
                // The outbox just accepted the off owed by the native tick.
                world.attack_off_left();
            }
        }
        Ok(seq)
    }

    fn skill(
        &self,
        world: &ClientWorld,
        ability: Ability,
        key: Option<Key>,
    ) -> Result<ClientCommand, Why> {
        if !(crate::MELEE_ABILITIES.contains(&ability) || ability == Ability::FeignDeath)
            || !crate::resources::skill_states(world, self.stamp.created, self.velocity)(ability)
                .ready
        {
            return Err(Why::AbilityNotReady);
        }
        let target = world.target_intent();
        if ability.at_target() {
            opponent(
                world,
                key.ok_or(Why::StaleRevision)?,
                Some(self.stamp.created),
            )?;
        } else if ability == Ability::BindWound {
            let selected = target.ok_or(Why::TargetPendingConfirmation)?.spawn_id;
            if selected != key.map(|k| k.0) {
                return Err(Why::StaleRevision);
            }
            if let Some(binding) = key {
                visible(world, binding)?;
            }
        }
        Ok(ClientCommand::Skill(self.stamp.on(SkillCommand::Use {
            ability,
            target,
            in_liquid: self.in_liquid,
        })))
    }

    fn target(
        &self,
        world: &ClientWorld,
        own_id: u16,
        action: TargetAction,
    ) -> Result<ClientCommand, Why> {
        let stamp = self.stamp;
        // A despawn can clear the local attack flag before its stop has
        // reached the outbox. Never redirect the session's remaining swings.
        if world.attack_off_waits() && !matches!(action, TargetAction::Consider { .. }) {
            return Err(Why::ControlRevoked);
        }
        let spawn_id = match action {
            TargetAction::Clear => None,
            TargetAction::Select { spawn_id, revision } => {
                visible(world, (spawn_id, revision))?;
                if targeting::unavailable(world, true, spawn_id).is_some() {
                    return Err(Why::TargetNotAttackable);
                }
                Some(spawn_id)
            }
            TargetAction::Assist {
                member_spawn_id,
                member_revision,
            } => {
                if self.attack_on_assist {
                    return Err(Why::ControlRevoked);
                }
                let key = (member_spawn_id, member_revision);
                if !observed_roster(world)
                    .iter()
                    .any(|m| m.spawn_id.zip(m.revision) == Some(key))
                {
                    return Err(Why::StaleRevision);
                }
                return Ok(ClientCommand::Social(stamp.on(SocialCommand::Assist {
                    spawn_id: member_spawn_id,
                })));
            }
            TargetAction::Consider { spawn_id, revision } => {
                combat_npc(world, (spawn_id, revision))?;
                return Ok(ClientCommand::Combat(stamp.on(CombatCommand::Consider {
                    own_id,
                    target_id: spawn_id,
                })));
            }
        };
        Ok(ClientCommand::Target(stamp.on(TargetCommand::Select {
            request_id: world.next_target_request(),
            spawn_id,
            expected_pet: None,
        })))
    }
}

fn visible(world: &ClientWorld, (id, revision): Key) -> Result<&Spawn, Why> {
    world
        .spawn(id)
        .filter(|s| {
            id != 0
                && revision != 0
                && s.revision == revision
                && !world.is_player(id)
                && !s.state.invisible
                && world.can_see(&s.state)
                && !world.hides_by_body(&s.state)
                && !matches!(s.state.kind, SpawnKind::Unknown(_))
        })
        .ok_or(Why::StaleRevision)
}

/// Recheck the bound recipient of a single-target agent spell. A hostile
/// cast additionally needs current evidence that it is fighting the group.
pub fn spell_recipient(
    world: &ClientWorld,
    key: Key,
    beneficial: bool,
    mut threats: impl Iterator<Item = (u16, u16)>,
) -> bool {
    if beneficial {
        return if world.is_player(key.0) {
            key.1 == 0 && !world.is_dead()
        } else {
            observed_roster(world).iter().any(|m| {
                m.spawn_id == Some(key.0) && m.revision == Some(key.1) && m.hp_pct != Some(0)
            }) && world.spawn(key.0).is_some_and(|s| !s.is_corpse())
        };
    }
    combat_npc(world, key).is_ok_and(|s| s.state.hp_percent != Some(0))
        && threats.any(|(enemy, _)| enemy == key.0)
}

fn combat_npc(world: &ClientWorld, key: Key) -> Result<&Spawn, Why> {
    let spawn = visible(world, key)?;
    let s = &spawn.state;
    if s.kind != SpawnKind::Npc
        || !world.interacts_with(s)
        || s.class.is_none()
        || matches!(
            Service::of(s),
            Some(Service::Merchant | Service::AdventureMerchant)
        )
        || s.pet_owner.is_some_and(|owner| {
            world.is_player(owner)
                || world
                    .spawn(owner)
                    .is_none_or(|s| s.state.kind != SpawnKind::Npc)
        })
    {
        return Err(Why::TargetNotAttackable);
    }
    Ok(spawn)
}

/// Equipment and reach for one planned tag. Leave any extra allowance
/// for unusually large bodies to the session's final range check.
pub fn ranged_loadout(
    world: &ClientWorld,
    key: (u16, u64),
    now: std::time::Instant,
) -> Option<eq_client_core::combat::ranged::RangedLoadout> {
    use eq_client_core::{Capability, combat::ranged::RangedLoadout};
    if !world.can(Capability::RangedCombat) || world.attack().on() || world.attack_off_waits() {
        return None;
    }
    let me = world.player()?;
    if world.posture(me.spawn_id).or(me.posture) != Some(PostureState::Standing)
        || world.feign_held()
        || world.is_unconscious()
    {
        return None;
    }
    let loadout = RangedLoadout::current(world.inventory()).ok()?;
    let to = combat_npc(world, key)
        .ok()?
        .carried(world.generation(), now);
    let from = me.position;
    let horizontal = (from.x - to.x).hypot(from.y - to.y);
    // Titanium uses a horizontal minimum and a 3D maximum. The smallest
    // size allowance in the network session's check_range is 20 units.
    (horizontal >= 30. && horizontal.hypot(from.z - to.z) <= f32::from(loadout.item_range()) + 20.)
        .then_some(loadout)
}

fn opponent(world: &ClientWorld, key: Key, melee: Option<std::time::Instant>) -> Result<(), Why> {
    let spawn = combat_npc(world, key)?;
    if world.target_intent().and_then(|t| t.spawn_id) != Some(key.0) {
        return Err(Why::StaleRevision);
    }
    if let Some(now) = melee {
        let s = &spawn.state;
        let at = spawn.carried(world.generation(), now);
        let own = world.player().ok_or(Why::ControlRevoked)?;
        let size = if own.size == 0.0 {
            abilities::player_size(own.race)
        } else {
            own.size
        };
        let from = Body {
            race: own.race,
            size,
            x: own.position.x,
            y: own.position.y,
        };
        let to = Body {
            race: s.race,
            size: s.size,
            x: at.x,
            y: at.y,
        };
        if !abilities::in_melee_range(from, to) {
            return Err(Why::OutOfMeleeRange);
        }
    }
    Ok(())
}

fn social(world: &ClientWorld, stamp: Stamp, action: SocialAction) -> Result<ClientCommand, Why> {
    let group = match action {
        SocialAction::GroupInvite { spawn_id, revision } => {
            let actor = &visible(world, (spawn_id, revision))?.state;
            if actor.kind != SpawnKind::Player
                || !valid_name(&actor.name)
                || world.group_invitation().is_some()
                || world.spawns().values().any(|other| {
                    other.state.kind == SpawnKind::Player
                        && other.state.spawn_id != spawn_id
                        && other.state.name.eq_ignore_ascii_case(&actor.name)
                })
            {
                return Err(Why::StaleRevision);
            }
            world.group_invite(&actor.name)
        }
        SocialAction::GroupAccept { invitation_id }
        | SocialAction::GroupDecline { invitation_id } => {
            let id = world
                .group_invitation_id()
                .filter(|id| id.get() == invitation_id)
                .ok_or(Why::StaleRevision)?;
            let inviter = world.group_invitation().ok_or(Why::StaleRevision)?;
            if matches!(action, SocialAction::GroupAccept { .. }) {
                world.group_follow()
            } else {
                GroupCommand::Decline {
                    invitation_id: Some(id),
                    inviter: inviter.to_owned(),
                }
            }
        }
        // The ordinary slash command may decline an invitation that arrived
        // after enqueue. A policy cannot consent to an offer it never saw.
        SocialAction::GroupDisband => return Err(Why::ControlRevoked),
        SocialAction::Chat {
            channel,
            target,
            text,
        } => {
            if text.trim().is_empty() || text.chars().any(char::is_control) {
                return Err(Why::ControlRevoked);
            }
            let message = match (channel, target) {
                (ChatChannel::Say, None) => OutboundChat::Say(text),
                (ChatChannel::Group, None) if world.group().is_some() => OutboundChat::Group(text),
                (ChatChannel::Tell, Some(recipient)) if valid_name(&recipient) => {
                    OutboundChat::Tell {
                        recipient,
                        message: text,
                    }
                }
                _ => return Err(Why::ControlRevoked),
            };
            let sender = &world.player().ok_or(Why::ControlRevoked)?.name;
            encode_outbound_for(world.generation(), &message, sender)
                .map_err(|_| Why::ControlRevoked)?;
            return Ok(ClientCommand::Chat(stamp.on(ChatCommand::InAdmission {
                message,
                tongue: Tongue::COMMON,
            })));
        }
    };
    Ok(ClientCommand::Group(stamp.on(group)))
}

fn valid_name(name: &str) -> bool {
    !name.is_empty()
        && name.len() < 64
        && !name.chars().any(|c| c.is_whitespace() || c.is_control())
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;
    use crate::actors::tests::{admitted, npc};
    use eq_client_core::{
        Capability, WorldEvent, WorldUpdate,
        group::{GroupUpdate, InvitationId, InvitationKind},
        stamp::Admitted,
        targets::{TargetAnswer, TargetState},
        world::{Link, NoSpells},
    };
    use std::time::Instant;

    fn game(w: &mut ClientWorld, event: WorldEvent) {
        w.apply(&WorldUpdate::Game(event), Instant::now(), &NoSpells);
    }

    pub(crate) fn scene() -> (ClientWorld, CommandContext, Key) {
        let mut player = admitted().player().unwrap().clone();
        let mut skills = vec![0; 80];
        skills[usize::try_from(Ability::Kick.skill()).unwrap()] = 5;
        player.skills = Some(skills);
        let mut w = ClientWorld::default();
        game(
            &mut w,
            WorldEvent::Entered {
                session_id: 2,
                choices: vec![],
                capabilities: vec![
                    Capability::Targeting,
                    Capability::Combat,
                    Capability::Abilities,
                    Capability::Grouping,
                    Capability::Assisting,
                    Capability::Talking,
                    Capability::Posture,
                ],
                zone: "arena".into(),
                zone_id: 0,
                far_clip: None,
                player: Box::new(player),
                server: eq_client_core::server_rules::Server::EqEmu,
            },
        );
        w.apply(
            &WorldUpdate::Connection(Link::Connected),
            Instant::now(),
            &NoSpells,
        );
        game(&mut w, WorldEvent::Spawns(vec![npc(42)]));
        let key = (42, w.spawn(42).unwrap().revision);
        let context = CommandContext {
            stamp: Stamp {
                session_id: 2,
                created: Instant::now(),
            },
            ready: Ready {
                spell_data: false,
                cursor_drop_pending: false,
            },
            velocity: [0.0; 3],
            in_liquid: false,
            swimming: false,
            attack_on_assist: false,
        };
        (w, context, key)
    }

    #[test]
    fn feign_death_uses_the_skill_receipt_without_a_policy_slot() {
        use eq_client_core::abilities::AbilityAnswer;
        let skill = Ability::FeignDeath;
        let mut w = crate::actors::tests::admitted_with(vec![Capability::Abilities], |me| {
            me.class = Some(7);
            let mut skills = vec![0; 80];
            skills[usize::try_from(skill.skill()).unwrap()] = 50;
            me.skills = Some(skills);
        });
        let (_, mut ctx, _) = scene();
        ctx.stamp.session_id = 1;
        let now = ctx.stamp.created;
        let press = || CombatRequest::Ability(skill, None);
        let command = ctx.command(&w, press()).unwrap();
        assert!(
            !crate::observed_abilities(&w, now, ctx.velocity)
                .iter()
                .any(|slot| slot.ability == skill)
        );
        let mut book = crate::ReceiptBook::new(1);
        book.sent(&w, Some(10), &command);
        let used = WorldUpdate::Game(WorldEvent::AbilityAnswer(Admitted {
            session_id: 1,
            event: AbilityAnswer::Used {
                ability: skill,
                ready_in: std::time::Duration::from_secs(9),
                string_id: None,
            },
        }));
        let changes = w.apply(&used, now, &NoSpells);
        let receipt = book.observe(&w, &used, &changes, now).unwrap();
        assert_eq!(receipt.seq, 10);
        assert!(matches!(
            receipt.event,
            crate::ReceiptEvent::Evidence(crate::CommandEvidence::Ability(
                Ability::FeignDeath,
                None
            ))
        ));
        assert_eq!(ctx.command(&w, press()), Err(Why::AbilityNotReady));
    }

    #[test]
    fn spells_require_the_right_side_and_a_current_attacker() {
        let (w, _, key) = scene();
        let valid = |key, beneficial| spell_recipient(&w, key, beneficial, [(42, 9)].into_iter());
        assert!(valid(key, false));
        assert!(!valid(key, true));
        assert!(!valid((42, key.1 + 1), false));
        assert!(!spell_recipient(&w, key, false, std::iter::empty()));
        let me = (w.player().unwrap().spawn_id, 0);
        assert!(valid(me, true));
        assert!(!valid(me, false));
    }

    #[test]
    fn rest_cannot_sit_in_water_during_recovery() {
        let (w, mut ctx, _) = scene();
        let sit = || CombatRequest::Posture(PostureChoice::Sit);
        assert!(ctx.command(&w, sit()).is_ok());
        ctx.in_liquid = true;
        assert!(ctx.command(&w, sit()).is_ok());
        ctx.swimming = true;
        assert_eq!(ctx.command(&w, sit()), Err(Why::PostureConflict));
    }

    #[test]
    fn selection_only_projects_after_enqueue_and_skills_use_session_authority() {
        let (mut w, ctx, (spawn_id, revision)) = scene();
        let choose = || CombatRequest::Target(TargetAction::Select { spawn_id, revision });
        let attack = || CombatRequest::AttackOn((spawn_id, revision));
        let request_id = w.next_target_request();
        assert_eq!(
            ctx.submit(&mut w, choose(), |_, _| Err(Refusal::Busy)),
            Err(Why::QueueFull)
        );
        assert_eq!(w.next_target_request(), request_id);
        assert_eq!(w.target().selected, None);
        let target = TargetCommand::Select {
            request_id,
            spawn_id: Some(spawn_id),
            expected_pet: None,
        };
        ctx.submit(&mut w, choose(), |_, command| {
            assert_eq!(command, ClientCommand::Target(ctx.stamp.on(target)));
            Ok(14)
        })
        .unwrap();
        assert_eq!(w.target().selected, Some(spawn_id));
        assert!(ctx.command(&w, attack()).is_err());
        let state = TargetState {
            spawn_id: Some(spawn_id),
            revision: 901,
            available: true,
        };
        game(
            &mut w,
            WorldEvent::TargetAnswer(Admitted {
                session_id: 2,
                event: TargetAnswer::Sent { request_id, state },
            }),
        );
        let skill = || CombatRequest::Ability(Ability::Kick, Some((spawn_id, revision)));
        let kick = SkillCommand::Use {
            target: Some(state),
            ability: Ability::Kick,
            in_liquid: false,
        };
        assert_eq!(
            ctx.command(&w, skill()).unwrap(),
            ClientCommand::Skill(ctx.stamp.on(kick))
        );
        assert_eq!(
            ctx.submit(&mut w, attack(), |_, _| Err(Refusal::Busy)),
            Err(Why::QueueFull)
        );
        assert!(!w.attack().on());
        ctx.submit(&mut w, attack(), |_, _| Ok(15)).unwrap();
        assert!(w.attack().on());
        let position = w.spawn(spawn_id).unwrap().state.position;
        game(
            &mut w,
            WorldEvent::Position {
                spawn_id,
                position,
                velocity: [0.; 3],
                forward: 0.5,
                turn: 0.,
            },
        );
        let mut later = ctx;
        later.stamp.created =
            w.spawn(spawn_id).unwrap().motion_report().at + std::time::Duration::from_secs(5);
        assert_eq!(later.command(&w, skill()), Err(Why::OutOfMeleeRange));
        game(&mut w, WorldEvent::Spawns(vec![npc(spawn_id)]));
        for stale in [attack(), skill(), choose()] {
            assert_eq!(ctx.command(&w, stale), Err(Why::StaleRevision));
        }
        ctx.submit(&mut w, CombatRequest::AttackOff, |_, _| Ok(16))
            .unwrap();
        assert!(!w.attack().on());
    }

    #[test]
    fn target_changes_wait_for_a_queued_stop_even_after_the_opponent_despawns() {
        let (mut w, ctx, (spawn_id, revision)) = scene();
        game(&mut w, WorldEvent::Spawns(vec![npc(9)]));
        w.select_target(Some(9));
        w.attack_sent(true);
        game(&mut w, WorldEvent::Despawn(9));
        assert!(!w.attack().on());
        assert!(w.attack_off_waits());

        let request_id = w.next_target_request();
        let select = TargetAction::Select { spawn_id, revision };
        let assist = TargetAction::Assist {
            member_spawn_id: 8,
            member_revision: 3,
        };
        assert_eq!(
            ctx.submit(&mut w, CombatRequest::AttackOff, |_, _| Err(Refusal::Busy)),
            Err(Why::QueueFull)
        );
        assert!(w.attack_off_waits());
        for action in [select, TargetAction::Clear, assist] {
            assert_eq!(
                ctx.submit(&mut w, CombatRequest::Target(action), |_, _| panic!(
                    "target changed before stop"
                )),
                Err(Why::ControlRevoked)
            );
        }
        assert_eq!(w.next_target_request(), request_id);
        let consider = TargetAction::Consider { spawn_id, revision };
        assert!(ctx.command(&w, CombatRequest::Target(consider)).is_ok());

        ctx.submit(&mut w, CombatRequest::AttackOff, |world, command| {
            assert!(world.attack_off_waits());
            assert_eq!(
                command,
                ClientCommand::Combat(ctx.stamp.on(CombatCommand::AutoAttack { enabled: false }))
            );
            Ok(21)
        })
        .unwrap();
        assert!(!w.attack_off_waits());
        ctx.submit(&mut w, CombatRequest::Target(select), |_, _| Ok(22))
            .unwrap();
        assert_eq!(w.target().selected, Some(spawn_id));
    }

    #[test]
    fn invitations_are_admission_and_generation_scoped() {
        let (mut w, mut ctx, _) = scene();
        let invite = |n| {
            WorldEvent::Group(GroupUpdate::Invited {
                inviter: "Leader".into(),
                player: "Example".into(),
                kind: InvitationKind::Initial,
                id: InvitationId::new(n),
            })
        };
        game(&mut w, invite(8));
        let accept = || CombatRequest::Social(SocialAction::GroupAccept { invitation_id: 8 });
        assert_eq!(
            ctx.command(&w, accept()).unwrap(),
            ClientCommand::Group(ctx.stamp.on(w.group_follow()))
        );
        game(
            &mut w,
            WorldEvent::Group(GroupUpdate::Declining {
                inviter: "Leader".into(),
            }),
        );
        game(&mut w, invite(9));
        assert_eq!(ctx.command(&w, accept()), Err(Why::StaleRevision));
        assert!(
            ctx.command(&w, CombatRequest::Social(SocialAction::GroupDisband))
                .is_err()
        );
        let decline = || CombatRequest::Social(SocialAction::GroupDecline { invitation_id: 9 });
        assert_eq!(
            ctx.command(&w, decline()).unwrap(),
            ClientCommand::Group(ctx.stamp.on(GroupCommand::Decline {
                invitation_id: InvitationId::new(9),
                inviter: "Leader".into()
            }))
        );
        ctx.stamp.session_id = 1;
        assert_eq!(ctx.command(&w, decline()), Err(Why::ControlRevoked));
    }

    #[test]
    fn zero_percent_does_not_block_a_combat_request() {
        let (mut world, _, key) = scene();
        game(
            &mut world,
            WorldEvent::HealthPercent {
                spawn_id: key.0,
                percent: 0,
            },
        );
        assert!(combat_npc(&world, key).is_ok());
    }

    #[test]
    fn assist_requires_a_unique_current_member_and_no_automatic_attack() {
        let (mut w, mut ctx, _) = scene();
        let mut player = npc(22);
        player.name = "Friend".into();
        player.kind = SpawnKind::Player;
        game(&mut w, WorldEvent::Spawns(vec![player.clone()]));
        let revision = w.spawn(22).unwrap().revision;
        let request = || {
            CombatRequest::Target(TargetAction::Assist {
                member_spawn_id: 22,
                member_revision: revision,
            })
        };
        let invite = || {
            CombatRequest::Social(SocialAction::GroupInvite {
                spawn_id: 22,
                revision,
            })
        };
        assert_eq!(
            ctx.command(&w, invite()).unwrap(),
            ClientCommand::Group(ctx.stamp.on(GroupCommand::Invite {
                name: "Friend".into()
            }))
        );
        assert!(ctx.command(&w, request()).is_err());
        game(
            &mut w,
            WorldEvent::Group(GroupUpdate::Members {
                leader: "Friend".into(),
                members: vec!["Friend".into()],
            }),
        );
        assert_eq!(
            ctx.command(&w, request()).unwrap(),
            ClientCommand::Social(ctx.stamp.on(SocialCommand::Assist { spawn_id: 22 }))
        );
        ctx.attack_on_assist = true;
        assert_eq!(ctx.command(&w, request()), Err(Why::ControlRevoked));
        ctx.attack_on_assist = false;
        player.spawn_id = 23;
        game(&mut w, WorldEvent::Spawns(vec![player]));
        assert_eq!(ctx.command(&w, request()), Err(Why::StaleRevision));
        assert_eq!(ctx.command(&w, invite()), Err(Why::StaleRevision));
    }

    #[test]
    fn consideration_posture_and_literal_chat_use_ordinary_commands() {
        let (w, ctx, (spawn_id, revision)) = scene();
        let consider = CombatRequest::Target(TargetAction::Consider { spawn_id, revision });
        assert_eq!(
            ctx.command(&w, consider).unwrap(),
            ClientCommand::Combat(ctx.stamp.on(CombatCommand::Consider {
                own_id: w.player().unwrap().spawn_id,
                target_id: spawn_id
            }))
        );
        let stand = CombatRequest::Posture(PostureChoice::Stand);
        assert_eq!(
            ctx.command(&w, stand).unwrap(),
            ClientCommand::Posture(ctx.stamp.on(PostureCommand::Set {
                spawn_id: w.player().unwrap().spawn_id,
                posture: Posture::Standing
            }))
        );
        let say = CombatRequest::Social(SocialAction::Chat {
            channel: ChatChannel::Say,
            target: None,
            text: "/sit".into(),
        });
        assert_eq!(
            ctx.command(&w, say).unwrap(),
            ClientCommand::Chat(ctx.stamp.on(ChatCommand::InAdmission {
                message: OutboundChat::Say("/sit".into()),
                tongue: Tongue::COMMON
            }))
        );
    }
}
