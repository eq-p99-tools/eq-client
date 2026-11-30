//! Compact inventory drawer with validated slot moves and local item inspection.
pub(crate) mod auto;
pub(super) mod colors;
pub(super) mod cursor;
pub(crate) mod destruction;
pub(super) mod ground_drop;
mod interaction;
mod layout;
#[cfg(test)]
mod reading_tests;

pub(crate) use interaction::{Handed, SplitAction};

use crate::theme::{self, Size};
use bevy::prelude::*;
use eq_client_core::inventory::{Inventory, InventorySlot, InventoryUpdate};
use eq_client_core::{poisons::PoisonCommand, stamp::Stamp};

#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub(super) enum Tab {
    #[default]
    Inventory,
    Bank,
}

/// The inventory window: what it shows and the actions under way. The items
/// themselves are the world's.
#[derive(Resource, Default)]
#[allow(clippy::struct_excessive_bools)] // These flags represent independent UI and server state.
pub(super) struct InventoryState {
    colors: colors::Colors,
    pub hovered: bool,
    /// The offline preview's inventory, whose moves settle here.
    demo: bool,
    tab: Tab,
    revision: u64,
    next_use_id: u64,
    bank_open: bool,
    /// The banker in reach, by name, while the bank is open.
    banker: String,
    actions: interaction::Actions,
    destruction: destruction::Destruction,
    ground_drop: ground_drop::State,
    /// Refusals of the player's actions, on their way to the chat.
    refused: Vec<String>,
    /// What the player's actions said besides, such as a buff's fade, on
    /// their way to the chat.
    said: Vec<eq_client_core::chat::ChatLine>,
    /// Moves the offline preview settled itself, on their way to the world.
    demo_news: Vec<InventoryUpdate>,
}

/// What the inventory window draws: its own state, and the items as the
/// world has them.
#[derive(Clone, Copy)]
pub(super) struct View<'a> {
    pub state: &'a InventoryState,
    pub inventory: &'a Inventory,
}

impl InventoryState {
    /// Shows the offline preview's inventory, on the bank's tab if asked.
    pub(crate) fn preview(&mut self, bank: bool) {
        self.demo = true;
        self.bank_open = bank;
        self.banker = if bank {
            "Preview banker".into()
        } else {
            String::new()
        };
        self.tab = if bank { Tab::Bank } else { Tab::Inventory };
    }

    /// Whether a stack is being split, so the quantity picker shows.
    pub(crate) const fn splitting(&self) -> bool {
        self.actions.split.is_some()
    }

    /// Opens the quantity picker for coins of one kind in a place, with the
    /// cursor empty; a shifted click takes them all instead.
    pub(crate) fn select_coins(
        &mut self,
        place: eq_client_core::money::CoinPlace,
        coin: eq_client_core::money::Coin,
        available: u32,
    ) {
        self.actions.auto_store = false;
        self.actions.split = (available > 0).then_some(interaction::SplitSelection {
            picked: interaction::Picked::Coins(place, coin),
            revision: 0,
            amount: available,
            available,
        });
        self.revision = self.revision.wrapping_add(1);
    }

    /// The coins the quantity picker took, once, for the coins system to move.
    pub(crate) fn take_coins(&mut self) -> Option<eq_client_core::money::CoinTransfer> {
        self.actions.coins.take()
    }

    /// Whether a banker is in reach, so the bank can be opened.
    pub(crate) const fn bank_open(&self) -> bool {
        self.bank_open
    }

    /// The banker in reach, by name; empty while none is.
    pub(crate) fn banker(&self) -> &str {
        &self.banker
    }

    /// Whether Escape can cancel a pending cursor action or split.
    pub(super) const fn action_under_way(&self) -> bool {
        self.actions.auto_store
            || self.actions.split.is_some()
            || self.destruction.selecting()
            || self.ground_drop.selecting()
    }

    /// Uses the same item controller for action-bar and inventory activation.
    pub(crate) fn activate_shortcut(
        &mut self,
        slot: InventorySlot,
        online: (&super::online::OnlineState, &crate::spellbook::SpellNames),
        sender: &crate::outbox::Outbox,
        target: Option<u16>,
        casting: bool,
        before: impl FnOnce() -> Vec<eq_client_core::chat::ChatLine>,
    ) {
        self.use_slot(slot, online, sender, target, casting, before);
    }
    /// Closes personal banking as soon as admission, life, or banker proximity changes.
    fn refresh_bank_access(&mut self, online: &super::online::OnlineState) {
        if self.demo && !online.enabled {
            return;
        }
        let world = online.world();
        let banker =
            (!self.demo && world.connected() && !world.is_dead() && world.session_id().is_some())
                .then(|| world.player())
                .flatten()
                .and_then(|player| nearest_banker(world, player.position));
        let available = banker.is_some();
        self.banker = banker.unwrap_or_default();
        if self.bank_open != available {
            self.bank_open = available;
            self.actions.split = None;
            if !available && self.tab == Tab::Bank {
                self.tab = Tab::Inventory;
            }
            self.revision = self.revision.wrapping_add(1);
        }
    }

    /// Follows a change to the world's inventory: one gone stale ends the
    /// split and the automatic storage under way.
    pub fn refresh(&mut self, stale: bool) {
        if stale {
            self.actions.auto_store = false;
            self.actions.split = None;
        }
        self.revision = self.revision.wrapping_add(1);
    }

    /// Forgets the window's state along with the inventory the world forgot.
    pub fn forget(&mut self) {
        self.cancel_actions();
        self.destruction = destruction::Destruction::default();
        self.ground_drop = ground_drop::State::default();
        self.demo_news.clear();
        self.demo = false;
        self.bank_open = false;
        self.banker.clear();
        // The bank tab closes with the bank; a stale choice would show no slots.
        self.tab = Tab::Inventory;
        self.revision = self.revision.wrapping_add(1);
        self.hovered = false;
    }
}
#[derive(Component)]
pub(super) struct Panel;
#[derive(Component)]
pub(super) struct Rows;
#[derive(Component)]
pub(super) struct Status;
#[derive(Component)]
pub(super) struct HoverLabel;
#[derive(Component)]
pub(super) struct TabButton(Tab);
/// An item's place: a press on it picks the item up or puts the cursor's
/// down as it begins, unless a hold picks up from it.
#[derive(Component)]
#[require(crate::clicks::OnPress)]
pub(super) struct SlotButton(pub(super) InventorySlot);

/// The equipment layout of the skin in use, read again when the skin changes.
#[derive(Default)]
pub(super) struct SkinLayout {
    skin: Option<String>,
    layout: Option<eq_client_assets::ui::EquipmentLayout>,
}

impl SkinLayout {
    /// Reads `skin`'s layout, or the default skin's when that fails, unless this
    /// skin's is the one already read. True when the layout was read again.
    fn follow(&mut self, directory: Option<&std::path::Path>, skin: &str) -> bool {
        use eq_client_assets::ui::{DEFAULT_SKIN, equipment_layout};
        if self.skin.as_deref() == Some(skin) {
            return false;
        }
        self.skin = Some(skin.to_owned());
        self.layout = directory.and_then(|directory| {
            equipment_layout(directory, skin)
                .or_else(|error| {
                    if skin == DEFAULT_SKIN {
                        return Err(error);
                    }
                    warn!("Inventory layout of skin {skin} unavailable: {error}");
                    equipment_layout(directory, DEFAULT_SKIN)
                })
                .inspect_err(|error| warn!("Inventory skin layout unavailable: {error}"))
                .ok()
        });
        true
    }
}
#[derive(Component)]
pub(super) struct StoreCursor;
#[derive(Component)]
pub(super) struct SplitStack(InventorySlot);

#[derive(Clone, Copy, Eq, PartialEq)]
pub(super) struct RenderStamp {
    revision: u64,
    tab: Tab,
    open: bool,
    bank_open: bool,
    root: Entity,
    /// The world inventory's revision.
    inventory: u64,
}

/// Creates the inventory window, closed; the selector and its key open it.
pub(super) fn spawn(commands: &mut Commands) {
    cursor::spawn(commands);
    let frame = super::windows::frame(
        commands,
        super::windows::WindowId::Inventory,
        Node {
            width: px(600),
            max_width: percent(95),
            // Clear of the chat window below it on a 720-line screen.
            max_height: percent(55),
            overflow: Overflow::scroll_y(),
            padding: UiRect::all(px(8)),
            flex_direction: FlexDirection::Column,
            row_gap: px(6),
            display: Display::None,
            ..default()
        },
    );
    commands.entity(frame).insert((
        super::hud::HudRoot,
        Panel,
        super::windows::pointer::TakesWheel,
        ScrollPosition::default(),
    ));
    commands.entity(frame).with_children(|panel| {
        panel
            .spawn(Node {
                column_gap: px(6),
                ..default()
            })
            .with_children(|tabs| {
                for (tab, name) in [(Tab::Inventory, "Inventory"), (Tab::Bank, "Bank")] {
                    theme::button_with(tabs, TabButton(tab), name, Size::Label);
                }
            });
        panel.spawn((
            Status,
            Text::new("Inventory not received"),
            theme::font(Size::Body),
            TextColor(theme::INK),
        ));
        panel.spawn((
            HoverLabel,
            Text::new(SLOT_HELP),
            theme::font(Size::Body),
            TextColor(theme::INK_WARM),
            Node {
                min_height: px(14),
                ..default()
            },
        ));
        destruction::spawn(panel);
        ground_drop::spawn(panel);
        panel.spawn((
            Rows,
            Node {
                flex_direction: FlexDirection::Column,
                row_gap: px(3),
                ..default()
            },
        ));
    });
}

/// What the inventory's mouse does, shown until a slot is hovered.
const SLOT_HELP: &str = "Click a stack: quantity | Shift-click: whole stack | Ctrl-click: one | Right-click: inspect | Alt+right-click: use | Ctrl+right-click: link to chat";

/// Says the inventory's refusals in the chat, where the official client
/// says them; a skinned window has no line of its own for them.
#[allow(clippy::needless_pass_by_value)] // Bevy system parameters are value wrappers.
pub(super) fn say_refusals(
    mut state: ResMut<InventoryState>,
    mut chat: ResMut<super::chat::ChatState>,
) {
    if state.refused.is_empty() && state.said.is_empty() {
        return;
    }
    for line in std::mem::take(&mut state.said) {
        chat.history.push(line);
    }
    for refusal in std::mem::take(&mut state.refused) {
        chat.refuse(refusal);
    }
}

/// The put-away button. On a client that runs R46's forms it runs
/// `/autoinventory`'s routine for an item (0x51881c calls 0x47477f, read
/// R49-8 b). Its coin path is the window's own (0x517ebb), taken here as the
/// same purse move (inferred, checklist 6.490). Its sound 0x92 isn't played:
/// this client has no sound for it yet (6.490). Elsewhere it stores the
/// cursor item as before.
fn put_away(
    state: &mut InventoryState,
    settings: &crate::ViewerSettings,
    online: &mut super::online::OnlineState,
    sender: &crate::outbox::Outbox,
) {
    state.actions.split = None;
    if settings.0.installed_client.runs_r46_forms() {
        match state.auto_inventory(online, sender) {
            Ok(true) => (),
            Ok(false) => state.refuse("There is no room for that item.".into()),
            Err(error) => state.refuse(crate::outbox::window_line(&error)),
        }
    } else {
        state.actions.auto_store = true;
    }
}

/// Left-click chooses a stack quantity or moves through the cursor; right-click inspects.
#[allow(clippy::needless_pass_by_value, clippy::too_many_arguments)]
pub(super) fn input(
    mut keys: ParamSet<(crate::keys::Keys, ResMut<super::keys::Typing>)>,
    mouse: Res<ButtonInput<MouseButton>>,
    mut online: ResMut<super::online::OnlineState>,
    sender: Res<crate::outbox::Outbox>,
    (mut shown, skinned, mut trade): (
        ResMut<super::windows::Shown>,
        Res<crate::skinned::Skinned>,
        ResMut<crate::trade::TradeState>,
    ),
    (spells, settings): (
        Res<crate::spellbook::SpellNames>,
        Res<crate::ViewerSettings>,
    ),
    tabs: crate::clicks::Clicks<TabButton>,
    (slots, clicks): (
        Query<(&Interaction, &SlotButton)>,
        crate::clicks::Clicks<SlotButton>,
    ),
    (store, split_buttons): (
        crate::clicks::Clicks<StoreCursor>,
        crate::clicks::Clicks<interaction::SplitAction>,
    ),
    stack_counts: Query<(&Interaction, &SplitStack), Changed<Interaction>>,
    mut state: ResMut<InventoryState>,
    mut items: ResMut<super::items::ItemState>,
    escape: Res<super::escape::Escape>,
    mut chat: Option<ResMut<super::chat::ChatState>>,
) {
    state.refresh_bank_access(&online);
    let (alt, ctrl, shift, focused) = {
        let keys = keys.p0();
        if !keys.window_focused() {
            state.actions.auto_store = false;
            return;
        }
        (
            keys.input
                .any_pressed([KeyCode::AltLeft, KeyCode::AltRight]),
            keys.input
                .any_pressed([KeyCode::ControlLeft, KeyCode::ControlRight]),
            keys.input
                .any_pressed([KeyCode::ShiftLeft, KeyCode::ShiftRight]),
            keys.focused(),
        )
    };
    if *escape == super::escape::Escape::Inventory {
        state.actions.auto_store = false;
        state.cancel_split();
        if state.actions.pending.is_none() {
            state.actions.message.clear();
        }
        state.revision = state.revision.wrapping_add(1);
    }
    // A closed inventory ends its own actions; slots in an open bag or bank
    // still take clicks.
    if !shown.is_open(super::windows::WindowId::Inventory) && !state.picking_merchant() {
        state.actions.auto_store = false;
        state.actions.split = None;
    }
    // A nested quantity button consumes the click before its enclosing item slot.
    if let Some((_, stack)) = stack_counts
        .iter()
        .find(|(interaction, _)| **interaction == Interaction::Pressed)
    {
        if online
            .world()
            .inventory()
            .items()
            .contains_key(&InventorySlot::CURSOR)
        {
            state.click_slot(stack.0, false, &mut online, &sender);
        } else {
            state.select_split(stack.0, online.world().inventory());
        }
        return;
    }
    if store.any() {
        put_away(&mut state, &settings, &mut online, &sender);
    }
    state.store_cursor(&mut online, &sender);
    for action in split_buttons.iter() {
        state.split_action(*action, &mut online, &sender);
    }
    for tab in tabs.iter() {
        if tab.0 != Tab::Bank || state.bank_open {
            state.tab = tab.0;
        }
    }
    for (interaction, slot) in &slots {
        if *interaction == Interaction::None {
            continue;
        }
        if mouse.just_pressed(MouseButton::Right) {
            if alt {
                if focused {
                    use_clicked(&mut state, slot.0, (&online, &sender), &spells, &settings);
                }
            } else if ctrl {
                if let Some(chat) = chat.as_deref_mut() {
                    match chat.compose_owned_link(slot.0, &online) {
                        Ok(()) => keys.p1().composing = true,
                        Err(reason) => chat.refuse(reason),
                    }
                }
                return;
            } else {
                right_click(
                    slot.0, &online, &sender, &mut shown, &skinned, &mut items, &mut state,
                );
            }
        }
    }
    // A slot a hold picks up from is clicked when its quick press is let go
    // (`crate::clicks::Clicks`).
    if let Some(SlotButton(slot)) = clicks.iter().next() {
        if !shift
            && !ctrl
            && skinned.has(super::windows::WindowId::Merchant)
            && !online
                .world()
                .inventory()
                .items()
                .contains_key(&InventorySlot::CURSOR)
            && trade.offer(slot.0)
        {
            // With the skin's merchant window open, a click on a carried
            // item chooses it to sell, as its one place for a chosen item
            // and its Sell button suggest; the official client's click there
            // is not checked yet.
        } else {
            state.left_click_slot(*slot, shift, ctrl, &mut online, &sender);
        }
    }
}

/// Uses the item in a slot, as Alt+right-click does, on the target.
fn use_clicked(
    state: &mut InventoryState,
    slot: InventorySlot,
    (online, sender): (&super::online::OnlineState, &crate::outbox::Outbox),
    spells: &crate::spellbook::SpellNames,
    settings: &crate::ViewerSettings,
) {
    let casting = online.world().casting().holds_actions();
    state.use_slot(
        slot,
        (online, spells),
        sender,
        online.world().target().selected,
        casting,
        || {
            super::invisibility::drop_before_cast(
                online.world(),
                sender,
                spells,
                settings.0.installed_client,
            )
        },
    );
}

/// Right-clicking a carried item: with the skin's bag windows, a bag opens
/// as in the official client; a book or note asks for its text, a poison
/// goes on the weapon, food and drink are eaten or drunk, and anything else
/// shows what it is.
fn right_click(
    slot: InventorySlot,
    online: &super::online::OnlineState,
    sender: &crate::outbox::Outbox,
    shown: &mut super::windows::Shown,
    skinned: &crate::skinned::Skinned,
    items: &mut super::items::ItemState,
    state: &mut InventoryState,
) {
    let Some(item) = online.world().inventory().items().get(&slot) else {
        return;
    };
    if item.bag_slots > 0 && skinned.has(super::windows::WindowId::Inventory) {
        crate::skinned::toggle_bag(shown, slot);
    } else if item.book.is_some() {
        // Outbox owns posting refusals and shows them in chat. A successful
        // post opens nothing; the book or note waits for the server's text.
        state.read_slot(slot, online, sender);
    } else if item.rules.item_type == eq_client_core::poisons::POISON_ITEM_TYPE
        && (0..0x20).contains(&slot.0)
    {
        // A poison goes on the weapon from a top-level slot, the cursor
        // included: the program's item use passes only slots below 0x20
        // (read R49-1 a), so one in a bag falls to the ordinary use. The
        // session sits the player and waits; the server's own record takes
        // the poison out (6.493).
        let _ = sender.post(online.world(), |stamp| {
            eq_client_core::ClientCommand::Poison(
                Stamp {
                    session_id: stamp.session_id,
                    created: stamp.created,
                }
                .on(PoisonCommand::Apply { slot }),
            )
        });
    } else if eq_client_core::food::Meal::of_item_type(item.rules.item_type).is_some() {
        let _ = sender.post(online.world(), |stamp| {
            eq_client_core::ClientCommand::Consume {
                session_id: stamp.session_id,
                slot,
                created: stamp.created,
            }
        });
    } else {
        items.open_received(item.details.clone());
    }
}

/// The nearest banker in reach, by the name players see.
fn nearest_banker(
    world: &eq_client_core::world::ClientWorld,
    position: eq_client_core::WorldPosition,
) -> Option<String> {
    let distance = |at: eq_client_core::WorldPosition| {
        (position.x - at.x)
            .hypot(position.y - at.y)
            .hypot(position.z - at.z)
    };
    world
        .spawns()
        .values()
        .map(|spawn| &spawn.state)
        .filter(|spawn| eq_client_core::inventory::banker_in_range(position, spawn))
        .min_by(|a, b| distance(a.position).total_cmp(&distance(b.position)))
        .map(|spawn| eq_client_core::entities::display_name(&spawn.name))
}

fn visible_slots(inventory: &Inventory, tab: Tab) -> Vec<InventorySlot> {
    let roots: Vec<_> = match tab {
        Tab::Inventory => (0..31).map(InventorySlot).collect(),
        Tab::Bank => (2000..=2007).map(InventorySlot).collect(),
    };
    let mut slots = Vec::new();
    for root in roots {
        slots.push(root);
        if let Some(item) = inventory.items().get(&root) {
            slots.extend((0..item.bag_slots).filter_map(|index| root.child(index)));
        }
    }
    // Preserve unusual addresses and partial child-only updates visibly.
    if tab == Tab::Inventory {
        for slot in inventory.items().keys() {
            if !slot.is_equipment() && slot.0 < 2000 && !slots.contains(slot) {
                slots.push(*slot);
            }
        }
    }
    slots
}

/// Rebuilds rows only when contents or the selected tab change.
#[allow(clippy::needless_pass_by_value, clippy::too_many_arguments)]
pub(super) fn update(
    mut commands: Commands,
    (state, shown): (Res<InventoryState>, Res<super::windows::Shown>),
    online: Res<super::online::OnlineState>,
    settings: Res<super::ViewerSettings>,
    mut art: super::sheets::Art,
    skin: Res<super::skin::UiSkin>,
    mut skin_layout: Local<SkinLayout>,
    figure: Option<Res<super::paperdoll::PaperdollImage>>,
    mut previous: Local<Option<RenderStamp>>,
    mut panels: Query<&mut Node, (With<Panel>, Without<TabButton>)>,
    rows: Query<Entity, With<Rows>>,
    mut statuses: Query<&mut Text, With<Status>>,
    mut tabs: Query<(&TabButton, &mut BackgroundColor, &mut Node), Without<Panel>>,
) {
    for mut panel in &mut panels {
        panel.display = if shown.is_open(super::windows::WindowId::Inventory) {
            Display::Flex
        } else {
            Display::None
        };
    }
    let Ok(root) = rows.single() else {
        return;
    };
    let directory = settings.0.eq_directory.as_deref();
    // Equipment follows the skin's inventory window; without one, a labeled grid.
    if skin_layout.follow(directory, &skin.0) {
        *previous = None;
    }
    let inventory = online.world().inventory();
    let stamp = RenderStamp {
        revision: state.revision,
        tab: state.tab,
        open: shown.is_open(super::windows::WindowId::Inventory),
        bank_open: state.bank_open,
        root,
        inventory: inventory.revision(),
    };
    if *previous == Some(stamp) {
        return;
    }
    *previous = Some(stamp);
    for mut status in &mut statuses {
        status.0 = if state.demo {
            "Offline demo: moves settle here, not on a server".into()
        } else if inventory.awaiting_correction() {
            "Server corrected the inventory; waiting for the remaining slots".into()
        } else if inventory.stale() {
            "Contents may be outdated - awaiting refresh".into()
        } else if !inventory.received() {
            "Inventory not received in full".into()
        } else if inventory.ground_drop_projected() {
            "Drop submitted. Its inventory change is not confirmed.".into()
        } else {
            String::new()
        };
    }
    for mut status in &mut statuses {
        if inventory.bandage_stock_pending() {
            status.0 = "Bandage stock is awaiting a server update".into();
        } else if inventory.received() && !inventory.stale() && !state.actions.message.is_empty() {
            status.0.clone_from(&state.actions.message);
        } else if inventory.predicted() && !inventory.stale() && !state.demo {
            status.0 = "Move sent; contents include local prediction".into();
        }
    }
    if !state.bank_open && state.tab == Tab::Bank {
        return;
    }
    for (tab, mut color, mut node) in &mut tabs {
        node.display = if tab.0 == Tab::Bank && !state.bank_open {
            Display::None
        } else {
            Display::Flex
        };
        color.0 = theme::button(true, tab.0 == state.tab, Interaction::None);
    }
    commands.entity(root).despawn_children();
    commands.entity(root).with_children(|list| {
        layout::contents(
            list,
            View {
                state: &state,
                inventory,
            },
            skin_layout.layout.as_ref().map(|layout| layout::Paperdoll {
                layout,
                figure: figure.as_deref(),
            }),
            &mut art,
        );
    });
}

/// Highlights squares and shows full names without crowding the slot grid.
#[allow(clippy::needless_pass_by_value)]
pub(super) fn feedback(
    online: Res<super::online::OnlineState>,
    trade: Res<crate::trade::TradeState>,
    mut slots: Query<(&SlotButton, &Interaction, &mut BorderColor)>,
    mut skin_slots: Query<(&SlotButton, &mut Outline)>,
    mut labels: Query<&mut Text, With<HoverLabel>>,
) {
    let mut description = SLOT_HELP.to_owned();
    let inventory = online.world().inventory();
    for (slot, interaction, mut border) in &mut slots {
        let item = inventory.items().get(&slot.0);
        let hovered = *interaction != Interaction::None;
        let tint = if trade.selected_sale(online.world(), slot.0.0)
            || (slot.0 == InventorySlot::CURSOR && item.is_some())
        {
            theme::FOCUS
        } else if hovered {
            theme::EDGE_HOVER
        } else if item.is_some() {
            theme::EDGE_HELD
        } else {
            theme::EDGE
        };
        *border = BorderColor::all(tint);
        if hovered {
            let value = item.map_or_else(
                || {
                    if inventory.received() && !inventory.stale() {
                        "Empty".into()
                    } else {
                        "Unknown".into()
                    }
                },
                |item| {
                    let count = item
                        .stack_count
                        .map_or_else(String::new, |n| format!(" x{n}"));
                    let charges = if item.stack_count.is_none() && item.charges > 0 {
                        format!(", {} charges", item.charges)
                    } else {
                        String::new()
                    };
                    format!("{}{count}{charges}", item.details.name)
                },
            );
            description = if inventory.bandage_stock_uncertain(slot.0) {
                format!("{}: {value} (bandage stock unconfirmed)", slot.0.label())
            } else {
                format!("{}: {value}", slot.0.label())
            };
            if let Some(effect) = item.and_then(|item| item.activation.effect.as_ref()) {
                use std::fmt::Write;
                let _ = write!(
                    description,
                    "\nAlt+right-click: use spell {} (level {})",
                    effect.spell_id, effect.required_level
                );
            }
        }
    }
    // Skinned slots have no layout border. Outline selection without
    // changing their icon size or pointer geometry (native checked bit0x51a891).
    for (slot, mut outline) in &mut skin_slots {
        let width = px(if trade.selected_sale(online.world(), slot.0.0) {
            1.0
        } else {
            0.0
        });
        if outline.width != width {
            outline.width = width;
        }
    }
    for mut text in &mut labels {
        if text.0 != description {
            text.0.clone_from(&description);
        }
    }
}

/// Scrolls inventory without zooming or dragging the camera through the drawer.
#[allow(clippy::needless_pass_by_value)]
pub(super) fn scroll(
    windows: Query<&Window, With<bevy::window::PrimaryWindow>>,
    mut panels: Query<
        (
            Entity,
            &UiGlobalTransform,
            &ComputedNode,
            &mut ScrollPosition,
        ),
        With<Panel>,
    >,
    wheel: Res<super::windows::pointer::Wheel>,
    shown: Res<super::windows::Shown>,
    mut state: ResMut<InventoryState>,
) {
    state.hovered = false;
    if !shown.is_open(super::windows::WindowId::Inventory) {
        return;
    }
    let Some(cursor) = windows
        .single()
        .ok()
        .and_then(Window::physical_cursor_position)
    else {
        return;
    };
    for (entity, transform, node, mut position) in &mut panels {
        if super::windows::contains(cursor, transform, node) {
            state.hovered = true;
        }
        if wheel.surface == Some(entity) {
            super::windows::scroll_by(&mut position, node, wheel.pixels);
        }
    }
}

/// The offline preview settles its own moves, as a server would: they
/// reach the world as news. Only the preview runs this.
#[allow(clippy::needless_pass_by_value)]
pub(crate) fn settle(
    mut state: ResMut<InventoryState>,
    mut online: ResMut<super::online::OnlineState>,
) {
    tell(&mut state, &mut online);
}

/// Gives the world the demo's news and follows what it changed.
fn tell(state: &mut InventoryState, online: &mut super::online::OnlineState) {
    use eq_client_core::{WorldEvent, WorldUpdate, world::NoSpells};
    for update in std::mem::take(&mut state.demo_news) {
        let news = WorldUpdate::Game(WorldEvent::Inventory(update));
        if online
            .tell(&news, std::time::Instant::now(), &NoSpells)
            .inventory
        {
            state.refresh(online.world().inventory().stale());
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    fn app() -> App {
        let mut app = crate::testing::app();
        app.add_systems(Startup, |mut commands: Commands| {
            spawn(&mut commands);
            super::super::items::spawn(&mut commands);
        })
        .add_systems(
            Update,
            (
                crate::windows::toggle,
                crate::hud::hotbar::carry::route,
                input,
                settle,
                update,
                feedback,
                super::super::items::update,
            )
                .chain(),
        );
        app
    }
    #[test]
    fn merchant_selection_highlights_plain_and_skinned_slots_after_pointer_release() {
        use crate::{
            online::{OnlineState, testing},
            trade::TradeState,
        };
        use eq_client_core::{WorldEvent, merchant::MerchantUpdate};
        let mut app = crate::testing::app();
        app.add_systems(Update, feedback);
        let mut online = OnlineState::new(true);
        testing::admit(&mut online, 1, testing::player(7));
        let mut first = crate::preview::items().remove(4);
        first.slot = InventorySlot(23);
        let mut next = first.clone();
        next.slot = InventorySlot(24);
        testing::inventory(&mut online, InventoryUpdate::Snapshot(vec![first, next]));
        testing::news(
            &mut online,
            [WorldEvent::Merchant(MerchantUpdate::Opened {
                merchant_id: 8,
                accepted: true,
                rate: 1.0,
            })],
        );
        let mut trade = TradeState::default();
        trade.follow(online.world());
        assert!(trade.offer(23));
        app.insert_resource(online).insert_resource(trade);
        let plain = app
            .world_mut()
            .spawn((
                Button,
                SlotButton(InventorySlot(23)),
                BorderColor::all(theme::EDGE),
                Interaction::None,
            ))
            .id();
        let skin = app
            .world_mut()
            .spawn((
                Button,
                SlotButton(InventorySlot(23)),
                Outline::new(px(0.0), px(0.0), theme::FOCUS),
            ))
            .id();
        app.update();
        assert_eq!(
            *app.world().get::<BorderColor>(plain).unwrap(),
            BorderColor::all(theme::FOCUS)
        );
        assert_eq!(app.world().get::<Outline>(skin).unwrap().width, px(1.0));
        assert_eq!(
            *app.world().get::<Interaction>(plain).unwrap(),
            Interaction::None
        );
        assert!(app.world_mut().resource_mut::<TradeState>().offer(24));
        app.update();
        assert_eq!(app.world().get::<Outline>(skin).unwrap().width, px(0.0));
        assert_eq!(
            *app.world().get::<BorderColor>(plain).unwrap(),
            BorderColor::all(theme::EDGE_HELD)
        );
        assert!(app.world_mut().resource_mut::<TradeState>().offer(23));
        testing::inventory(
            &mut app.world_mut().resource_mut::<OnlineState>(),
            InventoryUpdate::Remove(InventorySlot(23)),
        );
        app.update();
        assert_eq!(app.world().get::<Outline>(skin).unwrap().width, px(0.0));
        assert!(app.world_mut().resource_mut::<TradeState>().offer(24));
        testing::news(
            &mut app.world_mut().resource_mut::<OnlineState>(),
            [WorldEvent::Merchant(MerchantUpdate::Closed)],
        );
        app.update();
        assert!(
            !app.world()
                .resource::<TradeState>()
                .selected_sale(app.world().resource::<OnlineState>().world(), 24)
        );
    }

    #[test]
    fn chat_typing_and_unfocused_keys_do_not_toggle_inventory() {
        let mut app = app();
        app.world_mut()
            .resource_mut::<crate::keys::Typing>()
            .composing = true;
        app.world_mut()
            .resource_mut::<ButtonInput<KeyCode>>()
            .press(KeyCode::KeyI);
        app.update();
        assert!(
            !app.world()
                .resource::<crate::windows::Shown>()
                .is_open(crate::windows::WindowId::Inventory)
        );
        app.world_mut()
            .resource_mut::<crate::keys::Typing>()
            .composing = false;
        let world = app.world_mut();
        let mut windows = world.query::<&mut Window>();
        windows.single_mut(world).unwrap().focused = false;
        app.update();
        assert!(
            !app.world()
                .resource::<crate::windows::Shown>()
                .is_open(crate::windows::WindowId::Inventory)
        );
    }

    #[test]
    fn inventory_toggle_tabs_and_local_inspection_work_without_a_network_sender() {
        let mut app = app();
        crate::online::testing::inventory(
            &mut app.world_mut().resource_mut::<crate::online::OnlineState>(),
            InventoryUpdate::Snapshot(crate::preview::items()),
        );
        app.world_mut()
            .resource_mut::<ButtonInput<KeyCode>>()
            .press(KeyCode::KeyI);
        app.update();
        assert!(
            app.world()
                .resource::<crate::windows::Shown>()
                .is_open(crate::windows::WindowId::Inventory)
        );
        app.world_mut()
            .resource_mut::<ButtonInput<KeyCode>>()
            .clear();
        app.world_mut().resource_mut::<InventoryState>().tab = Tab::Inventory;
        app.update();
        let world = app.world_mut();
        let mut rows = world.query::<(&SlotButton, &mut Interaction)>();
        let (_, mut interaction) = rows
            .iter_mut(world)
            .find(|(slot, _)| slot.0 == InventorySlot(251))
            .unwrap();
        *interaction = Interaction::Hovered;
        app.world_mut()
            .resource_mut::<ButtonInput<MouseButton>>()
            .press(MouseButton::Right);
        app.update();
        assert_eq!(
            app.world()
                .resource::<super::super::items::ItemState>()
                .selected(),
            Some(3)
        );
        let world = app.world_mut();
        let mut text = world.query_filtered::<&Text, With<super::super::items::ItemText>>();
        assert!(text.single(world).unwrap().0.contains("Preview rations"));
        // The world forgets the inventory, as when the player camps.
        *app.world_mut()
            .resource_mut::<super::super::online::OnlineState>() =
            super::super::online::OnlineState::new(false);
        app.world_mut().resource_mut::<InventoryState>().forget();
        app.update();
        let world = app.world_mut();
        let mut text = world.query::<&Text>();
        assert!(text.iter(world).any(|t| t.0 == "?"));
        assert!(!text.iter(world).any(|t| t.0 == "Preview rations x20"));
    }
    #[test]
    fn bags_show_empty_capacity_and_bank_items_are_separate() {
        let mut inventory = Inventory::default();
        inventory.apply(InventoryUpdate::Snapshot(crate::preview::items()));
        let packs = visible_slots(&inventory, Tab::Inventory);
        assert!(packs.contains(&InventorySlot(254)));
        assert!(!packs.contains(&InventorySlot(2000)));
        assert!(!InventoryState::default().bank_open);
        assert_eq!(
            visible_slots(&inventory, Tab::Bank),
            (2000..=2007).map(InventorySlot).collect::<Vec<_>>()
        );
    }
    #[test]
    fn plain_click_opens_picker_and_buttons_pick_up_the_selected_quantity() {
        let mut app = app();
        crate::online::testing::inventory(
            &mut app.world_mut().resource_mut::<crate::online::OnlineState>(),
            InventoryUpdate::Snapshot(
                crate::preview::items()
                    .into_iter()
                    .filter(|item| item.slot != InventorySlot::CURSOR)
                    .collect(),
            ),
        );
        {
            app.world_mut()
                .resource_mut::<crate::windows::Shown>()
                .open(crate::windows::WindowId::Inventory);
            let mut state = app.world_mut().resource_mut::<InventoryState>();
            state.demo = true;
        }
        app.update();
        press_slot(&mut app, 251);
        assert!(
            app.world()
                .resource::<InventoryState>()
                .actions
                .split
                .is_some()
        );
        for choose_more in [true, false] {
            let world = app.world_mut();
            let button = world
                .query::<(Entity, &interaction::SplitAction)>()
                .iter(world)
                .find(|(_, action)| {
                    matches!(
                        (choose_more, action),
                        (true, interaction::SplitAction::More)
                            | (false, interaction::SplitAction::Confirm)
                    )
                })
                .map(|(button, _)| button)
                .unwrap();
            crate::clicks::testing::click(&mut app, button);
        }
        assert!(
            app.world()
                .resource::<InventoryState>()
                .actions
                .split
                .is_none()
        );
        let items = items(&app);
        assert_eq!(items.items()[&InventorySlot::CURSOR].stack_count, Some(2));
        assert_eq!(items.items()[&InventorySlot(251)].stack_count, Some(18));
    }

    #[test]
    fn left_click_uses_the_cursor_and_escape_does_not_discard_a_held_item() {
        let mut app = app();
        crate::online::testing::inventory(
            &mut app.world_mut().resource_mut::<crate::online::OnlineState>(),
            InventoryUpdate::Snapshot(
                crate::preview::items()
                    .into_iter()
                    .filter(|item| item.slot != InventorySlot::CURSOR)
                    .collect(),
            ),
        );
        {
            app.world_mut()
                .resource_mut::<crate::windows::Shown>()
                .open(crate::windows::WindowId::Inventory);
            let mut state = app.world_mut().resource_mut::<InventoryState>();
            state.demo = true;
            state.tab = Tab::Inventory;
        }
        app.update();
        app.world_mut()
            .resource_mut::<ButtonInput<KeyCode>>()
            .press(KeyCode::ShiftLeft);
        press_slot(&mut app, 251);
        app.world_mut()
            .resource_mut::<ButtonInput<KeyCode>>()
            .release(KeyCode::ShiftLeft);
        assert_eq!(
            items(&app).items()[&InventorySlot::CURSOR].stack_count,
            Some(20)
        );
        press_slot(&mut app, 24);
        assert_eq!(
            items(&app).items()[&InventorySlot(24)].stack_count,
            Some(20)
        );
        assert!(!items(&app).items().contains_key(&InventorySlot(251)));
        app.world_mut()
            .resource_mut::<ButtonInput<KeyCode>>()
            .press(KeyCode::ShiftLeft);
        press_slot(&mut app, 24);
        app.world_mut()
            .resource_mut::<ButtonInput<KeyCode>>()
            .release(KeyCode::ShiftLeft);
        app.world_mut()
            .resource_mut::<ButtonInput<KeyCode>>()
            .press(KeyCode::Escape);
        app.update();
        assert!(items(&app).items().contains_key(&InventorySlot::CURSOR));
    }

    /// The items as the world has them.
    fn items(app: &App) -> &Inventory {
        app.world()
            .resource::<super::super::online::OnlineState>()
            .world()
            .inventory()
    }
    fn press_slot(app: &mut App, slot: i32) {
        app.world_mut()
            .resource_mut::<ButtonInput<MouseButton>>()
            .reset_all();
        let world = app.world_mut();
        let mut slots = world.query::<(&SlotButton, &mut Interaction)>();
        for (button, mut interaction) in slots.iter_mut(world) {
            *interaction = if button.0 == InventorySlot(slot) {
                Interaction::Pressed
            } else {
                Interaction::None
            };
        }
        world
            .resource_mut::<ButtonInput<MouseButton>>()
            .press(MouseButton::Left);
        app.update();
        app.world_mut()
            .resource_mut::<ButtonInput<MouseButton>>()
            .reset_all();
    }
}
