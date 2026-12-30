//! Only the leader sends offers. A roster entry, never an invitation
//! receipt, is proof that a person joined.
use super::{ClientWorld, CommandContext, SocialAction, unique_player};
use crate::run::camp::Plan;
use eq_client_agent::{AgentEvent, ChatChannel, CombatRequest, displayed_chat};
use eq_client_core::{ClientCommand, WorldEvent, WorldUpdate, group::GroupUpdate};
use std::time::{Duration, Instant};

const INTERVAL: Duration = Duration::from_secs(30);
const ATTEMPTS: u8 = 3;

// The group window lists the other five characters.
fn full(world: &ClientWorld) -> bool {
    world.group().is_some_and(|g| g.members.len() >= 5)
}

struct Person {
    name: String,
    essential: bool,
    offers: Offers,
    absent_until: Option<Instant>,
    away: bool,
    requested: bool,
}

impl Person {
    fn joined(&self, world: &ClientWorld) -> bool {
        listed(world, &self.name)
    }

    fn present(&self, world: &ClientWorld) -> bool {
        self.joined(world) && unique_player(world, &self.name)
    }
}

#[derive(Default)]
pub(crate) struct People(Vec<Person>);

impl People {
    pub(crate) fn new(plan: &Plan) -> Self {
        Self(
            plan.players
                .iter()
                .map(|name| Person {
                    name: name.clone(),
                    essential: plan
                        .essential_players
                        .iter()
                        .any(|n| n.eq_ignore_ascii_case(name)),
                    offers: Offers::default(),
                    absent_until: None,
                    away: false,
                    requested: false,
                })
                .collect(),
        )
    }

    pub(crate) fn is_empty(&self) -> bool {
        self.0.is_empty()
    }

    pub(crate) fn timeout(&self, usual: Duration) -> Duration {
        if self.is_empty() {
            usual
        } else {
            Duration::from_secs(300)
        }
    }

    pub(crate) fn missing(&self, world: &ClientWorld) -> Option<usize> {
        self.0
            .iter()
            .position(|p| p.essential && !p.present(world))
            .map(|i| i + 1)
    }

    pub(super) fn ready(&self, world: &ClientWorld, leader: bool) -> bool {
        self.missing(world).is_none()
            && (!leader
                || full(world)
                || self
                    .0
                    .iter()
                    .all(|p| p.joined(world) || p.offers.finished()))
    }

    pub(crate) fn start(&mut self, world: &ClientWorld) {
        for (index, p) in self.0.iter_mut().enumerate() {
            if !p.joined(world) {
                eprintln!("person {} did not join, starting without them", index + 1);
            }
            p.away = world.group_member(&p.name).is_none();
        }
    }

    // Check each event so a disappearance and return in one drain count.
    pub(crate) fn observe(&mut self, world: &ClientWorld, update: &WorldUpdate, setup: bool) {
        if self.is_empty() || !world.in_world() {
            return;
        }
        match update {
            WorldUpdate::Game(
                WorldEvent::Spawns(_) | WorldEvent::Despawn(_) | WorldEvent::Group(_),
            ) => {
                for (index, p) in self.0.iter_mut().enumerate() {
                    if let WorldUpdate::Game(WorldEvent::Group(event)) = update {
                        p.offers
                            .observe(world, event, &p.name, Invitee::Person(index + 1));
                    }
                    let away = world.group_member(&p.name).is_none();
                    if away || p.joined(world) {
                        p.requested = false;
                    } else if !setup && p.away {
                        p.requested = true;
                    }
                    p.away = away;
                }
            }
            WorldUpdate::Chat(line) => {
                if let Some(AgentEvent::Chat {
                    channel: ChatChannel::Tell,
                    sender,
                    text,
                }) = displayed_chat(world, line)
                    && ["inv", "invite"]
                        .iter()
                        .any(|word| text.trim().eq_ignore_ascii_case(word))
                    && let Some(p) = self
                        .0
                        .iter_mut()
                        .find(|p| p.name.eq_ignore_ascii_case(&sender))
                    && !p.joined(world)
                    && unique_player(world, &p.name)
                {
                    p.requested = true;
                }
            }
            _ => {}
        }
    }

    pub(crate) fn step(
        &mut self,
        world: &ClientWorld,
        commands: CommandContext,
        setup: bool,
        mut send: impl FnMut(ClientCommand) -> bool,
    ) {
        if full(world) {
            return;
        }
        let now = commands.stamp.created;
        for p in &mut self.0 {
            if p.joined(world) {
                p.requested = false;
                continue;
            }
            if p.requested {
                if (setup || world.leads_group()) && invite(world, commands, &p.name, &mut send) {
                    p.requested = false;
                }
            } else if setup {
                // Never spend a required person's invitations before they appear.
                let absent_until = *p
                    .absent_until
                    .get_or_insert(now + INTERVAL * u32::from(ATTEMPTS));
                if !p.essential && now >= absent_until && !unique_player(world, &p.name) {
                    p.offers.attempts = ATTEMPTS;
                    p.offers.next = None;
                    continue;
                }
                p.offers.step(world, commands, &p.name, &mut send);
            }
        }
    }
}

#[derive(Clone, Copy)]
pub(super) enum Invitee {
    Slot(usize),
    Person(usize),
}

/// Shared by every planned invitee. Only a successful enqueue spends an
/// attempt. The final offer also gets a full interval for an answer.
#[derive(Default, Clone)]
pub(super) struct Offers {
    pub(super) attempts: u8,
    next: Option<Instant>,
    joined: bool,
}

impl Offers {
    fn finished(&self) -> bool {
        self.attempts == ATTEMPTS && self.next.is_none()
    }

    pub(super) fn step(
        &mut self,
        world: &ClientWorld,
        commands: CommandContext,
        name: &str,
        send: &mut impl FnMut(ClientCommand) -> bool,
    ) {
        let now = commands.stamp.created;
        if self.next.is_some_and(|at| now < at) {
            return;
        }
        if self.attempts == ATTEMPTS {
            self.next = None;
        } else if invite(world, commands, name, send) {
            self.attempts += 1;
            self.next = Some(now + INTERVAL);
        }
    }

    pub(super) fn observe(
        &mut self,
        world: &ClientWorld,
        event: &GroupUpdate,
        name: &str,
        invitee: Invitee,
    ) {
        let (kind, number) = match invitee {
            Invitee::Slot(n) => ("slot", n),
            Invitee::Person(n) => ("person", n),
        };
        // Followers log their own worker's acceptance even when it never
        // reaches the leader. People have only the server acknowledgement.
        match event {
            GroupUpdate::Inviting { player } if player.eq_ignore_ascii_case(name) => {
                eprintln!("slot 1 sent invitation to {kind} {number}");
            }
            GroupUpdate::Accepted { member }
                if matches!(invitee, Invitee::Person(_)) && member.eq_ignore_ascii_case(name) =>
            {
                eprintln!("person {number} accepted invitation from slot 1");
            }
            _ => {}
        }
        let joined = world.leads_group() && listed(world, name);
        if joined && !self.joined {
            eprintln!("{kind} {number} joined slot 1");
        }
        self.joined = joined;
    }
}

pub(super) fn listed(world: &ClientWorld, name: &str) -> bool {
    world
        .group()
        .is_some_and(|g| g.members.iter().any(|n| n.eq_ignore_ascii_case(name)))
}

fn invite(
    world: &ClientWorld,
    commands: CommandContext,
    name: &str,
    send: &mut impl FnMut(ClientCommand) -> bool,
) -> bool {
    if full(world) || world.group().is_some() && !world.leads_group() {
        return false;
    }
    let Some(actor) = world.group_member(name) else {
        return false;
    };
    let invite = SocialAction::GroupInvite {
        spawn_id: actor.state.spawn_id,
        revision: actor.revision,
    };
    commands
        .command(world, CombatRequest::Social(invite))
        .is_ok_and(send)
}
