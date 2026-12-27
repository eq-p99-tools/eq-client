//! An item-list question belongs to one zone admission and one dialog.
//! The session owns the challenge and decides when a check is complete.
use super::{Changes, ClientWorld, Ignored, Notice};
use crate::{Capability, ClientCommand, outbox::Sender};
use eq_network_game::item_list::{ItemListCommand, ItemListEvent};
use eq_network_game::stamp::Admitted;

/// A question still waiting for the player.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct ItemListPrompt {
    /// The admission in which the question arrived.
    pub session_id: u64,
    /// The session's identity for this question.
    pub prompt_id: u64,
    /// Which controls and instructions to show.
    pub kind: ItemListKind,
}

/// How the player can answer an item-list question.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum ItemListKind {
    /// Ask whether to join this list.
    Join {
        /// The count sent by the zone.
        players: u32,
    },
    /// Ask whether the player is still here.
    Check {
        /// When present the player must type the number before pressing OK.
        number: Option<u32>,
    },
}

#[derive(Default)]
pub(super) struct ItemLists {
    join: Option<ItemListPrompt>,
    check: Option<ItemListPrompt>,
    submitted: Option<u64>,
    last_confirmation: Option<u64>,
}

impl ItemLists {
    fn finish(&mut self, id: u64) {
        if self.submitted == Some(id) {
            self.submitted = None;
        }
        for slot in [&mut self.check, &mut self.join] {
            if slot.is_some_and(|p| p.prompt_id == id) {
                *slot = None;
            }
        }
    }

    fn show(&mut self, prompt: ItemListPrompt) {
        let previous = match prompt.kind {
            ItemListKind::Join { .. } => self.join.replace(prompt),
            ItemListKind::Check { .. } => self.check.replace(prompt),
        };
        if previous.is_some_and(|p| self.submitted == Some(p.prompt_id)) {
            self.submitted = None;
        }
    }
}

impl ClientWorld {
    /// Whether the zone takes the list command instead of the chat server.
    #[must_use]
    pub fn uses_item_lists(&self) -> bool {
        self.rules().is_some_and(|rules| rules.item_lists.value)
    }

    /// A presence check takes priority over a request to join.
    #[must_use]
    pub fn item_list_prompt(&self) -> Option<ItemListPrompt> {
        let lists = &self.item_lists;
        if !self.in_world() || lists.submitted.is_some() {
            return None;
        }
        lists.check.or(lists.join)
    }

    /// Submit a click only if the player can still see this question.
    ///
    /// # Errors
    /// Returns the reason a click could not be submitted. A busy queue
    /// leaves the question available for another click.
    pub fn answer_item_list(
        &mut self,
        prompt: ItemListPrompt,
        accepted: bool,
        outbox: &dyn Sender,
    ) -> Result<(), String> {
        if self.item_list_prompt() != Some(prompt) {
            return Err("That list question has changed.".into());
        }
        let prompt_id = prompt.prompt_id;
        let command = match prompt.kind {
            ItemListKind::Join { .. } => ItemListCommand::Join {
                prompt_id,
                accept: accepted,
            },
            ItemListKind::Check { .. } if accepted => ItemListCommand::Confirm { prompt_id },
            ItemListKind::Check { .. } => return Err("Use OK to confirm you are here.".into()),
        };
        let stamp = outbox.stamp_now(self).map_err(|error| error.to_string())?;
        outbox
            .deliver(self, ClientCommand::ItemList(stamp.on(command)))
            .map_err(|error| error.to_string())?;
        self.item_lists.submitted = Some(prompt_id);
        Ok(())
    }

    pub(super) fn item_list_event(&mut self, answer: &Admitted<ItemListEvent>, news: &mut Changes) {
        let Some(event) = self.admitted(answer, news) else {
            return;
        };
        if !self.in_world() || !self.uses_item_lists() || !self.can(Capability::ItemLists) {
            news.ignore(Ignored::Unexpected);
            return;
        }
        let lists = &mut self.item_lists;
        let show = |id, kind| ItemListPrompt {
            session_id: answer.session_id,
            prompt_id: id,
            kind,
        };
        match event {
            ItemListEvent::Population { prompt_id, players } => {
                lists.show(show(*prompt_id, ItemListKind::Join { players: *players }));
            }
            ItemListEvent::Check { prompt_id, number } => {
                lists.show(show(*prompt_id, ItemListKind::Check { number: *number }));
            }
            ItemListEvent::Resolved { prompt_id } => lists.finish(*prompt_id),
            ItemListEvent::Confirmed { prompt_id } => {
                // An immediate confirmation can replace an older, missed check
                // without ever showing its own dialog. Join offers are separate.
                if lists
                    .last_confirmation
                    .is_some_and(|last| last >= *prompt_id)
                    || lists
                        .check
                        .is_some_and(|check| check.prompt_id > *prompt_id)
                {
                    return;
                }
                if let Some(check) = lists.check {
                    lists.finish(check.prompt_id);
                }
                lists.last_confirmation = Some(*prompt_id);
                news.notices.push(Notice::ItemList(
                    "The client automatically answered the list presence check.".into(),
                ));
            }
            ItemListEvent::Removed { prompt_id } => {
                if lists
                    .check
                    .is_some_and(|check| check.prompt_id == *prompt_id)
                {
                    lists.finish(*prompt_id);
                    news.notices.push(Notice::ItemList(
                        "You did not respond in time and have been removed from the list.".into(),
                    ));
                }
            }
            ItemListEvent::Refused { prompt_id, reason } => {
                if lists.submitted == *prompt_id {
                    lists.submitted = None;
                }
                news.notices.push(Notice::ItemList(reason.clone()));
            }
        }
    }
}
