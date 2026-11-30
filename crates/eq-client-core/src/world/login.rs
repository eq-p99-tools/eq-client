//! The way into the world as the world keeps it: the login server's
//! worlds, the world server's characters, and its answers to a character
//! or a name the player asked for. [`Login`] owns them.
use super::{CharacterList, Creation, NameSuggestion, ServerList};
use crate::{
    CharacterChoice,
    creation::CreationOutcome,
    servers::{ServerChoice, ServerRefusal},
};

/// What the world keeps of the lists before a character enters it.
#[derive(Default)]
pub(super) struct Login {
    /// The login server's worlds, until the chosen world lists characters.
    servers: Option<ServerList>,
    /// The characters the world server offered, until one enters the world.
    characters: Option<CharacterList>,
    /// The world's answers to the player's character creations, counted, and
    /// the last of them.
    creation: Option<Creation>,
    /// The last name the world suggested.
    name_suggestion: Option<NameSuggestion>,
}

impl Login {
    /// The worlds the login server listed.
    pub(super) const fn servers(&self) -> Option<&ServerList> {
        self.servers.as_ref()
    }

    /// The characters the world server offered.
    pub(super) const fn characters(&self) -> Option<&CharacterList> {
        self.characters.as_ref()
    }

    /// The world's last answer to a character the player asked for.
    pub(super) const fn creation(&self) -> Option<&Creation> {
        self.creation.as_ref()
    }

    /// The last name the world suggested.
    pub(super) const fn name_suggestion(&self) -> Option<&NameSuggestion> {
        self.name_suggestion.as_ref()
    }

    /// The player asked to play on a world of the list, by its place; the
    /// list waits for the login server's answer.
    pub(super) fn ask_server(&mut self, index: usize) {
        if let Some(list) = self.servers.as_mut() {
            list.asked = Some(index);
            list.refused = None;
        }
    }

    /// The login server listed these worlds for the player to choose from.
    pub(super) fn servers_offered(&mut self, selection_id: u64, servers: &[ServerChoice]) {
        self.servers = Some(ServerList {
            selection_id,
            servers: servers.to_vec(),
            asked: None,
            refused: None,
        });
    }

    /// The login server refused the world chosen from its list, which stays
    /// up for another choice. Whether the refusal was for the list that is
    /// up: one for an older list changes nothing.
    pub(super) fn server_refused(&mut self, selection_id: u64, refusal: &ServerRefusal) -> bool {
        match self.servers.as_mut() {
            Some(list) if list.selection_id == selection_id => {
                list.asked = None;
                list.refused = Some(refusal.clone());
                true
            }
            _ => false,
        }
    }

    /// The world server offered these characters to play: the login
    /// server's list is done with. Whether the offer was taken: one of no
    /// connection, or no newer than the list that is up, changes nothing.
    pub(super) fn characters_offered(
        &mut self,
        (connection_id, selection_id): (u64, u64),
        characters: &[CharacterChoice],
        (creation, deletion): (
            Option<crate::creation::Rules>,
            Option<crate::deletion::Rules>,
        ),
    ) -> bool {
        if connection_id == 0
            || self.characters.as_ref().is_some_and(|list| {
                connection_id < list.connection_id
                    || (connection_id == list.connection_id && selection_id <= list.selection_id)
            })
        {
            return false;
        }
        self.servers = None;
        self.characters = Some(CharacterList {
            connection_id,
            selection_id,
            characters: characters.to_vec(),
            creation,
            deletion,
        });
        true
    }

    /// The world answered a character the player asked for.
    pub(super) fn created(&mut self, name: &str, outcome: CreationOutcome) {
        let count = self.creation.as_ref().map_or(0, |last| last.count) + 1;
        self.creation = Some(Creation {
            count,
            name: name.to_owned(),
            outcome,
        });
    }

    /// The world suggested a name for a request.
    pub(super) fn suggested(&mut self, selection_id: u64, request_id: u64, name: Option<String>) {
        self.name_suggestion = Some(NameSuggestion {
            selection_id,
            request_id,
            name,
        });
    }

    /// A character entered the world: its list is done with.
    pub(super) fn forget_characters(&mut self) {
        self.characters = None;
    }

    /// The session ended: both lists are done with.
    pub(super) fn forget_lists(&mut self) {
        self.servers = None;
        self.characters = None;
    }
}
