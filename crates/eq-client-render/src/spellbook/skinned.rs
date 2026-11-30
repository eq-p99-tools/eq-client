//! The skin's spellbook window (`SpellBookWnd`): two pages of the book's
//! places as the server keeps them, eight to a page, used through the
//! cursor and the gems as the installed client's own strings describe it
//! (inferred until a recording shows it): a left click puts a spell on the
//! cursor, and a click on a gem then memorizes it there; with a scroll on
//! the cursor, a left click on an empty place scribes it there. A right
//! click chooses a spell, a right click on another place then swaps the
//! two, and the Delete key deletes the chosen spell, each where the session
//! offers it; the client asks first unless the player turned that off
//! ([`Fix::AskBeforeDeletingSpells`]).
use super::{BookView, ScribeRefusal, SpellNames, action_pending, note, prepare_scribe};
use crate::chat::{ChatState, Said, system_line};
use crate::confirm::{Asked, Question};
use crate::hud::action_bar::{ActionRequests, BookChange};
use crate::outbox::BookEditReceipt;
use crate::windows::WindowId;
use bevy::prelude::*;
use eq_client_core::{
    BookActionStatus, Capability, ClientCommand, inventory::InventorySlot, qol::Fix,
};
use eq_client_core::{SpellbookCommand, stamp::Stamped};

/// The places on the two open pages: eight on each.
pub(crate) const PLACES: usize = 16;

/// A place on the open pages, by its number there (`SBW_Spell0` to
/// `SBW_Spell15`): the left page's eight, then the right's.
#[derive(Component, Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct BookPlace(pub(crate) u8);

/// One of the skin's arrows that turn the book's pages: forward (true) or
/// back.
#[derive(Component, Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct TurnsPages(pub(crate) bool);

/// The mark on a place whose spell a right click chose: the client's own,
/// as how the official client shows the choice is not known.
#[derive(Component, Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct ChosenMark(pub(crate) u8);

/// A spell in the skin's book: its place in the book and the spell.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct Entry {
    pub(crate) slot: usize,
    pub(crate) spell: u32,
}

/// What the player does with the skin's book.
#[derive(Resource, Default)]
pub(crate) struct BookHand {
    /// The spell picked up from the book, which rides the cursor until a
    /// gem takes it, a click on an empty place drops it or the book closes.
    pub(crate) held: Option<Entry>,
    /// The spell a right click chose, which a right click on another place
    /// swaps with that place and the Delete key deletes.
    pub(crate) chosen: Option<Entry>,
    editing: Option<PendingEdit>,
}

/// A local edit awaiting a worker result in the admission where it was sent.
struct PendingEdit {
    kind: Edit,
    receipt: BookEditReceipt,
}

/// A change to the book's entries in flight.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Edit {
    Deleting,
    Moving,
}

impl Entry {
    /// The question whether to delete it.
    const fn deleting(self) -> Question {
        Question::DeleteSpell {
            slot: self.slot,
            spell: self.spell,
        }
    }

    /// Whether the book still keeps this spell in this place.
    pub(super) fn kept(self, book: Option<&eq_client_core::SpellBook>) -> bool {
        book.and_then(|book| book.slots().get(self.slot))
            .copied()
            .flatten()
            == Some(self.spell)
    }
}

impl BookView {
    /// The book's place a button on the open pages shows.
    pub(crate) const fn slot(&self, place: u8) -> usize {
        self.spread * PLACES + place as usize
    }

    /// The spell in the place a button on the open pages shows.
    pub(crate) fn spell(&self, book: Option<&eq_client_core::SpellBook>, place: u8) -> Option<u32> {
        self.entry(book, place).map(|entry| entry.spell)
    }

    fn entry(&self, book: Option<&eq_client_core::SpellBook>, place: u8) -> Option<Entry> {
        if self.search.active() {
            let &(slot, spell) = self
                .search
                .entries
                .get(self.search.page * PLACES + usize::from(place))?;
            let entry = Entry { slot, spell };
            return entry.kept(book).then_some(entry);
        }
        let slot = self.slot(place);
        let spell = book?.slots().get(slot).copied().flatten()?;
        Some(Entry { slot, spell })
    }
}

/// The places on the skin's book's open pages, under the pointer or not.
type Places<'w, 's> = Query<'w, 's, (&'static Interaction, &'static BookPlace)>;

/// The skin's book's arrows, as they are clicked.
type Arrows<'w, 's> = crate::clicks::Clicks<'w, 's, TurnsPages>;

/// The skin's book under the player's clicks: its arrows turn its pages, a
/// left click on a spell puts the spell on the cursor and one on an empty
/// place takes it off, and with a scroll on the cursor a left click on an
/// empty place scribes the scroll there. A right click chooses a spell or
/// swaps the chosen one with the place clicked, and the Delete key deletes
/// the chosen spell, asking first where the player wants that, only while
/// no box takes the keyboard.
#[allow(clippy::needless_pass_by_value, clippy::too_many_lines)]
#[expect(
    clippy::match_same_arms,
    reason = "each RoF2 arm stays its own until a read of its program replaces it (6.489)"
)]
pub(crate) fn clicks(
    (keys, mouse): (crate::keys::Keys, Res<ButtonInput<MouseButton>>),
    (shown, skinned): (Res<crate::windows::Shown>, Res<crate::skinned::Skinned>),
    (online, outbox): (Res<crate::online::OnlineState>, Res<crate::outbox::Outbox>),
    (names, messages): (Res<SpellNames>, Res<crate::hud::messages::Messages>),
    (mut view, mut hand, mut chat): (ResMut<BookView>, ResMut<BookHand>, ResMut<ChatState>),
    (mut requests, mut asked, options): (
        Option<ResMut<ActionRequests>>,
        ResMut<Asked>,
        Res<crate::options::OptionsState>,
    ),
    (places, arrows): (Places, Arrows),
) {
    let world = online.world();
    let book = world.spell_book();
    answer(&mut hand, world, &messages, &mut chat);
    let open = skinned.has(WindowId::Spellbook) && shown.is_open(WindowId::Spellbook);
    // A spell the book no longer keeps in its place leaves the cursor, and
    // is no longer chosen, as both do when the book closes.
    if !open || hand.held.is_some_and(|held| !held.kept(book)) {
        hand.held = None;
    }
    let searching = view.search.active();
    if !open || searching || hand.chosen.is_some_and(|chosen| !chosen.kept(book)) {
        hand.chosen = None;
    }
    follow_deleting(
        (&mut hand, &mut asked),
        (world, &outbox),
        (requests.as_deref_mut(), &mut chat),
    );
    if !open {
        return;
    }
    // An item or coins taken onto the cursor take the place of a spell from
    // the book, so a gem can no longer memorize it; what the official client
    // does is not checked yet.
    let cursor = world.inventory().items().get(&InventorySlot::CURSOR);
    let cursor_busy = cursor.is_some() || crate::coins::on_cursor(world).is_some();
    if cursor_busy {
        hand.held = None;
    }
    let spreads = if searching {
        view.search.entries.len().div_ceil(PLACES).max(1)
    } else {
        book.map_or(1, |book| book.slots().len().div_ceil(PLACES).max(1))
    };
    let view = &mut *view;
    let page = if searching {
        &mut view.search.page
    } else {
        &mut view.spread
    };
    let old_page = *page;
    *page = (*page).min(spreads - 1);
    if !keys.focused() || view.search.changed {
        return;
    }
    for TurnsPages(forward) in arrows.iter() {
        *page = if *forward {
            (*page + 1).min(spreads - 1)
        } else {
            page.saturating_sub(1)
        };
    }
    if searching {
        if view.search.page == old_page
            && mouse.just_pressed(MouseButton::Left)
            && !cursor_busy
            && let Some((_, place)) = places
                .iter()
                .find(|(interaction, _)| **interaction == Interaction::Pressed)
        {
            hand.held = view.entry(book, place.0);
        }
        return;
    }
    if keys.input.just_pressed(KeyCode::Delete) {
        delete_key(
            (&mut hand, &mut asked),
            (world, &outbox),
            (requests.as_deref_mut(), &mut chat),
            &options.options.qol,
        );
    }
    // A right click lands on the place under the pointer.
    if mouse.just_pressed(MouseButton::Right)
        && let Some((_, place)) = places
            .iter()
            .find(|(interaction, _)| **interaction != Interaction::None)
    {
        let entry = (view.slot(place.0), view.spell(book, place.0));
        let said = choose(
            entry,
            &mut hand,
            (world, &outbox),
            (&messages, requests.as_deref_mut()),
        );
        for said in said {
            if said.1 {
                chat.refuse(said.0);
            } else {
                chat.history.push(system_line(said.0));
            }
        }
        return;
    }
    if !mouse.just_pressed(MouseButton::Left) {
        return;
    }
    let Some(place) = places
        .iter()
        .find(|(interaction, _)| **interaction == Interaction::Pressed)
        .map(|(_, place)| place.0)
    else {
        return;
    };
    let slot = view.slot(place);
    let in_place = view.spell(book, place);
    // The Titanium program's press takes any item on the cursor and refuses
    // one that is not a usable scroll (R27 check 4); the Mac-era program is
    // unread, so another item there leaves the book as it is.
    let titanium = match online.world().generation() {
        eq_client_core::GameDialect::Titanium => true,
        // Titanium's, inferred for RoF2 (6.489).
        eq_client_core::GameDialect::Rof2 => true,
        eq_client_core::GameDialect::EqMac => false,
    };
    match (cursor, in_place) {
        (Some(item), _) if item.scroll_spell.is_some() || titanium => {
            let refusal = scribe(
                (&online, &outbox),
                (slot, in_place, item.scroll_spell),
                (&names, &messages),
                requests.as_deref_mut(),
            );
            if let Some(said) = refusal {
                chat.refuse(said);
            }
        }
        (Some(_), _) => (),
        (None, Some(spell)) => hand.held = Some(Entry { slot, spell }),
        (None, None) => hand.held = None,
    }
}

/// Names the spell in each place of the skin's book under the pointer, with
/// its base mana, cast time and range, as the client's own list does, and
/// marks the place of the spell a right click chose.
#[allow(clippy::needless_pass_by_value)] // Bevy system parameters are value wrappers.
pub(crate) fn present(
    online: Res<crate::online::OnlineState>,
    (view, names, hand): (Res<BookView>, Res<SpellNames>, Res<BookHand>),
    mut places: Query<(&BookPlace, &mut crate::tooltip::Tooltip, &mut Node), Without<ChosenMark>>,
    mut marks: Query<(&ChosenMark, &mut Node)>,
) {
    let book = online.world().spell_book();
    let searching = view.search.active();
    for (place, mut tooltip, mut node) in &mut places {
        let entry = view.entry(book, place.0);
        let wanted = entry.map_or_else(String::new, |Entry { slot, spell }| {
            if searching {
                return format!(
                    "{} · Book slot {}\n{}",
                    names.label(spell),
                    slot + 1,
                    names.details(spell)
                );
            }
            format!("{}\n{}", names.label(spell), names.details(spell))
        });
        let display = if searching && entry.is_none() {
            Display::None
        } else {
            Display::Flex
        };
        if node.display != display {
            node.display = display;
        }
        if tooltip.0 != wanted {
            tooltip.0 = wanted;
        }
    }
    for (ChosenMark(place), mut node) in &mut marks {
        let selection = if searching { hand.held } else { hand.chosen };
        let chosen = selection.is_some() && selection == view.entry(book, *place);
        let display = if chosen { Display::Flex } else { Display::None };
        if node.display != display {
            node.display = display;
        }
    }
}

/// Replaces the XML's sample button background as the book program does:
/// an empty slot uses `A_SpellBookSlot`; occupied slots use the beneficial
/// or detrimental background (`EQMac` 0x4352ff, 0x409520). Skin-defined hover
/// and disabled states still take precedence over that normal background.
/// Only the Mac-era draw is read; that Titanium's book swaps the same two
/// backgrounds by its file's column 83 is inferred from the shared skin
/// pieces (recording checklist 6.376).
#[allow(clippy::needless_pass_by_value)] // Bevy system parameters.
pub(crate) fn frames(
    online: Res<crate::online::OnlineState>,
    (view, names): (Res<BookView>, Res<SpellNames>),
    mut art: crate::sheets::Art,
    mut places: Query<(
        &BookPlace,
        &crate::skinned::SkinButton,
        &Interaction,
        Has<crate::skinned::Greyed>,
        &mut ImageNode,
    )>,
) {
    for (place, crate::skinned::SkinButton(look), interaction, greyed, mut image) in &mut places {
        let state = if greyed {
            look.disabled.as_ref()
        } else if *interaction != Interaction::None {
            look.flyby.as_ref()
        } else {
            None
        };
        let normal = match view.spell(online.world().spell_book(), place.0) {
            None => Some("A_SpellBookSlot"),
            Some(spell) => names.beneficial(spell).map(|beneficial| {
                if beneficial {
                    "BlueIconBackground"
                } else {
                    "RedIconBackground"
                }
            }),
        };
        let wanted = state
            .and_then(|piece| art.cut(piece))
            .or_else(|| normal.and_then(|name| art.named(name)))
            .or_else(|| look.normal.as_ref().and_then(|piece| art.cut(piece)));
        // Assign only on a change: a write every frame would mark every
        // slot's node changed and redo its extraction.
        if let Some(wanted) = wanted
            && (image.image != wanted.image || image.rect != wanted.rect)
        {
            *image = wanted;
        }
    }
}

/// What the chat says while a memorization, a scribe or another change to
/// the book is under way, which a move or a deletion waits for, as the
/// session refuses one meanwhile.
const BUSY: &str = "Wait for the current spell action";

/// A right click on a place: with no spell chosen, chooses the place's
/// spell, as the official client says how to swap and delete it; on the
/// chosen spell, unchooses it; on another place, swaps the chosen spell with
/// whatever is there, unless another change to the book is under way. What
/// the chat says, each line marked when it refuses.
fn choose(
    (slot, in_place): (usize, Option<u32>),
    hand: &mut BookHand,
    (world, outbox): (&eq_client_core::world::ClientWorld, &crate::outbox::Outbox),
    (messages, requests): (&crate::hud::messages::Messages, Option<&mut ActionRequests>),
) -> Vec<(Said, bool)> {
    let offered = |capability| crate::outbox::offered(world, capability);
    match hand.chosen.take() {
        Some(chosen) if chosen.slot == slot => Vec::new(),
        Some(chosen) => {
            if action_pending(world) {
                hand.chosen = Some(chosen);
                return vec![(Said::own(BUSY), true)];
            }
            let (Ok(from), Ok(to)) = (u16::try_from(chosen.slot), u16::try_from(slot)) else {
                return Vec::new();
            };
            // The outbox says why a move it holds back did not go.
            let sent = outbox.post_book_edit(world, |stamp| {
                ClientCommand::Spellbook(stamp.on(SpellbookCommand::Swap {
                    from,
                    to,
                    from_spell: chosen.spell,
                    to_spell: in_place,
                }))
            });
            let Ok(receipt) = sent else {
                return Vec::new();
            };
            hand.editing = Some(PendingEdit {
                kind: Edit::Moving,
                receipt,
            });
            if let Some(requests) = requests {
                // The move is the book's change now, not a memorization or a
                // scribe for the gauges and the chat's lines to follow.
                requests.book = None;
            }
            vec![(messages.said_text(1388, "Moving the spell."), false)]
        }
        None => {
            let Some(spell) = in_place else {
                return Vec::new();
            };
            let (moving, deleting) = (
                offered(Capability::MovingSpells),
                offered(Capability::DeletingSpells),
            );
            if !moving && !deleting {
                return vec![(Said::own(crate::outbox::UNAVAILABLE), true)];
            }
            hand.chosen = Some(Entry { slot, spell });
            let mut said = Vec::new();
            if moving {
                let fallback = "Right-click another place to swap the two.";
                said.push((messages.said_text(12046, fallback), false));
            }
            if deleting {
                let fallback = "The Delete key deletes the chosen spell for good.";
                said.push((messages.said_text(4027, fallback), false));
            }
            said
        }
    }
}

/// The Delete key: asks whether to delete the chosen spell where the player
/// wants to be asked and the session deletes spells at all, or else deletes
/// it. The chat says why either waits, and the outbox why a deletion it
/// holds back did not go.
fn delete_key(
    (hand, asked): (&mut BookHand, &mut Asked),
    (world, outbox): (&eq_client_core::world::ClientWorld, &crate::outbox::Outbox),
    (requests, chat): (Option<&mut ActionRequests>, &mut ChatState),
    qol: &eq_client_core::qol::Settings,
) {
    let refusal = if qol.on(Fix::AskBeforeDeletingSpells)
        && crate::outbox::offered(world, Capability::DeletingSpells)
    {
        ask_deleting(hand, world, asked)
    } else {
        delete(hand, world, outbox, requests)
    };
    if let Some(refusal) = refusal {
        chat.refuse(refusal);
    }
}

/// The Delete key where the player is asked first: asks whether to delete
/// the spell a right click chose, unless another change to the book is
/// under way; what the chat says if it waits.
fn ask_deleting(
    hand: &BookHand,
    world: &eq_client_core::world::ClientWorld,
    asked: &mut Asked,
) -> Option<Said> {
    let chosen = hand.chosen?;
    if action_pending(world) {
        return Some(Said::own(BUSY));
    }
    // A question already waiting stays: this one, as when Delete is pressed
    // again, or another, which the dialog shows until it is answered.
    let _ = asked.ask(chosen.deleting());
    None
}

/// Follows the question whether to delete the chosen spell: takes it back
/// once that spell is no longer the chosen one, as when the book closes,
/// and once it is answered, Yes deletes the spell, unless another change to
/// the book is under way, which the chat then says, and No keeps it, no
/// longer chosen.
fn follow_deleting(
    (hand, asked): (&mut BookHand, &mut Asked),
    (world, outbox): (&eq_client_core::world::ClientWorld, &crate::outbox::Outbox),
    (requests, chat): (Option<&mut ActionRequests>, &mut ChatState),
) {
    if let Some(question @ Question::DeleteSpell { .. }) = asked.question()
        && hand.chosen.map(Entry::deleting) != Some(question)
    {
        asked.withdraw();
    }
    match hand
        .chosen
        .and_then(|chosen| asked.answer(chosen.deleting()))
    {
        Some(true) => {
            if let Some(refusal) = delete(hand, world, outbox, requests) {
                chat.refuse(refusal);
            }
        }
        Some(false) => hand.chosen = None,
        None => (),
    }
}

/// The Delete key: deletes the spell a right click chose, unless another
/// change to the book is under way; what the chat says if it waits. Its
/// answer is said once the server gives it (`answer`).
fn delete(
    hand: &mut BookHand,
    world: &eq_client_core::world::ClientWorld,
    outbox: &crate::outbox::Outbox,
    requests: Option<&mut ActionRequests>,
) -> Option<Said> {
    let chosen = hand.chosen?;
    if action_pending(world) {
        return Some(Said::own(BUSY));
    }
    hand.chosen = None;
    let slot = u16::try_from(chosen.slot).ok()?;
    // The outbox says why a deletion it holds back did not go.
    let sent = outbox.post_book_edit(world, |stamp| {
        ClientCommand::Spellbook(stamp.on(SpellbookCommand::Delete {
            slot,
            spell_id: chosen.spell,
        }))
    });
    if let Ok(receipt) = sent {
        hand.editing = Some(PendingEdit {
            kind: Edit::Deleting,
            receipt,
        });
        if let Some(requests) = requests {
            // The deletion is the book's change now, not a memorization or a
            // scribe for the gauges and the chat's lines to follow.
            requests.book = None;
        }
    }
    None
}

/// Says how the server answered a deletion or a move, once it has: a
/// deletion is done or the spell stays, in the official words; a move the
/// session refused says why, in its words, as the official client's line
/// for a move was said as it went.
fn answer(
    hand: &mut BookHand,
    world: &eq_client_core::world::ClientWorld,
    messages: &crate::hud::messages::Messages,
    chat: &mut ChatState,
) {
    let Some(edit) = hand.editing.as_ref() else {
        return;
    };
    if world.ended() || !edit.receipt.belongs_to(world.session_id()) {
        hand.editing = None;
        return;
    }
    match (edit.kind, edit.receipt.outcome()) {
        (Edit::Deleting, Some(BookActionStatus::Confirmed)) => chat.history.push(system_line(
            messages.said_text(4028, "The spell is gone from the book."),
        )),
        (Edit::Deleting, Some(BookActionStatus::Rejected(_) | BookActionStatus::Cancelled(_))) => {
            chat.history.push(system_line(
                messages.said_text(4029, "The spell stays in the book."),
            ));
        }
        (
            Edit::Moving,
            Some(BookActionStatus::Rejected(reason) | BookActionStatus::Cancelled(reason)),
        ) => {
            chat.refuse(Said::own(reason));
        }
        (Edit::Moving, Some(BookActionStatus::Confirmed)) => (),
        (_, Some(BookActionStatus::Unconfirmed)) => {
            chat.refuse("Spellbook change unconfirmed.");
        }
        _ => return,
    }
    hand.editing = None;
}

/// Scribes the scroll on the cursor into this empty place of the book; what
/// the chat says if it does not.
#[expect(
    clippy::match_same_arms,
    reason = "each RoF2 arm stays its own until a read of its program replaces it (6.489)"
)]
fn scribe(
    (online, outbox): (&crate::online::OnlineState, &crate::outbox::Outbox),
    (slot, in_place, scroll): (usize, Option<u32>, Option<u32>),
    (names, messages): (&SpellNames, &crate::hud::messages::Messages),
    requests: Option<&mut ActionRequests>,
) -> Option<Said> {
    let world = online.world();
    let book = world.spell_book();
    // Titanium's press tests these in its own order (R27), in
    // `prepare_scribe`; the Mac-era press keeps this client's earlier order.
    match world.generation() {
        eq_client_core::GameDialect::Titanium => {}
        // Titanium's, inferred for RoF2 (6.489).
        eq_client_core::GameDialect::Rof2 => {}
        eq_client_core::GameDialect::EqMac => {
            let scroll = scroll?;
            if in_place.is_some() {
                return ScribeRefusal::PlaceTaken.said(messages);
            }
            if book.is_some_and(|book| book.slots().contains(&Some(scroll))) {
                return ScribeRefusal::AlreadyScribed(names.label(scroll)).said(messages);
            }
            if action_pending(world) {
                return Some(Said::own(ScribeRefusal::Busy.to_string()));
            }
        }
    }
    // The outbox says why a scribe it holds back did not go.
    let stamp = outbox.stamp(world).ok()?;
    let command = match prepare_scribe(Some(online), book, Some(stamp), Some(slot), names) {
        Ok(command) => command,
        Err(refusal) => return refusal.said(messages),
    };
    let eq_client_core::ClientCommand::Spellbook(Stamped {
        command: SpellbookCommand::Scribe {
            spell_id: scroll, ..
        },
        ..
    }) = command
    else {
        return None;
    };
    let receipt = outbox.send_book_edit(world, command).ok()?;
    note(
        requests,
        (BookChange::Scribe, scroll, receipt),
        format!("Scribing {}", names.label(scroll)),
    );
    None
}

/// Memorizes the spell picked up from the book into the gem the player
/// clicked; what the chat says if it does not. A spell memorized already
/// stays where it is, as the official client refuses it.
pub(crate) fn memorize(
    held: Entry,
    gem: u8,
    (online, outbox): (&crate::online::OnlineState, &crate::outbox::Outbox),
    (names, messages): (&SpellNames, &crate::hud::messages::Messages),
    requests: Option<&mut ActionRequests>,
) -> Option<Said> {
    let world = online.world();
    if !held.kept(world.spell_book()) {
        return Some(Said::own("That spell is no longer in its book slot."));
    }
    if world.gems().contains(&Some(held.spell)) {
        return Some(messages.said_text(12052, "That spell is in a gem already."));
    }
    if super::memorize_pending(world) {
        return Some(Said::own("Wait for the current spell action"));
    }
    // The outbox says why a memorization it holds back did not go.
    let (spell, receipt) = super::request_memorize(
        Some(online),
        world.spell_book(),
        Some(outbox),
        (Some(held.spell), Some(held.slot)),
        gem,
        names,
    )
    .ok()?;
    note(
        requests,
        (BookChange::Memorize, spell, receipt),
        format!("Memorizing {} into gem {}", names.label(spell), gem + 1),
    );
    None
}

#[cfg(test)]
mod tests {
    use super::*;
    use eq_client_core::{SpellUpdate, WorldEvent, WorldUpdate, world::Link};

    /// The spellbook command a sent command carries.
    fn book(command: ClientCommand) -> SpellbookCommand {
        match command {
            ClientCommand::Spellbook(stamped) => stamped.command,
            other => panic!("not a spellbook command: {other:?}"),
        }
    }

    fn scroll(spell: u32) -> eq_client_core::inventory::InventoryItem {
        eq_client_core::inventory::InventoryItem {
            activation: eq_client_core::inventory::ItemActivation::default(),
            scroll_spell: Some(spell),
            book: None,
            rules: eq_client_core::inventory::ItemPlacement {
                item_type: 20,
                ..eq_client_core::inventory::ItemPlacement::default()
            },
            slot: InventorySlot::CURSOR,
            details: eq_client_core::ItemDetails {
                base_held_model: None,
                equipment: None,
                bonuses: None,
                id: 15000 + spell,
                name: "Synthetic scroll".into(),
                lore: String::new(),
                weight_tenths: 1,
                slots: 0,
                classes: 1,
                races: 1,
                flags: Vec::new(),
                stats: Vec::new(),
                price: None,
                icon: None,
            },
            stack_count: None,
            charges: 1,
            bag_slots: 0,
            augments: Default::default(),
        }
    }

    /// A player whose book holds spell 42 in its second place.
    fn online() -> crate::online::OnlineState {
        let mut online = crate::online::OnlineState::new(true);
        crate::online::testing::admit(&mut online, 7, crate::online::testing::player(1));
        let mut book = eq_client_core::SpellBook::default();
        book.apply(&eq_client_core::SpellUpdate::Slot {
            slot: 1,
            spell_id: 42,
            mode: 0,
        });
        crate::online::testing::news(&mut online, [eq_client_core::WorldEvent::SpellBook(book)]);
        online
    }

    #[test]
    fn book_slots_resolve_empty_occupied_and_hover_art_from_sidl() {
        let mut app = App::new();
        app.init_resource::<Assets<Image>>();
        crate::sheets::testing::blank(&mut app);
        let frame = |name, x| {
            format!(
                "<Ui2DAnimation item=\"{name}\"><Frames>\
            <Texture>spells01.tga</Texture><Location><X>{x}</X><Y>0</Y></Location>\
            <Size><CX>8</CX><CY>8</CY></Size></Frames></Ui2DAnimation>"
            )
        };
        let definitions = format!(
            "<XML>{}{}{}{}</XML>",
            frame("A_SpellBookSlot", 0),
            frame("BlueIconBackground", 10),
            frame("RedIconBackground", 20),
            frame("Hover", 30)
        );
        crate::sheets::testing::definitions(&mut app, &definitions);
        let mut fields = vec!["0"; 147];
        fields[0] = "42";
        fields[71] = "1";
        fields[131] = "5";
        let names = SpellNames::parse_for(
            &fields.join("^"),
            eq_client_assets::ui::InstalledClient::EqMac,
        );
        app.insert_resource(online())
            .insert_resource(names)
            .init_resource::<BookView>()
            .insert_resource(crate::ViewerSettings(crate::ViewerConfig {
                eq_directory: Some("synthetic-install".into()),
                ..default()
            }))
            .add_systems(Update, frames);
        let spawn = |app: &mut App, place| {
            app.world_mut()
                .spawn((
                    BookPlace(place),
                    crate::skinned::SkinButton(eq_client_assets::sidl::ButtonLook {
                        flyby: Some(eq_client_assets::sidl::Piece {
                            texture: "spells01.tga".into(),
                            x: 30,
                            y: 0,
                            width: 8,
                            height: 8,
                        }),
                        ..default()
                    }),
                    Interaction::None,
                    ImageNode::default(),
                ))
                .id()
        };
        let empty = spawn(&mut app, 0);
        let occupied = spawn(&mut app, 1);
        let rect = |app: &App, entity| app.world().get::<ImageNode>(entity).unwrap().rect;
        app.update();
        assert_eq!(rect(&app, empty), Some(Rect::new(0.0, 0.0, 8.0, 8.0)));
        assert_eq!(rect(&app, occupied), Some(Rect::new(10.0, 0.0, 18.0, 8.0)));
        *app.world_mut().get_mut::<Interaction>(occupied).unwrap() = Interaction::Hovered;
        app.update();
        assert_eq!(rect(&app, occupied), Some(Rect::new(30.0, 0.0, 38.0, 8.0)));
        *app.world_mut().get_mut::<Interaction>(occupied).unwrap() = Interaction::None;
        fields[71] = "0";
        app.insert_resource(SpellNames::parse_for(
            &fields.join("^"),
            eq_client_assets::ui::InstalledClient::EqMac,
        ));
        app.update();
        assert_eq!(rect(&app, occupied), Some(Rect::new(20.0, 0.0, 28.0, 8.0)));
        app.world_mut().resource_mut::<BookView>().spread = 1;
        app.update();
        assert_eq!(rect(&app, occupied), Some(Rect::new(0.0, 0.0, 8.0, 8.0)));
    }

    #[test]
    fn a_place_on_the_open_pages_is_its_place_in_the_book() {
        let view = BookView {
            spread: 2,
            ..default()
        };
        assert_eq!(view.slot(0), 32);
        assert_eq!(view.slot(15), 47);
        let online = online();
        let first = BookView::default();
        assert_eq!(first.spell(online.world().spell_book(), 1), Some(42));
        assert_eq!(first.spell(online.world().spell_book(), 0), None);
        assert_eq!(view.spell(None, 1), None);
    }

    #[test]
    fn a_scroll_is_scribed_into_the_empty_place_clicked_and_refused_elsewhere() {
        let mut online = online();
        crate::online::testing::inventory(
            &mut online,
            eq_client_core::inventory::InventoryUpdate::Snapshot(vec![scroll(73)]),
        );
        let (queue, sent) = std::sync::mpsc::sync_channel(4);
        let outbox = crate::outbox::Outbox::new(Some(queue));
        let names = SpellNames::parse("73^Synthetic spell");
        let messages = crate::hud::messages::Messages::default();
        let mut requests = ActionRequests::default();
        // The place holds a spell.
        let refused = scribe(
            (&online, &outbox),
            (1, Some(42), Some(73)),
            (&names, &messages),
            Some(&mut requests),
        );
        assert!(refused.is_some());
        assert!(sent.try_recv().is_err());
        // An empty place takes it, where it was clicked.
        let scribed = scribe(
            (&online, &outbox),
            (5, None, Some(73)),
            (&names, &messages),
            Some(&mut requests),
        );
        assert_eq!(scribed, None);
        assert!(matches!(
            sent.try_recv().unwrap(),
            ClientCommand::Spellbook(Stamped {
                command: SpellbookCommand::Scribe {
                    slot: 5,
                    spell_id: 73,
                    ..
                },
                ..
            })
        ));
        let request = requests.book.unwrap();
        assert_eq!(request.change, BookChange::Scribe);
        assert_eq!(request.label, "Scribing Synthetic spell");
        // A scroll for a spell the book has already is refused.
        crate::online::testing::inventory(
            &mut online,
            eq_client_core::inventory::InventoryUpdate::Snapshot(vec![scroll(42)]),
        );
        let refused = scribe(
            (&online, &outbox),
            (6, None, Some(42)),
            (&names, &messages),
            None,
        );
        assert!(refused.is_some());
        assert!(sent.try_recv().is_err());
    }

    /// The Titanium press's refusal for this cursor item clicked into book
    /// place `slot`: what the chat says, with nothing sent and the item
    /// still on the cursor.
    #[allow(clippy::needless_pass_by_value)] // Cases build each item for one press.
    fn press(
        item: eq_client_core::inventory::InventoryItem,
        slot: usize,
        spells: &str,
    ) -> Option<Said> {
        let mut online = online();
        crate::online::testing::inventory(
            &mut online,
            eq_client_core::inventory::InventoryUpdate::Snapshot(vec![item.clone()]),
        );
        let (queue, sent) = std::sync::mpsc::sync_channel(4);
        let outbox = crate::outbox::Outbox::new(Some(queue));
        let names = SpellNames::parse(spells);
        // A table with the program's ids, in placeholder words.
        let messages = crate::hud::messages::Messages::parse(
            "EQST0002\n0 1\n181 line 181\n6192 line 6192\n12047 line 12047\n\
             12048 line 12048 %1 %2\n12050 line 12050\n12051 line 12051\n",
        );
        let in_place = online
            .world()
            .spell_book()
            .and_then(|book| book.slots()[slot]);
        let said = scribe(
            (&online, &outbox),
            (slot, in_place, item.scroll_spell),
            (&names, &messages),
            None,
        );
        assert!(sent.try_recv().is_err(), "a refused press sent a request");
        assert_eq!(
            online
                .world()
                .inventory()
                .items()
                .get(&InventorySlot::CURSOR),
            Some(&item)
        );
        said
    }

    #[allow(clippy::unnecessary_wraps)] // Compared with what a press returns.
    fn official(text: &str) -> Option<Said> {
        Some(Said::official(text))
    }

    #[test]
    fn the_titanium_press_refuses_in_the_programs_order_by_its_string_ids() {
        // Spell 73 is level 1 for the player's class (warrior); 74 level 2;
        // 75 has no warrior level.
        let mut fields = vec![""; 120];
        let mut spells = String::new();
        for (id, level) in [("73", "1"), ("74", "2"), ("75", "255")] {
            fields[0] = id;
            fields[1] = "Synthetic spell";
            fields[104] = level;
            spells.push_str(&fields.join("^"));
            spells.push('\n');
        }
        // Check 4: not a scroll (item type), or one the class cannot use.
        let mut not_scroll = scroll(73);
        not_scroll.rules.item_type = 0;
        assert_eq!(press(not_scroll, 5, &spells), official("line 181"));
        let mut other_class = scroll(73);
        other_class.details.classes = 2;
        assert_eq!(press(other_class.clone(), 5, &spells), official("line 181"));
        // The class test comes before the place, the book and the level.
        other_class.scroll_spell = Some(74);
        assert_eq!(press(other_class, 1, &spells), official("line 181"));
        // Check 5, then 6: the place holds a spell; the book has it.
        assert_eq!(press(scroll(74), 1, &spells), official("line 12051"));
        assert_eq!(press(scroll(42), 5, &spells), official("line 12050"));
        // Check 7: no level for the class; above the player's level, with
        // the level and the spell's name.
        assert_eq!(press(scroll(75), 5, &spells), official("line 12047"));
        assert_eq!(
            press(scroll(74), 5, &spells),
            official("line 12048 2 Synthetic spell")
        );
        // The level comes before the stack.
        let mut stack = scroll(74);
        stack.stack_count = Some(2);
        assert_eq!(
            press(stack.clone(), 5, &spells),
            official("line 12048 2 Synthetic spell")
        );
        // Check 8: a stack of two or more.
        stack.scroll_spell = Some(73);
        assert_eq!(press(stack, 5, &spells), official("line 6192"));
        // Without the installed strings, this client's words say it.
        let mut not_scroll = scroll(73);
        not_scroll.rules.item_type = 0;
        let mut online = online();
        crate::online::testing::inventory(
            &mut online,
            eq_client_core::inventory::InventoryUpdate::Snapshot(vec![not_scroll]),
        );
        let (queue, _sent) = std::sync::mpsc::sync_channel(4);
        let said = scribe(
            (&online, &crate::outbox::Outbox::new(Some(queue))),
            (5, None, None),
            (
                &SpellNames::parse(&spells),
                &crate::hud::messages::Messages::default(),
            ),
            None,
        );
        assert_eq!(
            said,
            Some(Said::own("That is not a scroll you can scribe."))
        );
    }

    #[test]
    fn a_pending_spell_action_returns_silently_on_titanium_and_says_so_on_the_mac_era() {
        for (generation, said) in [
            (eq_client_core::GameDialect::Titanium, None),
            (
                eq_client_core::GameDialect::EqMac,
                Some(Said::own("Wait for the current spell action")),
            ),
        ] {
            let mut online = online();
            let player = online.world().player().unwrap().clone();
            let mut world = eq_client_core::world::ClientWorld::default();
            world.carry_as(generation);
            crate::online::testing::set_world(&mut online, world);
            crate::online::testing::admit(&mut online, 7, player);
            let mut book = eq_client_core::SpellBook::default();
            book.apply(&eq_client_core::SpellUpdate::Slot {
                slot: 1,
                spell_id: 42,
                mode: 0,
            });
            crate::online::testing::news(
                &mut online,
                [
                    eq_client_core::WorldEvent::SpellBook(book),
                    eq_client_core::WorldEvent::BookAction(
                        eq_client_core::BookActionStatus::Preparing,
                    ),
                ],
            );
            crate::online::testing::inventory(
                &mut online,
                eq_client_core::inventory::InventoryUpdate::Snapshot(vec![scroll(73)]),
            );
            let (queue, sent) = std::sync::mpsc::sync_channel(4);
            let refused = scribe(
                (&online, &crate::outbox::Outbox::new(Some(queue))),
                (5, None, Some(73)),
                (
                    &SpellNames::parse("73^Synthetic spell"),
                    &crate::hud::messages::Messages::default(),
                ),
                None,
            );
            assert_eq!(refused, said, "{generation:?}");
            assert!(sent.try_recv().is_err());
        }
    }

    #[test]
    fn the_mac_era_press_keeps_its_earlier_rules() {
        let mut online = online();
        let player = online.world().player().unwrap().clone();
        let mut world = eq_client_core::world::ClientWorld::default();
        world.carry_as(eq_client_core::GameDialect::EqMac);
        crate::online::testing::set_world(&mut online, world);
        crate::online::testing::admit(&mut online, 7, player);
        crate::online::testing::news(
            &mut online,
            [eq_client_core::WorldEvent::SpellBook(
                eq_client_core::SpellBook::default(),
            )],
        );
        // A stack of a class's unusable scroll typed as no scroll, above
        // the player's level: none of the Titanium press's tests apply.
        let mut item = scroll(74);
        item.rules.item_type = 0;
        item.details.classes = 2;
        item.stack_count = Some(2);
        crate::online::testing::inventory(
            &mut online,
            eq_client_core::inventory::InventoryUpdate::Snapshot(vec![item]),
        );
        let (queue, sent) = std::sync::mpsc::sync_channel(4);
        let mut fields = vec![""; 120];
        fields[0] = "74";
        fields[104] = "2";
        let said = scribe(
            (&online, &crate::outbox::Outbox::new(Some(queue))),
            (5, None, Some(74)),
            (
                &SpellNames::parse(&fields.join("^")),
                &crate::hud::messages::Messages::default(),
            ),
            None,
        );
        assert_eq!(said, None);
        assert!(matches!(
            sent.try_recv().unwrap(),
            ClientCommand::Spellbook(Stamped {
                command: SpellbookCommand::Scribe {
                    slot: 5,
                    spell_id: 74,
                    ..
                },
                ..
            })
        ));
    }

    #[test]
    fn a_right_click_chooses_a_spell_to_swap_or_delete_and_says_how() {
        let mut online = online();
        let (queue, sent) = std::sync::mpsc::sync_channel(4);
        let outbox = crate::outbox::Outbox::new(Some(queue));
        let messages = crate::hud::messages::Messages::default();
        let mut hand = BookHand::default();
        // An empty place chooses nothing.
        let said = choose(
            (0, None),
            &mut hand,
            (online.world(), &outbox),
            (&messages, None),
        );
        assert_eq!(said, Vec::new());
        assert_eq!(hand.chosen, None);
        // A spell is chosen, with how to swap it and how to delete it.
        let said = choose(
            (1, Some(42)),
            &mut hand,
            (online.world(), &outbox),
            (&messages, None),
        );
        assert_eq!(said.len(), 2);
        assert!(said.iter().all(|(_, refused)| !refused));
        assert_eq!(hand.chosen, Some(Entry { slot: 1, spell: 42 }));
        // A right click on it again unchooses it.
        let said = choose(
            (1, Some(42)),
            &mut hand,
            (online.world(), &outbox),
            (&messages, None),
        );
        assert_eq!(said, Vec::new());
        assert!(hand.chosen.is_none());
        // A right click on another place swaps the two.
        choose(
            (1, Some(42)),
            &mut hand,
            (online.world(), &outbox),
            (&messages, None),
        );
        let said = choose(
            (9, None),
            &mut hand,
            (online.world(), &outbox),
            (&messages, None),
        );
        assert_eq!(said.len(), 1);
        assert_eq!(
            book(sent.try_recv().unwrap()),
            SpellbookCommand::Swap {
                from: 1,
                to: 9,
                from_spell: 42,
                to_spell: None,
            }
        );
        assert!(hand.chosen.is_none());
        // The worker confirms the swap before forwarding the new slots.
        for event in [
            WorldEvent::BookAction(BookActionStatus::Confirmed),
            WorldEvent::Spell(SpellUpdate::BookSwap { from: 1, to: 9 }),
        ] {
            crate::online::testing::book_news(&mut online, &outbox, event);
        }
        // The Delete key deletes the chosen spell; the answer is said once
        // the server gives it.
        choose(
            (9, Some(42)),
            &mut hand,
            (online.world(), &outbox),
            (&messages, None),
        );
        delete(&mut hand, online.world(), &outbox, None);
        assert_eq!(
            book(sent.try_recv().unwrap()),
            SpellbookCommand::Delete {
                slot: 9,
                spell_id: 42,
            }
        );
        let mut chat = ChatState::default();
        answer(&mut hand, online.world(), &messages, &mut chat);
        assert_eq!(chat.newest(), "");
        for status in [BookActionStatus::AwaitingReply, BookActionStatus::Confirmed] {
            crate::online::testing::book_news(&mut online, &outbox, WorldEvent::BookAction(status));
            answer(&mut hand, online.world(), &messages, &mut chat);
            assert_eq!(chat.newest(), "");
        }
        outbox.interrupt_book(online.world().session_id());
        answer(&mut hand, online.world(), &messages, &mut chat);
        assert!(hand.editing.is_some());
        assert_eq!(chat.newest(), "");

        crate::online::testing::book_news(
            &mut online,
            &outbox,
            WorldEvent::Spell(SpellUpdate::BookDeletion {
                slot: 9,
                success: true,
            }),
        );
        answer(&mut hand, online.world(), &messages, &mut chat);
        assert_eq!(chat.newest(), "The spell is gone from the book.");
        // With nothing chosen, the key does nothing.
        delete(&mut hand, online.world(), &outbox, None);
        assert!(sent.try_recv().is_err());
    }

    #[test]
    fn a_late_delete_updates_the_book_without_claiming_a_timed_out_result() {
        let mut online = online();
        let mut hand = BookHand {
            chosen: Some(Entry { slot: 1, spell: 42 }),
            ..BookHand::default()
        };
        let (queue, sent) = std::sync::mpsc::sync_channel(1);
        let outbox = crate::outbox::Outbox::new(Some(queue));
        let messages = crate::hud::messages::Messages::default();
        let mut chat = ChatState::default();
        delete(&mut hand, online.world(), &outbox, None);
        assert!(matches!(
            sent.try_recv().unwrap(),
            ClientCommand::Spellbook(Stamped {
                command: SpellbookCommand::Delete {
                    slot: 1,
                    spell_id: 42,
                    ..
                },
                ..
            })
        ));

        crate::online::testing::book_news(
            &mut online,
            &outbox,
            WorldEvent::BookAction(BookActionStatus::AwaitingReply),
        );
        answer(&mut hand, online.world(), &messages, &mut chat);
        assert!(hand.editing.is_some());
        crate::online::testing::book_news(
            &mut online,
            &outbox,
            WorldEvent::BookAction(BookActionStatus::Unconfirmed),
        );
        answer(&mut hand, online.world(), &messages, &mut chat);
        assert!(hand.editing.is_none());
        assert_eq!(online.world().spell_book().unwrap().slots()[1], Some(42));
        assert_eq!(chat.newest(), "Spellbook change unconfirmed.");

        crate::online::testing::book_news(
            &mut online,
            &outbox,
            WorldEvent::Spell(SpellUpdate::BookDeletion {
                slot: 1,
                success: true,
            }),
        );
        answer(&mut hand, online.world(), &messages, &mut chat);
        assert!(hand.editing.is_none());
        assert_eq!(online.world().spell_book().unwrap().slots()[1], None);
        assert_eq!(chat.newest(), "Spellbook change unconfirmed.");
        assert!(sent.try_recv().is_err());
    }

    /// An app with the skin's book open, a spell chosen in place 1, and the
    /// confirmation dialog's buttons answering before the book's clicks.
    fn book_app() -> (App, std::sync::mpsc::Receiver<ClientCommand>) {
        let mut app = crate::testing::app();
        let (queue, sent) = std::sync::mpsc::sync_channel(4);
        let hand = BookHand {
            chosen: Some(Entry { slot: 1, spell: 42 }),
            ..BookHand::default()
        };
        let mut shown = crate::windows::Shown::default();
        shown.open(WindowId::Spellbook);
        app.insert_resource(online())
            .insert_resource(crate::outbox::Outbox::new(Some(queue)))
            .insert_resource(crate::skinned::Skinned::of(&[WindowId::Spellbook]))
            .insert_resource(shown)
            .insert_resource(hand)
            .add_systems(Update, (crate::confirm::buttons, clicks).chain());
        (app, sent)
    }

    /// Presses the Delete key afresh.
    fn press_delete(app: &mut App) {
        let mut keys = app.world_mut().resource_mut::<ButtonInput<KeyCode>>();
        keys.reset(KeyCode::Delete);
        keys.press(KeyCode::Delete);
    }

    /// Answers the confirmation dialog, with the key let go.
    fn answer_dialog(app: &mut App, yes: bool) {
        app.world_mut()
            .resource_mut::<ButtonInput<KeyCode>>()
            .reset(KeyCode::Delete);
        let answer = app
            .world_mut()
            .spawn((Interaction::None, crate::confirm::AnswerButton(yes)))
            .id();
        crate::clicks::testing::click(app, answer);
    }

    #[test]
    fn the_delete_key_asks_first_and_only_while_no_box_has_the_keyboard() {
        let (mut app, sent) = book_app();
        let question = Question::DeleteSpell { slot: 1, spell: 42 };
        // A Delete typed in the chat box asks nothing.
        app.world_mut()
            .resource_mut::<crate::keys::Typing>()
            .composing = true;
        press_delete(&mut app);
        app.update();
        assert_eq!(app.world().resource::<Asked>().question(), None);
        // With the game holding the keyboard, it asks first.
        app.world_mut()
            .resource_mut::<crate::keys::Typing>()
            .composing = false;
        app.update();
        assert!(sent.try_recv().is_err());
        assert_eq!(app.world().resource::<Asked>().question(), Some(question));
        // No keeps the spell, no longer chosen.
        answer_dialog(&mut app, false);
        app.update();
        assert!(sent.try_recv().is_err());
        assert!(app.world().resource::<BookHand>().chosen.is_none());
        // Chosen again, Yes deletes it.
        app.world_mut().resource_mut::<BookHand>().chosen = Some(Entry { slot: 1, spell: 42 });
        press_delete(&mut app);
        app.update();
        answer_dialog(&mut app, true);
        app.update();
        assert!(matches!(
            sent.try_recv().unwrap(),
            ClientCommand::Spellbook(Stamped {
                command: SpellbookCommand::Delete {
                    slot: 1,
                    spell_id: 42,
                    ..
                },
                ..
            })
        ));
        assert!(app.world().resource::<BookHand>().chosen.is_none());
        // Closing the book takes a question back.
        app.world_mut().resource_mut::<BookHand>().chosen = Some(Entry { slot: 1, spell: 42 });
        press_delete(&mut app);
        app.update();
        assert_eq!(app.world().resource::<Asked>().question(), Some(question));
        app.world_mut()
            .resource_mut::<crate::windows::Shown>()
            .close(WindowId::Spellbook);
        app.update();
        assert_eq!(app.world().resource::<Asked>().question(), None);
    }

    #[test]
    fn with_asking_turned_off_the_delete_key_deletes_at_once() {
        let (mut app, sent) = book_app();
        app.world_mut()
            .resource_mut::<crate::options::OptionsState>()
            .options
            .set(
                eq_client_core::options::Toggle::Qol(Fix::AskBeforeDeletingSpells),
                false,
            );
        press_delete(&mut app);
        app.update();
        assert!(matches!(
            sent.try_recv().unwrap(),
            ClientCommand::Spellbook(Stamped {
                command: SpellbookCommand::Delete {
                    slot: 1,
                    spell_id: 42,
                    ..
                },
                ..
            })
        ));
        assert_eq!(app.world().resource::<Asked>().question(), None);
    }

    #[test]
    fn a_rejected_skinned_delete_keeps_its_result_when_the_link_resumes() {
        use crate::online::{OnlineState, Updates, receive};
        use bevy::mesh::skinning::SkinnedMeshInverseBindposes;
        use eq_client_core::chat::ChatTab;
        use std::sync::{Mutex, mpsc};

        let (mut app, sent) = book_app();
        let (updates, incoming) = mpsc::channel();
        app.insert_resource(Updates(Mutex::new(Some(incoming))))
            .init_resource::<Assets<Mesh>>()
            .init_resource::<Assets<SkinnedMeshInverseBindposes>>()
            .init_resource::<Assets<StandardMaterial>>()
            .add_systems(Update, receive.before(clicks));

        press_delete(&mut app);
        app.update();
        answer_dialog(&mut app, true);
        app.update();
        assert!(matches!(
            sent.try_recv().unwrap(),
            ClientCommand::Spellbook(Stamped {
                command: SpellbookCommand::Delete {
                    slot: 1,
                    spell_id: 42,
                    ..
                },
                ..
            })
        ));

        for update in [
            WorldUpdate::Game(WorldEvent::BookAction(BookActionStatus::Rejected(
                "Server rejected spellbook deletion".into(),
            ))),
            WorldUpdate::Game(WorldEvent::Spell(SpellUpdate::BookDeletion {
                slot: 1,
                success: false,
            })),
            WorldUpdate::Connection(Link::Zoning),
        ] {
            updates.send(update).unwrap();
        }
        app.update();
        let world = app.world().resource::<OnlineState>().world();
        assert!(world.book_action_status().is_none());
        assert!(!world.connected());
        assert!(app.world().resource::<BookHand>().editing.is_none());
        assert_eq!(
            app.world().resource::<ChatState>().newest(),
            "The spell stays in the book."
        );

        updates
            .send(WorldUpdate::Connection(Link::Connected))
            .unwrap();
        app.update();
        let world = app.world().resource::<OnlineState>().world();
        assert_eq!(world.session_id(), Some(7));
        app.world()
            .resource::<crate::outbox::Outbox>()
            .post(world, |stamp| {
                ClientCommand::Spellbook(stamp.on(SpellbookCommand::Memorize {
                    preparation: None,
                    gem: 0,
                    spell_id: 42,
                }))
            })
            .unwrap();
        assert!(matches!(
            sent.try_recv().unwrap(),
            ClientCommand::Spellbook(Stamped {
                command: SpellbookCommand::Memorize { gem: 0, .. },
                ..
            })
        ));
        for event in [
            WorldEvent::BookAction(BookActionStatus::Confirmed),
            WorldEvent::Spell(SpellUpdate::Slot {
                slot: 0,
                spell_id: 42,
                mode: 1,
            }),
        ] {
            updates.send(WorldUpdate::Game(event)).unwrap();
        }
        app.update();
        let world = app.world().resource::<OnlineState>().world();
        assert_eq!(world.gem(0), Some(42));
        assert_eq!(world.spell_book().unwrap().slots()[1], Some(42));
        let chat = app.world().resource::<ChatState>();
        let lines = chat.history.lines(ChatTab::All);
        assert_eq!(
            lines
                .iter()
                .filter(|(_, line)| line.message.text == "The spell stays in the book.")
                .count(),
            1
        );
        assert!(
            lines
                .iter()
                .all(|(_, line)| line.message.text != "The spell is gone from the book.")
        );
    }

    #[test]
    fn a_session_offering_neither_swaps_nor_deletes_chooses_nothing() {
        let mut online = crate::online::OnlineState::new(true);
        crate::online::testing::news(
            &mut online,
            [eq_client_core::WorldEvent::Entered {
                capabilities: vec![Capability::Spellbook],
                choices: Vec::new(),
                session_id: 7,
                zone: "qeytoqrg".into(),
                player: Box::new(crate::online::testing::player(1)),
                far_clip: None,
                spell_landing_flag: None,
                zone_id: 0,
            }],
        );
        let (queue, _sent) = std::sync::mpsc::sync_channel(4);
        let outbox = crate::outbox::Outbox::new(Some(queue));
        let messages = crate::hud::messages::Messages::default();
        let mut hand = BookHand::default();
        let said = choose(
            (1, Some(42)),
            &mut hand,
            (online.world(), &outbox),
            (&messages, None),
        );
        assert_eq!(said.len(), 1);
        assert!(said[0].1);
        assert!(hand.chosen.is_none());
    }

    #[test]
    fn a_held_spell_goes_into_the_gem_clicked_unless_a_gem_has_it() {
        let online = online();
        let (queue, sent) = std::sync::mpsc::sync_channel(4);
        let outbox = crate::outbox::Outbox::new(Some(queue));
        let names = SpellNames::parse("42^Synthetic spell");
        let messages = crate::hud::messages::Messages::default();
        let mut requests = ActionRequests::default();
        let held = Entry { slot: 1, spell: 42 };
        assert_eq!(
            memorize(
                held,
                2,
                (&online, &outbox),
                (&names, &messages),
                Some(&mut requests)
            ),
            None
        );
        assert!(matches!(
            sent.try_recv().unwrap(),
            ClientCommand::Spellbook(Stamped {
                command: SpellbookCommand::Memorize {
                    gem: 2,
                    spell_id: 42,
                    ..
                },
                ..
            })
        ));
        let request = requests.book.unwrap();
        assert_eq!(request.change, BookChange::Memorize);
        assert_eq!(request.label, "Memorizing Synthetic spell into gem 3");
        let mut player = crate::online::testing::player(1);
        player.memorized_spells[4] = Some(42);
        let mut memorized = crate::online::OnlineState::new(true);
        crate::online::testing::admit(&mut memorized, 7, player);
        assert!(memorize(held, 2, (&memorized, &outbox), (&names, &messages), None).is_some());
        assert!(sent.try_recv().is_err());
    }
}
