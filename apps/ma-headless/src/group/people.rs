//! Only the leader sends offers. A roster entry, never an invitation
//! receipt, is proof that a person joined.
use super::{ClientWorld, CommandContext, SocialAction, unique_player};
use crate::run::camp::Plan;
use eq_client_agent::{AgentEvent, ChatChannel, CombatRequest, displayed_chat};
use eq_client_core::{ClientCommand, WorldEvent, WorldUpdate};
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
    attempts: u8,
    next: Option<Instant>,
    absent_until: Option<Instant>,
    away: bool,
    requested: bool,
}

impl Person {
    fn joined(&self, world: &ClientWorld) -> bool {
        world
            .group()
            .is_some_and(|g| g.members.iter().any(|n| n.eq_ignore_ascii_case(&self.name)))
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
                    attempts: 0,
                    next: None,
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
                    .all(|p| p.joined(world) || p.attempts == ATTEMPTS && p.next.is_none()))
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
                for p in &mut self.0 {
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
            let automatic = setup && !p.requested;
            if automatic {
                // Never spend a required person's invitations before they appear.
                let absent_until = *p
                    .absent_until
                    .get_or_insert(now + INTERVAL * u32::from(ATTEMPTS));
                if !p.essential && now >= absent_until && !unique_player(world, &p.name) {
                    p.attempts = ATTEMPTS;
                    p.next = None;
                    continue;
                }
                if p.next.is_some_and(|at| now < at) {
                    continue;
                }
                if p.attempts == ATTEMPTS {
                    p.next = None;
                    continue;
                }
            } else if !p.requested || !setup && !world.leads_group() {
                continue;
            }
            // An absent person gets the same three opportunities without
            // targeting an unseen or ambiguous player. Give each offer
            // its full interval to be answered, including the last.
            if let Some(actor) = world.group_member(&p.name) {
                if world.group().is_some() && !world.leads_group() {
                    continue;
                }
                let invite = SocialAction::GroupInvite {
                    spawn_id: actor.state.spawn_id,
                    revision: actor.revision,
                };
                let Ok(command) = commands.command(world, CombatRequest::Social(invite)) else {
                    continue;
                };
                if !send(command) {
                    continue;
                }
            } else {
                continue;
            }
            if automatic {
                p.attempts += 1;
                p.next = Some(now + INTERVAL);
            } else {
                p.requested = false;
            }
        }
    }
}
