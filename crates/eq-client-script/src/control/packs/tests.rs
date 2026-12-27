//! Synthetic worker reports. Deliberately include addresses outside supported packs.
use super::*;
use eq_client_core::inventory::{InventoryUpdate, ItemActivation, ItemPlacement};

fn fixture(slot: InventorySlot) -> InventoryItem {
    InventoryItem {
        activation: ItemActivation::default(),
        scroll_spell: None,
        book: None,
        rules: ItemPlacement::default(),
        slot,
        details: eq_client_core::ItemDetails {
            base_held_model: None,
            equipment: None,
            bonuses: None,
            id: 20,
            name: "Fixture".into(),
            lore: "private".into(),
            weight_tenths: 1,
            slots: 0,
            classes: 0,
            races: 0,
            flags: vec![],
            stats: vec![],
            price: None,
            icon: None,
        },
        stack_count: None,
        charges: 27,
        bag_slots: 0,
        augments: Default::default(),
    }
}

#[test]
fn pack_cells_retain_holes_and_report_orphans_without_inventing_bags() {
    let root = InventorySlot(Place::numbered(8, None).unwrap().slot());
    let mut bag = Inventory::default();
    let mut child = fixture(root.child(1).unwrap());
    child.stack_count = Some(1);
    bag.apply(InventoryUpdate::Snapshot(vec![child.clone()]));
    let orphan = Pack::capture(&bag, root);
    assert_eq!(orphan.item, None);
    assert_eq!(orphan.cells.len(), 0);
    assert!(orphan.partial);
    let mut parent = fixture(root);
    parent.bag_slots = 3;
    bag.apply(InventoryUpdate::Snapshot(vec![parent.clone(), child]));
    let observed = Pack::capture(&bag, root);
    assert_eq!(observed.item.as_ref().unwrap().stack_count, None);
    assert_eq!(observed.cells.len(), 3);
    assert_eq!(observed.cells[0], None);
    assert_eq!(observed.cells[1].as_ref().unwrap().stack_count, Some(1));
    assert_eq!(observed.cells[2], None);
    assert!(!observed.partial);
    parent.bag_slots = u8::MAX;
    bag.apply(InventoryUpdate::Snapshot(vec![parent]));
    let clipped = Pack::capture(&bag, root);
    assert_eq!(clipped.cells.len(), usize::from(BAG_CELLS));
    assert!(clipped.partial);
}

#[test]
fn unknown_item_metadata_is_not_filled_from_charges_or_other_text() {
    assert!(Snapshot::capture(&ClientWorld::default()).is_none());
    let mut item = fixture(InventorySlot::CURSOR);
    item.details.id = 0;
    item.stack_count = Some(0);
    for text in [
        String::new(),
        "Control\rLine".into(),
        "Hide\u{202e}".into(),
        "é".repeat(25),
    ] {
        item.details.name = text;
        assert_eq!(
            Item::capture(&item).json(),
            json!({
                "id":null,"name":null,"stack_count":null,"bag_slots":0
            })
        );
    }
    item.details.name = "é".repeat(24);
    assert_eq!(Item::capture(&item).name, Some(item.details.name));
}

#[test]
fn all_supported_slots_fit_a_bounded_worker_view_even_when_every_name_needs_escaping() {
    let item = Item {
        id: Some(u32::MAX),
        name: Some("\\".repeat(48)),
        stack_count: Some(u32::MAX),
        bag_slots: 10,
    };
    let pack = Pack {
        item: Some(item.clone()),
        cells: vec![Some(item); 10],
        partial: false,
    };
    let snapshot = Snapshot {
        admission_id: u64::MAX,
        worker: Worker {
            revision: u64::MAX,
            received: true,
            stale: false,
            predicted: true,
            outstanding: Outstanding {
                correction: false,
                ground_drop: false,
                bandages: false,
            },
        },
        inventory_capability: false,
        moves_pending: false,
        cursor_coins: None,
        contents: Some(Contents {
            cursor_item: false,
            cursor_queue: false,
            packs: vec![pack; 8],
        }),
    };
    let status = snapshot.json();
    assert_eq!(Snapshot::read(&status, u64::MAX), Some(snapshot));
    let bytes = status.to_string().len();
    assert!(bytes < 16 * 1024, "{bytes}");
}
