use super::*;
use crate::online::testing;
use eq_client_core::inventory::InventoryCommand;
use eq_client_core::money::CoinCommand;
use eq_client_core::stamp::Stamped;
use eq_client_core::{
    WorldEvent,
    exchange::ExchangeUpdate,
    inventory::{InventoryUpdate, MoveQuantity},
};
use std::sync::mpsc;

const NPC: u16 = 42;

mod range_custody;

/// An admitted player beside an NPC, holding a sword on the cursor.
fn app() -> (App, mpsc::Receiver<ClientCommand>) {
    let mut app = crate::testing::app();
    let mut online = OnlineState::new(true);
    testing::admit(&mut online, 1, testing::player(7));
    testing::spawns(
        &mut online,
        vec![eq_client_core::SpawnState {
            body_type: None,
            class: Some(1),
            spawn_id: NPC,
            name: "Guard_Example000".into(),
            kind: SpawnKind::Npc,
            race: 1,
            gender: 0,
            position: eq_client_core::WorldPosition::default(),
            velocity: [0.0; 3],
            forward: 0.0,
            walk_speed: 0.0,
            run_speed: 0.0,
            size: 6.0,
            invisible: false,
            appearance: eq_client_core::outfit::Appearance::default(),
            level: 0,
            listing: eq_client_core::listing::Listing::default(),
            name_parts: eq_client_core::names::NameParts::default(),
            pet_owner: None,
            hp_percent: None,
            posture: None,
        }],
    );
    let mut sword = crate::preview::items()
        .into_iter()
        .find(|item| item.slot == InventorySlot(13))
        .unwrap();
    sword.slot = InventorySlot::CURSOR;
    testing::inventory(&mut online, InventoryUpdate::Snapshot(vec![sword]));
    let (tx, rx) = mpsc::sync_channel(8);
    app.insert_resource(online)
        .insert_resource(Outbox::new(Some(tx)))
        .add_systems(Update, window);
    (app, rx)
}

fn online(app: &mut App) -> Mut<'_, OnlineState> {
    app.world_mut().resource_mut::<OnlineState>()
}

#[test]
fn the_npcs_answer_opens_the_window_with_the_cursor_item_in_it() {
    let (mut app, rx) = app();
    // Without a session, nothing is asked.
    let offline = Outbox::new(None);
    assert_eq!(
        offer(NPC, &mut online(&mut app), &offline),
        Err(OfferFailure::Refused(Refusal::Offline))
    );
    assert_eq!(offline.take_refused(), []);
    assert!(online(&mut app).world().exchange().is_none());
    app.world_mut()
        .resource_scope(|world, mut online: Mut<OnlineState>| {
            offer(NPC, &mut online, world.resource::<Outbox>()).unwrap();
        });
    assert!(matches!(
        rx.try_recv().unwrap(),
        ClientCommand::Trade(Stamped {
            command: TradeCommand::Offer { with_id: NPC, .. },
            ..
        })
    ));
    assert_eq!(online(&mut app).world().exchange().unwrap().with, NPC);
    app.update();
    assert!(!app.world().resource::<Shown>().is_open(WindowId::Give));
    testing::news(
        &mut online(&mut app),
        [WorldEvent::Exchange(ExchangeUpdate::Opened {
            with: u32::from(NPC),
        })],
    );
    app.update();
    assert!(app.world().resource::<Shown>().is_open(WindowId::Give));
    let ClientCommand::Inventory(Stamped {
        command: InventoryCommand::Move(request),
        ..
    }) = rx.try_recv().unwrap()
    else {
        panic!("the cursor item moves into the window");
    };
    assert_eq!(
        (request.from, request.to, request.quantity),
        (
            InventorySlot::CURSOR,
            InventorySlot(3000),
            MoveQuantity::Whole
        )
    );
    // The server ends it: the window closes and nothing is cancelled.
    testing::news(
        &mut online(&mut app),
        [WorldEvent::Exchange(ExchangeUpdate::Finished)],
    );
    app.update();
    assert!(!app.world().resource::<Shown>().is_open(WindowId::Give));
    assert!(rx.try_recv().is_err());
}

#[test]
fn closing_the_window_cancels_the_exchange() {
    let (mut app, rx) = app();
    online(&mut app).offer_trade(NPC);
    testing::news(
        &mut online(&mut app),
        [WorldEvent::Exchange(ExchangeUpdate::Opened {
            with: u32::from(NPC),
        })],
    );
    app.update();
    while rx.try_recv().is_ok() {}
    app.world_mut()
        .resource_mut::<Shown>()
        .close(WindowId::Give);
    app.update();
    assert!(matches!(
        rx.try_recv().unwrap(),
        ClientCommand::Trade(Stamped {
            stamp: Stamp { session_id: 1, .. },
            command: TradeCommand::Cancel
        })
    ));
    assert!(online(&mut app).world().exchange().is_none());
}

#[test]
fn another_players_request_opens_the_trade_window_with_nothing_moved() {
    let (mut app, rx) = app();
    testing::spawns(
        &mut online(&mut app),
        vec![eq_client_core::SpawnState {
            body_type: None,
            class: Some(1),
            spawn_id: 50,
            name: "Trader".into(),
            kind: SpawnKind::Player,
            race: 1,
            gender: 0,
            position: eq_client_core::WorldPosition::default(),
            velocity: [0.0; 3],
            forward: 0.0,
            walk_speed: 0.0,
            run_speed: 0.0,
            size: 0.0,
            invisible: false,
            appearance: eq_client_core::outfit::Appearance::default(),
            level: 0,
            listing: eq_client_core::listing::Listing::default(),
            name_parts: eq_client_core::names::NameParts::default(),
            pet_owner: None,
            hp_percent: None,
            posture: None,
        }],
    );
    testing::news(
        &mut online(&mut app),
        [WorldEvent::Exchange(ExchangeUpdate::Taken { from: 50 })],
    );
    app.update();
    let shown = app.world().resource::<Shown>();
    assert!(shown.is_open(WindowId::Trade) && !shown.is_open(WindowId::Give));
    assert!(
        rx.try_recv().is_err(),
        "the sword stays on the cursor until the player puts it in"
    );
    assert_eq!(partner(online(&mut app).world()), "Trader");
    // Their click lights their name; anything put in puts it out.
    testing::news(
        &mut online(&mut app),
        [WorldEvent::Exchange(ExchangeUpdate::Accepted { by: 50 })],
    );
    assert_eq!(
        ink(online(&mut app).world(), Side::Theirs),
        Color::srgb(0.0, 1.0, 0.0)
    );
    assert_eq!(
        ink(online(&mut app).world(), Side::Mine),
        Color::srgb(1.0, 0.0, 0.0)
    );
    for generation in [
        eq_client_core::GameDialect::EqMac,
        eq_client_core::GameDialect::Rof2,
    ] {
        testing::generation(&mut online(&mut app), generation);
        assert_eq!(
            ink(online(&mut app).world(), Side::Theirs),
            crate::theme::AGREED
        );
        assert_eq!(
            ink(online(&mut app).world(), Side::Mine),
            crate::theme::INK_BRIGHT
        );
    }
    testing::generation(&mut online(&mut app), eq_client_core::GameDialect::Titanium);
    // The other player closing it closes it here, without a cancel.
    testing::news(
        &mut online(&mut app),
        [WorldEvent::Exchange(ExchangeUpdate::Cancelled { by: 7 })],
    );
    app.update();
    assert!(!app.world().resource::<Shown>().is_open(WindowId::Trade));
    assert!(rx.try_recv().is_err());
}

/// Opens the NPC's give window on `client` with `items` in the
/// inventory and `gold` on the cursor; what the opening sends.
fn open_with(
    client: eq_client_assets::ui::InstalledClient,
    items: Vec<eq_client_core::inventory::InventoryItem>,
    gold: u32,
) -> (App, Option<ClientCommand>, mpsc::Receiver<ClientCommand>) {
    let (mut app, rx) = app();
    app.world_mut()
        .resource_mut::<crate::ViewerSettings>()
        .0
        .installed_client = client;
    testing::inventory(&mut online(&mut app), InventoryUpdate::Snapshot(items));
    let cursor = eq_client_core::Coins {
        gold,
        ..eq_client_core::Coins::default()
    };
    testing::news(
        &mut online(&mut app),
        [WorldEvent::CoinsElsewhere {
            cursor,
            bank: eq_client_core::Coins::default(),
            given: eq_client_core::Coins::default(),
            offered: eq_client_core::Coins::default(),
        }],
    );
    online(&mut app).offer_trade(NPC);
    testing::news(
        &mut online(&mut app),
        [WorldEvent::Exchange(ExchangeUpdate::Opened {
            with: u32::from(NPC),
        })],
    );
    app.update();
    let sent = rx.try_recv().ok();
    (app, sent, rx)
}

#[test]
fn takp_puts_the_cursor_item_on_a_matching_stack_first_and_says_when_full() {
    use eq_client_assets::ui::InstalledClient;
    let stack = |slot, count| {
        let mut item = crate::preview::items()
            .into_iter()
            .find(|item| item.slot == InventorySlot(13))
            .unwrap();
        item.slot = InventorySlot(slot);
        item.stack_count = Some(count);
        item.rules.stack_size = 20;
        item
    };
    let moved = |sent: Option<ClientCommand>| match sent {
        Some(ClientCommand::Inventory(Stamped {
            command: InventoryCommand::Move(request),
            ..
        })) => Some((request.from, request.to)),
        _ => None,
    };
    // Onto the same item's stack in the second trade slot, past the
    // free first one; Titanium keeps today's first free slot.
    let items = vec![stack(InventorySlot::CURSOR.0, 2), stack(3001, 5)];
    let (_, sent, _) = open_with(InstalledClient::EqMac, items.clone(), 0);
    assert_eq!(
        moved(sent),
        Some((InventorySlot::CURSOR, InventorySlot(3001)))
    );
    let (_, sent, _) = open_with(InstalledClient::Titanium, items, 0);
    assert_eq!(
        moved(sent),
        Some((InventorySlot::CURSOR, InventorySlot(3000)))
    );
    // A full stack is passed over for the first free slot.
    let items = vec![stack(InventorySlot::CURSOR.0, 2), stack(3000, 20)];
    let (_, sent, _) = open_with(InstalledClient::EqMac, items, 0);
    assert_eq!(
        moved(sent),
        Some((InventorySlot::CURSOR, InventorySlot(3001)))
    );
    // An NPC's four slots all taken: nothing moves, and the line says so
    // in colour 10.
    let mut items: Vec<_> = (3000..3004).map(|slot| stack(slot, 20)).collect();
    items.push(stack(InventorySlot::CURSOR.0, 2));
    let (app, sent, _) = open_with(InstalledClient::EqMac, items, 0);
    assert!(sent.is_none());
    let line = app
        .world()
        .resource::<crate::chat::ChatState>()
        .history
        .lines(eq_client_core::chat::ChatTab::All)
        .last()
        .map(|(_, line)| (*line).clone())
        .unwrap();
    assert_eq!(line.message_type, Some(10));
    assert!(line.message.text.contains("12319"), "{}", line.message.text);
}

#[test]
fn what_a_takp_merge_leaves_on_the_cursor_goes_to_the_first_free_slot() {
    let stack = |slot, count| {
        let mut item = crate::preview::items()
            .into_iter()
            .find(|item| item.slot == InventorySlot(13))
            .unwrap();
        item.slot = InventorySlot(slot);
        item.stack_count = Some(count);
        item.rules.stack_size = 20;
        item
    };
    // 15 on the cursor onto a stack of 10 out of 20: the stack fills.
    let (mut app, sent, rx) = open_with(
        eq_client_assets::ui::InstalledClient::EqMac,
        vec![stack(InventorySlot::CURSOR.0, 15), stack(3000, 10)],
        0,
    );
    let Some(ClientCommand::Inventory(Stamped {
        command: InventoryCommand::Move(merge),
        ..
    })) = sent
    else {
        panic!("the merge goes first: {sent:?}");
    };
    assert_eq!(
        (merge.from, merge.to, merge.quantity),
        (
            InventorySlot::CURSOR,
            InventorySlot(3000),
            MoveQuantity::Count(std::num::NonZeroU32::new(10).unwrap())
        )
    );
    // The projected remainder goes on before any worker reply.
    app.update();
    let Ok(ClientCommand::Inventory(Stamped {
        command: InventoryCommand::Move(rest),
        ..
    })) = rx.try_recv()
    else {
        panic!("the rest goes on");
    };
    assert_eq!(
        (rest.from, rest.to, rest.quantity),
        (
            InventorySlot::CURSOR,
            InventorySlot(3001),
            MoveQuantity::Whole
        )
    );
    assert_eq!(rest.revision, merge.revision + 1);
    assert_eq!(
        rest.sequence.unwrap().after,
        Some(merge.sequence.unwrap().id)
    );
    // The projected cursor is empty, so automatic handover stops.
    app.update();
    assert!(rx.try_recv().is_err());
}

#[test]
fn coins_on_the_cursor_go_to_the_trade_as_the_window_opens() {
    let (_, sent, _) = open_with(eq_client_assets::ui::InstalledClient::EqMac, Vec::new(), 3);
    let Some(ClientCommand::Coins(Stamped {
        command: CoinCommand::Move { transfer, .. },
        ..
    })) = sent
    else {
        panic!("the cursor's coins move in: {sent:?}");
    };
    assert_eq!(
        (transfer.from, transfer.to, transfer.coin, transfer.amount),
        (
            eq_client_core::money::CoinPlace::Cursor,
            eq_client_core::money::CoinPlace::Trade,
            eq_client_core::money::Coin::Gold,
            3
        )
    );
}

#[test]
fn the_window_names_the_npc() {
    let (mut app, _rx) = app();
    online(&mut app).offer_trade(NPC);
    assert_eq!(partner(online(&mut app).world()), "Guard Example");
}
