//! The player's moves between and within zones as the world keeps them:
//! the transfer the server offered, its last placement in the same zone,
//! and the pad crossings the client made itself. [`Transfers`] owns them.
use crate::{LocalPadCrossing, SameZoneRelocation, ZoneOffer, ZoneRejection};

/// What the world keeps of the admission's transfers and placements.
#[derive(Default)]
pub(super) struct Transfers {
    /// The transfer the server offered, until the next admission or its
    /// refusal.
    offer: Option<ZoneOffer>,
    offer_revision: u64,
    refused_crossing: Option<(u16, ZoneRejection)>,
    /// The server's last placement in the same zone, counted.
    relocation: Option<(u64, SameZoneRelocation)>,
    /// The last pad the client crossed by itself.
    last_pad: Option<LocalPadCrossing>,
    /// The crossing whose completion is still awaited.
    pending_pad: Option<LocalPadCrossing>,
}

impl Transfers {
    /// The transfer the server offered.
    pub(super) const fn offer(&self) -> Option<&ZoneOffer> {
        self.offer.as_ref()
    }

    /// Whether an offered transfer waits for its admission.
    pub(super) const fn pending(&self) -> bool {
        self.offer.is_some()
    }

    /// The server offered a transfer.
    pub(super) fn offered(&mut self, offer: &ZoneOffer) {
        self.offer_revision = self.offer_revision.saturating_add(1);
        self.refused_crossing = None;
        self.offer = Some(offer.clone());
    }

    /// Both the offer and its answer can arrive between two steps of a walk.
    pub(super) fn refused(&mut self, reason: ZoneRejection) {
        if let Some(offer) = self.offer.take()
            && !offer.solicited
            && !offer.to_bind
        {
            self.refused_crossing = Some((offer.zone_id, reason));
        }
    }

    pub(super) fn refused_crossing(&self) -> Option<(u64, u16, ZoneRejection)> {
        self.refused_crossing
            .map(|(zone, reason)| (self.offer_revision, zone, reason))
    }

    /// The session ended.
    pub(super) fn withdraw_offer(&mut self) {
        self.offer = None;
        self.refused_crossing = None;
    }

    /// The server's last placement in the same zone, with its count.
    pub(super) const fn relocation(&self) -> Option<(u64, SameZoneRelocation)> {
        self.relocation
    }

    /// The server placed the player in the same zone: each counts one more.
    pub(super) fn relocated(&mut self, relocation: SameZoneRelocation) {
        let revision = self
            .relocation
            .map_or(1, |(revision, _)| revision.saturating_add(1));
        self.relocation = Some((revision, relocation));
    }

    /// The last pad the client crossed by itself.
    pub(super) const fn last_pad(&self) -> Option<LocalPadCrossing> {
        self.last_pad
    }

    /// Whether a crossing is no newer than the last one of its session.
    pub(super) fn pad_is_stale(&self, crossing: LocalPadCrossing) -> bool {
        self.last_pad.is_some_and(|last| {
            last.session_id == crossing.session_id && last.revision >= crossing.revision
        })
    }

    /// The client crossed a pad, and awaits its completion.
    pub(super) const fn pad_crossed(&mut self, crossing: LocalPadCrossing) {
        self.last_pad = Some(crossing);
        self.pending_pad = Some(crossing);
    }

    /// Whether exactly this crossing awaits its completion.
    pub(super) fn pad_awaits(&self, crossing: LocalPadCrossing) -> bool {
        self.pending_pad == Some(crossing)
    }

    /// Whether the crossing of this session and revision awaits its
    /// completion.
    pub(super) fn pad_awaits_revision(&self, session_id: u64, revision: u64) -> bool {
        self.pending_pad
            .is_some_and(|pad| pad.session_id == session_id && pad.revision == revision)
    }

    /// The awaited crossing completed, or the server placed the player.
    pub(super) const fn pad_settled(&mut self) {
        self.pending_pad = None;
    }

    /// The admission ended, and its transfers and placements with it.
    pub(super) fn forget(&mut self) {
        *self = Self::default();
    }
}
