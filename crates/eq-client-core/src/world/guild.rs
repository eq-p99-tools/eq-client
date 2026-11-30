//! The player's guild as the server tells it: its members, kept from the
//! full list the server sends at zone entry and the changes after it, and
//! an invitation waiting for an answer. [`Guild`] owns what the world keeps
//! of guilds and applies their news itself.
use super::{ClientWorld, Reset};
use crate::guild::{GuildMember, GuildUpdate};
use crate::listing::GuildRank;
use std::collections::{BTreeMap, BTreeSet, VecDeque};

/// An invitation into a guild, or to a higher rank in it, that waits for
/// the player's answer.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct GuildInvitation {
    /// Who invites.
    pub inviter: String,
    /// The guild.
    pub guild_id: u32,
    /// The rank offered.
    pub rank: GuildRank,
}

/// What the world keeps of guilds: the names the world lists, the player's
/// own guild's members, its last refusal and the invitations that wait.
#[derive(Default)]
pub(super) struct Guild {
    /// Guild names by number, from the world's guild list.
    names: BTreeMap<u32, String>,
    /// The guild's members, retained across a bound ordinary character transfer.
    members: Option<Vec<GuildMember>>,
    /// Counts the received membership and rank boundaries.
    membership_revision: u64,
    /// The latest refusal's observation counter and its reason.
    refusal: (u64, String),
    /// Members added without a public-note field, until a note or full list arrives.
    unknown_notes: BTreeSet<String>,
    /// Guild invitations waiting for the player's answer, oldest first.
    invitations: VecDeque<GuildInvitation>,
}

impl ClientWorld {
    /// The guild's members as the server last listed them and changed them
    /// since. A bound transfer of the same character keeps this last
    /// received evidence; other admission boundaries require a new list.
    #[must_use]
    pub fn guild_members(&self) -> Option<&[GuildMember]> {
        self.guild.members.as_deref()
    }

    /// A received membership/rank boundary. Confirmation tickets bind to this
    /// revision, so removing and readding the same name invalidates old intent.
    #[must_use]
    pub const fn guild_membership_revision(&self) -> u64 {
        self.guild.membership_revision
    }

    /// The latest admission-checked guild refusal and its observation counter.
    /// A queued request is never evidence that the server accepted it.
    #[must_use]
    pub fn guild_refusal(&self) -> (u64, &str) {
        (self.guild.refusal.0, &self.guild.refusal.1)
    }

    /// A listed member's public note, once a full list or note update supplied
    /// it. An add-member update has no note field; that note remains unknown.
    #[must_use]
    pub fn guild_member_note(&self, name: &str) -> Option<&str> {
        if self.guild.unknown_notes.contains(name) {
            return None;
        }
        self.guild_members()?
            .iter()
            .find(|member| member.name == name)
            .map(|member| member.note.as_str())
    }

    /// Takes the oldest guild invitation not yet answered or asked about.
    pub fn take_guild_invitation(&mut self) -> Option<GuildInvitation> {
        self.guild.invitations.pop_front()
    }

    /// Whether looted coins are shared with the group, once the profile
    /// said.
    #[must_use]
    pub const fn auto_split(&self) -> Option<bool> {
        self.auto_split
    }

    /// The server profile's corpse auto-consent value, where it was reported.
    #[must_use]
    pub const fn corpse_auto_consent(
        &self,
        audience: crate::corpses::ConsentAudience,
    ) -> Option<bool> {
        self.corpse_auto_consent[audience.index()]
    }

    /// The preference last sent on this visit, which carries no server acknowledgement.
    #[must_use]
    pub const fn requested_auto_consent(
        &self,
        audience: crate::corpses::ConsentAudience,
    ) -> Option<bool> {
        self.requested_auto_consent[audience.index()]
    }

    /// `/played`'s fields from the latest Titanium profile, and when the
    /// profile came: the program adds a played minute each minute after it
    /// (0x422526, read R49-8 a).
    #[must_use]
    pub const fn played(&self) -> Option<(crate::played::PlayedTime, std::time::Instant)> {
        self.played
    }
}

/// The listed member of this name.
fn member<'a>(
    members: &'a mut Option<Vec<GuildMember>>,
    name: &str,
) -> Option<&'a mut GuildMember> {
    members
        .as_mut()
        .and_then(|members| members.iter_mut().find(|member| member.name == name))
}

fn membership_boundary(update: &GuildUpdate) -> bool {
    matches!(
        update,
        GuildUpdate::Members(_)
            | GuildUpdate::MemberAdded { .. }
            | GuildUpdate::MemberRemoved { .. }
            | GuildUpdate::MemberRank { .. }
            | GuildUpdate::MemberRenamed { .. }
            | GuildUpdate::Disbanded { .. }
    )
}

fn received_guild(update: &GuildUpdate) -> Option<u32> {
    match update {
        GuildUpdate::MemberLocation { guild_id, .. }
        | GuildUpdate::MemberAdded { guild_id, .. }
        | GuildUpdate::MemberRemoved { guild_id, .. }
        | GuildUpdate::MemberLevel { guild_id, .. }
        | GuildUpdate::MemberNote { guild_id, .. }
        | GuildUpdate::MemberRenamed { guild_id, .. }
        | GuildUpdate::Renamed { guild_id, .. }
        | GuildUpdate::Disbanded { guild_id } => Some(*guild_id),
        GuildUpdate::MemberRank { guild_id, .. } => *guild_id,
        GuildUpdate::Members(_) | GuildUpdate::Invite { .. } => None,
    }
}

impl ClientWorld {
    /// Whether a positively identified character has a session-reported
    /// transfer. Link loss without such a destination clears the list.
    fn guild_transfer_pending(&self) -> bool {
        self.world_name
            .as_ref()
            .is_some_and(|name| !name.is_empty())
            && self.session_id.is_some()
            && self
                .player()
                .and_then(|player| player.listing.guild)
                .is_some()
            && self.pending_transfer.is_some()
    }

    /// Whether the next admission completes that same character's offered
    /// transfer. World changes withdraw roster evidence when their event arrives.
    pub(super) fn guild_follows_transfer(
        &self,
        player: &crate::PlayerState,
        zone_id: u16,
        session_id: u64,
    ) -> bool {
        self.guild_transfer_pending()
            && self.session_id != Some(session_id)
            && self
                .pending_transfer
                .as_ref()
                .is_some_and(|offer| offer.zone_id == zone_id)
            && self.player().is_some_and(|old| {
                old.name == player.name && old.listing.guild == player.listing.guild
            })
    }

    /// Preserves last-received membership during a bound transfer;
    /// invitations remain zone-scoped even when the member list survives.
    pub(super) fn reset_guild(&mut self, reason: Reset) {
        if reason == Reset::Died {
            return;
        }
        let transferring = matches!(
            reason,
            Reset::Zoning { .. }
                | Reset::Lost {
                    ended: false,
                    transferring: true
                }
        );
        if !transferring || !self.guild_transfer_pending() {
            self.guild.forget();
        }
        self.guild.invitations.clear();
    }
}

impl Guild {
    /// Discards roster and invitation evidence at a membership or admission boundary.
    pub(super) fn forget(&mut self) {
        self.membership_revision = self.membership_revision.wrapping_add(1);
        self.members = None;
        self.unknown_notes.clear();
        self.invitations.clear();
    }

    /// An add has no note or flags: retain prior reports for an existing
    /// member and keep a new member's absent note explicitly unknown.
    fn member_added(&mut self, update: &GuildUpdate) {
        let GuildUpdate::MemberAdded {
            name,
            level,
            class,
            rank,
            zone_id,
            last_on,
            ..
        } = update
        else {
            return;
        };
        let Some(members) = &mut self.members else {
            return;
        };
        if let Some(member) = members.iter_mut().find(|member| member.name == *name) {
            member.level = *level;
            member.class = *class;
            member.rank = *rank;
            member.zone_id = *zone_id;
            member.last_on = *last_on;
            return;
        }
        members.push(GuildMember {
            name: name.clone(),
            level: *level,
            class: *class,
            rank: *rank,
            banker: false,
            alt: false,
            last_on: *last_on,
            tribute: crate::guild::GuildTribute {
                on: false,
                total: 0,
                last: 0,
            },
            note: String::new(),
            zone_id: *zone_id,
        });
        self.unknown_notes.insert(name.clone());
    }

    /// Keeps the guild's news. News of a guild that is not the player's is
    /// left out.
    pub(super) fn apply(&mut self, update: &GuildUpdate, player: Option<&crate::PlayerState>) {
        let guild_id = received_guild(update);
        if let (Some(current), Some(received)) =
            (player.and_then(|player| player.listing.guild), guild_id)
            && current != received
        {
            return;
        }
        if membership_boundary(update) {
            self.membership_revision = self.membership_revision.wrapping_add(1);
        }
        match update {
            GuildUpdate::Members(members) => {
                self.members = Some(members.clone());
                self.unknown_notes.clear();
            }
            GuildUpdate::MemberLocation {
                name,
                zone_id,
                last_on,
                ..
            } => {
                if let Some(member) = member(&mut self.members, name) {
                    member.zone_id = *zone_id;
                    member.last_on = *last_on;
                }
            }
            GuildUpdate::MemberAdded { .. } => self.member_added(update),
            GuildUpdate::MemberRemoved { name, .. } => {
                if player.is_some_and(|player| player.name.eq_ignore_ascii_case(name)) {
                    self.forget();
                    return;
                }
                if let Some(members) = &mut self.members {
                    members.retain(|member| member.name != *name);
                }
                self.unknown_notes.remove(name);
            }
            GuildUpdate::MemberLevel { name, level, .. } => {
                if let Some(member) = member(&mut self.members, name) {
                    member.level = *level;
                }
            }
            GuildUpdate::MemberNote { name, note, .. } => {
                if let Some(member) = member(&mut self.members, name) {
                    member.note.clone_from(note);
                    self.unknown_notes.remove(name);
                }
            }
            GuildUpdate::MemberRank {
                name,
                rank,
                banker,
                alt,
                guild_id,
            } => {
                if let Some(member) = member(&mut self.members, name) {
                    member.rank = *rank;
                    member.banker = *banker;
                    // `OP_SetGuildRank` names no guild and sets no alt flag.
                    if guild_id.is_some() {
                        member.alt = *alt;
                    }
                }
            }
            GuildUpdate::MemberRenamed {
                old_name, new_name, ..
            } => {
                if let Some(member) = member(&mut self.members, old_name) {
                    member.name.clone_from(new_name);
                    if self.unknown_notes.remove(old_name) {
                        self.unknown_notes.insert(new_name.clone());
                    }
                }
            }
            GuildUpdate::Renamed { .. } => (),
            GuildUpdate::Disbanded { .. } => self.forget(),
            GuildUpdate::Invite {
                inviter,
                guild_id,
                rank,
            } => {
                self.invitations.push_back(GuildInvitation {
                    inviter: inviter.clone(),
                    guild_id: *guild_id,
                    rank: *rank,
                });
            }
        }
    }

    /// Keeps the world's guild list.
    pub(super) fn named(&mut self, names: &[(u32, String)]) {
        self.names = names.iter().cloned().collect();
    }

    /// A guild's name, by its number in the world's guild list.
    pub(super) fn name(&self, number: u32) -> Option<&str> {
        self.names.get(&number).map(String::as_str)
    }

    /// Counts a refusal the session made, and keeps its reason.
    pub(super) fn refused(&mut self, reason: &str) {
        self.refusal.0 = self.refusal.0.wrapping_add(1);
        reason.clone_into(&mut self.refusal.1);
    }

    /// Takes the member list and its unknown notes out, for an admission
    /// that keeps them through its reset.
    pub(super) fn take_roster(&mut self) -> Option<(Vec<GuildMember>, BTreeSet<String>)> {
        self.members
            .take()
            .map(|members| (members, std::mem::take(&mut self.unknown_notes)))
    }

    /// Puts back the member list an admission kept.
    pub(super) fn restore_roster(
        &mut self,
        (members, notes): (Vec<GuildMember>, BTreeSet<String>),
    ) {
        self.members = Some(members);
        self.unknown_notes = notes;
    }

    /// Whether no added member's note is still unknown.
    #[cfg(test)]
    pub(super) fn knows_every_note(&self) -> bool {
        self.unknown_notes.is_empty()
    }
}
