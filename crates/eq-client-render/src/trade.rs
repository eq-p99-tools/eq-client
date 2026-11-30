//! Corpse loot and merchant windows; the server settles every transfer.
//!
//! L loots the targeted corpse, U trades with the targeted NPC, and Escape
//! closes the window (see `escape`). A window closes only once the server has
//! been told, so the server never keeps a session the player can no longer end.
use crate::{
    online::OnlineState,
    outbox::{Outbox, Refusal, Stamp},
    theme::{self, Size},
};
use bevy::prelude::*;
use eq_client_core::abilities::SkillCommand;
use eq_client_core::combat::CombatCommand;
use eq_client_core::loot::LootCommand;
use eq_client_core::merchant::MerchantCommand;
use eq_client_core::{ClientCommand, SpawnKind, inventory::InventoryItem, world::ClientWorld};

use super::windows;

mod auto_loot;
mod loot_clicks;
pub(crate) mod loot_range;
mod loot_requests;
mod merchant;
mod merchant_quantity;
pub(crate) mod no_drop;
pub(crate) use merchant_quantity::Selection as MerchantSelection;
pub(crate) mod spawn_use;
use loot_requests::PendingLoot;
pub(crate) use merchant::{
    ChosenPicture, MerchantRows, MerchantSlot, chosen, fill as fill_wares, picture,
};

/// The NPC class that answers ordinary shop requests; servers ignore other classes.
const MERCHANT_CLASS: u8 = 41;

/// The NPC class that keeps the player's bank.
const BANKER_CLASS: u8 = 40;

/// The open loot and merchant windows: what they show besides the world's
/// lists, which say what is on the corpse and for sale.
#[derive(Resource, Default)]
pub(super) struct TradeState {
    range: loot_range::RangeClose,
    loot_press: loot_clicks::Press,
    automatic: auto_loot::AutoLoot,
    /// One scene click, consumed once in its own admission.
    right_clicked: Option<(u64, u16)>,
    loot: Option<LootWindow>,
    merchant: Option<MerchantWindow>,
    /// Shop open was queued. Only a matching received answer or a new
    /// admission resolves it for scripted interaction.
    opening_shop: Option<(u64, u16)>,
    merchant_pending: Option<merchant_quantity::Pending>,
    /// Words/pricing retained for a matched sale result, never a local success.
    merchant_sale: Option<merchant_quantity::SaleNotice>,
    /// Revisions bound when the current item was selected.
    merchant_choice: Option<MerchantSelection>,
    revision: u64,
    /// How the installed client prices its merchant window, where its
    /// program's rules are read.
    prices: Option<eq_client_assets::merchants::MerchantPrices>,
    /// A NO DROP loot the dialog asks about, or is about to.
    no_drop: no_drop::Confirm,
}

struct LootWindow {
    name: String,
    /// The opening action awaiting a local disposition.
    opening: Option<PendingLoot>,
    /// The item action awaiting its local disposition or the server's reply.
    pending: Option<PendingLoot>,
    loot_all: bool,
}

struct MerchantWindow {
    name: String,
    /// What the skin's merchant window has chosen to buy or to sell.
    chosen: Option<Chosen>,
}

/// An item chosen in the skin's merchant window: one of the merchant's
/// wares, by list slot, or one of the player's carried items to sell.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Chosen {
    Ware(u32),
    Carried(i32),
}

impl TradeState {
    /// Slash loot shares normal opening/custody without the Loot key's close toggle.
    pub(crate) fn slash_loot(
        &mut self,
        online: &mut OnlineState,
        outbox: &Outbox,
        stamp: Stamp,
        target: u16,
        revision: Option<u64>,
    ) {
        let world = online.world();
        if self.loot.is_some()
            || world.loot().is_some()
            || self.merchant.is_some()
            || world.merchant().is_some()
            || self.merchant_pending.is_some()
            || world.exchange().is_some()
            || world.container().is_some()
            || world.pending_container_open().is_some()
            || world.combining().is_some()
            || world.training().is_some()
            || world.inventory_moves_pending()
            || world.casting().holds_actions()
        {
            return;
        }
        let Some(spawn) = world.spawn(target).filter(|spawn| {
            Some(spawn.revision) == revision
                && world.target().selected == Some(target)
                && !world.target_stale()
                && !spawn.state.invisible
                && matches!(
                    spawn.state.kind,
                    SpawnKind::NpcCorpse | SpawnKind::PlayerCorpse
                )
        }) else {
            return;
        };
        let name = eq_client_core::entities::display_name(&spawn.state.name);
        let _ = self.open_loot(online, outbox, stamp, target, name);
    }

    /// A script withdrawn before release must not leave a native right gesture.
    pub(crate) fn cancel_loot_press(&mut self, entity: Entity) {
        self.loot_press.cancel_target(entity);
    }

    /// Both buttons and a delayed confirmation use the same current request gates.
    fn can_take_loot(
        &self,
        world: &ClientWorld,
        place: u16,
        chat: &mut super::chat::ChatState,
    ) -> bool {
        let ready = !self.range.closing(world)
            && self
                .loot
                .as_ref()
                .is_some_and(|window| window.pending.is_none())
            && world
                .loot()
                .is_some_and(|loot| loot.items.contains_key(&place));
        if ready && !loot_clicks::cursor_empty(world) {
            chat.history.push(super::chat::system_line(
                "Your cursor must be empty to loot.",
            ));
            return false;
        }
        ready
    }

    /// The spawn a scene click or the Use key asked to use, until taken.
    #[cfg(test)]
    pub(crate) fn right_clicked(&self) -> Option<u16> {
        self.right_clicked.map(|(_, id)| id)
    }

    fn open_loot(
        &mut self,
        online: &mut OnlineState,
        outbox: &Outbox,
        stamp: Stamp,
        corpse_id: u16,
        name: String,
    ) -> Result<(), &'static str> {
        outbox
            .send(
                online.world(),
                ClientCommand::Looting(stamp.on(LootCommand::Open { corpse_id })),
            )
            .map_err(Refusal::text)?;
        online.open_loot(corpse_id);
        // Reopening even the same corpse is a fresh native close latch.
        self.range = loot_range::RangeClose::default();
        self.loot = Some(LootWindow {
            name,
            opening: Some(PendingLoot::new(
                stamp,
                eq_client_core::loot::LootRequest::Open { corpse_id },
            )),
            pending: None,
            loot_all: false,
        });
        self.changed();
        Ok(())
    }

    fn open_shop(
        &mut self,
        world: &ClientWorld,
        outbox: &Outbox,
        stamp: Stamp,
        merchant_id: u16,
        own_id: u16,
    ) -> Result<(), &'static str> {
        outbox
            .send(
                world,
                ClientCommand::Merchant(stamp.on(MerchantCommand::Shop {
                    merchant_id,
                    own_id,
                    open: true,
                })),
            )
            .map_err(Refusal::text)?;
        // The latest request is the one awaiting an answer. A request the
        // server never answers must not keep the fence on its merchant.
        self.opening_shop = Some((stamp.session_id, merchant_id));
        Ok(())
    }

    pub(crate) fn opening_shop(&self, world: &ClientWorld) -> Option<u16> {
        let (admission, merchant) = self.opening_shop?;
        (world.session_id() == Some(admission)
            && world
                .merchant()
                .is_none_or(|shop| shop.merchant_id != merchant))
        .then_some(merchant)
    }

    pub(crate) fn reset_opening_shop(&mut self) {
        self.opening_shop = None;
    }

    /// The name of the corpse the loot window is open on.
    pub(crate) fn corpse(&self) -> Option<&str> {
        self.loot.as_ref().map(|window| window.name.as_str())
    }

    /// The name of the merchant the merchant window is open at.
    pub(crate) fn merchant(&self) -> Option<&str> {
        self.merchant.as_ref().map(|window| window.name.as_str())
    }

    /// What the skin's merchant window has chosen, if anything.
    pub(crate) fn chosen(&self) -> Option<Chosen> {
        self.merchant.as_ref().and_then(|window| window.chosen)
    }

    /// A persistent inventory selection while its merchant and item remain.
    pub(crate) fn selected_sale(&self, world: &ClientWorld, slot: i32) -> bool {
        self.chosen() == Some(Chosen::Carried(slot))
            && world.merchant().is_some()
            && !world.inventory().stale()
            && world
                .inventory()
                .items()
                .contains_key(&eq_client_core::inventory::InventorySlot(slot))
    }

    /// Chooses one of the player's carried items to sell, as a click on it
    /// does while the skin's merchant window is open; false, leaving the
    /// click to the inventory, when no merchant is open or the slot is not
    /// one a merchant buys from.
    pub(crate) fn offer(&mut self, slot: i32) -> bool {
        let Some(window) = self.merchant.as_mut().filter(|_| sellable_slot(slot)) else {
            return false;
        };
        window.chosen = Some(Chosen::Carried(slot));
        self.merchant_choice = None;
        self.changed();
        true
    }

    /// What a ware of the open merchant's costs, as the window shows it:
    /// the installed client's price for one at the merchant's rate where its
    /// rule is read (the Mac-era servers list prices before the rate), else
    /// the price the server listed.
    pub(crate) fn ware_price(&self, world: &ClientWorld, price: u32) -> u32 {
        match (self.prices, world.merchant()) {
            (Some(prices), Some(merchant)) => {
                u32::try_from(prices.buy_total(price, merchant.rate, 1)).unwrap_or(u32::MAX)
            }
            _ => price,
        }
    }

    /// What the open merchant pays for one of a carried item, as the window
    /// shows it: the installed client's value where its rule is read, else
    /// the server's own offer where the session offers it; None where
    /// neither says.
    pub(crate) fn sale_price(&self, world: &ClientWorld, item: &InventoryItem) -> Option<u32> {
        match self.prices {
            Some(prices) => {
                let merchant = world.merchant()?;
                if prices.says_sale && (!merchant.rate.is_finite() || merchant.rate <= 0.0) {
                    return None;
                }
                let price = sale_base(prices, item)?;
                u32::try_from(prices.sale_total(price, merchant.rate, 1)).ok()
            }
            None => crate::outbox::offered(world, eq_client_core::Capability::MerchantOffers)
                .then(|| world.merchant()?.offer(item))
                .flatten(),
        }
    }

    /// The installed client's merchant prices, where its rule is read.
    pub(crate) const fn prices(&self) -> Option<eq_client_assets::merchants::MerchantPrices> {
        self.prices
    }

    /// Something the windows show changed: draw them again.
    pub(super) fn changed(&mut self) {
        self.revision = self.revision.wrapping_add(1);
    }

    /// Opens the offline preview's loot and merchant windows, named as the
    /// player's own requests would name them.
    pub(crate) fn preview(&mut self, corpse: &str, merchant: &str) {
        self.loot = Some(LootWindow {
            name: corpse.into(),
            opening: None,
            pending: None,
            loot_all: false,
        });
        self.merchant = Some(MerchantWindow {
            name: merchant.into(),
            chosen: None,
        });
        self.changed();
    }

    /// Closes the windows whose corpse or merchant the world no longer has
    /// open: the server closed or refused them, or the zone ended. Opens the
    /// merchant window once the server opens a merchant, named as the
    /// merchant is shown.
    pub(super) fn follow(&mut self, world: &ClientWorld) {
        if self.opening_shop(world).is_none() {
            self.opening_shop = None;
        }
        if self
            .merchant_choice
            .is_some_and(|selection| !selection.same_shop(world))
        {
            self.merchant = None;
            self.merchant_choice = None;
            self.merchant_pending = None;
            self.merchant_sale = None;
            self.changed();
        }
        if self.loot.is_some() && world.loot().is_none() {
            self.loot = None;
            self.changed();
        }
        match (self.merchant.is_some(), world.merchant()) {
            (true, None) => {
                self.merchant = None;
                self.merchant_pending = None;
                self.merchant_sale = None;
                self.merchant_choice = None;
                self.changed();
            }
            (false, Some(merchant)) => {
                let name = world
                    .spawn(merchant.merchant_id)
                    .map(|spawn| eq_client_core::entities::display_name(&spawn.state.name))
                    .unwrap_or_default();
                self.merchant = Some(MerchantWindow { name, chosen: None });
                self.changed();
            }
            _ => (),
        }
    }

    /// The server answered a request for a place on the corpse.
    pub(super) fn taken(&mut self, place: u16, accepted: bool) {
        if let Some(window) = self.loot.as_mut() {
            if window.pending.and_then(PendingLoot::place) == Some(place) {
                window.pending = None;
            }
            if !accepted {
                window.loot_all = false;
            }
        }
        self.changed();
    }

    /// Receipt retires the matching manual request, without claiming item
    /// delivery or driving another automatic request.
    pub(super) fn received(&mut self, place: u16) {
        if let Some(window) = self.loot.as_mut() {
            if window.pending.and_then(PendingLoot::place) == Some(place) {
                window.pending = None;
            }
            window.loot_all = false;
        }
        self.changed();
    }
}

/// How far the installed generation's program reaches a merchant, where
/// it is read: TAKP's 3-D 20 (eq-network's reach table); Titanium's is
/// unread (6.312), and the server alone decides.
#[expect(
    clippy::match_same_arms,
    reason = "each RoF2 arm stays its own until a read of its program replaces it (6.489)"
)]
const fn merchant_reach(
    client: eq_client_assets::ui::InstalledClient,
) -> Option<eq_client_core::reach::Reach> {
    use eq_client_assets::ui::InstalledClient;
    use eq_client_core::reach;
    match client {
        InstalledClient::Titanium => reach::TITANIUM.merchants,
        // Titanium's, inferred for RoF2 (6.489).
        InstalledClient::Rof2 => reach::TITANIUM.merchants,
        InstalledClient::EqMac => reach::EQMAC.merchants,
    }
}

/// The open corpse's `(place, item id)` and the merchant's rate and
/// `(slot, item id, price)` lists, for script reports.
pub(super) fn summary(world: &ClientWorld) -> String {
    let loot = world.loot().map(|loot| {
        let items: Vec<_> = loot
            .items
            .iter()
            .map(|(place, item)| (*place, item.details.id))
            .collect();
        format!("loot corpse={} items={items:?}", loot.corpse_id)
    });
    let merchant = world.merchant().map(|merchant| {
        let stock: Vec<_> = merchant
            .stock
            .values()
            .map(|entry| (entry.slot, entry.item.details.id, entry.price))
            .collect();
        format!(
            "merchant {} rate={:?} stock={stock:?}",
            merchant.merchant_id, merchant.rate
        )
    });
    [loot, merchant]
        .into_iter()
        .flatten()
        .collect::<Vec<_>>()
        .join("; ")
}
/// `1p 2g 3s 4c`, omitting empty denominations.
pub(super) fn coin_text(copper: u64) -> String {
    let parts: Vec<String> = [
        (copper / 1000, "p"),
        (copper / 100 % 10, "g"),
        (copper / 10 % 10, "s"),
        (copper % 10, "c"),
    ]
    .iter()
    .filter(|(amount, _)| *amount > 0)
    .map(|(amount, unit)| format!("{amount}{unit}"))
    .collect();
    if parts.is_empty() {
        "0c".into()
    } else {
        parts.join(" ")
    }
}

/// A loot or merchant window, by the list it shows.
#[derive(Component)]
pub(super) struct Panel(Rows);

/// The scrolling item list inside the loot or merchant window.
#[derive(Component, Clone, Copy, Debug, Eq, PartialEq)]
pub(super) enum Rows {
    Loot,
    Merchant,
}

#[derive(Component, Clone, Copy, Debug, Eq, PartialEq)]
pub(super) enum Action {
    /// Takes the item at a place on the corpse, from 0.
    Take {
        place: u16,
        auto: bool,
    },
    TakeAll,
    EndLoot,
    Buy(u32),
    Sell(i32),
    EndShop,
    /// Chooses one of the merchant's wares in the skin's merchant window.
    Choose(u32),
    /// Buys the ware chosen in the skin's merchant window.
    BuyChosen,
    /// Sells the carried item chosen in the skin's merchant window.
    SellChosen,
}

/// What the session must offer for a loot or merchant button to work.
pub(crate) const fn needs(action: Action) -> eq_client_core::Capability {
    use eq_client_core::Capability;
    match action {
        Action::Take { .. } | Action::TakeAll | Action::EndLoot => Capability::Looting,
        Action::Buy(_)
        | Action::Sell(_)
        | Action::EndShop
        | Action::Choose(_)
        | Action::BuyChosen
        | Action::SellChosen => Capability::Trading,
    }
}

/// Opens, drives and closes sessions from keys and window buttons.
#[allow(
    clippy::needless_pass_by_value,
    clippy::too_many_arguments,
    clippy::too_many_lines
)]
#[expect(
    clippy::match_same_arms,
    reason = "each RoF2 arm stays its own until a read of its program replaces it (6.489)"
)]
pub(super) fn input(
    keys: super::keys::Keys,
    mut online: ResMut<super::online::OnlineState>,
    outbox: Res<crate::outbox::Outbox>,
    mut trade: ResMut<TradeState>,
    (mut chat, mut shown): (ResMut<super::chat::ChatState>, ResMut<windows::Shown>),
    (buttons, loot_buttons): (crate::clicks::Clicks<Action>, loot_clicks::Buttons),
    escape: Res<super::escape::Escape>,
    (settings, messages, mut inventory, skinned): (
        Res<crate::ViewerSettings>,
        Res<super::hud::messages::Messages>,
        ResMut<crate::inventory::InventoryState>,
        Option<Res<crate::skinned::Skinned>>,
    ),
    options: Option<Res<crate::options::OptionsState>>,
) {
    trade.follow_automatic(
        online.world(),
        options
            .as_ref()
            .is_some_and(|options| options.options.qol.on(eq_client_core::qol::Fix::AutoLoot)),
    );
    let prices = settings.0.installed_client.merchant_prices();
    if trade.prices != prices {
        trade.prices = prices;
    }
    let loot_no_drop = if settings.0.installed_client.asks_before_no_drop_loot() {
        options
            .as_ref()
            .map_or_else(Default::default, |options| options.options.loot_no_drop)
    } else {
        eq_client_core::no_drop::LootNoDrop::Take
    };
    trade.follow(online.world());
    inventory.refresh_merchant(&trade, online.world());
    if trade.chosen().is_some() && trade.merchant_choice.is_none() {
        trade.merchant_choice = trade.quantity_selection(online.world());
    }
    let inspect_others = options.as_ref().is_none_or(|options| {
        options
            .options
            .get(eq_client_core::options::Toggle::InspectOthers)
    });
    let right_clicked = trade.take_right_click(
        online.world(),
        settings.0.installed_client,
        &outbox,
        inspect_others,
    );
    match right_clicked {
        // A right-click on a boat goes to the piloting request, which sends
        // nothing unless the player stands on it (read R35).
        Some(spawn_use::Use::Boat(boat)) => chat.interact_with_boat(boat, None),
        // A player too far to inspect: the program names them by line
        // 0x305a (read R49-16).
        Some(spawn_use::Use::TooFarToInspect(id)) => {
            if let Some(spawn) = online.world().spawn(id) {
                let name = eq_client_core::entities::display_name(&spawn.state.name);
                chat.history.push(super::chat::system_line(messages.said_or(
                    spawn_use::TOO_FAR_TO_INSPECT,
                    std::slice::from_ref(&name),
                    &format!("{name} is too far away to inspect."),
                )));
            }
            return;
        }
        _ => (),
    }
    // Only a player in the world trades; the outbox stamps what they ask.
    let (Some(stamp), Some(own_id)) = (
        outbox.peek(online.world()),
        online.world().player().map(|player| player.spawn_id),
    ) else {
        return;
    };
    let (session_id, now) = (stamp.session_id, stamp.created);
    // The outbox says why a request did not leave.
    let send = |world: &eq_client_core::world::ClientWorld, command: ClientCommand| {
        outbox.send(world, command).is_ok()
    };
    // The target's ID, kind, class, visibility and shown name.
    let targeted = right_clicked
        .map(spawn_use::Use::id)
        .or(online.world().target().selected)
        .and_then(|id| {
            let spawn = &online.world().spawn(id)?.state;
            Some((
                id,
                spawn.kind,
                spawn.class,
                spawn.invisible,
                eq_client_core::entities::display_name(&spawn.name),
            ))
        });
    // Loot cells have their own two-button rule; do not also consume their
    // generic left-release/OnPress action, including a scripted right press.
    let mut clicked: Vec<Action> = buttons
        .iter()
        .filter(|action| !matches!(action, Action::Take { .. }))
        .copied()
        .collect();
    clicked.extend(loot_buttons.actions(online.world(), &mut trade.loot_press));
    match *escape {
        super::escape::Escape::Close(windows::WindowId::Loot) => clicked.push(Action::EndLoot),
        super::escape::Escape::Close(windows::WindowId::Merchant) => {
            clicked.push(Action::EndShop);
        }
        _ => (),
    }
    if keys.pressed(super::keys::Act::Loot)
        || matches!(right_clicked, Some(spawn_use::Use::Loot(_)))
    {
        if trade.loot.is_some() {
            clicked.push(Action::EndLoot);
        } else if let Some((corpse_id, _, _, _, name)) = targeted
            .clone()
            .filter(|(_, kind, ..)| matches!(kind, SpawnKind::NpcCorpse | SpawnKind::PlayerCorpse))
        {
            let _ = trade.open_loot(&mut online, &outbox, stamp, corpse_id, name);
        } else {
            chat.history
                .push(super::chat::system_line("Target a corpse to loot it."));
        }
    }
    if keys.pressed(super::keys::Act::Trade)
        || matches!(right_clicked, Some(spawn_use::Use::Trade(_)))
    {
        let banker = targeted.as_ref().is_some_and(|(_, kind, class, ..)| {
            *kind == SpawnKind::Npc && *class == Some(BANKER_CLASS)
        });
        let guildmaster = targeted
            .as_ref()
            .filter(|(_, kind, class, invisible, _)| {
                *kind == SpawnKind::Npc && !invisible && super::training::is_guildmaster(*class)
            })
            .map(|(trainer, ..)| *trainer);
        let adventure = targeted
            .as_ref()
            .filter(|(_, kind, class, invisible, _)| {
                *kind == SpawnKind::Npc
                    && *class == Some(eq_client_core::purchases::ADVENTURE_MERCHANT_CLASS)
                    && !invisible
            })
            .map(|(merchant, ..)| *merchant);
        if trade.merchant.is_some() {
            clicked.push(Action::EndShop);
        } else if let Some(merchant) = adventure {
            let _ = crate::purchases::open_adventure(online.world(), &outbox, merchant);
        } else if let Some((merchant_id, ..)) = targeted.filter(|(_, kind, class, invisible, _)| {
            *kind == SpawnKind::Npc
                && !invisible
                && class.is_none_or(|class| class == MERCHANT_CLASS)
        }) {
            let out_of_reach = merchant_reach(settings.0.installed_client).is_some_and(|reach| {
                online
                    .world()
                    .player()
                    .zip(online.world().spawn(merchant_id))
                    .is_some_and(|(player, merchant)| {
                        !reach.admits(player.position, merchant.state.position)
                    })
            });
            if out_of_reach {
                // Out of the generation's reach the program considers the
                // merchant instead of asking to trade (TAKP read T6).
                send(
                    online.world(),
                    ClientCommand::Combat(
                        Stamp {
                            session_id,
                            created: now,
                        }
                        .on(CombatCommand::Consider {
                            own_id,
                            target_id: merchant_id,
                        }),
                    ),
                );
            } else {
                // Only the server's answer opens the window. Where the reach
                // is unread, a merchant out of the server's range gets no
                // answer and nothing opens; whether the official client says
                // anything then is inferred (item 6.236).
                let _ = trade.open_shop(online.world(), &outbox, stamp, merchant_id, own_id);
            }
        } else if let Some(trainer) = guildmaster {
            // A guildmaster's answer opens the Training window.
            send(
                online.world(),
                ClientCommand::Skill(
                    Stamp {
                        session_id,
                        created: now,
                    }
                    .on(SkillCommand::Train {
                        request: eq_client_core::training::TrainingRequest::Open { trainer },
                    }),
                ),
            );
        } else if banker {
            // A banker opens the bank, drawn from the skin, while in reach.
            shown.open(windows::WindowId::Bank);
        } else {
            chat.history.push(super::chat::system_line(
                "Target a merchant to trade with it.",
            ));
        }
    }
    let corpse = online.world().loot().map(|loot| loot.corpse_id);
    let merchant = online
        .world()
        .merchant()
        .map(|merchant| merchant.merchant_id);
    let closing = clicked.contains(&Action::EndShop);
    if closing {
        inventory.cancel_merchant();
    } else if let Some((selection, quantity)) = inventory.take_merchant()
        && let Err(reason) =
            trade.submit_quantity(online.world(), &outbox, stamp, selection, quantity)
    {
        say_refused(&mut chat, &messages, &trade, online.world(), reason);
    }
    for action in clicked {
        if trade.range.closing(online.world())
            && matches!(
                action,
                Action::Take { .. } | Action::TakeAll | Action::EndLoot
            )
        {
            continue;
        }
        if match settings.0.installed_client {
            eq_client_assets::ui::InstalledClient::Titanium => true,
            // Titanium's, inferred for RoF2 (6.489).
            eq_client_assets::ui::InstalledClient::Rof2 => true,
            eq_client_assets::ui::InstalledClient::EqMac => false,
        } && matches!(
            action,
            Action::Buy(_) | Action::Sell(_) | Action::BuyChosen | Action::SellChosen
        ) {
            if closing {
                continue;
            }
            let choice = match action {
                Action::Buy(slot) => Some(Chosen::Ware(slot)),
                Action::Sell(slot) => Some(Chosen::Carried(slot)),
                Action::BuyChosen => trade
                    .chosen()
                    .filter(|choice| matches!(choice, Chosen::Ware(_))),
                Action::SellChosen => trade
                    .chosen()
                    .filter(|choice| matches!(choice, Chosen::Carried(_))),
                _ => None,
            };
            if let Some(choice) = choice {
                let current = !matches!(action, Action::BuyChosen | Action::SellChosen)
                    || trade
                        .merchant_choice
                        .is_none_or(|selection| selection.current(&trade, online.world()));
                if !current {
                    chat.refuse("Merchant or inventory changed; choose the item again".to_owned());
                    continue;
                }
                match trade.quantity_limit(online.world(), choice) {
                    Ok(limit) => {
                        if let Some(window) = trade.merchant.as_mut() {
                            window.chosen = Some(choice);
                        }
                        trade.changed();
                        if let Some(selection) = trade.quantity_selection(online.world()) {
                            trade.merchant_choice = Some(selection);
                            inventory.cancel_merchant();
                            if limit == 1 {
                                if let Err(reason) = trade.submit_quantity(
                                    online.world(),
                                    &outbox,
                                    stamp,
                                    selection,
                                    1,
                                ) {
                                    say_refused(
                                        &mut chat,
                                        &messages,
                                        &trade,
                                        online.world(),
                                        reason,
                                    );
                                }
                            } else {
                                inventory.select_merchant(selection, limit);
                                // Unskinned inventories contain the existing picker.
                                if skinned
                                    .as_ref()
                                    .is_none_or(|skin| !skin.has(windows::WindowId::Quantity))
                                {
                                    shown.open(windows::WindowId::Inventory);
                                }
                            }
                        }
                    }
                    Err(reason) => {
                        say_refused(&mut chat, &messages, &trade, online.world(), reason);
                    }
                }
            }
            continue;
        }
        // The skin's Buy and Sell act on what its window has chosen.
        let chosen = trade.chosen();
        let action = match (action, chosen) {
            (Action::BuyChosen, Some(Chosen::Ware(slot))) => Action::Buy(slot),
            (Action::SellChosen, Some(Chosen::Carried(slot))) => {
                if let Some(window) = trade.merchant.as_mut() {
                    window.chosen = None;
                }
                trade.changed();
                Action::Sell(slot)
            }
            (Action::BuyChosen | Action::SellChosen, _) => continue,
            (other, _) => other,
        };
        match action {
            Action::Take { place, auto } => {
                if trade.no_drop.active() || !trade.can_take_loot(online.world(), place, &mut chat)
                {
                    continue;
                }
                if let Some(question) =
                    no_drop::question(online.world(), session_id, place, auto, loot_no_drop)
                {
                    trade.no_drop.want(question);
                    continue;
                }
                if let Some(window) = trade
                    .loot
                    .as_mut()
                    .filter(|window| window.pending.is_none())
                    && let Some(corpse_id) = corpse
                    && send(
                        online.world(),
                        ClientCommand::Looting(
                            Stamp {
                                session_id,
                                created: now,
                            }
                            .on(LootCommand::Take {
                                corpse_id,
                                own_id,
                                place,
                                auto,
                            }),
                        ),
                    )
                {
                    window.pending = Some(PendingLoot::new(
                        stamp,
                        eq_client_core::loot::LootRequest::Item {
                            corpse_id,
                            own_id,
                            place,
                            auto,
                        },
                    ));
                }
            }
            Action::TakeAll => {
                if !online.world().loot_continuation().automatic() {
                    chat.history.push(super::chat::system_line(
                        "Take items individually; automatic looting is unavailable here.",
                    ));
                } else if let Some(window) = trade.loot.as_mut() {
                    window.loot_all = true;
                }
            }
            Action::EndLoot => {
                if let Some(corpse_id) = corpse.filter(|_| trade.loot.is_some())
                    && send(
                        online.world(),
                        ClientCommand::Looting(
                            Stamp::now(session_id).on(LootCommand::End { corpse_id }),
                        ),
                    )
                {
                    online.close_loot();
                    trade.loot = None;
                    trade.changed();
                }
            }
            Action::Buy(slot) => {
                // The Mac-era client sends no buy the coins on the player
                // don't cover, and says so.
                if let Some(short) = short_of(&trade, online.world(), slot, 1) {
                    let names = short_names(&trade, online.world(), slot);
                    chat.refuse(messages.said(short, &names));
                    continue;
                }
                if let Some(merchant_id) = merchant.filter(|_| trade.merchant.is_some()) {
                    send(
                        online.world(),
                        ClientCommand::Merchant(
                            Stamp {
                                session_id,
                                created: now,
                            }
                            .on(MerchantCommand::Buy {
                                merchant_id,
                                own_id,
                                slot,
                                quantity: 1,
                            }),
                        ),
                    );
                }
            }
            Action::Sell(slot) => {
                // The row may be older than the inventory: sell only what the
                // slot holds now.
                let Some(item) = online
                    .world()
                    .inventory()
                    .items()
                    .get(&eq_client_core::inventory::InventorySlot(slot))
                else {
                    continue;
                };
                if no_drop(item) {
                    chat.history.push(super::chat::system_line(
                        "The merchant will not buy NO DROP items.",
                    ));
                    continue;
                }
                // Servers take a bag with its contents and the contents are
                // lost; the official client has the bag emptied first.
                if holds_items(item, online.world().inventory().items()) {
                    chat.history
                        .push(super::chat::system_line("Empty the bag before selling it."));
                    continue;
                }
                let quantity = item.stack_count.unwrap_or(1).max(1);
                // The Mac-era client won't sell an item worth less than a
                // copper a unit.
                if let (Some(prices), Some(open)) = (trade.prices, online.world().merchant())
                    && prices.sale_unit(item.details.price.unwrap_or(0), open.rate) < 1
                {
                    continue;
                }
                if let Some(merchant_id) = merchant.filter(|_| trade.merchant.is_some()) {
                    send(
                        online.world(),
                        ClientCommand::Merchant(
                            Stamp {
                                session_id,
                                created: now,
                            }
                            .on(MerchantCommand::Sell {
                                merchant_id,
                                own_id,
                                slot,
                                quantity,
                            }),
                        ),
                    );
                }
            }
            Action::Choose(slot) => {
                if online
                    .world()
                    .merchant()
                    .is_some_and(|merchant| merchant.stock.contains_key(&slot))
                    && let Some(window) = trade.merchant.as_mut()
                {
                    window.chosen = Some(Chosen::Ware(slot));
                    trade.changed();
                    trade.merchant_choice = trade.quantity_selection(online.world());
                }
            }
            Action::BuyChosen | Action::SellChosen => (),
            Action::EndShop => {
                if let Some(merchant_id) = merchant.filter(|_| trade.merchant.is_some())
                    && send(
                        online.world(),
                        ClientCommand::Merchant(
                            Stamp {
                                session_id,
                                created: now,
                            }
                            .on(MerchantCommand::Shop {
                                merchant_id,
                                own_id,
                                open: false,
                            }),
                        ),
                    )
                {
                    online.close_shop();
                    trade.merchant = None;
                    trade.changed();
                }
            }
        }
    }
    // Preserve the existing loop only where its reply boundary is supported.
    let next = trade
        .loot
        .as_ref()
        .filter(|window| window.loot_all && window.pending.is_none())
        .filter(|_| !trade.range.closing(online.world()))
        .filter(|_| loot_clicks::cursor_empty(online.world()))
        .filter(|_| online.world().loot_continuation().automatic())
        .and(online.world().loot())
        .filter(|loot| loot.listed)
        .map(|loot| {
            let automatic = trade.automatic.active == Some((session_id, loot.corpse_id));
            // Taking all asks nothing: a NO DROP item the click would ask
            // about stays for its own click (checklist 6.487).
            let asks = |item| no_drop::asks(online.world(), loot.corpse_id, item, loot_no_drop);
            let place = loot
                .items
                .iter()
                .find(|(_, item)| (!automatic || !no_drop(item)) && !asks(item))
                .map(|(place, _)| *place);
            let held = loot.items.values().any(asks);
            (loot.corpse_id, place, held)
        });
    match next {
        Some((_, None, true)) => {
            if let Some(window) = trade.loot.as_mut() {
                window.loot_all = false;
            }
        }
        Some((corpse_id, Some(place), _)) => {
            if send(
                online.world(),
                ClientCommand::Looting(
                    Stamp {
                        session_id,
                        created: now,
                    }
                    .on(LootCommand::Take {
                        corpse_id,
                        own_id,
                        place,
                        auto: true,
                    }),
                ),
            ) && let Some(window) = trade.loot.as_mut()
            {
                window.pending = Some(PendingLoot::new(
                    stamp,
                    eq_client_core::loot::LootRequest::Item {
                        corpse_id,
                        own_id,
                        place,
                        auto: true,
                    },
                ));
            }
        }
        Some((corpse_id, None, false))
            if send(
                online.world(),
                ClientCommand::Looting(Stamp::now(session_id).on(LootCommand::End { corpse_id })),
            ) =>
        {
            online.close_loot();
            trade.loot = None;
            trade.changed();
        }
        Some(_) | None => (),
    }
    // Explicit input has priority over starting another automatic corpse.
    if !keys.pressed(super::keys::Act::Loot)
        && !keys.pressed(super::keys::Act::Trade)
        && buttons.iter().next().is_none()
        && matches!(*escape, super::escape::Escape::Unused)
    {
        trade.open_automatic(&mut online, &outbox, stamp);
    }
}

/// Rebuilds the loot and merchant windows' contents whenever they change, keeping
/// each list's scroll offset so a sale does not jump back to the top. A window
/// stays the same window while it is open, so one being dragged keeps
/// following the pointer as its rows change.
#[allow(clippy::needless_pass_by_value)]
pub(super) fn present(
    mut commands: Commands,
    (trade, skinned): (Res<TradeState>, Res<crate::skinned::Skinned>),
    online: Res<super::online::OnlineState>,
    panels: Query<(Entity, &Panel)>,
    lists: Query<(&Rows, &ScrollPosition)>,
    mut shown: Local<Option<(u64, u64)>>,
) {
    let inventory = online.world().inventory();
    let signature = (trade.revision, inventory.revision());
    if *shown == Some(signature) {
        return;
    }
    *shown = Some(signature);
    let offset = |kind: Rows| {
        lists
            .iter()
            .find(|(list, _)| **list == kind)
            .map_or(0.0, |(_, position)| position.y)
    };
    let (loot_offset, merchant_offset) = (offset(Rows::Loot), offset(Rows::Merchant));
    let mut open: Vec<(Rows, Entity)> = panels
        .iter()
        .map(|(entity, panel)| (panel.0, entity))
        .collect();
    let mut frame = |kind: Rows| {
        open.iter()
            .position(|(shown, _)| *shown == kind)
            .map(|index| open.swap_remove(index).1)
    };
    // A local request keeps its cancellation state without drawing a window.
    // The received grant opens even an empty corpse or a delayed item list.
    let loot = trade
        .loot
        .as_ref()
        .zip(online.world().loot().filter(|loot| loot.granted));
    let merchant = trade.merchant.as_ref().zip(online.world().merchant());
    let (loot_frame, merchant_frame) = (
        loot.and_then(|_| frame(Rows::Loot)),
        merchant.and_then(|_| frame(Rows::Merchant)),
    );
    // Windows that closed.
    for (_, entity) in open {
        commands.entity(entity).despawn();
    }
    // The skin's loot window, once the skin draws it, needs only its frame:
    // its places show the corpse's items (`skinned::loot`).
    if loot.is_some() && skinned.has(windows::WindowId::Loot) {
        if loot_frame.is_none() {
            let frame = windows::frame(&mut commands, windows::WindowId::Loot, Node::default());
            commands.entity(frame).insert(Panel(Rows::Loot));
        }
    } else if let Some((window, contents)) = loot {
        let rows: Vec<(Action, String)> = contents
            .items
            .iter()
            .map(|(place, item)| {
                (
                    Action::Take {
                        place: *place,
                        auto: false,
                    },
                    item_label(item),
                )
            })
            .collect();
        let status = if contents.listed && rows.is_empty() {
            "No items listed"
        } else if contents.listed {
            "Click an item to take it"
        } else {
            "Opening..."
        };
        let actions: &[(Action, &str)] = if online.world().loot_continuation().automatic() {
            &[(Action::TakeAll, "Loot all"), (Action::EndLoot, "Done")]
        } else {
            &[(Action::EndLoot, "Done")]
        };
        show_panel(
            &mut commands,
            loot_frame,
            &format!("{}: {status}", window.name),
            (Rows::Loot, &rows, loot_offset),
            actions,
        );
    }
    // As the loot window, the skin's merchant window needs only its frame.
    if merchant.is_some() && skinned.has(windows::WindowId::Merchant) {
        if merchant_frame.is_none() {
            let frame = windows::frame(&mut commands, windows::WindowId::Merchant, Node::default());
            commands.entity(frame).insert(Panel(Rows::Merchant));
        }
    } else if let Some((window, stock)) = merchant {
        let rows = merchant_rows(&trade, online.world(), stock, inventory);
        let coins = online
            .world()
            .coins()
            .map_or_else(|| "--".into(), |coins| coin_text(coins.total_copper()));
        show_panel(
            &mut commands,
            merchant_frame,
            &format!("{}   Your coin: {coins}", window.name),
            (Rows::Merchant, &rows, merchant_offset),
            &[(Action::EndShop, "Done")],
        );
    }
}

/// The client's own merchant window's rows: a Buy row for each ware, then a
/// Sell row for each carried item a merchant takes.
fn merchant_rows(
    trade: &TradeState,
    world: &ClientWorld,
    stock: &eq_client_core::world::Merchant,
    inventory: &eq_client_core::inventory::Inventory,
) -> Vec<(Action, String)> {
    let wares = stock.stock.values().map(|entry| {
        (
            Action::Buy(entry.slot),
            format!(
                "Buy  {}  {}",
                item_label(&entry.item),
                coin_text(u64::from(trade.ware_price(world, entry.price)))
            ),
        )
    });
    let sales = inventory
        .items()
        .values()
        .filter(|item| {
            sellable_slot(item.slot.0) && !no_drop(item) && !holds_items(item, inventory.items())
        })
        .map(|item| {
            (
                Action::Sell(item.slot.0),
                format!("Sell {}", item_label(item)),
            )
        });
    wares.chain(sales).collect()
}

/// The refusal the installed client says for a buy of `quantity` of a ware
/// the coins on the player don't cover, where its rule is read; None where
/// they cover it, or nothing says.
fn short_of(trade: &TradeState, world: &ClientWorld, slot: u32, quantity: u32) -> Option<u32> {
    let prices = trade.prices?;
    let merchant = world.merchant()?;
    let ware = merchant.stock.get(&slot)?;
    let coins = world.coins()?.total_copper();
    (prices.buy_total(ware.price, merchant.rate, quantity) > coins)
        .then_some(prices.short[usize::from(quantity > 1)])
}

/// The Titanium program's buy lines (read R49-35 a): something on the
/// cursor, and coins short of one of the ware.
const CURSOR_ITEM_LINE: u32 = 0x2164;
const CURSOR_ITEM_COLOUR: u32 = 0x114;
const SHORT_LINE: u32 = 0x2f1c;
const SHORT_COLOUR: u32 = 0x111;

/// Says why a merchant trade didn't go: nothing where the program says
/// nothing, its lines where it has them, and this client's words for its
/// own guards.
fn say_refused(
    chat: &mut super::chat::ChatState,
    messages: &super::hud::messages::Messages,
    trade: &TradeState,
    world: &ClientWorld,
    refused: merchant_quantity::Refused,
) {
    use merchant_quantity::Refused;
    match refused {
        Refused::Silent => (),
        Refused::CursorItem => chat.refuse(
            messages
                .said_text(CURSOR_ITEM_LINE, "Place the cursor item before trading")
                .typed(CURSOR_ITEM_COLOUR),
        ),
        Refused::Short(slot) => chat.refuse(
            messages
                .said(SHORT_LINE, &short_names(trade, world, slot))
                .typed(SHORT_COLOUR),
        ),
        Refused::Words(words) => chat.refuse(words.to_owned()),
    }
}

/// What the refusal of a buy the coins don't cover names: the merchant
/// (`%1`) and the ware (`%2`), as the string's placeholders take them.
fn short_names(trade: &TradeState, world: &ClientWorld, slot: u32) -> [String; 2] {
    let merchant = trade
        .merchant
        .as_ref()
        .map(|window| window.name.clone())
        .unwrap_or_default();
    let ware = world
        .merchant()
        .and_then(|merchant| merchant.stock.get(&slot))
        .map(|ware| ware.item.details.name.clone())
        .unwrap_or_default();
    [merchant, ware]
}

/// Scrolls the loot or merchant list the wheel turns.
#[allow(clippy::needless_pass_by_value)]
pub(super) fn scroll(
    wheel: Res<windows::pointer::Wheel>,
    mut lists: Query<(&ComputedNode, &mut ScrollPosition), With<Rows>>,
) {
    if let Some((node, mut position)) = wheel.surface.and_then(|list| lists.get_mut(list).ok()) {
        windows::scroll_by(&mut position, node, wheel.pixels);
    }
}

/// Carried slots and their bag contents; equipment and the cursor are excluded.
fn sellable_slot(slot: i32) -> bool {
    eq_client_core::inventory::InventorySlot(slot).is_carried()
}

/// A container with anything inside: selling it would sell its contents too, and
/// the official client asks for it to be emptied first.
fn holds_items(
    item: &InventoryItem,
    items: &std::collections::BTreeMap<eq_client_core::inventory::InventorySlot, InventoryItem>,
) -> bool {
    item.bag_slots > 0
        && (0..10)
            .filter_map(|index| item.slot.child(index))
            .any(|child| items.contains_key(&child))
}

/// Display pricing only; submission eligibility is checked separately.
/// Native sale eligibility precedes the price getter (0x5e1690). Augment
/// prices are not retained, so their sum remains unknown (6.570 G2).
fn sale_base(
    prices: eq_client_assets::merchants::MerchantPrices,
    item: &InventoryItem,
) -> Option<u32> {
    if item.augmented() {
        return None;
    }
    if prices.says_sale
        && item
            .details
            .flags
            .iter()
            .any(|flag| flag == "NO RENT" || flag == "NO DROP")
    {
        return Some(0);
    }
    item.details.price
}

fn no_drop(item: &InventoryItem) -> bool {
    item.details.flags.iter().any(|flag| flag == "NO DROP")
}

fn item_label(item: &InventoryItem) -> String {
    match item.stack_count {
        Some(count) if count > 1 => format!("{} x{count}", item.details.name),
        _ => item.details.name.clone(),
    }
}

/// A window whose item list scrolls between a fixed status line and footer, so
/// the closing buttons stay reachable however long the list is. An open window
/// keeps its frame and only its contents are rebuilt.
fn show_panel(
    commands: &mut Commands,
    frame: Option<Entity>,
    status: &str,
    (list, rows, offset): (Rows, &[(Action, String)], f32),
    footer: &[(Action, &str)],
) {
    // The window keeps its id for every corpse and merchant, and so its place.
    let id = match list {
        Rows::Loot => windows::WindowId::Loot,
        Rows::Merchant => windows::WindowId::Merchant,
    };
    let frame = if let Some(frame) = frame {
        commands.entity(frame).despawn_children();
        commands
            .entity(frame)
            .with_children(|parent| windows::title_bar(parent, frame, id));
        frame
    } else {
        let frame = windows::frame(
            commands,
            id,
            Node {
                width: px(300),
                padding: UiRect::all(px(6)),
                row_gap: px(4),
                flex_direction: FlexDirection::Column,
                ..default()
            },
        );
        commands.entity(frame).insert(Panel(list));
        frame
    };
    commands.entity(frame).with_children(|parent| {
        parent.spawn((
            Text::new(status),
            theme::font(Size::Body),
            TextColor(theme::INK),
        ));
        parent
            .spawn((
                list,
                windows::pointer::TakesWheel,
                ScrollPosition(Vec2::new(0.0, offset)),
                Node {
                    flex_direction: FlexDirection::Column,
                    row_gap: px(4),
                    max_height: px(320),
                    overflow: Overflow::scroll_y(),
                    ..default()
                },
            ))
            .with_children(|list| {
                for (action, label) in rows {
                    button(list, *action, label);
                }
            });
        parent
            .spawn(Node {
                column_gap: px(6),
                ..default()
            })
            .with_children(|row| {
                for (action, label) in footer {
                    button(row, *action, label);
                }
            });
    });
}

fn button(parent: &mut ChildSpawnerCommands, action: Action, label: &str) {
    theme::button_with(
        parent,
        (action, crate::outbox::Needs::Capability(needs(action))),
        label,
        Size::Label,
    );
}

#[cfg(test)]
mod tests {
    use super::*;
    use eq_client_core::merchant::MerchantItem;
    use eq_client_core::stamp::Stamped;
    use eq_client_core::{loot::LootUpdate, merchant::MerchantUpdate};
    use std::collections::BTreeMap;

    fn pending(place: u16) -> PendingLoot {
        PendingLoot::new(
            crate::outbox::Stamp {
                session_id: 5,
                created: std::time::Instant::now(),
            },
            eq_client_core::loot::LootRequest::Item {
                corpse_id: 9,
                own_id: 7,
                place,
                auto: true,
            },
        )
    }

    #[test]
    fn loot_receipt_releases_only_matching_manual_pending_and_stops_auto() {
        let mut trade = TradeState {
            loot: Some(LootWindow {
                name: "Corpse".into(),
                opening: None,
                pending: Some(pending(0)),
                loot_all: true,
            }),
            ..TradeState::default()
        };
        trade.received(1);
        assert_eq!(
            trade
                .loot
                .as_ref()
                .unwrap()
                .pending
                .and_then(PendingLoot::place),
            Some(0)
        );
        assert!(!trade.loot.as_ref().unwrap().loot_all);
        trade.received(0);
        assert_eq!(trade.loot.as_ref().unwrap().pending, None);
        assert!(!trade.loot.as_ref().unwrap().loot_all);
    }

    fn eqmac_loot_world() -> super::super::online::OnlineState {
        use eq_client_core::{WorldEvent, WorldUpdate, world::NoSpells};
        let mut online = super::super::online::OnlineState::new(false);
        super::super::online::testing::admit(
            &mut online,
            5,
            super::super::online::testing::player(7),
        );
        online.open_loot(9);
        let item = crate::preview::items().remove(0);
        for event in [
            WorldEvent::Loot(LootUpdate::Item {
                place: 0,
                item: Box::new(item),
            }),
            WorldEvent::Loot(LootUpdate::Listed { corpse_id: 9 }),
        ] {
            online.tell(
                &WorldUpdate::Game(event),
                std::time::Instant::now(),
                &NoSpells,
            );
        }
        online
    }

    #[test]
    fn eqmac_loot_all_and_armed_auto_loop_send_nothing_but_manual_take_sends() {
        let online = eqmac_loot_world();
        let (sender, receiver) = std::sync::mpsc::sync_channel(8);
        let mut app = App::new();
        app.insert_resource(TradeState {
            loot: Some(LootWindow {
                name: "Corpse".into(),
                opening: None,
                pending: None,
                loot_all: false,
            }),
            ..TradeState::default()
        })
        .insert_resource(online)
        .insert_resource(crate::outbox::Outbox::new(Some(sender)))
        .init_resource::<windows::Shown>()
        .init_resource::<crate::notices::Lines>()
        .init_resource::<super::super::chat::ChatState>()
        .init_resource::<crate::ViewerSettings>()
        .init_resource::<crate::inventory::InventoryState>()
        .init_resource::<crate::hud::messages::Messages>()
        .init_resource::<super::super::escape::Escape>()
        .init_resource::<ButtonInput<KeyCode>>()
        .add_systems(Update, (super::super::online::carry_as, input).chain());
        app.world_mut()
            .resource_mut::<crate::ViewerSettings>()
            .0
            .installed_client = eq_client_assets::ui::InstalledClient::EqMac;
        crate::keys::testing::install(&mut app);
        crate::clicks::testing::install(&mut app);
        app.world_mut().spawn((
            Window {
                focused: true,
                ..default()
            },
            bevy::window::PrimaryWindow,
        ));
        let all = app
            .world_mut()
            .spawn((Button, Action::TakeAll, Interaction::None))
            .id();
        crate::clicks::testing::click(&mut app, all);
        assert!(receiver.try_recv().is_err());
        assert!(
            !app.world()
                .resource::<TradeState>()
                .loot
                .as_ref()
                .unwrap()
                .loot_all
        );
        // Also refuse an already-armed loop, independently of the UI entry.
        app.world_mut()
            .resource_mut::<TradeState>()
            .loot
            .as_mut()
            .unwrap()
            .loot_all = true;
        app.update();
        assert!(receiver.try_recv().is_err());
        let one = app
            .world_mut()
            .spawn((
                Button,
                Action::Take {
                    place: 0,
                    auto: false,
                },
                Interaction::None,
            ))
            .id();
        crate::clicks::testing::click(&mut app, one);
        assert!(matches!(
            receiver.try_recv(),
            Ok(ClientCommand::Looting(Stamped {
                command: LootCommand::Take { place: 0, .. },
                ..
            }))
        ));
        assert_eq!(
            app.world()
                .resource::<TradeState>()
                .loot
                .as_ref()
                .unwrap()
                .pending
                .and_then(PendingLoot::place),
            Some(0)
        );
        assert!(receiver.try_recv().is_err());
    }

    /// A world where the player has this corpse and merchant open.
    fn trading(
        corpse: Option<u16>,
        merchant: Option<(u16, BTreeMap<u32, MerchantItem>)>,
    ) -> super::super::online::OnlineState {
        use eq_client_core::{WorldEvent, WorldUpdate, world::NoSpells};
        let mut online = super::super::online::OnlineState::new(false);
        let mut news = Vec::new();
        if let Some(corpse_id) = corpse {
            online.open_loot(corpse_id);
            news.push(WorldEvent::Loot(LootUpdate::Opened {
                response: eq_client_core::loot::LootResponse::Normal,
                coins: eq_client_core::Coins::default(),
            }));
            news.push(WorldEvent::Loot(LootUpdate::Listed { corpse_id }));
        }
        if let Some((merchant_id, stock)) = merchant {
            news.push(WorldEvent::Merchant(MerchantUpdate::Opened {
                merchant_id,
                accepted: true,
                rate: 1.0,
            }));
            news.extend(
                stock
                    .into_values()
                    .map(|entry| WorldEvent::Merchant(MerchantUpdate::Item(Box::new(entry)))),
            );
        }
        for event in news {
            online.tell(
                &WorldUpdate::Game(event),
                std::time::Instant::now(),
                &NoSpells,
            );
        }
        online
    }

    #[test]
    fn a_loot_window_being_dragged_follows_the_pointer_while_its_rows_change() {
        use bevy::math::{Affine2, DVec2};
        let mut app = App::new();
        app.insert_resource(TradeState {
            loot: Some(LootWindow {
                name: "Corpse".into(),
                opening: None,
                pending: None,
                loot_all: false,
            }),
            ..TradeState::default()
        })
        .insert_resource(trading(Some(7), None))
        .init_resource::<ButtonInput<MouseButton>>()
        .init_resource::<windows::DragState>()
        .init_resource::<crate::skinned::Skinned>()
        .add_systems(Update, (present, windows::input).chain());
        let mut window = Window {
            focused: true,
            resolution: bevy::window::WindowResolution::new(800, 600),
            ..default()
        };
        window.set_physical_cursor_position(Some(DVec2::new(100.0, 100.0)));
        let window = app
            .world_mut()
            .spawn((window, bevy::window::PrimaryWindow))
            .id();
        app.update();
        let panel = |app: &mut App| {
            app.world_mut()
                .query_filtered::<Entity, With<Panel>>()
                .single(app.world())
                .unwrap()
        };
        let frame = panel(&mut app);
        // Where the UI layout puts the window: 300 by 200 at (24, 110).
        app.world_mut().entity_mut(frame).insert((
            ComputedNode {
                size: Vec2::new(300.0, 200.0),
                inverse_scale_factor: 1.0,
                ..default()
            },
            UiGlobalTransform::from(Affine2::from_translation(Vec2::new(174.0, 210.0))),
        ));
        let title = app
            .world_mut()
            .query_filtered::<Entity, With<windows::TitleBar>>()
            .single(app.world())
            .unwrap();
        *app.world_mut().get_mut::<Interaction>(title).unwrap() = Interaction::Pressed;
        app.world_mut()
            .resource_mut::<ButtonInput<MouseButton>>()
            .press(MouseButton::Left);
        app.update();
        // A loot reply changes the rows while the pointer moves on.
        app.world_mut().resource_mut::<TradeState>().changed();
        app.world_mut()
            .resource_mut::<ButtonInput<MouseButton>>()
            .clear();
        app.world_mut()
            .get_mut::<Window>(window)
            .unwrap()
            .set_physical_cursor_position(Some(DVec2::new(140.0, 120.0)));
        app.update();
        assert_eq!(panel(&mut app), frame);
        let node = app.world().get::<Node>(frame).unwrap();
        assert_eq!((node.left, node.top), (px(64.0), px(130.0)));
    }

    #[test]
    fn one_wheel_turn_scrolls_only_the_list_on_top() {
        use bevy::input::mouse::{MouseScrollUnit, MouseWheel};
        let mut app = App::new();
        app.add_message::<MouseWheel>()
            .init_resource::<windows::pointer::Wheel>()
            .add_systems(Update, (windows::pointer::wheel, scroll).chain());
        let mut window = Window::default();
        window.set_physical_cursor_position(Some(bevy::math::DVec2::new(100.0, 100.0)));
        let window = app
            .world_mut()
            .spawn((window, bevy::window::PrimaryWindow))
            .id();
        // The merchant's list dragged over the loot list, both long enough to scroll.
        let list = |app: &mut App, rows: Rows, stack: u32| {
            app.world_mut()
                .spawn((
                    rows,
                    windows::pointer::TakesWheel,
                    ScrollPosition(Vec2::new(0.0, 50.0)),
                    ComputedNode {
                        size: Vec2::new(200.0, 200.0),
                        content_size: Vec2::new(200.0, 1000.0),
                        inverse_scale_factor: 1.0,
                        ..default()
                    },
                    bevy::ui::ComputedStackIndex(stack),
                    UiGlobalTransform::from(bevy::math::Affine2::from_translation(Vec2::new(
                        100.0, 100.0,
                    ))),
                ))
                .id()
        };
        let (below, above) = (
            list(&mut app, Rows::Loot, 1),
            list(&mut app, Rows::Merchant, 2),
        );
        app.world_mut().write_message(MouseWheel {
            unit: MouseScrollUnit::Line,
            x: 0.0,
            y: -1.0,
            window,
            phase: bevy::input::touch::TouchPhase::Moved,
        });
        app.update();
        let offset = |entity| app.world().get::<ScrollPosition>(entity).unwrap().y;
        assert!(offset(above) > 50.0);
        assert!((offset(below) - 50.0).abs() < f32::EPSILON);
    }

    #[test]
    fn containers_with_contents_are_not_offered_for_sale() {
        let items: BTreeMap<_, _> = crate::preview::items()
            .into_iter()
            .map(|item| (item.slot, item))
            .collect();
        let by_slot = |slot| &items[&eq_client_core::inventory::InventorySlot(slot)];
        // The backpack (22) holds rations; the satchel (23) holds arrows.
        assert!(holds_items(by_slot(22), &items));
        assert!(!holds_items(by_slot(13), &items));
        let mut emptied = items.clone();
        emptied.retain(|slot, _| slot.0 != 261);
        assert!(!holds_items(by_slot(23), &emptied));
    }

    #[test]
    fn long_lists_scroll_inside_the_window_while_its_buttons_stay_outside() {
        let stock: BTreeMap<u32, MerchantItem> = crate::preview::items()
            .into_iter()
            .cycle()
            .take(30)
            .zip(1u32..)
            .map(|(item, slot)| {
                (
                    slot,
                    MerchantItem {
                        slot,
                        price: 10,
                        quantity: 0,
                        item,
                    },
                )
            })
            .collect();
        let mut app = App::new();
        app.insert_resource(TradeState {
            merchant: Some(MerchantWindow {
                name: "Merchant".into(),
                chosen: None,
            }),
            ..TradeState::default()
        })
        .insert_resource(trading(None, Some((8, stock))))
        .init_resource::<crate::skinned::Skinned>()
        .add_systems(Update, present);
        app.update();
        let world = app.world_mut();
        let in_list = |world: &World, entity: Entity| {
            std::iter::successors(Some(entity), |entity| {
                world.get::<ChildOf>(*entity).map(ChildOf::parent)
            })
            .any(|entity| world.get::<Rows>(entity) == Some(&Rows::Merchant))
        };
        let buttons: Vec<(Entity, Action)> = world
            .query::<(Entity, &Action)>()
            .iter(world)
            .map(|(entity, action)| (entity, *action))
            .collect();
        assert_eq!(
            buttons
                .iter()
                .filter(
                    |(entity, action)| matches!(action, Action::Buy(_)) && in_list(world, *entity)
                )
                .count(),
            30
        );
        let done = buttons
            .iter()
            .find(|(_, action)| *action == Action::EndShop)
            .unwrap()
            .0;
        assert!(!in_list(world, done));
        // A rebuild, as after a sale, keeps the list where the player scrolled it.
        let mut lists = world.query_filtered::<&mut ScrollPosition, With<Rows>>();
        lists.single_mut(world).unwrap().y = 120.0;
        world.resource_mut::<TradeState>().changed();
        app.update();
        let world = app.world_mut();
        assert!(
            (world
                .query_filtered::<&ScrollPosition, With<Rows>>()
                .single(world)
                .unwrap()
                .y
                - 120.0)
                .abs()
                < 0.001
        );
    }

    #[test]
    fn coins_format_by_denomination() {
        assert_eq!(coin_text(0), "0c");
        assert_eq!(coin_text(1234), "1p 2g 3s 4c");
        assert_eq!(coin_text(1005), "1p 5c");
    }

    #[test]
    fn a_refused_item_ends_its_request_and_looting_everything() {
        let mut trade = TradeState {
            loot: Some(LootWindow {
                name: "a rat".into(),
                opening: None,
                pending: Some(pending(0)),
                loot_all: true,
            }),
            ..TradeState::default()
        };
        trade.taken(1, true);
        assert_eq!(
            trade
                .loot
                .as_ref()
                .unwrap()
                .pending
                .and_then(PendingLoot::place),
            Some(0)
        );
        trade.taken(0, false);
        let window = trade.loot.as_ref().unwrap();
        assert_eq!(window.pending, None);
        assert!(!window.loot_all);
        // Windows the world closed close too.
        trade.follow(&ClientWorld::default());
        assert!(trade.loot.is_none());
    }

    #[test]
    fn a_window_closes_only_once_the_server_is_told() {
        let mut online = super::super::online::OnlineState::new(true);
        crate::online::testing::admit(
            &mut online,
            1,
            eq_client_core::PlayerState {
                name: "Example".into(),
                titanium_environment: None,
                base_attributes: None,
                spawn_id: 7,
                race: 1,
                gender: 0,
                class: Some(2),
                deity: None,
                level: 1,
                position: eq_client_core::WorldPosition::default(),
                mana: 0,
                endurance: None,
                skills: None,
                practice_points: None,
                languages: None,
                intoxication: None,
                disciplines: None,
                spell_refresh_ms: None,
                memorized_spells: [None; 8],
                size: 6.0,
                walk_speed: 0.0,
                run_speed: 0.0,
                hp_percent: Some(100),
                appearance: eq_client_core::outfit::Appearance::default(),
                listing: eq_client_core::listing::Listing::default(),
                name_parts: eq_client_core::names::NameParts::default(),
                posture: None,
            },
        );
        // A command queue that can no longer take anything.
        let (sender, receiver) = std::sync::mpsc::sync_channel(1);
        drop(receiver);
        let mut app = App::new();
        app.init_resource::<windows::Shown>();
        crate::keys::testing::install(&mut app);
        online.open_loot(9);
        app.insert_resource(online)
            .insert_resource(TradeState {
                loot: Some(LootWindow {
                    name: "a rat".into(),
                    opening: None,
                    pending: None,
                    loot_all: false,
                }),
                ..TradeState::default()
            })
            .insert_resource(crate::outbox::Outbox::new(Some(sender)))
            .init_resource::<crate::notices::Lines>()
            .init_resource::<super::super::chat::ChatState>()
            .init_resource::<crate::ViewerSettings>()
            .init_resource::<crate::inventory::InventoryState>()
            .init_resource::<crate::hud::messages::Messages>()
            .init_resource::<super::super::escape::Escape>()
            .init_resource::<ButtonInput<KeyCode>>()
            .add_systems(Update, input);
        crate::clicks::testing::install(&mut app);
        app.world_mut().spawn((
            Window {
                focused: true,
                ..default()
            },
            bevy::window::PrimaryWindow,
        ));
        let end = app
            .world_mut()
            .spawn((Button, Action::EndLoot, Interaction::None))
            .id();
        crate::clicks::testing::click(&mut app, end);
        assert!(app.world().resource::<TradeState>().loot.is_some());
    }

    #[test]
    fn an_unanswered_shop_request_yields_to_the_latest_request_and_to_any_opened_shop() {
        use eq_client_core::{WorldEvent, WorldUpdate};
        let mut online = super::super::online::OnlineState::new(true);
        crate::online::testing::admit(&mut online, 1, crate::online::testing::player(7));
        let (tx, rx) = std::sync::mpsc::sync_channel(4);
        let outbox = crate::outbox::Outbox::new(Some(tx));
        let mut trade = TradeState::default();
        let stamp = outbox.stamp(online.world()).unwrap();
        trade
            .open_shop(online.world(), &outbox, stamp, 8, 7)
            .unwrap();
        assert_eq!(trade.opening_shop(online.world()), Some(8));
        // A later request supersedes one the server never answered.
        let stamp = outbox.stamp(online.world()).unwrap();
        trade
            .open_shop(online.world(), &outbox, stamp, 9, 7)
            .unwrap();
        assert_eq!(trade.opening_shop(online.world()), Some(9));
        assert_eq!(rx.try_iter().count(), 2);
        // Whichever shop the server opens settles the pending request.
        shop_opened(&mut online, 8);
        let _ = trade.merchant_news(
            &WorldUpdate::Game(WorldEvent::Merchant(MerchantUpdate::Opened {
                merchant_id: 8,
                accepted: true,
                rate: 1.0,
            })),
            online.world(),
        );
        assert!(trade.opening_shop(online.world()).is_none());
        assert_eq!(
            online.world().merchant().map(|shop| shop.merchant_id),
            Some(8)
        );
    }

    /// The server opening this merchant for the player at a neutral rate.
    fn shop_opened(online: &mut super::super::online::OnlineState, merchant_id: u16) {
        use eq_client_core::{WorldEvent, WorldUpdate, world::NoSpells};
        online.tell(
            &WorldUpdate::Game(WorldEvent::Merchant(MerchantUpdate::Opened {
                merchant_id,
                accepted: true,
                rate: 1.0,
            })),
            std::time::Instant::now(),
            &NoSpells,
        );
    }

    #[test]
    fn the_mac_era_window_prices_at_the_merchants_rate_and_refuses_a_buy_the_purse_cant_cover() {
        use eq_client_core::{WorldEvent, WorldUpdate, world::NoSpells};
        let mut online = super::super::online::OnlineState::new(true);
        crate::online::testing::admit(&mut online, 1, crate::online::testing::player(7));
        let tell = |online: &mut super::super::online::OnlineState, event| {
            online.tell(
                &WorldUpdate::Game(event),
                std::time::Instant::now(),
                &NoSpells,
            );
        };
        tell(
            &mut online,
            WorldEvent::Merchant(MerchantUpdate::Opened {
                merchant_id: 8,
                accepted: true,
                rate: 1.25,
            }),
        );
        let mut item = crate::preview::items().remove(0);
        item.details.price = Some(10);
        tell(
            &mut online,
            WorldEvent::Merchant(MerchantUpdate::Item(Box::new(MerchantItem {
                slot: 3,
                price: 10,
                quantity: 0,
                item: item.clone(),
            }))),
        );
        tell(
            &mut online,
            WorldEvent::Coins(eq_client_core::Coins {
                copper: 12,
                ..eq_client_core::Coins::default()
            }),
        );
        let world = online.world();
        let titanium = TradeState::default();
        let mac = TradeState {
            prices: eq_client_assets::ui::InstalledClient::EqMac.merchant_prices(),
            merchant: Some(MerchantWindow {
                name: "Example Trader".into(),
                chosen: None,
            }),
            ..TradeState::default()
        };
        // Titanium shows the server's price; the Mac-era client the list
        // price at the rate, 12.5 rounded to 13, and pays 8 a unit.
        assert_eq!(titanium.ware_price(world, 10), 10);
        assert_eq!(mac.ware_price(world, 10), 13);
        assert_eq!(mac.sale_price(world, &item), Some(8));
        // 12 copper doesn't cover 13: refused in the program's words.
        assert_eq!(short_of(&mac, world, 3, 1), Some(12060));
        assert_eq!(short_of(&mac, world, 3, 2), Some(12061));
        assert_eq!(short_of(&titanium, world, 3, 1), None);
        // The line names the merchant and the ware.
        assert_eq!(
            short_names(&mac, world, 3),
            ["Example Trader".to_owned(), item.details.name.clone()]
        );
    }

    #[test]
    fn the_merchant_window_opens_on_the_servers_answer_not_the_key() {
        let mut online = super::super::online::OnlineState::new(true);
        crate::online::testing::admit(&mut online, 1, crate::online::testing::player(7));
        let mut merchant = crate::online::testing::pet(8, 7);
        merchant.pet_owner = None;
        merchant.class = Some(MERCHANT_CLASS);
        merchant.name = "Example_Trader00".into();
        crate::online::testing::spawn_entry(&mut online, 8, merchant);
        online.select_target(Some(8));
        let (sender, receiver) = std::sync::mpsc::sync_channel(4);
        let mut app = App::new();
        app.init_resource::<windows::Shown>();
        crate::keys::testing::install(&mut app);
        // Direct target trading is an explicit user shortcut, not native U.
        crate::keys::testing::bind(
            &mut app,
            crate::keys::Act::Trade,
            crate::keys::Chord::key(KeyCode::KeyT),
        );
        app.insert_resource(online)
            .init_resource::<TradeState>()
            .insert_resource(crate::outbox::Outbox::new(Some(sender)))
            .init_resource::<crate::notices::Lines>()
            .init_resource::<super::super::chat::ChatState>()
            .init_resource::<crate::ViewerSettings>()
            .init_resource::<crate::inventory::InventoryState>()
            .init_resource::<crate::hud::messages::Messages>()
            .init_resource::<super::super::escape::Escape>()
            .init_resource::<ButtonInput<KeyCode>>()
            .add_systems(Update, input);
        app.world_mut().spawn((
            Window {
                focused: true,
                ..default()
            },
            bevy::window::PrimaryWindow,
        ));
        let press_trade = |app: &mut App| {
            app.world_mut()
                .resource_mut::<ButtonInput<KeyCode>>()
                .press(KeyCode::KeyT);
            app.update();
            let mut keys = app.world_mut().resource_mut::<ButtonInput<KeyCode>>();
            keys.release(KeyCode::KeyT);
            keys.clear();
        };
        // The key asks; with no answer, as from a merchant out of the
        // server's range, no window opens.
        press_trade(&mut app);
        assert!(matches!(
            receiver.try_recv(),
            Ok(ClientCommand::Merchant(Stamped {
                command: MerchantCommand::Shop {
                    merchant_id: 8,
                    open: true,
                    ..
                },
                ..
            }))
        ));
        app.update();
        assert_eq!(app.world().resource::<TradeState>().merchant(), None);
        // Asking again asks again.
        press_trade(&mut app);
        assert!(matches!(
            receiver.try_recv(),
            Ok(ClientCommand::Merchant(Stamped {
                command: MerchantCommand::Shop { merchant_id: 8, .. },
                ..
            }))
        ));
        // The server's answer opens it, named as the merchant is shown.
        shop_opened(
            &mut app
                .world_mut()
                .resource_mut::<super::super::online::OnlineState>(),
            8,
        );
        app.update();
        assert_eq!(
            app.world().resource::<TradeState>().merchant(),
            Some("Example Trader")
        );
        // Open, the key ends the trade.
        press_trade(&mut app);
        assert!(matches!(
            receiver.try_recv(),
            Ok(ClientCommand::Merchant(Stamped {
                command: MerchantCommand::Shop { open: false, .. },
                ..
            }))
        ));
    }

    #[test]
    fn a_takp_merchant_out_of_reach_is_considered_instead() {
        use eq_client_assets::ui::InstalledClient;
        let ask = |client, x: f32| {
            let mut online = super::super::online::OnlineState::new(true);
            crate::online::testing::admit(&mut online, 1, crate::online::testing::player(7));
            let mut merchant = crate::online::testing::pet(8, 7);
            merchant.pet_owner = None;
            merchant.class = Some(MERCHANT_CLASS);
            merchant.name = "Example_Trader00".into();
            merchant.position = online
                .world()
                .player()
                .map(|player| player.position)
                .unwrap_or_default();
            merchant.position.x += x;
            crate::online::testing::spawn_entry(&mut online, 8, merchant);
            online.select_target(Some(8));
            let (sender, receiver) = std::sync::mpsc::sync_channel(4);
            let mut settings = crate::ViewerSettings::default();
            settings.0.installed_client = client;
            let mut app = App::new();
            app.insert_resource(settings);
            app.init_resource::<windows::Shown>();
            crate::keys::testing::install(&mut app);
            crate::keys::testing::bind(
                &mut app,
                crate::keys::Act::Trade,
                crate::keys::Chord::key(KeyCode::KeyT),
            );
            app.insert_resource(online)
                .init_resource::<TradeState>()
                .init_resource::<crate::inventory::InventoryState>()
                .insert_resource(crate::outbox::Outbox::new(Some(sender)))
                .init_resource::<crate::notices::Lines>()
                .init_resource::<super::super::chat::ChatState>()
                .init_resource::<crate::hud::messages::Messages>()
                .init_resource::<super::super::escape::Escape>()
                .init_resource::<ButtonInput<KeyCode>>()
                .add_systems(Update, input);
            app.world_mut().spawn((
                Window {
                    focused: true,
                    ..default()
                },
                bevy::window::PrimaryWindow,
            ));
            // Native U is Use, not direct target trading. Merely selecting
            // a merchant and pressing it cannot invoke Trade's shortcut.
            app.world_mut()
                .resource_mut::<ButtonInput<KeyCode>>()
                .press(KeyCode::KeyU);
            app.update();
            assert!(receiver.try_recv().is_err());
            assert_eq!(app.world().resource::<TradeState>().merchant(), None);
            app.world_mut()
                .resource_mut::<ButtonInput<KeyCode>>()
                .reset_all();
            app.world_mut()
                .resource_mut::<ButtonInput<KeyCode>>()
                .press(KeyCode::KeyT);
            app.update();
            receiver.try_recv().ok()
        };
        // TAKP reaches a merchant at 20 in 3-D: within, it asks to trade;
        // beyond, it considers the merchant.
        assert!(matches!(
            ask(InstalledClient::EqMac, 20.0),
            Some(ClientCommand::Merchant(Stamped {
                command: MerchantCommand::Shop { open: true, .. },
                ..
            }))
        ));
        assert!(matches!(
            ask(InstalledClient::EqMac, 21.0),
            Some(ClientCommand::Combat(Stamped {
                command: CombatCommand::Consider { target_id: 8, .. },
                ..
            }))
        ));
        // Titanium's reach is unread: it asks, and the server decides.
        assert!(matches!(
            ask(InstalledClient::Titanium, 21.0),
            Some(ClientCommand::Merchant(Stamped {
                command: MerchantCommand::Shop { open: true, .. },
                ..
            }))
        ));
    }

    fn merchant_window_fixture() -> (
        App,
        std::sync::mpsc::Receiver<ClientCommand>,
        Vec<InventoryItem>,
    ) {
        use eq_client_core::{WorldEvent, WorldUpdate, inventory::InventorySlot, world::NoSpells};
        let mut online = super::super::online::OnlineState::new(true);
        crate::online::testing::admit(&mut online, 1, crate::online::testing::player(7));
        let mut items = crate::preview::items();
        items.truncate(1);
        items[0].slot = InventorySlot(23);
        items[0].details.flags.clear();
        crate::online::testing::inventory(
            &mut online,
            eq_client_core::inventory::InventoryUpdate::Snapshot(items.clone()),
        );
        shop_opened(&mut online, 8);
        crate::online::testing::news(
            &mut online,
            [WorldEvent::Coins(eq_client_core::Coins::from_copper(1_000))],
        );
        online.tell(
            &WorldUpdate::Game(WorldEvent::Merchant(MerchantUpdate::Item(Box::new(
                MerchantItem {
                    slot: 3,
                    price: 10,
                    quantity: 0,
                    item: items[0].clone(),
                },
            )))),
            std::time::Instant::now(),
            &NoSpells,
        );
        let (sender, receiver) = std::sync::mpsc::sync_channel(4);
        let mut app = App::new();
        app.init_resource::<windows::Shown>();
        crate::keys::testing::install(&mut app);
        app.insert_resource(online)
            .insert_resource(TradeState {
                merchant: Some(MerchantWindow {
                    name: "Merchant".into(),
                    chosen: None,
                }),
                ..TradeState::default()
            })
            .insert_resource(crate::outbox::Outbox::new(Some(sender)))
            .init_resource::<crate::notices::Lines>()
            .init_resource::<super::super::chat::ChatState>()
            .init_resource::<crate::ViewerSettings>()
            .init_resource::<crate::inventory::InventoryState>()
            .init_resource::<crate::hud::messages::Messages>()
            .init_resource::<super::super::escape::Escape>()
            .init_resource::<ButtonInput<KeyCode>>()
            .add_systems(Update, input);
        crate::clicks::testing::install(&mut app);
        app.world_mut().spawn((
            Window {
                focused: true,
                ..default()
            },
            bevy::window::PrimaryWindow,
        ));
        (app, receiver, items)
    }

    #[test]
    fn the_skins_merchant_window_buys_and_sells_what_it_has_chosen() {
        use eq_client_core::{WorldEvent, WorldUpdate, inventory::InventorySlot};
        let (mut app, receiver, items) = merchant_window_fixture();
        let press = |app: &mut App, action| {
            let button = app
                .world_mut()
                .spawn((Button, action, Interaction::None))
                .id();
            crate::clicks::testing::click(app, button);
            app.world_mut().despawn(button);
        };
        let receive = |app: &mut App, update| {
            app.world_mut()
                .resource_scope(|world, mut trade: Mut<TradeState>| {
                    let _ = trade.merchant_news(
                        &WorldUpdate::Game(WorldEvent::Merchant(update)),
                        world.resource::<crate::online::OnlineState>().world(),
                    );
                });
        };
        // Buy and Sell do nothing until something is chosen.
        press(&mut app, Action::BuyChosen);
        assert!(receiver.try_recv().is_err());
        press(&mut app, Action::Choose(3));
        assert_eq!(
            app.world().resource::<TradeState>().chosen(),
            Some(Chosen::Ware(3))
        );
        press(&mut app, Action::BuyChosen);
        assert!(matches!(
            receiver.try_recv(),
            Ok(ClientCommand::Merchant(Stamped {
                command: MerchantCommand::Buy {
                    slot: 3,
                    quantity: 1,
                    ..
                },
                ..
            }))
        ));
        receive(
            &mut app,
            MerchantUpdate::Bought {
                slot: 3,
                quantity: 1,
                price: 10,
            },
        );
        // A carried item chosen, as a click on it chooses it, is sold.
        assert!(app.world_mut().resource_mut::<TradeState>().offer(23));
        assert!(!app.world_mut().resource_mut::<TradeState>().offer(13));
        press(&mut app, Action::SellChosen);
        assert!(matches!(
            receiver.try_recv(),
            Ok(ClientCommand::Merchant(Stamped {
                command: MerchantCommand::Sell { slot: 23, .. },
                ..
            }))
        ));
        receive(
            &mut app,
            MerchantUpdate::Sold {
                slot: 23,
                quantity: 1,
                price: 1,
            },
        );
        assert_eq!(app.world().resource::<TradeState>().chosen(), None);
        // A bag with something in it is not sold, whichever button asks.
        let mut bag = items[0].clone();
        bag.slot = InventorySlot(24);
        bag.bag_slots = 8;
        let mut inside = items[0].clone();
        inside.slot = InventorySlot(24).child(0).unwrap();
        crate::online::testing::inventory(
            &mut app
                .world_mut()
                .resource_mut::<super::super::online::OnlineState>(),
            eq_client_core::inventory::InventoryUpdate::Snapshot(vec![bag, inside]),
        );
        assert!(app.world_mut().resource_mut::<TradeState>().offer(24));
        press(&mut app, Action::SellChosen);
        press(&mut app, Action::Sell(24));
        assert!(receiver.try_recv().is_err());
    }

    #[test]
    fn sales_stay_off_view_only_slots() {
        assert!(
            sellable_slot(22) && sellable_slot(300) && !sellable_slot(30) && !sellable_slot(13)
        );
    }
}
