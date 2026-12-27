//! Camping as the world keeps it: the camp under way, where the next one
//! ends, and how the last one ended. [`Camping`] owns these and follows the
//! session's word on a camp that has not ended; the world itself ends the
//! admission when one has.
use super::Camp;
use crate::{
    CampStatus,
    camp::{CampTo, Completion},
};
use std::time::Instant;

/// What the world keeps of camping.
#[derive(Default)]
pub(super) struct Camping {
    /// The camp under way.
    under_way: Option<Camp>,
    /// Where the camp the player last asked for ends, until the session
    /// says it began, or it ends.
    to: Option<CampTo>,
    // An admission can have more than one local attempt, including a
    // player's own request after a rejected script. Keep the local order.
    attempt: u64,
    refused: Option<u64>,
    /// Where the last camp ended, until a front end takes it: one to the
    /// desktop ends the program.
    camped: Option<CampTo>,
    /// Evidence retained separately from taking the local desktop destination.
    completion: Option<Completion>,
}

impl Camping {
    /// The camp under way.
    pub(super) const fn under_way(&self) -> Option<Camp> {
        self.under_way
    }

    /// The player asked the session to camp, ending there.
    pub(super) const fn ask(&mut self, to: CampTo) {
        self.attempt = self.attempt.saturating_add(1);
        self.to = Some(to);
    }

    pub(super) const fn attempts(&self) -> (u64, Option<u64>) {
        (self.attempt, self.refused)
    }

    /// The local command can precede the worker's first status.
    pub(super) const fn requested(&self) -> bool {
        self.to.is_some() || self.under_way.is_some()
    }

    /// Where a camp ends now: the camp under way keeps where it ends; one
    /// the session only now says began ends where the player last asked.
    pub(super) fn destination(&self) -> CampTo {
        self.under_way
            .map_or(self.to.unwrap_or_default(), |camp| camp.to)
    }

    /// Whether the player camped to the desktop, once.
    pub(super) fn take_leaving(&mut self) -> bool {
        self.camped.take() == Some(CampTo::Desktop)
    }

    /// Whether the player camped to the desktop and the program is to end.
    pub(super) fn leaving(&self) -> bool {
        self.camped == Some(CampTo::Desktop)
    }

    /// The last completed camp's scope and evidence.
    pub(super) const fn completion(&self) -> Option<Completion> {
        self.completion
    }

    /// A camp ended: where it ended waits for a front end, with its
    /// evidence.
    pub(super) const fn completed(&mut self, completion: Completion) {
        self.camped = Some(completion.destination);
        self.completion = Some(completion);
    }

    /// A reset other than the player's death ends the camp under way, and
    /// the next camp ends where it asks.
    pub(super) fn interrupt(&mut self) {
        self.under_way = None;
        self.to = None;
    }

    /// A new admission forgets how the last camp ended.
    pub(super) const fn forget_completion(&mut self) {
        self.completion = None;
    }

    /// Camping began, went on, or stopped short of its end.
    pub(super) fn apply(&mut self, status: &CampStatus, now: Instant) {
        if self.requested()
            && matches!(
                status,
                CampStatus::Abandoned { .. } | CampStatus::Rejected(_)
            )
        {
            self.refused = Some(self.attempt);
        }
        let to = self.destination();
        if matches!(status, CampStatus::Preparing | CampStatus::LoggingOut) {
            self.completion = None;
        }
        self.under_way = match status {
            CampStatus::Preparing => Some(Camp {
                since: now,
                logging_out: false,
                to,
            }),
            // The countdown is the camp going on as it was.
            CampStatus::Countdown { .. } => self.under_way,
            CampStatus::LoggingOut => Some(Camp {
                since: self.under_way.map_or(now, |camp| camp.since),
                logging_out: true,
                to,
            }),
            CampStatus::Abandoned { .. }
            | CampStatus::Rejected(_)
            | CampStatus::Camped
            | CampStatus::ClosedWithoutReply
            | CampStatus::ServerClosedWithoutReply => None,
        };
        if self.under_way.is_none() {
            // Abandoned or refused: the next camp ends where it asks.
            self.to = None;
        }
    }
}
