//! One opt-in group per launch. The runner owns invitations until every
//! slot sees the requested roster. Policy replies cannot change that roster.
pub(crate) mod diagnostics;
mod people;
pub(crate) use people::People;

use eq_client_agent::{AgentController, CommandContext, SocialAction};
use eq_client_core::{
    Capability, ClientCommand, WorldEvent, WorldUpdate, group::GroupUpdate, outbox::Sender,
    world::ClientWorld,
};

pub(crate) struct Group {
    pub(crate) agents: Vec<String>,
    pub(crate) people: People,
    me: String,
    leader: String,
    peers: Vec<String>,
    offers: Vec<people::Offers>,
    accepted: Option<u64>,
}

impl Group {
    /// Configuration has already checked names, uniqueness and the six slots.
    pub fn new(slot: u32, characters: &[String], external: Option<&str>) -> Self {
        let me = characters[slot as usize - 1].clone();
        let leader = external.unwrap_or(&characters[0]).to_owned();
        let peers: Vec<_> = characters
            .iter()
            .filter(|name| **name != me)
            .cloned()
            .chain(external.map(str::to_owned))
            .collect();
        Self {
            agents: characters.to_vec(),
            people: People::default(),
            me,
            leader,
            offers: vec![people::Offers::default(); peers.len()],
            peers,
            accepted: None,
        }
    }

    pub(crate) fn admitted(&self, world: &ClientWorld) -> bool {
        world.in_world()
            && world.can(Capability::Grouping)
            && world
                .player()
                .is_some_and(|p| p.name.eq_ignore_ascii_case(&self.me))
    }

    /// Neither a submitted invite nor a follow receipt proves membership.
    pub fn ready(&self, world: &ClientWorld) -> bool {
        self.admitted(world)
            && world.group().is_some_and(|group| {
                group
                    .leader
                    .as_ref()
                    .is_some_and(|name| name.eq_ignore_ascii_case(&self.leader))
                    && (!self.people.is_empty() || group.members.len() == self.peers.len())
                    && self.people.ready(world, self.me == self.leader)
                    && self
                        .peers
                        .iter()
                        .all(|peer| people::listed(world, peer) && unique_player(world, peer))
            })
    }

    pub(crate) fn reset_admission(&mut self) {
        // Invitation IDs are local to the worker's current admission.
        self.accepted = None;
    }

    pub(crate) fn observe(&mut self, slot: u32, world: &ClientWorld, update: &WorldUpdate) {
        if self.me == self.leader {
            self.people.observe(world, update, true);
            if let WorldUpdate::Game(WorldEvent::Group(event)) = update {
                for (index, (peer, offers)) in self.peers.iter().zip(&mut self.offers).enumerate() {
                    offers.observe(world, event, peer, people::Invitee::Slot(index + 2));
                }
            }
        } else if let WorldUpdate::Game(WorldEvent::Group(GroupUpdate::Following { inviter })) =
            update
            && inviter.eq_ignore_ascii_case(&self.leader)
        {
            let leader = if self.agents[0] == self.leader {
                "slot 1"
            } else {
                "external leader"
            };
            eprintln!("slot {slot} accepted invitation from {leader}");
        }
    }

    pub fn step(
        &mut self,
        world: &ClientWorld,
        agent: &mut AgentController,
        sender: &dyn Sender,
        commands: CommandContext,
        mut send: impl FnMut(ClientCommand) -> bool,
    ) {
        if !self.admitted(world) {
            return;
        }
        let leading = self.me == self.leader;
        if let Some(inviter) = world.group_invitation() {
            let Some(id) = world.group_invitation_id() else {
                return;
            };
            let invitation_id = id.get();
            if leading || !inviter.eq_ignore_ascii_case(&self.leader) {
                // Only one invitation can wait. The ordinary response lane
                // blocks repeats even on timeout, until the worker declines
                // the offer or a different invitation takes its place.
                let action = SocialAction::GroupDecline { invitation_id };
                let _ = agent.setup_group(world, sender, commands, action);
            } else if self.accepted != Some(invitation_id) && world.group().is_none() {
                let action = SocialAction::GroupAccept { invitation_id };
                if agent.setup_group(world, sender, commands, action).is_ok() {
                    self.accepted = Some(invitation_id);
                }
            }
            return;
        }
        if !leading
            || world.group().is_some_and(|group| {
                !world.leads_group()
                    || self.people.is_empty()
                        && group.members.iter().any(|name| {
                            !self
                                .peers
                                .iter()
                                .any(|peer| name.eq_ignore_ascii_case(peer))
                        })
            })
        {
            return;
        }
        for (peer, offers) in self.peers.iter().zip(&mut self.offers) {
            if !people::listed(world, peer) {
                offers.step(world, commands, peer, &mut send);
            }
        }
    }
}

fn unique_player(world: &ClientWorld, name: &str) -> bool {
    let mut actors = world.spawns().values().filter(|spawn| {
        spawn.state.kind == eq_client_core::SpawnKind::Player
            && spawn.state.name.eq_ignore_ascii_case(name)
    });
    actors.next().is_some() && actors.next().is_none()
}
