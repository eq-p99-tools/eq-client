//! The player's own death as the world keeps it: whether the admission
//! established it and how, the HP at which the server takes them as dead,
//! and a bleed-out not yet reported. [`Dying`] owns them.
use crate::Death;
use std::time::Instant;

/// Own lifecycle knowledge; bind-only knowledge never manufactures packet details.
enum OwnDeath {
    Reported { details: Death, since: Instant },
    BindTransfer { since: Instant },
}

/// What the world keeps of the player's own death in an admission.
#[derive(Default)]
pub(super) struct Dying {
    death: Option<OwnDeath>,
    /// The HP at or below which the server takes the player as dead, where
    /// it leaves that death to the client's own report; the session names
    /// it only where it can count what the player's items add.
    threshold: Option<i32>,
    /// The player's HP, with what their items add, when the server's last
    /// report said they bled out, until a front end reports it.
    bled_out: Option<i64>,
}

impl Dying {
    /// Whether the session established death, from a death event or a
    /// death-only bind transfer.
    pub(super) const fn dead(&self) -> bool {
        self.death.is_some()
    }

    /// Details supplied by a death event. A death-only bind transfer
    /// supplies lifecycle knowledge without details.
    pub(super) const fn details(&self) -> Option<&Death> {
        match self.death.as_ref() {
            Some(OwnDeath::Reported { details, .. }) => Some(details),
            _ => None,
        }
    }

    /// When this admission first established own death.
    pub(super) const fn since(&self) -> Option<Instant> {
        match self.death {
            Some(OwnDeath::Reported { since, .. } | OwnDeath::BindTransfer { since }) => {
                Some(since)
            }
            None => None,
        }
    }

    /// The HP a bleed-out not yet reported was seen at.
    pub(super) const fn bled_out(&self) -> Option<i64> {
        self.bled_out
    }

    /// The HP a bleed-out was seen at, once.
    pub(super) const fn take_bled_out(&mut self) -> Option<i64> {
        self.bled_out.take()
    }

    /// The session named the HP at or below which the player is dead.
    pub(super) const fn threshold(&mut self, threshold: i32) {
        self.threshold = Some(threshold);
    }

    /// A death event named the player: it keeps the time an earlier word of
    /// this death gave, and no bleed-out is left to report.
    pub(super) fn reported(&mut self, details: &Death, now: Instant) {
        self.death = Some(OwnDeath::Reported {
            details: details.clone(),
            since: self.since().unwrap_or(now),
        });
        self.bled_out = None;
    }

    /// A death-only bind transfer established the death.
    pub(super) fn bind_transfer(&mut self, now: Instant) {
        self.death = Some(OwnDeath::BindTransfer { since: now });
        self.bled_out = None;
    }

    /// The server reported the player's HP, counted with what their items
    /// add: they bled out when it is at or below the threshold named, the
    /// session takes the client's word for it (`reports`), and no death was
    /// named for them.
    pub(super) fn hp_reported(&mut self, current: Option<i64>, reports: bool) {
        self.bled_out = current.filter(|current| {
            !self.dead()
                && reports
                && self
                    .threshold
                    .is_some_and(|threshold| *current <= i64::from(threshold))
        });
    }

    /// The character left the world, and its death with it.
    pub(super) fn forget(&mut self) {
        *self = Self::default();
    }
}
