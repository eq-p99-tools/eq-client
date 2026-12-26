//! Preserve per-event modifier state when an entire chord arrives in one frame.
use bevy::{
    input::keyboard::{Key, KeyboardInput},
    prelude::*,
};

pub(crate) const MODIFIERS: [Key; 4] = [Key::Control, Key::Shift, Key::Alt, Key::Super];

/// Whether a key event arrives as a chord rather than as typing: a modifier
/// other than Shift is held. Control and Alt held together are `AltGr`, which
/// Windows reports that way for the third-level characters of many
/// layouts (`@`, `{`, `€`), so that pair types.
#[must_use]
pub(crate) const fn chorded(held: [bool; 4]) -> bool {
    chorded_on(held, cfg!(target_os = "macos"))
}

const fn chorded_on(held: [bool; 4], _macos: bool) -> bool {
    let alt_gr = held[0] && held[2] && !held[3];
    (held[0] || held[2] || held[3]) && !alt_gr
}

/// Infer the modifier state before this batch from its final state, then
/// associate each event with the state at that point in the batch.
pub(crate) fn snapshots<T: std::borrow::Borrow<KeyboardInput>>(
    events: &[T],
    final_keys: &ButtonInput<Key>,
) -> Vec<[bool; 4]> {
    let events = events
        .iter()
        .map(std::borrow::Borrow::<KeyboardInput>::borrow);
    let mut held = MODIFIERS
        .each_ref()
        .map(|key| final_keys.pressed(key.clone()));
    for event in events.clone().rev().filter(|event| !event.repeat) {
        if let Some(index) = MODIFIERS.iter().position(|key| *key == event.logical_key) {
            held[index] = !event.state.is_pressed();
        }
    }
    events
        .map(|event| {
            if let Some(index) = MODIFIERS.iter().position(|key| *key == event.logical_key) {
                held[index] = event.state.is_pressed();
            }
            held
        })
        .collect()
}

#[cfg(test)]
mod chord_tests {
    fn chorded(held: [bool; 4]) -> bool {
        super::chorded_on(held, false)
    }

    #[test]
    fn option_types_on_mac_unless_control_or_command_is_held() {
        for shift in [false, true] {
            assert!(!super::chorded_on([false, shift, true, false], true));
            assert!(super::chorded_on([true, shift, true, false], true));
            assert!(super::chorded_on([false, shift, true, true], true));
            assert!(super::chorded_on([true, shift, false, false], true));
        }
    }

    #[test]
    fn alt_gr_types_while_other_modifiers_chord() {
        // [Control, Shift, Alt, Super].
        assert!(!chorded([false, false, false, false]));
        assert!(!chorded([false, true, false, false]));
        assert!(chorded([true, false, false, false]));
        assert!(chorded([false, false, true, false]));
        assert!(chorded([false, false, false, true]));
        // Control and Alt together are AltGr, with or without Shift.
        assert!(!chorded([true, false, true, false]));
        assert!(!chorded([true, true, true, false]));
        // Super alongside them is a chord again.
        assert!(chorded([true, false, true, true]));
    }
}
