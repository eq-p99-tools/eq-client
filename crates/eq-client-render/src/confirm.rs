//! The skin's confirmation dialog, asking one Yes-or-No question at a time:
//! a resurrection the server offers first, then a translocate where the
//! installed client asks about one (`translocate`), then a registered Sacrifice
//! question (`sacrifice`), then another player's
//! challenge to a duel (`duel`), since the server waits for their answers,
//! then a question of the client's own before something
//! that cannot be undone, as Ask Before Deleting Spells asks before a spell
//! leaves the book, or before a bug report goes. Whoever asked acts on the
//! answer. Manual item list questions wait behind these and ahead of
//! notices. They never claim the keyboard needed for an answer in chat.
use crate::{
    online::OnlineState,
    outbox::Outbox,
    windows::{Shown, WindowId},
};
use bevy::prelude::*;
use eq_client_core::{
    confirmations::{ConsentId, ConsentKind},
    world::{ClientWorld, ItemChoice, ItemListKind, ItemListPrompt},
};
use std::time::{Duration, Instant};

/// The confirmation dialog's Yes (true) or No (false).
#[derive(Component, Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct AnswerButton(pub(crate) bool);

/// The confirmation dialog's Ok for a notice or a presence check.
#[derive(Component, Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct OkButton;

/// The confirmation dialog's text, which says what is asked.
#[derive(Component)]
pub(crate) struct QuestionText;

/// A question the client asks of its own.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Question {
    /// Exact list and request token; the deletion owner retains the frozen name.
    DeleteCharacter {
        scope: eq_client_core::deletion::Scope,
        request_id: u64,
    },
    /// A frozen whole cursor item; the inventory controller owns its metadata.
    DestroyItem {
        session_id: u64,
        choice: ItemChoice,
        item_id: u32,
    },
    /// The coins on the cursor, in this admission, selected to destroy
    /// ([`crate::inventory::destruction`]).
    DestroyCoins {
        session_id: u64,
        coins: eq_client_core::Coins,
    },
    /// The exact cursor item selected for ground drop.
    DropItem {
        request_id: u64,
        session_id: u64,
        revision: u64,
        item_id: u32,
    },
    /// Whether to delete this spell from this place in the book for good
    /// ([`eq_client_core::qol::Fix::AskBeforeDeletingSpells`]).
    DeleteSpell {
        /// The spell's place in the book.
        slot: usize,
        /// The spell.
        spell: u32,
    },
    /// Whether to join a guild, or take a higher rank in it, as the player
    /// was invited ([`crate::guild::Invitations`]).
    GuildInvite,
    /// Frozen guild-window target/action owned by its management controller.
    GuildManagement { request_id: u64 },
    /// An exact received offer and the price presented before submission.
    Purchase(crate::purchases::OfferKey),
    /// Whether to send the surname named ([`crate::surname::Pending`]).
    Surname,
    /// Whether to loot a NO DROP item from this place on this corpse
    /// ([`crate::trade::no_drop`]).
    LootNoDrop {
        session_id: u64,
        corpse_id: u16,
        place: u16,
        item_id: u32,
        /// Retain the button's destination while the question is open.
        auto: bool,
    },
    /// `/guilddelete`'s question to the guild's leader.
    GuildDisband,
    /// Whether to remove this entry from the journal
    /// ([`crate::task_journal`]).
    RemoveTask {
        session_id: u64,
        /// Which of the admission's entries it is.
        generation: u64,
    },
    /// The bug report window's question before its report goes
    /// ([`crate::report_windows`]): every answer sends.
    BugReport,
}

impl Question {
    /// How long the dialog waits for an answer, as the program's own timed
    /// dialog (`eqgame.exe` 0x548460) is given where a time is cited. A
    /// question without a time stays until it is answered.
    pub(crate) const fn wait(self) -> Option<Duration> {
        let seconds = match self {
            // Reads R49-11 b and R49-33 d. The surname's is the same, and the
            // journal's is inferred.
            Self::DestroyCoins { .. }
            | Self::GuildInvite
            | Self::Surname
            | Self::RemoveTask { .. } => 10,
            // Reads R45b (0x52b9d5) and 0x49c472. The ground drop's is the same.
            Self::LootNoDrop { .. } | Self::GuildDisband | Self::DropItem { .. } => 20,
            // 0xea60 ms (0x4ea552).
            Self::BugReport => 60,
            Self::DeleteCharacter { .. }
            | Self::DestroyItem { .. }
            | Self::DeleteSpell { .. }
            | Self::GuildManagement { .. }
            | Self::Purchase(_) => return None,
        };
        Some(Duration::from_secs(seconds))
    }

    /// What the dialog says: the program's words where the installation
    /// has them and a read names them, else the client's own.
    pub(crate) fn text(
        self,
        names: &crate::spellbook::SpellNames,
        online: &OnlineState,
        messages: Option<&crate::hud::messages::Messages>,
        titles: Option<&crate::purchases::Titles>,
    ) -> String {
        match self {
            Self::DeleteCharacter { .. } => online.deletion.prompt().filter(|request| crate::character_delete::question(request) == self).map_or_else(String::new, |request| format!("Delete character {}? This may permanently remove the character. Choose Yes to confirm this exact name, or No to cancel.", request.name())),
            Self::DestroyItem { session_id, choice, item_id } => {
                let world = online.world();
                world.inventory().items().get(&eq_client_core::inventory::InventorySlot::CURSOR)
                    .filter(|item| world.session_id() == Some(session_id)
                        && world.choice_stands(choice) && item.details.id == item_id)
                    .map_or_else(String::new, |item| {
                        let fallback = format!("Permanently destroy {}?", item.details.name);
                        messages.map_or_else(|| fallback.clone(), |messages|
                            messages.official(crate::inventory::destruction::ITEM_QUESTION,
                                std::slice::from_ref(&item.details.name), &fallback))
                    })
            }
            Self::DestroyCoins { session_id, coins } => {
                let world = online.world();
                if world.session_id() == Some(session_id)
                    && world.coins_in(eq_client_core::money::CoinPlace::Cursor) == Some(coins)
                {
                    // The program asks with its own string (read R49-11 b).
                    let ours = crate::inventory::destruction::coins_question(coins);
                    messages.map_or_else(|| ours.clone(), |messages| {
                        messages.official(crate::inventory::destruction::COINS_QUESTION, &[], &ours)
                    })
                } else {
                    String::new()
                }
            }
            Self::DropItem { session_id, revision, item_id, .. } => {
                let inventory = online.world().inventory();
                inventory.items().get(&eq_client_core::inventory::InventorySlot::CURSOR)
                    .filter(|item| online.world().session_id() == Some(session_id)
                        && inventory.revision() == revision && item.details.id == item_id)
                    .map_or_else(String::new, |item| {
                        let fallback = format!("Drop {} on the ground?", item.details.name);
                        messages.map_or_else(|| fallback.clone(), |messages|
                            messages.official(0x2361, std::slice::from_ref(&item.details.name), &fallback))
                    })
            }
            Self::DeleteSpell { spell, .. } => {
                format!(
                    "Delete {} from your spell book for good?",
                    names.label(spell)
                )
            }
            // Asked in words of their own ([`Asked::ask_in`]).
            Self::GuildInvite | Self::GuildManagement { .. } | Self::Surname => String::new(),
            Self::LootNoDrop { .. } => crate::trade::no_drop::text(online.world(), self, messages),
            Self::Purchase(key) => crate::purchases::question(online.world(), key, titles),
            Self::GuildDisband => {
                let ours = "Are you sure you want to disband your guild?";
                messages.map_or_else(|| ours.to_owned(), |messages| {
                    messages.official(crate::guild::DISBAND_QUESTION, &[], ours)
                })
            }
            Self::RemoveTask { .. } => crate::task_journal::question(online.world(), self, messages),
            Self::BugReport => {
                // The program asks with its own string (read R49-52b).
                let ours = "Send your system information with this bug report?";
                messages.map_or_else(|| ours.to_owned(), |messages| {
                    messages.official(crate::report_windows::SYSTEM_INFO_QUESTION, &[], ours)
                })
            }
        }
    }
}

/// What the dialog's owner of a question is told when another is still open.
pub(crate) const BUSY: &str = "Answer the question that is open first.";

/// The dialog is still taken by another question.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct Busy;

impl std::fmt::Display for Busy {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(BUSY)
    }
}

impl std::error::Error for Busy {}

/// How a question ended. Whoever asked is told once, unless they took the
/// question back.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Answer {
    Yes,
    No,
    /// Nobody answered within [`Question::wait`].
    TimedOut,
    /// The session it was asked in ended.
    SessionEnded,
}

/// A question on the dialog.
struct Open {
    question: Question,
    /// What the dialog says, for a question that does not say it itself.
    words: Option<String>,
    since: Instant,
    /// The admission it was asked in, if any.
    session: Option<u64>,
}

/// An answer whoever asked has not taken yet.
struct Given {
    question: Question,
    answer: Answer,
    /// Whether the dialog has run since.
    aged: bool,
}

/// The client's own question waiting for Yes or No, and the answer given,
/// until whoever asked takes it.
///
/// The dialog follows a question from its asking to its end: it takes one at
/// a time, ends it when its time or its session does, and keeps the answer
/// for whoever asked. They keep what the question is about, and look at how
/// it ended once a frame.
#[derive(Resource, Default)]
pub(crate) struct Asked {
    open: Option<Open>,
    given: Option<Given>,
    presented: Option<ConsentId>,
    presented_list: Option<ItemListPrompt>,
    /// Words the dialog shows with only its Ok, as the program's message
    /// boxes do (0x548460 with buttons 1): waiting behind any question.
    notices: std::collections::VecDeque<String>,
}

impl Asked {
    /// Asks the question. Asking the one that is open already changes
    /// nothing.
    ///
    /// # Errors
    /// Another question is open, or its answer still waits for whoever asked.
    pub(crate) fn ask(
        &mut self,
        question: Question,
        world: &ClientWorld,
        now: Instant,
    ) -> Result<(), Busy> {
        self.open(question, None, world, now)
    }

    /// [`Self::ask`], with the words the dialog says.
    pub(crate) fn ask_in(
        &mut self,
        words: String,
        question: Question,
        world: &ClientWorld,
        now: Instant,
    ) -> Result<(), Busy> {
        self.open(question, Some(words), world, now)
    }

    fn open(
        &mut self,
        question: Question,
        words: Option<String>,
        world: &ClientWorld,
        now: Instant,
    ) -> Result<(), Busy> {
        let same = |open: &Open| open.question == question && open.words == words;
        if self.open.as_ref().is_some_and(same) {
            return Ok(());
        }
        if self.busy() {
            return Err(Busy);
        }
        self.open = Some(Open {
            question,
            words,
            since: now,
            session: session(world),
        });
        Ok(())
    }

    /// The question waiting for an answer, if any.
    pub(crate) fn question(&self) -> Option<Question> {
        self.open.as_ref().map(|open| open.question)
    }

    /// Whether a question is open, or its answer still waits for whoever
    /// asked.
    pub(crate) const fn busy(&self) -> bool {
        self.open.is_some() || self.given.is_some()
    }

    /// The current list question, when no other question takes precedence.
    fn item_list(&self, world: &ClientWorld, consent: Option<ConsentId>) -> Option<ItemListPrompt> {
        if consent.is_some() || self.open.is_some() {
            return None;
        }
        world.item_list_prompt()
    }

    /// The server offer whose question the confirmation window last drew.
    pub(crate) const fn presented(&self) -> Option<ConsentId> {
        self.presented
    }

    /// Takes this question back, or its answer: whoever asked no longer
    /// wants it.
    pub(crate) fn withdraw(&mut self, question: Question) {
        self.open.take_if(|open| open.question == question);
        self.given.take_if(|given| given.question == question);
    }

    /// Takes the answer to the question, once it has one.
    pub(crate) fn answer(&mut self, question: Question) -> Option<Answer> {
        self.given
            .take_if(|given| given.question == question)
            .map(|given| given.answer)
    }

    /// Answers the waiting question as Yes or No would.
    #[cfg(test)]
    pub(crate) fn give(&mut self, yes: bool) {
        self.close(if yes { Answer::Yes } else { Answer::No });
    }

    /// Asks the question where no session is played.
    #[cfg(test)]
    pub(crate) fn put(&mut self, question: Question) {
        self.ask(question, &ClientWorld::default(), Instant::now())
            .unwrap();
    }

    /// Whether an answer waits for whoever asked.
    #[cfg(test)]
    pub(crate) const fn answered(&self) -> bool {
        self.given.is_some()
    }

    /// The words the open question was asked in, where it was asked in any.
    #[cfg(test)]
    pub(crate) fn words(&self) -> Option<&str> {
        self.open.as_ref()?.words.as_deref()
    }

    /// Makes the open question this much older.
    #[cfg(test)]
    pub(crate) fn age(&mut self, by: Duration) {
        let open = self.open.as_mut().expect("no question is open");
        open.since = open.since.checked_sub(by).unwrap();
    }

    fn close(&mut self, answer: Answer) {
        if let Some(open) = self.open.take() {
            self.given = Some(Given {
                question: open.question,
                answer,
                aged: false,
            });
        }
    }

    /// Ends a question whose time or session is over, once a frame. An answer
    /// nobody took for a whole frame is dropped, so that no question can lock
    /// the dialog.
    fn settle(&mut self, session: Option<u64>, now: Instant) {
        if self.given.as_ref().is_some_and(|given| given.aged) {
            self.given = None;
        }
        if let Some(given) = &mut self.given {
            given.aged = true;
        }
        if let Some(open) = &self.open {
            let waited = now.saturating_duration_since(open.since);
            if open.session != session {
                self.close(Answer::SessionEnded);
            } else if open.question.wait().is_some_and(|wait| waited >= wait) {
                self.close(Answer::TimedOut);
            }
        }
    }

    /// Shows these words with only Ok, after any question or notice
    /// already waiting.
    pub(crate) fn notify(&mut self, words: String) {
        self.notices.push_back(words);
    }

    /// The notice the dialog shows when no question waits.
    pub(crate) fn notice(&self) -> Option<&str> {
        self.notices.front().map(String::as_str)
    }
}

/// The server question that takes precedence in the confirmation window.
pub(crate) fn current_consent(
    online: &OnlineState,
    options: Option<&crate::options::OptionsState>,
    client: Option<eq_client_assets::ui::InstalledClient>,
) -> Option<ConsentId> {
    consent_in(
        online.world(),
        duel_card(options),
        client.is_some_and(|client| client.sacrifice_offer().is_some()),
    )
}

/// Whether a challenge to a duel is asked on a card
/// ([`eq_client_core::qol::Fix::DuelAnswerCard`]): the setting, or its
/// default before the options are loaded.
fn duel_card(options: Option<&crate::options::OptionsState>) -> bool {
    let fix = eq_client_core::qol::Fix::DuelAnswerCard;
    options.map_or_else(
        || eq_client_core::qol::Settings::default().on(fix),
        |options| options.options.qol.on(fix),
    )
}

/// The server question that takes precedence in the confirmation window of
/// this world: a resurrection, then a translocate, then a supported Sacrifice
/// question, then a duel where the
/// duel card is on. With it off, a challenge is only the program's chat
/// line, answered with `/duel` (read R49-6a).
pub(crate) fn consent_in(
    world: &ClientWorld,
    duel_card: bool,
    sacrifice: bool,
) -> Option<ConsentId> {
    world
        .resurrection()
        .map(|question| question.id)
        .or_else(|| world.translocate().map(|question| question.id))
        .or_else(|| {
            world
                .sacrifice()
                .filter(|_| sacrifice)
                .map(|question| question.id)
        })
        .or_else(|| {
            world
                .duel()
                .filter(|_| duel_card)
                .map(|question| question.id)
        })
}

/// Keeps the confirmation dialog open while a question waits for an answer.
pub(crate) fn window(
    online: Res<OnlineState>,
    asked: Res<Asked>,
    mut shown: ResMut<Shown>,
    options: Option<Res<crate::options::OptionsState>>,
    settings: Option<Res<crate::ViewerSettings>>,
) {
    let asking = current_consent(
        &online,
        options.as_deref(),
        settings.as_ref().map(|s| s.0.installed_client),
    )
    .is_some()
        || asked.open.is_some()
        || online.world().item_list_prompt().is_some()
        || !asked.notices.is_empty();
    if asking != shown.is_open(WindowId::Confirmation) {
        if asking {
            shown.open(WindowId::Confirmation);
        } else {
            shown.close(WindowId::Confirmation);
        }
    }
}

/// The session a question is asked in. A connection that ended for good has
/// none, though the world keeps its number until the next one.
fn session(world: &ClientWorld) -> Option<u64> {
    world.session_id().filter(|_| !world.ended())
}

/// Ends the client's own question when its time or its session has run out,
/// before the frame's clicks: a Yes on the frame it ends comes too late.
pub(crate) fn settle(
    online: Res<OnlineState>,
    mut asked: ResMut<Asked>,
    real: crate::real_clock::RealClock,
) {
    if asked.busy() {
        asked.settle(session(online.world()), real.now());
    }
}

fn list_words(prompt: ItemListPrompt) -> String {
    match prompt.kind {
        ItemListKind::Join { players } => {
            format!("Do you want to join the list? ({players} waiting)")
        }
        ItemListKind::Check { number: None } => "Click OK to stay on the list.".to_owned(),
        ItemListKind::Check {
            number: Some(number),
        } => {
            format!(
                "Type /list afk {number} in chat. If this window stays open, click OK to confirm."
            )
        }
    }
}

/// The question's own set of buttons is the only one that may answer it.
fn list_choice(kind: ItemListKind, yes: Option<bool>, ok: bool) -> Option<bool> {
    match (kind, yes, ok) {
        (ItemListKind::Join { .. }, Some(accept), false) => Some(accept),
        (ItemListKind::Check { .. }, None, true) => Some(true),
        _ => None,
    }
}

/// Sends the player's answer to the owner of the question the dialog drew.
pub(crate) fn buttons(
    (mut online, outbox): (ResMut<OnlineState>, ResMut<Outbox>),
    (settings, messages, mut chat): (
        Res<crate::ViewerSettings>,
        Option<Res<crate::hud::messages::Messages>>,
        ResMut<crate::chat::ChatState>,
    ),
    (mut asked, options): (ResMut<Asked>, Option<Res<crate::options::OptionsState>>),
    (buttons, ok): (
        crate::clicks::Clicks<AnswerButton>,
        crate::clicks::Clicks<OkButton>,
    ),
    authored: Option<Res<crate::script::AuthoredInput>>,
) {
    let yes = buttons.iter().next().map(|answer| answer.0);
    let ok = ok.any();
    if yes.is_none() && !ok {
        return;
    }
    let current = current_consent(
        &online,
        options.as_deref(),
        Some(settings.0.installed_client),
    );
    // A frame may have received a replacement before it draws the question.
    let list = asked.item_list(online.world(), current);
    if current != asked.presented || list != asked.presented_list {
        return;
    }
    if let Some(prompt) = list {
        if authored.is_some_and(|input| input.button(MouseButton::Left)) {
            return;
        }
        if let Some(accepted) = list_choice(prompt.kind, yes, ok)
            && let Err(reason) = online.answer_item_list(prompt, accepted, &outbox)
        {
            chat.history.push(crate::chat::system_line(reason));
        }
        return;
    }
    if ok && current.is_none() && asked.open.is_none() {
        asked.notices.pop_front();
    }
    let Some(yes) = yes else { return };
    match current.map(|id| (id, id.kind)) {
        Some((id, ConsentKind::Resurrection)) => {
            super::resurrection::answer(&mut online, &outbox, id, yes);
        }
        Some((id, ConsentKind::Translocate)) => {
            let rules = settings.0.installed_client.translocate_offer();
            let declined = rules.declined.zip(messages.as_deref());
            if let Some(line) = super::translocate::answer(&mut online, &outbox, id, yes, declined)
            {
                chat.history.push(line);
            }
        }
        Some((id, ConsentKind::Sacrifice)) => {
            if let Ok(Some(line)) = super::sacrifice::answer(
                &mut online,
                &outbox,
                id,
                yes,
                settings.0.installed_client,
                messages.as_deref(),
            ) {
                chat.history.push(line);
            }
        }
        Some((id, ConsentKind::Duel)) => super::duel::answer(&mut online, &outbox, id, yes),
        None => asked.close(if yes { Answer::Yes } else { Answer::No }),
    }
}

type DialogControl = Or<(With<AnswerButton>, With<OkButton>)>;

/// Shows the dialog's question.
pub(crate) fn show(
    (online, mut asked, settings, options): (
        Res<OnlineState>,
        ResMut<Asked>,
        Res<crate::ViewerSettings>,
        Option<Res<crate::options::OptionsState>>,
    ),
    (messages, names, titles): (
        Option<Res<crate::hud::messages::Messages>>,
        Res<crate::spellbook::SpellNames>,
        Option<Res<crate::purchases::Titles>>,
    ),
    mut texts: Query<&mut Text, With<QuestionText>>,
    controls: Query<Entity, DialogControl>,
    mouse: Option<ResMut<crate::clicks::LeftButton>>,
    authored: Option<Res<crate::script::AuthoredInput>>,
) {
    let (current, list) = if texts.is_empty() {
        (None, None)
    } else {
        let current = current_consent(
            &online,
            options.as_deref(),
            Some(settings.0.installed_client),
        );
        (current, asked.item_list(online.world(), current))
    };
    let scripted = list.is_some() && authored.is_some_and(|input| input.button(MouseButton::Left));
    if asked.presented != current || asked.presented_list != list || scripted {
        // A held press must not move to a new prompt. Item list answers
        // also need a player's own press, even when the release is manual.
        if let Some(mut mouse) = mouse {
            for control in &controls {
                mouse.claim(control);
            }
        }
        asked.presented = current;
        asked.presented_list = list;
    }
    if texts.is_empty() {
        return;
    }
    let wanted = match current.map(|id| id.kind) {
        Some(ConsentKind::Resurrection) => {
            super::resurrection::question(online.world(), messages.as_deref())
        }
        Some(ConsentKind::Translocate) => super::translocate::question(
            online.world(),
            settings.0.installed_client.translocate_offer(),
            messages.as_deref(),
        ),
        Some(ConsentKind::Sacrifice) => super::sacrifice::question(
            online.world(),
            settings.0.installed_client,
            messages.as_deref(),
        ),
        Some(ConsentKind::Duel) => super::duel::question(
            online.world(),
            settings.0.installed_client.duel_offer(),
            messages.as_deref(),
        ),
        None => match &asked.open {
            Some(open) => open.words.clone().unwrap_or_else(|| {
                open.question
                    .text(&names, &online, messages.as_deref(), titles.as_deref())
            }),
            None => list.map_or_else(|| asked.notice().unwrap_or_default().to_owned(), list_words),
        },
    };
    for mut text in &mut texts {
        if text.0 != wanted {
            text.0.clone_from(&wanted);
        }
    }
}

/// Shows Ok alone for notices and presence checks, Yes and No otherwise.
pub(crate) fn faces(
    (online, asked, options): (
        Res<OnlineState>,
        Res<Asked>,
        Option<Res<crate::options::OptionsState>>,
    ),
    settings: Option<Res<crate::ViewerSettings>>,
    mut answers: Query<&mut Visibility, (With<AnswerButton>, Without<OkButton>)>,
    mut oks: Query<&mut Visibility, (With<OkButton>, Without<AnswerButton>)>,
) {
    let current = current_consent(
        &online,
        options.as_deref(),
        settings.as_ref().map(|s| s.0.installed_client),
    );
    let ok_only = match asked.item_list(online.world(), current) {
        Some(prompt) => matches!(prompt.kind, ItemListKind::Check { .. }),
        None => current.is_none() && asked.open.is_none() && !asked.notices.is_empty(),
    };
    let shown = |on: bool| {
        if on {
            Visibility::Inherited
        } else {
            Visibility::Hidden
        }
    };
    for mut visibility in &mut answers {
        visibility.set_if_neq(shown(!ok_only));
    }
    for mut visibility in &mut oks {
        visibility.set_if_neq(shown(ok_only));
    }
}

/// How the confirmation dialog binds its skin's buttons: Yes and No answer
/// a question, Ok shows alone for notices and checks ([`faces`]), and any other
/// button is left out.
pub(crate) struct Skin;

impl crate::skinned::SkinWindow for Skin {
    fn text_words(
        &self,
        _id: Option<&str>,
        _owner: crate::windows::WindowId,
        words: &mut bevy::ecs::system::EntityCommands<'_>,
    ) {
        words.insert(QuestionText);
    }

    fn button(&self, id: &str, _owner: crate::windows::WindowId) -> Option<crate::skinned::Bound> {
        use crate::skinned::Bound;
        match id {
            "Yes_Button" => Some(Bound::carries(AnswerButton(true))),
            "No_Button" => Some(Bound::carries(AnswerButton(false))),
            "OK_Button" | "CD_OK_Button" => Some(Bound::carries(OkButton)),
            _ => None,
        }
    }

    fn leaves_out(&self, id: &str) -> bool {
        !matches!(
            id,
            "Yes_Button" | "No_Button" | "OK_Button" | "CD_OK_Button"
        )
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::controls_base::Interaction;
    use eq_client_core::confirmations::ConsentCommand;
    use eq_client_core::{confirmations::DuelCommand, stamp::Stamp, stamp::Stamped};

    #[test]
    fn with_the_duel_card_off_a_challenge_asks_nothing() {
        use crate::online::testing;
        use eq_client_core::{WorldEvent, socials::DuelQuestion};
        let mut online = OnlineState::new(true);
        testing::admit(&mut online, 1, testing::player(7));
        let id = ConsentId {
            session_id: 1,
            kind: ConsentKind::Duel,
            sequence: 1,
        };
        testing::news(
            &mut online,
            [WorldEvent::DuelOffer(DuelQuestion { id, challenger: 44 })],
        );
        // On, the default, the card asks; off, the program's chat line is
        // all, and /duel answers.
        assert_eq!(current_consent(&online, None, None), Some(id));
        assert_eq!(consent_in(online.world(), true, true), Some(id));
        assert_eq!(consent_in(online.world(), false, true), None);
    }

    #[test]
    fn the_players_click_answers_a_duel() {
        use crate::{clicks::testing as clicks, online::testing};
        use eq_client_core::{ClientCommand, WorldEvent, socials::DuelQuestion};

        let mut app = crate::testing::app();
        let (tx, rx) = std::sync::mpsc::sync_channel(4);
        app.insert_resource(Outbox::new(Some(tx)))
            .init_resource::<Asked>()
            .init_resource::<crate::chat::ChatState>()
            .init_resource::<eq_client_state::asks::Asks>()
            .add_systems(Update, (buttons, window, show).chain());
        let yes = app
            .world_mut()
            .spawn((Interaction::None, AnswerButton(true)))
            .id();
        let text = app.world_mut().spawn((QuestionText, Text::default())).id();
        let mut online = OnlineState::new(true);
        testing::admit(&mut online, 1, testing::player(7));
        let id = ConsentId {
            session_id: 1,
            kind: ConsentKind::Duel,
            sequence: 1,
        };
        testing::news(
            &mut online,
            [WorldEvent::DuelOffer(DuelQuestion { id, challenger: 44 })],
        );
        app.insert_resource(online);
        app.update();
        assert_eq!(
            app.world().get::<Text>(text).unwrap().0,
            "Someone challenges you to a duel. Do you accept?"
        );
        assert!(rx.try_recv().is_err());
        clicks::click(&mut app, yes);
        assert!(matches!(
            rx.try_recv(),
            Ok(ClientCommand::Duel(Stamped { stamp: Stamp { session_id: 1, .. }, command: DuelCommand::Answer { offer_id, accept: true } })) if offer_id == id
        ));
        assert!(
            app.world()
                .resource::<OnlineState>()
                .world()
                .duel()
                .is_none()
        );
    }

    #[test]
    fn a_notice_shows_with_ok_alone_until_ok_is_pressed() {
        use crate::clicks::testing as clicks;

        let mut app = crate::testing::app();
        app.insert_resource(Outbox::new(None))
            .insert_resource(OnlineState::new(true))
            .init_resource::<Asked>()
            .init_resource::<crate::chat::ChatState>()
            .init_resource::<eq_client_state::asks::Asks>()
            .add_systems(Update, (buttons, window, show, faces).chain());
        let yes = app
            .world_mut()
            .spawn((Interaction::None, AnswerButton(true), Visibility::Inherited))
            .id();
        let ok = app
            .world_mut()
            .spawn((Interaction::None, OkButton, Visibility::Hidden))
            .id();
        let text = app.world_mut().spawn((QuestionText, Text::default())).id();
        {
            let mut asked = app.world_mut().resource_mut::<Asked>();
            asked.notify("First.".into());
            asked.notify("Second.".into());
        }
        app.update();
        let visible = |app: &App, entity| {
            *app.world().get::<Visibility>(entity).unwrap() != Visibility::Hidden
        };
        assert!(
            app.world()
                .resource::<Shown>()
                .is_open(WindowId::Confirmation)
        );
        assert_eq!(app.world().get::<Text>(text).unwrap().0, "First.");
        assert!(visible(&app, ok) && !visible(&app, yes));
        clicks::click(&mut app, ok);
        app.update();
        assert_eq!(app.world().get::<Text>(text).unwrap().0, "Second.");
        clicks::click(&mut app, ok);
        app.update();
        assert!(
            !app.world()
                .resource::<Shown>()
                .is_open(WindowId::Confirmation)
        );
        assert!(visible(&app, yes) && !visible(&app, ok));
    }

    #[test]
    fn a_press_started_on_one_offer_cannot_answer_its_replacement() {
        use crate::{clicks::testing as clicks, online::testing};
        use eq_client_core::{ClientCommand, WorldEvent, confirmations::ConsentOffer};
        use std::time::{Duration, Instant};

        let mut app = crate::testing::app();
        let (tx, rx) = std::sync::mpsc::sync_channel(4);
        app.insert_resource(Outbox::new(Some(tx)))
            .init_resource::<Asked>()
            .init_resource::<crate::chat::ChatState>()
            .init_resource::<eq_client_state::asks::Asks>()
            .add_systems(Update, (buttons, window, show).chain());
        let yes = app
            .world_mut()
            .spawn((Interaction::None, AnswerButton(true)))
            .id();
        let text = app.world_mut().spawn((QuestionText, Text::default())).id();
        let mut online = OnlineState::new(true);
        testing::admit(&mut online, 1, testing::player(7));
        let offer = |sequence, caster: &[u8]| {
            let mut body = vec![0; 92];
            body[..4].copy_from_slice(&4u32.to_le_bytes());
            body[4..8].copy_from_slice(&2000u32.to_le_bytes());
            body[12..12 + caster.len()].copy_from_slice(caster);
            WorldEvent::TranslocateOffer(ConsentOffer {
                id: ConsentId {
                    session_id: 1,
                    kind: ConsentKind::Translocate,
                    sequence,
                },
                offer: eq_client_core::confirmations::titanium_translocate(&body).unwrap(),
                expires_at: Instant::now() + Duration::from_secs(300),
            })
        };
        testing::news(&mut online, [offer(1, b"First")]);
        app.insert_resource(online);
        app.update();
        assert!(app.world().get::<Text>(text).unwrap().0.contains("First"));
        clicks::press(&mut app, Some(yes));
        testing::news(
            &mut app.world_mut().resource_mut::<OnlineState>(),
            [offer(2, b"Second")],
        );
        app.update();
        assert!(app.world().get::<Text>(text).unwrap().0.contains("Second"));
        clicks::release(&mut app, Some(yes));
        assert!(rx.try_recv().is_err());
        clicks::click(&mut app, yes);
        assert!(matches!(
            rx.try_recv(),
            Ok(ClientCommand::Consent(Stamped {
                stamp: Stamp { session_id: 1, .. },
                command: ConsentCommand::Translocate {
                    offer_id: ConsentId {
                        session_id: 1,
                        kind: ConsentKind::Translocate,
                        sequence: 2
                    },
                    accept: true
                }
            }))
        ));
    }

    #[test]
    fn a_question_of_the_clients_own_waits_for_its_answer() {
        let mut app = crate::testing::app();
        app.init_resource::<Asked>()
            .init_resource::<crate::chat::ChatState>()
            .init_resource::<eq_client_state::asks::Asks>()
            .add_systems(Update, (buttons, window, show).chain());
        let text = app.world_mut().spawn((QuestionText, Text::default())).id();
        let question = Question::DeleteSpell { slot: 3, spell: 0 };
        app.world_mut().resource_mut::<Asked>().put(question);
        // One question at a time.
        let other = Question::DeleteSpell { slot: 4, spell: 0 };
        let world = ClientWorld::default();
        let now = Instant::now();
        let mut asked = app.world_mut().resource_mut::<Asked>();
        assert_eq!(asked.ask(other, &world, now), Err(Busy));
        app.update();
        let open = |app: &App| {
            app.world()
                .resource::<Shown>()
                .is_open(WindowId::Confirmation)
        };
        assert!(open(&app));
        assert!(
            app.world()
                .get::<Text>(text)
                .unwrap()
                .0
                .ends_with("from your spell book for good?")
        );
        // No answers it, and the dialog closes; the answer waits for the
        // asker, and only for its own question.
        let no = app
            .world_mut()
            .spawn((Interaction::None, AnswerButton(false)))
            .id();
        crate::clicks::testing::click(&mut app, no);
        assert!(!open(&app));
        let mut asked = app.world_mut().resource_mut::<Asked>();
        assert_eq!(asked.question(), None);
        assert_eq!(asked.answer(other), None);
        // Another question can't take the place of an answer nobody took.
        assert_eq!(asked.ask(other, &world, now), Err(Busy));
        assert_eq!(asked.answer(question), Some(Answer::No));
        assert_eq!(asked.answer(question), None);
        // A question taken back goes unanswered.
        asked.put(question);
        asked.withdraw(other);
        assert_eq!(asked.question(), Some(question));
        asked.withdraw(question);
        assert!(!asked.busy());
        // So does its answer.
        asked.put(question);
        asked.give(true);
        asked.withdraw(question);
        assert_eq!(asked.answer(question), None);
        assert!(!asked.busy());
    }

    #[test]
    fn a_question_ends_with_its_time_and_with_its_session() {
        let world = ClientWorld::default();
        let start = Instant::now();
        let timed = Question::GuildDisband;
        let wait = timed.wait().unwrap();
        assert_eq!(wait, Duration::from_secs(20));
        let mut asked = Asked::default();
        asked.ask(timed, &world, start).unwrap();
        asked.settle(None, start + wait.saturating_sub(Duration::from_millis(1)));
        // Asked again meanwhile, it does not start over.
        asked.ask(timed, &world, start + wait).unwrap();
        assert_eq!(asked.question(), Some(timed));
        asked.settle(None, start + wait);
        assert_eq!(asked.question(), None);
        assert_eq!(asked.answer(timed), Some(Answer::TimedOut));

        let untimed = Question::DeleteSpell { slot: 3, spell: 0 };
        asked.ask(untimed, &world, start).unwrap();
        asked.settle(None, start + wait * 100);
        assert_eq!(asked.question(), Some(untimed));
        asked.settle(Some(5), start);
        assert_eq!(asked.answer(untimed), Some(Answer::SessionEnded));
    }

    #[test]
    fn a_connection_that_ended_for_good_ends_the_question() {
        use crate::online::testing;
        let mut online = OnlineState::new(true);
        testing::admit(&mut online, 7, testing::player(9));
        let untimed = Question::DeleteSpell { slot: 3, spell: 0 };
        let now = Instant::now();
        let mut asked = Asked::default();
        asked.ask(untimed, online.world(), now).unwrap();
        asked.settle(session(online.world()), now);
        assert_eq!(asked.question(), Some(untimed));
        testing::link(&mut online, eq_client_core::world::Link::Ended);
        asked.settle(session(online.world()), now);
        assert_eq!(asked.answer(untimed), Some(Answer::SessionEnded));
    }

    #[test]
    fn an_answer_nobody_takes_frees_the_dialog_after_a_whole_frame() {
        let now = Instant::now();
        let mut asked = Asked::default();
        asked.put(Question::BugReport);
        asked.give(true);
        asked.settle(None, now);
        assert!(asked.busy());
        asked.settle(None, now);
        assert!(!asked.busy());
        assert_eq!(asked.answer(Question::BugReport), None);
    }

    use crate::{clicks::testing as clicks, online::testing};
    use eq_client_core::{ClientCommand, WorldEvent, server_rules::Server, stamp::Admitted};
    use eq_network_game::item_list::{ItemListCommand, ItemListEvent};

    struct ListDialog {
        app: App,
        rx: std::sync::mpsc::Receiver<ClientCommand>,
        yes: Entity,
        no: Entity,
        ok: Entity,
        text: Entity,
    }

    impl ListDialog {
        fn new() -> Self {
            let mut app = crate::testing::app();
            let (tx, rx) = std::sync::mpsc::sync_channel(4);
            let mut online = OnlineState::new(true);
            testing::admit_on(&mut online, Server::Project1999, 9, testing::player(7));
            app.insert_resource(online)
                .insert_resource(Outbox::new(Some(tx)))
                .init_resource::<Asked>()
                .init_resource::<crate::chat::ChatState>()
                .init_resource::<eq_client_state::asks::Asks>()
                .add_systems(Update, (settle, buttons, window, show, faces).chain());
            let world = app.world_mut();
            let yes = world
                .spawn((Interaction::None, AnswerButton(true), Visibility::Inherited))
                .id();
            let no = world
                .spawn((
                    Interaction::None,
                    AnswerButton(false),
                    Visibility::Inherited,
                ))
                .id();
            let ok = world
                .spawn((Interaction::None, OkButton, Visibility::Hidden))
                .id();
            let text = world.spawn((QuestionText, Text::default())).id();
            Self {
                app,
                rx,
                yes,
                no,
                ok,
                text,
            }
        }

        fn receive(&mut self, session_id: u64, event: ItemListEvent) {
            let mut online = self.app.world_mut().resource_mut::<OnlineState>();
            testing::news(
                &mut online,
                [WorldEvent::ItemList(Admitted { session_id, event })],
            );
        }

        fn words(&self) -> &str {
            &self.app.world().get::<Text>(self.text).unwrap().0
        }

        fn open(&self) -> bool {
            self.app
                .world()
                .resource::<Shown>()
                .is_open(WindowId::Confirmation)
        }

        fn check_controls(&self, ok: bool) {
            assert!(self.open());
            for (button, shown) in [(self.yes, !ok), (self.no, !ok), (self.ok, ok)] {
                assert_eq!(
                    *self.app.world().get::<Visibility>(button).unwrap() != Visibility::Hidden,
                    shown
                );
            }
        }
    }

    #[test]
    fn joining_an_item_list_needs_the_players_yes_or_no_after_the_count() {
        for accept in [false, true] {
            let mut dialog = ListDialog::new();
            dialog.receive(
                9,
                ItemListEvent::Population {
                    prompt_id: 41,
                    players: 23,
                },
            );
            dialog.app.update();
            dialog.check_controls(false);
            assert!(dialog.words().contains("23"));
            assert!(dialog.words().contains("join"));
            clicks::click(&mut dialog.app, dialog.ok);
            let choice = if accept { dialog.yes } else { dialog.no };
            clicks::press(&mut dialog.app, Some(choice));
            assert!(dialog.rx.try_recv().is_err());
            clicks::release(&mut dialog.app, Some(choice));
            assert!(
                matches!(dialog.rx.try_recv(),Ok(ClientCommand::ItemList(Stamped{
                stamp:Stamp {session_id:9,..},
                command:ItemListCommand::Join{prompt_id:41,accept:sent}
            })) if sent==accept)
            );
            dialog.app.update();
            assert!(!dialog.open());
            assert!(dialog.rx.try_recv().is_err());
        }
    }

    #[test]
    fn item_list_checks_leave_chat_available_and_only_a_manual_ok_confirms() {
        use crate::keys::Typing;
        for number in [None, Some(1742)] {
            let mut dialog = ListDialog::new();
            dialog.app.insert_resource(Typing::composing());
            dialog.receive(
                9,
                ItemListEvent::Check {
                    prompt_id: 53,
                    number,
                },
            );
            dialog.app.update();
            dialog.check_controls(true);
            assert!(dialog.words().contains("OK"));
            assert_eq!(dialog.words().contains("/list afk 1742"), number.is_some());
            assert_eq!(dialog.words().contains("/list"), number.is_some());
            assert!(dialog.app.world().resource::<Typing>().only_chat_line());
            clicks::click(&mut dialog.app, dialog.no);
            clicks::click(&mut dialog.app, dialog.yes);
            clicks::press(&mut dialog.app, Some(dialog.ok));
            clicks::release(&mut dialog.app, None);
            assert!(dialog.rx.try_recv().is_err());
            dialog.check_controls(true);
            clicks::click(&mut dialog.app, dialog.ok);
            assert!(matches!(
                dialog.rx.try_recv(),
                Ok(ClientCommand::ItemList(Stamped {
                    stamp: Stamp { session_id: 9, .. },
                    command: ItemListCommand::Confirm { prompt_id: 53 }
                }))
            ));
            dialog.app.update();
            assert!(!dialog.open());
            assert!(dialog.rx.try_recv().is_err());
        }
    }

    #[test]
    fn a_numbered_check_can_reopen_and_still_needs_ok_after_typing() {
        use crate::chat::commands::testing::editor_in;
        let mut dialog = ListDialog::new();
        let check = || ItemListEvent::Check {
            prompt_id: 11,
            number: Some(1432),
        };
        for event in [
            check(),
            ItemListEvent::Refused {
                prompt_id: Some(11),
                reason: "Try again.".into(),
            },
        ] {
            dialog.receive(9, event);
            dialog.app.update();
            dialog.check_controls(true);
            clicks::click(&mut dialog.app, dialog.ok);
            assert!(matches!(
                dialog.rx.try_recv(),
                Ok(ClientCommand::ItemList(Stamped {
                    command: ItemListCommand::Confirm { prompt_id: 11 },
                    ..
                }))
            ));
            assert!(!dialog.open());
        }
        dialog.receive(9, check());
        dialog.app.update();
        editor_in(&mut dialog.app, "/list afk 1432").unwrap();
        dialog.app.update();
        assert!(matches!(
            dialog.rx.try_recv(),
            Ok(ClientCommand::ItemList(Stamped {
                command: ItemListCommand::Answer {
                    prompt_id: 11,
                    number: 1432
                },
                ..
            }))
        ));
        assert!(dialog.rx.try_recv().is_err());
        dialog.check_controls(true);
        clicks::click(&mut dialog.app, dialog.ok);
        assert!(matches!(
            dialog.rx.try_recv(),
            Ok(ClientCommand::ItemList(Stamped {
                command: ItemListCommand::Confirm { prompt_id: 11 },
                ..
            }))
        ));
        dialog.receive(9, ItemListEvent::Resolved { prompt_id: 11 });
        dialog.app.update();
        assert!(!dialog.open());
        assert!(dialog.rx.try_recv().is_err());
    }

    #[test]
    fn a_held_ok_cannot_answer_a_new_item_list_check_or_a_new_session() {
        for (session_id, prompt_id) in [(9, 54), (10, 53)] {
            for redraw in [false, true] {
                let mut dialog = ListDialog::new();
                let check = |prompt_id| ItemListEvent::Check {
                    prompt_id,
                    number: None,
                };
                dialog.receive(9, check(53));
                dialog.app.update();
                dialog.check_controls(true);
                clicks::press(&mut dialog.app, Some(dialog.ok));
                if session_id != 9 {
                    let mut online = dialog.app.world_mut().resource_mut::<OnlineState>();
                    testing::admit_on(
                        &mut online,
                        Server::Project1999,
                        session_id,
                        testing::player(7),
                    );
                }
                dialog.receive(session_id, check(prompt_id));
                if redraw {
                    dialog.app.update();
                }
                clicks::release(&mut dialog.app, Some(dialog.ok));
                assert!(dialog.rx.try_recv().is_err());
                dialog.check_controls(true);
                clicks::click(&mut dialog.app, dialog.ok);
                assert!(
                    matches!(dialog.rx.try_recv(),Ok(ClientCommand::ItemList(Stamped{
                    stamp:Stamp {session_id:sent_session,..},
                    command:ItemListCommand::Confirm{prompt_id:sent_id}
                })) if (sent_session,sent_id)==(session_id,prompt_id))
                );
            }
        }
    }

    #[test]
    fn a_withdrawn_item_list_check_cannot_consume_the_waiting_notice() {
        for event in [
            ItemListEvent::Removed { prompt_id: 31 },
            ItemListEvent::Resolved { prompt_id: 31 },
        ] {
            let mut dialog = ListDialog::new();
            dialog
                .app
                .world_mut()
                .resource_mut::<Asked>()
                .notify("Still waiting.".into());
            dialog.receive(
                9,
                ItemListEvent::Check {
                    prompt_id: 31,
                    number: None,
                },
            );
            dialog.app.update();
            dialog.check_controls(true);
            assert!(dialog.words().contains("OK"));
            clicks::press(&mut dialog.app, Some(dialog.ok));
            dialog.receive(9, event);
            clicks::release(&mut dialog.app, Some(dialog.ok));
            dialog.check_controls(true);
            assert_eq!(dialog.words(), "Still waiting.");
            clicks::click(&mut dialog.app, dialog.ok);
            assert!(!dialog.open());
            assert!(dialog.rx.try_recv().is_err());
        }
    }

    #[test]
    fn an_item_list_press_cannot_answer_a_local_question_that_takes_its_place() {
        let mut dialog = ListDialog::new();
        dialog.receive(
            9,
            ItemListEvent::Population {
                prompt_id: 22,
                players: 6,
            },
        );
        dialog.app.update();
        dialog.check_controls(false);
        clicks::press(&mut dialog.app, Some(dialog.yes));
        let question = Question::BugReport;
        dialog
            .app
            .world_mut()
            .resource_scope(|world, mut asked: Mut<Asked>| {
                let online = world.resource::<OnlineState>();
                asked
                    .ask_in(
                        "Send report?".into(),
                        question,
                        online.world(),
                        Instant::now(),
                    )
                    .unwrap();
            });
        clicks::release(&mut dialog.app, Some(dialog.yes));
        assert_eq!(dialog.words(), "Send report?");
        assert_eq!(
            dialog.app.world().resource::<Asked>().question(),
            Some(question)
        );
        clicks::click(&mut dialog.app, dialog.no);
        assert_eq!(
            dialog
                .app
                .world_mut()
                .resource_mut::<Asked>()
                .answer(question),
            Some(Answer::No)
        );
        dialog.check_controls(false);
        assert!(dialog.words().contains("join"));
        assert!(dialog.rx.try_recv().is_err());
    }

    #[test]
    fn a_scripted_press_or_release_cannot_confirm_an_item_list_check() {
        use crate::script::AuthoredInput;
        for scripted_press in [false, true] {
            let mut dialog = ListDialog::new();
            dialog.receive(
                9,
                ItemListEvent::Check {
                    prompt_id: 11,
                    number: None,
                },
            );
            dialog.app.update();
            dialog.check_controls(true);
            let input = |scripted| {
                if scripted {
                    AuthoredInput::pressing(MouseButton::Left)
                } else {
                    AuthoredInput::default()
                }
            };
            dialog.app.insert_resource(input(scripted_press));
            clicks::press(&mut dialog.app, Some(dialog.ok));
            dialog.app.insert_resource(input(!scripted_press));
            clicks::release(&mut dialog.app, Some(dialog.ok));
            assert!(dialog.rx.try_recv().is_err());
            dialog.check_controls(true);
        }
    }

    #[test]
    fn a_busy_item_list_answer_needs_another_click_after_the_queue_clears() {
        let mut dialog = ListDialog::new();
        let (tx, rx) = std::sync::mpsc::sync_channel(0);
        dialog.app.insert_resource(Outbox::new(Some(tx)));
        dialog.receive(
            9,
            ItemListEvent::Check {
                prompt_id: 13,
                number: None,
            },
        );
        dialog.app.update();
        dialog.check_controls(true);
        clicks::click(&mut dialog.app, dialog.ok);
        dialog.check_controls(true);
        assert!(rx.try_recv().is_err());
        let (tx, rx) = std::sync::mpsc::sync_channel(1);
        dialog.app.insert_resource(Outbox::new(Some(tx)));
        dialog.app.update();
        dialog.check_controls(true);
        assert!(rx.try_recv().is_err());
        clicks::click(&mut dialog.app, dialog.ok);
        assert!(matches!(
            rx.try_recv(),
            Ok(ClientCommand::ItemList(Stamped {
                stamp: Stamp { session_id: 9, .. },
                command: ItemListCommand::Confirm { prompt_id: 13 }
            }))
        ));
        assert!(!dialog.open());
    }
}
