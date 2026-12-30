//! Snapshot the first failed setup before logout clears the roster and spawns.
//! Only slot numbers and fixed explanations leave this module.
use super::{Group, unique_player};
use crate::{config::Launch, host::Host};
use eq_client_core::{Capability, world::ClientWorld};

pub(crate) struct Setup(usize);

impl Setup {
    pub fn new(launches: &[Launch]) -> Self {
        Self(launches.iter().filter(|l| l.group.is_some()).count())
    }

    pub fn complete(&mut self) {
        self.0 = 0;
    }

    pub fn report<'a>(
        &mut self,
        hosts: impl ExactSizeIterator<Item = &'a Host> + Clone,
        mut line: impl FnMut(usize, &'static str),
    ) {
        if self.0 == 0
            || hosts.len() != 0
                && !hosts
                    .clone()
                    .any(|host| host.setup_snapshot().is_some_and(|(_, _, ended)| ended))
        {
            return;
        }
        // A failed worker launch can leave holes in the numbered slots.
        let mut slots = vec![None; self.0];
        for host in hosts {
            if let Some((group, world, _)) = host.setup_snapshot() {
                slots[host.slot as usize - 1] = Some((group, world));
            }
        }
        for (index, slot) in slots.iter().enumerate() {
            if let Some(reason) = missing(*slot, &slots) {
                line(index + 1, reason);
            }
        }
        self.complete();
    }
}

type View<'a> = (&'a Group, &'a ClientWorld);

fn missing(slot: Option<View<'_>>, slots: &[Option<View<'_>>]) -> Option<&'static str> {
    let Some((group, world)) = slot.filter(|(_, w)| w.connected() && w.session_id().is_some())
    else {
        return Some("not logged in to the world");
    };
    if !world.in_world() {
        return Some("dead or changing zones");
    }
    if !world.can(Capability::Grouping) {
        return Some("grouping unavailable");
    }
    if !group.admitted(world) {
        return Some("logged in as a different character");
    }
    if let Some(index) = group.people.missing(world) {
        return Some(match index {
            1 => "essential person 1 missing from group or not uniquely visible",
            2 => "essential person 2 missing from group or not uniquely visible",
            _ => "essential person 3 missing from group or not uniquely visible",
        });
    }
    let leader = group.me == group.leader;
    if let Some(roster) = world.group() {
        if !roster
            .leader
            .as_ref()
            .is_some_and(|name| name.eq_ignore_ascii_case(&group.leader))
        {
            return Some("expected leader not confirmed");
        }
        if group.people.is_empty()
            && roster.members.iter().any(|name| {
                !group
                    .peers
                    .iter()
                    .any(|peer| name.eq_ignore_ascii_case(peer))
            })
        {
            return Some(if world.group_place(4).is_some() {
                "group full with unexpected members"
            } else {
                "unexpected group members"
            });
        }
    }
    // Report the absent peer once, even if several joined players cannot see it.
    for &(other, view) in slots.iter().flatten() {
        if group.me == other.me || !other.admitted(view) {
            continue;
        }
        let owns = other.me == other.leader;
        if !owns
            && !view.group().is_some_and(|r| {
                r.leader
                    .as_ref()
                    .is_some_and(|n| n.eq_ignore_ascii_case(&other.leader))
            })
        {
            continue;
        }
        let listed = view
            .group()
            .is_some_and(|r| r.members.iter().any(|n| n.eq_ignore_ascii_case(&group.me)));
        if !listed && view.group_place(4).is_some() {
            return Some("group full");
        }
        if !unique_player(view, &group.me) {
            return Some("not in this zone or not uniquely visible");
        }
        if !listed
            && owns
            && group.accepted.is_none()
            && other
                .peers
                .iter()
                .zip(&other.offers)
                .any(|(peer, offers)| peer == &group.me && offers.attempts > 0)
        {
            return Some("invitation queued without observed acceptance");
        }
        if !listed && world.group().is_some() {
            return Some("roster not confirmed by all slots");
        }
    }
    if !leader && !unique_player(world, &group.leader) {
        return Some("leader not in this zone or not uniquely visible");
    }
    if !leader && world.group().is_none() {
        return Some(if group.accepted.is_some() {
            "acceptance queued without roster confirmation"
        } else if world
            .group_invitation()
            .is_some_and(|name| name.eq_ignore_ascii_case(&group.leader))
        {
            "leader invitation waiting for acceptance"
        } else {
            "no pending invitation from leader"
        });
    }
    None
}
