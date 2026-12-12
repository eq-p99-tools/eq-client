use super::*;

fn rect(x: u32, y: u32, width: u32, height: u32) -> ViewRect {
    ViewRect {
        x,
        y,
        width,
        height,
    }
}

#[test]
fn handler_uses_lowercase_reset_substring_and_first_four_quoted_numbers() {
    for words in ["reset", "preset", "0 0 800 600 reset"] {
        assert_eq!(request(words), Request::Reset);
    }
    for words in ["", "RESET", "0 0 800", "-1 0 800 600", "0 0 1.5 600"] {
        assert_eq!(request(words), Request::Report, "{words}");
    }
    assert_eq!(
        request("+10 '20' \"800\" 600 extra"),
        Request::Set(rect(10, 20, 800, 600))
    );
    assert_eq!(request("+ -0 800 600"), Request::Set(rect(0, 0, 800, 600)));
    assert_eq!(
        request("0 0 800 600\0reset"),
        Request::Set(rect(0, 0, 800, 600))
    );
}

#[test]
fn decimal_and_field_bounds_do_not_invent_checked_i32_argument_rules() {
    assert_eq!(
        request("4294967296 0 800 600"),
        Request::Set(rect(0, 0, 800, 600))
    );
    assert_eq!(request("2147483648 0 800 600"), Request::Report);
    let bounded = format!("{} 1 2 3", "0".repeat(63));
    assert_eq!(request(&bounded), Request::Set(rect(0, 0, 1, 2)));
}

#[test]
fn native_clamp_keeps_the_extent_and_moves_the_origin() {
    assert_eq!(
        rect(1900, 1000, 800, 600).clamped((1920, 1080)),
        rect(1120, 480, 800, 600)
    );
    assert_eq!(
        rect(500, 600, 4000, 2000).clamped((1920, 1080)),
        ViewRect::full((1920, 1080))
    );
    // Large origins must never produce an overflowing or out-of-target GPU rect.
    assert_eq!(
        rect(u32::MAX, u32::MAX, 800, 600).clamped((1920, 1080)),
        rect(1120, 480, 800, 600)
    );
    let empty = rect(10, 20, 0, 600).clamped((1920, 1080));
    assert_eq!(empty, rect(10, 20, 0, 600));
    assert!(empty.empty());
}

#[test]
fn resolution_presets_and_explicit_reset_roundtrip_independently() {
    let mut saved = Presets::default();
    saved.set((1920, 1080), rect(100, 200, 800, 600));
    saved.set((1280, 720), rect(5, 6, 640, 480));
    assert_eq!(saved.at((1920, 1080)), rect(100, 200, 800, 600));
    assert_eq!(saved.at((800, 600)), ViewRect::full((800, 600)));
    saved.set((1280, 720), ViewRect::full((1280, 720)));
    let restored = Presets::read(&saved.text());
    assert_eq!(restored, saved);
    assert_eq!(restored.at((1920, 1080)), rect(100, 200, 800, 600));
    assert_eq!(restored.at((1280, 720)), ViewRect::full((1280, 720)));
}

#[test]
fn own_saved_data_rejects_bad_numbers_and_repositions_valid_extents() {
    let saved =
        Presets::read("800x600 = 799 599 400 300\n0x600 = 0 0 1 1\n1280x720 = -1 0 4 5\ngarbage\n");
    assert_eq!(saved.at((800, 600)), rect(400, 300, 400, 300));
    assert_eq!(saved.at((1280, 720)), ViewRect::full((1280, 720)));
    assert_eq!(Presets::read(&saved.text()), saved);
}
