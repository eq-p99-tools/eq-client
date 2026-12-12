//! Cursor identity and drawing through real received inventory events.
//! Names and placement fields are synthetic; IDs distinguish current and queue.
//! These controls make no claim about the real items' placement eligibility.
use super::*;
use eq_client_core::inventory::{InventoryItem, InventoryUpdate};

fn scene() -> App {
    let mut app = crate::testing::app();
    app.add_systems(Startup, |mut commands: Commands| spawn(&mut commands))
        .add_systems(Update, update);
    app.world_mut()
        .resource_mut::<crate::skinned::CursorLook>()
        .0 = Some(CursorPlace {
        size: Vec2::splat(50.0),
        icon: eq_client_assets::ui::Area {
            x: 5.0,
            y: 5.0,
            width: 40.0,
            height: 40.0,
        },
        coins: [const { None }; 4],
    });
    pointer(&mut app, true, Some(Vec2::new(100.0, 80.0)));
    app
}

fn pointer(app: &mut App, focused: bool, at: Option<Vec2>) {
    let entity = app
        .world_mut()
        .query_filtered::<Entity, With<PrimaryWindow>>()
        .single(app.world())
        .unwrap();
    let mut window = app.world_mut().get_mut::<Window>(entity).unwrap();
    window.focused = focused;
    window.set_cursor_position(at);
}

fn item(id: u32, name: &str) -> InventoryItem {
    let mut item = crate::preview::items()
        .into_iter()
        .find(|item| item.slot == InventorySlot::CURSOR)
        .unwrap();
    item.details.id = id;
    item.details.name = name.into();
    item.details.icon = None;
    item
}

fn received(app: &mut App, update: InventoryUpdate) {
    crate::online::testing::inventory(
        &mut app.world_mut().resource_mut::<crate::online::OnlineState>(),
        update,
    );
    app.update();
}

fn check(app: &mut App, current: Option<u32>, queued: usize, caption: Option<&str>) {
    let inventory = app
        .world()
        .resource::<crate::online::OnlineState>()
        .world()
        .inventory();
    assert_eq!(
        inventory
            .items()
            .get(&InventorySlot::CURSOR)
            .map(|item| item.details.id),
        current
    );
    assert_eq!(inventory.queued().count(), queued);
    assert!(!inventory.stale());
    assert!(!inventory.predicted());
    let world = app.world_mut();
    let mut overlays = world.query_filtered::<&Node, With<Overlay>>();
    assert_eq!(
        overlays.single(world).unwrap().display,
        if caption.is_some() {
            Display::Flex
        } else {
            Display::None
        }
    );
    let mut texts = world.query::<&Text>();
    let words = texts
        .iter(world)
        .map(|text| text.0.as_str())
        .collect::<Vec<_>>();
    for name in [
        "Held item fixture",
        "First queued fixture",
        "Second queued fixture",
    ] {
        assert_eq!(
            words.iter().any(|text| text.starts_with(name)),
            caption == Some(name)
        );
    }
}

#[test]
fn received_summon_on_empty_cursor_is_drawn_without_selecting_an_inventory_slot() {
    let mut app = scene();
    received(&mut app, InventoryUpdate::Snapshot(Vec::new()));
    check(&mut app, None, 0, None);
    received(
        &mut app,
        InventoryUpdate::Cursor(vec![item(24990, "First queued fixture")]),
    );
    check(&mut app, Some(24990), 0, Some("First queued fixture"));
}

#[test]
fn received_current_remains_drawn_until_removal_promotes_each_queued_item_in_order() {
    let mut app = scene();
    received(
        &mut app,
        InventoryUpdate::Snapshot(vec![item(12056, "Held item fixture")]),
    );
    check(&mut app, Some(12056), 0, Some("Held item fixture"));
    received(
        &mut app,
        InventoryUpdate::Cursor(vec![item(24990, "First queued fixture")]),
    );
    check(&mut app, Some(12056), 1, Some("Held item fixture"));
    received(
        &mut app,
        InventoryUpdate::Cursor(vec![item(14751, "Second queued fixture")]),
    );
    check(&mut app, Some(12056), 2, Some("Held item fixture"));
    received(&mut app, InventoryUpdate::Remove(InventorySlot::CURSOR));
    check(&mut app, Some(24990), 1, Some("First queued fixture"));
    received(&mut app, InventoryUpdate::Remove(InventorySlot::CURSOR));
    check(&mut app, Some(14751), 0, Some("Second queued fixture"));
    received(&mut app, InventoryUpdate::Remove(InventorySlot::CURSOR));
    check(&mut app, None, 0, None);
}

#[test]
fn absent_pointer_hides_presentation_without_changing_current_or_queue_custody() {
    let mut app = scene();
    received(
        &mut app,
        InventoryUpdate::Snapshot(vec![item(12056, "Held item fixture")]),
    );
    received(
        &mut app,
        InventoryUpdate::Cursor(vec![item(24990, "First queued fixture")]),
    );
    check(&mut app, Some(12056), 1, Some("Held item fixture"));
    app.world_mut()
        .remove_resource::<crate::script::pointer::LastPointer>();
    pointer(&mut app, false, None);
    app.update();
    // Hidden text children can remain cached. Assert custody and visibility here.
    let inventory = app
        .world()
        .resource::<crate::online::OnlineState>()
        .world()
        .inventory();
    assert_eq!(inventory.items()[&InventorySlot::CURSOR].details.id, 12056);
    assert_eq!(inventory.queued().count(), 1);
    let world = app.world_mut();
    let mut overlays = world.query_filtered::<&Node, With<Overlay>>();
    assert_eq!(overlays.single(world).unwrap().display, Display::None);
    pointer(&mut app, true, Some(Vec2::new(100.0, 80.0)));
    app.update();
    check(&mut app, Some(12056), 1, Some("Held item fixture"));
}
