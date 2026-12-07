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
    let since = std::time::Instant::now();
    app.insert_resource(crate::real_clock::TestNow(since));
    app.world_mut()
        .resource_mut::<ButtonInput<MouseButton>>()
        .press(MouseButton::Right);
    app.update();
    assert_eq!(
        app.world().resource::<crate::items::ItemState>().selected(),
        None
    );
    app.world_mut()
        .resource_mut::<ButtonInput<MouseButton>>()
        .clear();
    app.insert_resource(crate::real_clock::TestNow(
        since + crate::hud::hotbar::carry::HOLD,
    ));
    app.update();
    assert_eq!(
        app.world().resource::<crate::items::ItemState>().selected(),
        None
    );
    app.insert_resource(crate::real_clock::TestNow(
        since + std::time::Duration::from_millis(751),
    ));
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
    app.world_mut()
        .resource_mut::<ButtonInput<MouseButton>>()
        .release(MouseButton::Right);
    app.update();
    assert_eq!(
        app.world().resource::<crate::items::ItemState>().selected(),
        None
    );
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
fn pending_asks_leave_the_stack_and_cursor_unchanged_and_open_no_quantity_picker() {
    let mut state = InventoryState::default();
    let mut online = crate::online::OnlineState::new(true);
    let (tx, rx) = std::sync::mpsc::sync_channel(4);
    let outbox = crate::outbox::Outbox::new(Some(tx));
    crate::online::testing::generation(&mut online, eq_client_core::GameDialect::Titanium);
    crate::online::testing::admit(&mut online, 7, crate::online::testing::player(9));
    let item = crate::preview::items()
        .into_iter()
        .find(|item| item.stack_count.is_some_and(|count| count > 1))
        .unwrap();
    let slot = item.slot;
    crate::online::testing::inventory(&mut online, InventoryUpdate::Snapshot(vec![item]));
    crate::online::testing::pending_asks(&mut online, 7, 1);
    state.left_click_slot(slot, false, false, &mut online, &outbox);
    assert!(state.actions.split.is_none());
    assert!(!state.click_slot(slot, false, &mut online, &outbox));
    assert!(rx.try_recv().is_err());
    assert!(online.world().inventory().items().contains_key(&slot));
    assert!(
        !online
            .world()
            .inventory()
            .items()
            .contains_key(&InventorySlot::CURSOR)
    );
    crate::online::testing::pending_asks(&mut online, 7, 0);
    state.left_click_slot(slot, false, false, &mut online, &outbox);
    assert!(state.actions.split.is_some());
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

#[test]
fn right_tapping_a_bag_waits_for_the_same_slot_and_ignores_modified_releases() {
    use crate::windows::{Shown, WindowId};
    let mut app = crate::testing::app();
    app.add_systems(Update, input);
    crate::online::testing::inventory(
        &mut app.world_mut().resource_mut::<crate::online::OnlineState>(),
        InventoryUpdate::Snapshot(crate::preview::items()),
    );
    let id = WindowId::Bag(22);
    let bag = app
        .world_mut()
        .spawn((SlotButton(InventorySlot(22)), Interaction::Hovered))
        .id();
    let mut gesture = |modifier: Option<KeyCode>, release_over: bool, expected: bool| {
        app.world_mut()
            .resource_mut::<crate::keys::Typing>()
            .composing = false;
        if let Some(m) = modifier {
            app.world_mut()
                .resource_mut::<ButtonInput<KeyCode>>()
                .press(m);
        }
        *app.world_mut().get_mut::<Interaction>(bag).unwrap() = Interaction::Hovered;
        app.world_mut()
            .resource_mut::<ButtonInput<MouseButton>>()
            .press(MouseButton::Right);
        app.update();
        assert!(!app.world().resource::<Shown>().is_open(id));
        app.world_mut()
            .resource_mut::<ButtonInput<MouseButton>>()
            .clear();
        if !release_over {
            *app.world_mut().get_mut::<Interaction>(bag).unwrap() = Interaction::None;
        }
        app.world_mut()
            .resource_mut::<ButtonInput<MouseButton>>()
            .release(MouseButton::Right);
        app.update();
        assert_eq!(app.world().resource::<Shown>().is_open(id), expected);
        app.world_mut()
            .resource_mut::<ButtonInput<MouseButton>>()
            .clear();
        if let Some(m) = modifier {
            app.world_mut()
                .resource_mut::<ButtonInput<KeyCode>>()
                .release(m);
        }
    };
    gesture(Some(KeyCode::ShiftLeft), true, false);
    gesture(Some(KeyCode::AltRight), true, false);
    gesture(None, false, false);
    gesture(Some(KeyCode::ControlLeft), true, false);
    gesture(None, true, true);
}
