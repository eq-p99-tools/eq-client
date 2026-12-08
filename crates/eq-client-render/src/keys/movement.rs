//! Shared character movement input; camera and UI actions do not take a walk.
use super::{Act, KeyMap};
use bevy::prelude::*;
use eq_client_core::movement::keys::{Act as Command, ActSet, Key, Keyboard};

/// The key table's action for a movement command.
pub(crate) const fn act(command: Command) -> Act {
    match command {
        Command::Forward => Act::Forward,
        Command::Back => Act::Back,
        Command::StrafeLeft => Act::StrafeLeft,
        Command::StrafeRight => Act::StrafeRight,
        Command::CameraForward => Act::CameraForward,
        Command::CameraBack => Act::CameraBack,
        Command::CameraLeft => Act::CameraLeft,
        Command::CameraRight => Act::CameraRight,
        Command::TurnLeft => Act::TurnLeft,
        Command::TurnRight => Act::TurnRight,
        Command::Jump => Act::Jump,
        Command::Duck => Act::Duck,
        Command::Walk => Act::Walk,
        Command::Autorun => Act::Autorun,
    }
}

/// Whether this action is one of movement's.
pub(crate) fn moves(owner: Act) -> bool {
    Command::ALL
        .into_iter()
        .any(|command| act(command) == owner)
}

/// The movement commands among these actions.
pub(crate) fn commands(acts: &[Act]) -> ActSet {
    let mut commands = ActSet::NONE;
    for command in Command::ALL {
        if acts.contains(&act(command)) {
            commands.insert(command);
        }
    }
    commands
}

/// These keys as movement reads them: every key the table binds to a
/// movement command, whatever its modifiers, with the commands it is bound
/// to and whether it is down or freshly pressed.
pub(crate) fn keyboard(map: &KeyMap, keys: &ButtonInput<KeyCode>) -> Keyboard {
    chorded_keyboard(map, keys, &|_| false)
}

/// [`keyboard`], but a key that went down in another action's chord, as W
/// in Ctrl+W, runs only that action and doesn't move while it stays down
/// (Adam 12-08). A key already moving keeps moving when a modifier joins it.
pub(crate) fn chorded_keyboard(
    map: &KeyMap,
    keys: &ButtonInput<KeyCode>,
    in_chord: &dyn Fn(KeyCode) -> bool,
) -> Keyboard {
    let mut bound: Vec<(KeyCode, ActSet)> = Vec::new();
    for command in Command::ALL {
        for key in map.keys(act(command)) {
            if let Some((_, acts)) = bound.iter_mut().find(|(known, _)| *known == key) {
                acts.insert(command);
            } else {
                bound.push((key, ActSet::of(&[command])));
            }
        }
    }
    Keyboard::new(bound.into_iter().map(|(key, acts)| {
        let chorded = in_chord(key);
        Key {
            acts,
            pressed: keys.pressed(key) && !chorded,
            fresh: keys.just_pressed(key) && !chorded,
        }
    }))
}

/// Callers supply native keys only after text ownership, or explicit script acts.
/// Steering means an acquired character look, not a camera-only drag or UI click.
pub(crate) fn requested(
    map: &KeyMap,
    keys: &ButtonInput<KeyCode>,
    scripted: &[Act],
    steering: bool,
) -> bool {
    steering || keyboard(map, keys).holding(commands(scripted)).requested()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn movement_input_6721_remapped_character_acts_and_steering_share_one_table() {
        for act in [
            Act::Forward,
            Act::Back,
            Act::StrafeLeft,
            Act::StrafeRight,
            Act::CameraForward,
            Act::CameraBack,
            Act::CameraLeft,
            Act::CameraRight,
            Act::TurnLeft,
            Act::TurnRight,
            Act::Jump,
            Act::Duck,
            Act::Walk,
            Act::Autorun,
        ] {
            let map = crate::keys::testing::map(&[(act, super::super::Chord::key(KeyCode::F12))]);
            let mut keys = ButtonInput::default();
            assert!(!requested(&map, &keys, &[], false));
            keys.press(KeyCode::F12);
            assert!(requested(&map, &keys, &[], false), "{act:?}");
            keys.reset_all();
            assert!(requested(&map, &keys, &[act], false), "script {act:?}");
        }
        assert!(requested(
            &KeyMap::default(),
            &ButtonInput::default(),
            &[],
            true
        ));
    }

    #[test]
    fn movement_input_6721_camera_ui_chat_and_combat_actions_do_not_move_the_character() {
        for act in [
            Act::FreeCamera,
            Act::CameraUp,
            Act::CameraDown,
            Act::LookUp,
            Act::LookDown,
            Act::CenterView,
            Act::Attack,
            Act::Hail,
            Act::Slot(0),
            Act::Toggle(crate::windows::WindowId::Inventory),
        ] {
            let map = crate::keys::testing::map(&[(act, super::super::Chord::key(KeyCode::F12))]);
            let mut keys = ButtonInput::default();
            keys.press(KeyCode::F12);
            assert!(!requested(&map, &keys, &[], false), "{act:?}");
        }
    }

    #[test]
    fn the_plain_keyboard_holds_what_the_key_table_holds() {
        let map = crate::keys::testing::map(&[
            (Act::Forward, super::super::Chord::key(KeyCode::KeyW)),
            (Act::Back, super::super::Chord::key(KeyCode::KeyS)),
            (Act::Jump, super::super::Chord::key(KeyCode::Space)),
            (Act::Attack, super::super::Chord::key(KeyCode::KeyQ)),
        ]);
        let mut keys = ButtonInput::default();
        keys.press(KeyCode::KeyW);
        keys.press(KeyCode::KeyQ);
        keys.press(KeyCode::Space);
        keys.release(KeyCode::Space);
        let plain = keyboard(&map, &keys);
        for command in Command::ALL {
            assert_eq!(
                plain.held(command),
                map.held(&keys, act(command)),
                "{command:?}"
            );
        }
        assert!(plain.tapped(ActSet::of(&[Command::Jump])));
        assert!(!plain.tapped(Command::MOVING));
        assert_eq!(
            plain.fresh(Command::MOVING).collect::<Vec<_>>(),
            [ActSet::of(&[Command::Forward])]
        );
        keys.clear();
        let mut cleared = plain.clone();
        cleared.clear();
        assert_eq!(cleared, keyboard(&map, &keys));
        assert_eq!(
            commands(&[Act::Forward, Act::Attack, Act::TurnLeft]),
            ActSet::of(&[Command::Forward, Command::TurnLeft])
        );
    }
}
