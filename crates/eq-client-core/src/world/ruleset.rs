//! The world's own rules as the world keeps them. They stay with the world
//! across zones and characters, and a new session forgets them.
//! [`Ruleset`] owns them.
use crate::rules::{Expansions, LanguageZeroSelector, SpellScribeSelector, WorldRules};

/// What the world keeps of the world server's rules.
#[derive(Default)]
pub(super) struct Ruleset {
    /// The world's player-versus-player ruleset, by the server's number, as
    /// its rules last said: 0 until they say. The Titanium program keeps it
    /// from its start, whatever zone or character follows (0x4a4cd5).
    pvp: u32,
    /// The received world setting choosing language zero's installed name.
    language_zero_selector: Option<LanguageZeroSelector>,
    /// Whether the world turns on the program's listener garble: Titanium's
    /// log-server word at 16, or `EQMac`'s `gibberish` at the same place
    /// (reads R49-4 (c), R49-4m).
    listener_garble: Option<bool>,
    /// Whether the world turns on its name generator.
    name_generator: Option<bool>,
    /// Whether the world turns the petition window on (Titanium's
    /// log-server byte), for [`eq_network_game::reports::petition_form`].
    petition_window: Option<bool>,
    /// Whether the world allows the tutorial and home buttons on the character list.
    tutorial_way_home: Option<bool>,
    /// The received Titanium utility gate, independent of account role.
    spell_scribe_selector: Option<SpellScribeSelector>,
    /// The world's expansion mask, when it reported one.
    expansions: Option<Expansions>,
}

impl Ruleset {
    /// The player-versus-player ruleset: 0 for none, and until the rules say.
    pub(super) const fn pvp(&self) -> u32 {
        self.pvp
    }

    /// The received language-zero name selector.
    pub(super) const fn language_zero_selector(&self) -> Option<LanguageZeroSelector> {
        self.language_zero_selector
    }

    /// Whether the world turns on the listener garble; false until it says.
    pub(super) fn listener_garble(&self) -> bool {
        self.listener_garble.unwrap_or(false)
    }

    /// Whether the world enables its name generator (unknown means allowed).
    pub(super) const fn name_generator(&self) -> bool {
        !matches!(self.name_generator, Some(false))
    }

    /// Whether the world turns the petition window on, once it said.
    pub(super) const fn petition_window(&self) -> Option<bool> {
        self.petition_window
    }

    pub(super) const fn tutorial_way_home(&self) -> Option<bool> {
        self.tutorial_way_home
    }

    pub(super) const fn spell_scribe_selector(&self) -> Option<SpellScribeSelector> {
        self.spell_scribe_selector
    }

    /// Expansions the world lets this account use; unknown until reported.
    pub(super) const fn expansions(&self) -> Option<Expansions> {
        self.expansions
    }

    /// The world reported its expansion mask.
    pub(super) const fn expansions_reported(&mut self, expansions: Expansions) {
        self.expansions = Some(expansions);
    }

    /// The world said its rules: what it does not say stays as it was.
    /// Whether language zero's name selector changed.
    pub(super) fn apply(&mut self, rules: &WorldRules) -> bool {
        self.pvp = rules.pvp;
        let renamed = rules
            .language_zero_selector
            .is_some_and(|selector| self.language_zero_selector != Some(selector));
        if renamed {
            self.language_zero_selector = rules.language_zero_selector;
        }
        if let Some(enabled) = rules.name_generator {
            self.name_generator = Some(enabled);
        }
        if let Some(on) = rules.tutorial_way_home {
            self.tutorial_way_home = Some(on);
        }
        if let Some(on) = rules.petition_window {
            self.petition_window = Some(on);
        }
        if let Some(selector) = rules.spell_scribe_selector {
            self.spell_scribe_selector = Some(selector);
        }
        if let Some(on) = rules.listener_garble.or(rules.gibberish) {
            self.listener_garble = Some(on);
        }
        renamed
    }
}
