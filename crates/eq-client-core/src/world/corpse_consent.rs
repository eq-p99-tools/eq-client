//! Corpse auto-consent as the world keeps it: what the server's profile
//! said, and what the player asked for since. [`AutoConsent`] owns both.
use crate::corpses::ConsentAudience;

/// What the world keeps of corpse auto-consent, for each audience.
#[derive(Default)]
pub(super) struct AutoConsent {
    /// Last corpse auto-consent settings received from the server.
    reported: [Option<bool>; 3],
    /// Requests sent in the current admission, independent of confirmation.
    requested: [Option<bool>; 3],
}

impl AutoConsent {
    /// The server profile's value, where it was reported.
    pub(super) const fn reported(&self, audience: ConsentAudience) -> Option<bool> {
        self.reported[audience.index()]
    }

    /// The preference last sent on this visit, which carries no server
    /// acknowledgement.
    pub(super) const fn requested(&self, audience: ConsentAudience) -> Option<bool> {
        self.requested[audience.index()]
    }

    /// The server's profile said the settings: what was asked before it is
    /// done with.
    pub(super) const fn report(&mut self, reported: [Option<bool>; 3]) {
        self.reported = reported;
        self.requested = [None; 3];
    }

    /// The player's preference for an audience was sent.
    pub(super) const fn sent(&mut self, audience: ConsentAudience, enabled: bool) {
        self.requested[audience.index()] = Some(enabled);
    }

    /// The character left the world, and its settings with it.
    pub(super) fn forget(&mut self) {
        *self = Self::default();
    }
}
