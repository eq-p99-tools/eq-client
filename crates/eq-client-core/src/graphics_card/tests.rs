use super::*;

const GTX_1070: GraphicsCard = GraphicsCard {
    linux: true,
    vulkan: true,
    vendor: 0x10de,
    device: 0x1b81,
    driver: "NVIDIA",
};

#[test]
fn a_pascal_card_on_nvidias_linux_driver_loses_the_two_heavy_shaders() {
    assert_eq!(held_off(&GTX_1070), [Fix::BetterWater, Fix::RichLighting]);
}

#[test]
fn only_pascal_device_ids_count() {
    let held = |device| !held_off(&GraphicsCard { device, ..GTX_1070 }).is_empty();
    // Each range's ends: GP100, its module boards, GP102 to GP108.
    for device in [0x15c0, 0x15ff, 0x1720, 0x172f, 0x1b00, 0x1d7f] {
        assert!(held(device), "{device:#06x}");
    }
    // Their neighbours, a Maxwell card, a Volta card and a Turing card.
    for device in [
        0x15bf, 0x1600, 0x171f, 0x1730, 0x1aff, 0x1d80, 0x13c2, 0x1d81, 0x1e84,
    ] {
        assert!(!held(device), "{device:#06x}");
    }
}

#[test]
fn where_the_fault_was_never_seen_the_players_choice_stands() {
    for card in [
        GraphicsCard {
            linux: false,
            ..GTX_1070
        },
        GraphicsCard {
            vulkan: false,
            ..GTX_1070
        },
        GraphicsCard {
            vendor: 0x1002,
            ..GTX_1070
        },
        GraphicsCard {
            driver: "NVK",
            ..GTX_1070
        },
    ] {
        assert!(held_off(&card).is_empty(), "{card:?}");
    }
}
