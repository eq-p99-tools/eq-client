//! The player's spellbook as the world keeps it: the book, the change in
//! flight with the worker's last word on it, and the memorization gauge.
//! [`Spellbook`] owns them.
use super::ClientWorld;
use crate::{
    BookActionStatus, Capability, ClientCommand, PostureState, SpellBook, SpellUpdate,
    SpellbookCommand,
    outbox::{Refusal, Sender},
    stamp::Stamp,
};
use eq_network_game::spells::MemorizationProgress;

/// What the world keeps of the character's spellbook.
#[derive(Default)]
pub(super) struct Spellbook {
    book: Option<SpellBook>,
    /// The spellbook change's latest worker status, until a reset.
    action: Option<BookActionStatus>,
    /// Counts the session's spellbook replies, so that two alike still
    /// differ; it goes on across sessions.
    action_revision: u64,
    memorization: Option<MemorizationProgress>,
    meditation: Meditation,
    meditation_id: u64,
}

impl Spellbook {
    /// The player's spellbook.
    pub(super) const fn book(&self) -> Option<&SpellBook> {
        self.book.as_ref()
    }

    /// The last worker status of the change in flight.
    pub(super) const fn action(&self) -> Option<&BookActionStatus> {
        self.action.as_ref()
    }

    /// The count of the session's spellbook replies.
    pub(super) const fn action_revision(&self) -> u64 {
        self.action_revision
    }

    /// The worker's memorization gauge.
    pub(super) const fn memorization(&self) -> Option<&MemorizationProgress> {
        self.memorization.as_ref()
    }

    /// The server sent the book.
    pub(super) fn received(&mut self, book: &SpellBook) {
        self.book = Some(book.clone());
    }

    /// A spell notice changes the book, where there is one.
    pub(super) fn apply(&mut self, update: &SpellUpdate) {
        if let Some(book) = self.book.as_mut() {
            book.apply(update);
        }
    }

    /// The session's word on the change in flight: its gauge is done with,
    /// and the reply is counted.
    pub(super) fn action_news(&mut self, status: &BookActionStatus) {
        self.memorization = None;
        self.action = Some(status.clone());
        self.action_revision = self.action_revision.wrapping_add(1);
    }

    /// The worker said how far the memorization is, or that none runs.
    pub(super) const fn memorizing(&mut self, progress: Option<MemorizationProgress>) {
        self.memorization = progress;
    }

    /// The change in flight is dropped, with its gauge.
    pub(super) fn drop_action(&mut self) {
        self.meditation = Meditation::Up;
        self.action = None;
        self.memorization = None;
    }

    /// The book closes while the session cannot accept a stop. A new
    /// admission clears this state and sends its own stop. Only a refusal
    /// brings this same admission back to accept the delayed release.
    pub(super) fn suspend_for_transfer(&mut self) {
        let stop = !matches!(self.meditation, Meditation::Up);
        self.drop_action();
        if stop {
            self.meditation = Meditation::StopOnReturn;
        }
    }

    /// The book is the character's, and goes with it.
    pub(super) fn forget_book(&mut self) {
        self.book = None;
    }

    /// A new session keeps only the count of replies, so nothing drawn for
    /// the old session matches the new one's.
    pub(super) fn restarted(&self) -> Self {
        Self {
            action_revision: self.action_revision,
            ..Self::default()
        }
    }
}

/// Local button intent, never an assertion about mana or a server reply.
/// A stop gets its stamp once the admission can take it. A full local
/// queue keeps the same stamp for the next attempt.
#[derive(Default)]
enum Meditation {
    #[default]
    Up,
    Down {
        reported: bool,
    },
    StopOnReturn,
    Releasing(Stamp),
}

impl Spellbook {
    pub(super) fn reported(&mut self, id: Option<u64>, enabled: bool) {
        // A session stop belongs to the press already reported, never a
        // later one just sent from the book.
        if let Meditation::Down { reported } = &mut self.meditation {
            if enabled && id == Some(self.meditation_id) {
                *reported = true;
            } else if !enabled && id.is_none() && *reported {
                self.meditation = Meditation::Up;
            }
        }
    }

    pub(super) fn refused(&mut self, id: u64, enabled: bool) -> bool {
        if id != self.meditation_id {
            return false;
        }
        if enabled {
            self.meditation = Meditation::Up;
        }
        true
    }
}

impl ClientWorld {
    /// Whether this admission offers the spellbook's Meditate button.
    #[must_use]
    pub fn offers_meditation(&self) -> bool {
        self.in_world()
            && self.can(Capability::Meditation)
            && self
                .rules()
                .is_some_and(|rules| rules.report_meditation.value)
    }

    /// Applies a book frame, returning the button's pressed state. Only
    /// a seated player can start. Standing releases it even while reading
    /// standing, and closing the book never leaves a press for the next one.
    ///
    /// # Errors
    /// The line to show when a press needs a seat.
    pub fn meditate(
        &mut self,
        open: bool,
        clicked: bool,
        outbox: &dyn Sender,
    ) -> Result<bool, &'static str> {
        if self.pending_transfer().is_some() {
            return Ok(false);
        }
        if !self.offers_meditation() {
            self.spellbook.meditation = Meditation::Up;
            return Ok(false);
        }
        let available = open && self.camp().is_none();
        let sitting =
            self.player().and_then(|p| self.posture(p.spawn_id)) == Some(PostureState::Sitting);
        if matches!(self.spellbook.meditation, Meditation::StopOnReturn)
            || (matches!(self.spellbook.meditation, Meditation::Down { .. })
                && (!available || !sitting || clicked))
        {
            self.spellbook.meditation_id = self.spellbook.meditation_id.wrapping_add(1);
            self.spellbook.meditation = outbox
                .peek(self)
                .map_or(Meditation::Up, Meditation::Releasing);
        } else if clicked && available {
            if !sitting {
                return Err("You must be sitting to meditate.");
            }
            if matches!(self.spellbook.meditation, Meditation::Up) {
                let request_id = self.spellbook.meditation_id.wrapping_add(1);
                if outbox
                    .post(self, |stamp| report(stamp, request_id, true))
                    .is_ok()
                {
                    self.spellbook.meditation_id = request_id;
                    self.spellbook.meditation = Meditation::Down { reported: false };
                }
            }
        }
        if let Meditation::Releasing(stamp) = self.spellbook.meditation
            && outbox.deliver(self, report(stamp, self.spellbook.meditation_id, false))
                != Err(Refusal::Busy)
        {
            self.spellbook.meditation = Meditation::Up;
        }
        Ok(matches!(self.spellbook.meditation, Meditation::Down { .. }))
    }
}

fn report(stamp: Stamp, request_id: u64, enabled: bool) -> ClientCommand {
    ClientCommand::Spellbook(stamp.on(SpellbookCommand::Meditate {
        request_id,
        enabled,
    }))
}
