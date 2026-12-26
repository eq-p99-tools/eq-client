//! Preserve per-event modifier state when an entire chord arrives in one frame.
use bevy::{
    input::keyboard::{Key, KeyboardInput},
    prelude::*,
};

pub(crate) const MODIFIERS: [Key; 4] = [Key::Control, Key::Shift, Key::Alt, Key::Super];

/// Does this press carry a printable character from the keyboard layout?
pub(crate) fn prints(event: &KeyboardInput) -> bool {
    event
        .text
        .as_ref()
        .is_some_and(|text| text.chars().any(|c| !c.is_control()))
}

/// Option can type a character on a Mac, but Option+Enter is still
/// the full screen shortcut. Elsewhere Control with Alt is `AltGr`.
pub(crate) fn chorded(held: [bool; 4], event: &KeyboardInput) -> bool {
    shortcut(held, prints(event))
}

pub(crate) const fn shortcut(held: [bool; 4], printable: bool) -> bool {
    chorded_on(held, cfg!(target_os = "macos"), printable)
}

const fn chorded_on([ctrl, _, alt, command]: [bool; 4], macos: bool, printable: bool) -> bool {
    command
        || if macos {
            ctrl || (alt && !printable)
        } else {
            ctrl != alt
        }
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
        super::chorded_on(held, false, true)
    }

    #[test]
    fn option_types_on_mac_unless_control_or_command_is_held() {
        for shift in [false, true] {
            assert!(!super::chorded_on([false, shift, true, false], true, true));
            assert!(super::chorded_on([true, shift, true, false], true, true));
            assert!(super::chorded_on([false, shift, true, true], true, true));
            assert!(super::chorded_on([true, shift, false, false], true, true));
        }
    }

    #[test]
    fn alt_enter_escape_and_arrows_remain_shortcuts_on_both_layouts() {
        for macos in [false, true] {
            for shift in [false, true] {
                assert!(super::chorded_on([false, shift, true, false], macos, false));
                assert!(!super::chorded_on(
                    [false, shift, false, false],
                    macos,
                    false
                ));
            }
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
