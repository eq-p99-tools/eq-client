//! The player's spellbook as the world keeps it: the book, the change in
//! flight with the worker's last word on it, and the memorization gauge.
//! [`Spellbook`] owns them.
use crate::{BookActionStatus, SpellBook, SpellUpdate};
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
        self.action = None;
        self.memorization = None;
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
