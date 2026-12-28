//! Device input owned by the player. Sample every frame, independently of
//! whether a script, control inbox or policy is running.
use bevy::{
    ecs::message::MessageId,
    input::{
        keyboard::{KeyboardFocusLost, KeyboardInput},
        mouse::{MouseButtonInput, MouseWheel},
    },
    prelude::*,
    window::{PrimaryWindow, WindowFocused},
};
use std::collections::HashSet;

/// A press and release can fit between two observations. Keep the start
/// of each uninterrupted stretch of native input visible after it ends.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) struct Activity {
    pub(crate) revision: u64,
    pub(crate) active: bool,
}

impl Activity {
    pub(crate) fn sampled(self, active: bool) -> Self {
        Self {
            revision: self
                .revision
                .saturating_add(u64::from(active && !self.active)),
            active,
        }
    }
}

/// The player's held controls and latest activity, shared by all input owners.
#[derive(Default, Resource)]
pub(crate) struct PlayerInput {
    authored: HashSet<MessageId<KeyboardInput>>,
    pub(crate) keys: HashSet<KeyCode>,
    pub(crate) buttons: HashSet<MouseButton>,
    activity: Activity,
}

impl PlayerInput {
    /// Ignore precisely the key message synthesized by the client when
    /// Bevy delivers it on the next frame.
    pub(crate) fn authored(&mut self, id: MessageId<KeyboardInput>) {
        self.authored.insert(id);
    }

    pub(crate) fn activity(&self) -> Activity {
        self.activity
    }

    /// A press, release or wheel movement this frame, or a held control.
    pub(crate) fn busy(&self) -> bool {
        self.activity.active
    }
}

pub(crate) fn install(app: &mut App) {
    app.add_message::<KeyboardInput>()
        .add_message::<KeyboardFocusLost>()
        .add_message::<MouseButtonInput>()
        .add_message::<MouseWheel>()
        .add_message::<WindowFocused>()
        .init_resource::<PlayerInput>()
        .add_systems(PreUpdate, sample.in_set(crate::InputPhase::Player));
}

/// Read ordinary backend messages without consuming them for other readers.
/// A mouse that only moves asks for nothing, so it is no input here.
pub(crate) fn sample(
    mut state: ResMut<PlayerInput>,
    windows: Query<(), With<PrimaryWindow>>,
    mut keyboard: MessageReader<KeyboardInput>,
    mut mouse: MessageReader<MouseButtonInput>,
    mut wheel: MessageReader<MouseWheel>,
    mut focus: MessageReader<WindowFocused>,
    mut lost: MessageReader<KeyboardFocusLost>,
) {
    for event in focus.read().filter(|event| windows.contains(event.window)) {
        if !event.focused {
            state.keys.clear();
            state.buttons.clear();
        }
    }
    if !lost.is_empty() {
        state.keys.clear();
        lost.clear();
    }
    let mut active = false;
    for (event, id) in keyboard.read_with_id() {
        // Bevy shares ButtonInput across windows. A genuine event from
        // another app window must yield ownership as well.
        if state.authored.remove(&id) {
            continue;
        }
        active = true;
        if event.state.is_pressed() {
            state.keys.insert(event.key_code);
        } else {
            state.keys.remove(&event.key_code);
        }
    }
    state.authored.clear();
    for event in mouse.read() {
        active = true;
        if event.state.is_pressed() {
            state.buttons.insert(event.button);
        } else {
            state.buttons.remove(&event.button);
        }
    }
    active |= wheel.read().count() != 0;
    state.activity = state
        .activity
        .sampled(active || !state.keys.is_empty() || !state.buttons.is_empty());
}

#[cfg(test)]
mod tests {
    use super::*;
    use bevy::input::{
        ButtonState,
        keyboard::Key,
        mouse::{MouseMotion, MouseScrollUnit},
        touch::TouchPhase,
    };

    fn devices() -> (World, Entity) {
        let mut world = World::new();
        world.init_resource::<Messages<KeyboardInput>>();
        world.init_resource::<Messages<KeyboardFocusLost>>();
        world.init_resource::<Messages<MouseButtonInput>>();
        world.init_resource::<Messages<MouseWheel>>();
        world.init_resource::<Messages<WindowFocused>>();
        world.init_resource::<PlayerInput>();
        let window = world.spawn(PrimaryWindow).id();
        (world, window)
    }

    fn frame(world: &mut World, revision: u64, active: bool) {
        world.run_system_cached(sample).unwrap();
        let input = world.resource::<PlayerInput>();
        assert_eq!(input.activity(), Activity { revision, active });
        assert_eq!(input.busy(), active);
    }

    fn press(window: Entity) -> KeyboardInput {
        KeyboardInput {
            key_code: KeyCode::KeyW,
            logical_key: Key::Character("w".into()),
            state: ButtonState::Pressed,
            text: Some("w".into()),
            repeat: false,
            window,
        }
    }

    #[test]
    fn only_the_authored_message_is_ignored_even_for_the_same_key() {
        let (mut world, window) = devices();
        let id = world.write_message(press(window)).unwrap();
        world.resource_mut::<PlayerInput>().authored(id);
        frame(&mut world, 0, false);

        let id = world.write_message(press(window)).unwrap();
        world.resource_mut::<PlayerInput>().authored(id);
        world.write_message(press(window));
        frame(&mut world, 1, true);
        frame(&mut world, 1, true);
        world.write_message(KeyboardFocusLost);
        frame(&mut world, 1, false);
    }

    #[test]
    fn hover_is_idle_but_a_wheel_or_short_click_survives_the_next_idle_frame() {
        let (mut world, window) = devices();
        world.init_resource::<Messages<MouseMotion>>();
        world.write_message(MouseMotion { delta: Vec2::X });
        frame(&mut world, 0, false);
        world.write_message(MouseWheel {
            unit: MouseScrollUnit::Line,
            phase: TouchPhase::Moved,
            x: 0.0,
            y: 1.0,
            window,
        });
        frame(&mut world, 1, true);
        frame(&mut world, 1, false);
        for state in [ButtonState::Pressed, ButtonState::Released] {
            world.write_message(MouseButtonInput {
                button: MouseButton::Right,
                state,
                window,
            });
        }
        frame(&mut world, 2, true);
        frame(&mut world, 2, false);
    }

    #[test]
    fn a_held_button_yields_control_until_primary_focus_loss() {
        let (mut world, window) = devices();
        world.write_message(MouseButtonInput {
            button: MouseButton::Left,
            state: ButtonState::Pressed,
            window,
        });
        frame(&mut world, 1, true);
        frame(&mut world, 1, true);
        world.write_message(WindowFocused {
            window,
            focused: false,
        });
        frame(&mut world, 1, false);
    }
}
