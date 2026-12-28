//! A fixed policy strip on the HUD layer, below movable windows and dialogs.
//! The host owns the active directive and all control transitions.

use super::session::Pause;
use crate::{
    Slot,
    clicks::{Clicks, Enabled},
    controls_base::Interaction,
    theme::{self, Size},
    windows::{KeepsPress, Layer},
};
use bevy::{input::mouse::MouseButtonInput, prelude::*, ui::FocusPolicy, window::PrimaryWindow};
use eq_client_agent::GoalChoice;

/// The host publishes its status and takes each request once.
#[derive(Default, Resource)]
pub(super) struct Hud {
    /// Show during gameplay only when a policy is configured.
    pub(super) visible: bool,
    /// A short description of the current directive.
    pub(super) goal: String,
    /// True while the policy has control.
    pub(super) armed: bool,
    /// Missing evidence blocks decisions without handing back control.
    pub(super) pause: Option<Pause>,
    /// The host takes this after the button slot.
    pub(super) request: Option<Request>,
}

/// A player request, subject to validation by the current host.
#[derive(Component, Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Request {
    /// Resolve against the current selection, roster and location.
    Goal(GoalChoice),
    /// Request explicit handback after the last manual input.
    Arm,
}

#[derive(Component)]
struct Strip;

#[derive(Component)]
struct Summary;

/// Register the input and display systems without showing a panel.
pub(super) fn install(app: &mut App) {
    app.init_resource::<Hud>().add_systems(
        Update,
        (receive.in_set(Slot::Buttons), present.in_set(Slot::Frames)),
    );
}

/// Clicks owns the hit and release rule. Additionally require both physical
/// edges from this window, after handedness. Neither a semantic script click
/// nor a synthesized release of held controls may hand back the character.
fn receive(
    mut hud: ResMut<Hud>,
    clicks: Clicks<Request>,
    window: Query<(), With<PrimaryWindow>>,
    mut events: MessageReader<MouseButtonInput>,
    mut native: Local<bool>,
    mouse: Res<ButtonInput<MouseButton>>,
) {
    if !hud.visible {
        *native = false;
        events.clear();
        if hud.request.is_some() {
            hud.request = None;
        }
        return;
    }
    if mouse.just_pressed(MouseButton::Left) {
        *native = false;
    }
    let mut released = false;
    for event in events.read() {
        if event.button == MouseButton::Left && window.contains(event.window) {
            if event.state.is_pressed() {
                *native = true;
            } else {
                released = std::mem::take(&mut *native);
            }
        }
    }
    if !mouse.pressed(MouseButton::Left) {
        *native = false;
        if released && let Some(&request) = clicks.iter().next() {
            hud.request = Some(request);
        }
    }
}

fn present(
    mut commands: Commands,
    hud: Res<Hud>,
    strips: Query<Entity, With<Strip>>,
    mut summaries: Query<&mut Text, With<Summary>>,
    mut buttons: Query<(
        Entity,
        &Request,
        &Interaction,
        &Enabled,
        &mut BackgroundColor,
    )>,
) {
    if !hud.visible {
        for strip in &strips {
            commands.entity(strip).despawn();
        }
        return;
    }
    if strips.is_empty() {
        spawn(&mut commands, &hud);
        return;
    }
    if hud.is_changed() {
        for mut summary in &mut summaries {
            let value = hud.summary();
            if summary.0 != value {
                summary.0 = value;
            }
        }
    }
    for (entity, request, interaction, enabled, mut color) in &mut buttons {
        let usable = hud.usable(*request);
        if enabled.0 != usable {
            commands.entity(entity).insert(Enabled(usable));
        }
        color.set_if_neq(BackgroundColor(theme::button(usable, false, *interaction)));
    }
}

impl Hud {
    fn summary(&self) -> String {
        let state = match (self.armed, self.pause) {
            (false, _) => "Paused",
            (true, Some(_)) => "Waiting",
            (true, None) => "Active",
        };
        let mut label = format!("Agent   |   {state}   |   {}", self.goal);
        match self.pause {
            Some(Pause::Scene) => label.push_str("\nWaiting for scene data"),
            Some(Pause::Evidence(reason)) => {
                use std::fmt::Write;
                let _ = write!(label, "\nMissing observation: {reason:?}");
            }
            None => {}
        }
        label
    }

    // While armed a press takes over immediately. Disabling at the start
    // of that press prevents its release from arming the policy again.
    fn usable(&self, request: Request) -> bool {
        request != Request::Arm || !self.armed
    }
}

fn spawn(commands: &mut Commands, hud: &Hud) {
    commands
        .spawn((
            Strip,
            GlobalZIndex(Layer::Hud.base() + 3),
            FocusPolicy::Pass,
            Node {
                position_type: PositionType::Absolute,
                top: px(6),
                width: percent(100),
                justify_content: JustifyContent::Center,
                ..default()
            },
        ))
        .with_children(|row| {
            row.spawn((
                KeepsPress,
                FocusPolicy::Block,
                theme::surface(),
                Node {
                    width: px(488),
                    max_width: percent(98),
                    flex_direction: FlexDirection::Column,
                    border: UiRect::all(px(1)),
                    padding: UiRect::all(px(5)),
                    row_gap: px(4),
                    ..default()
                },
            ))
            .with_children(|panel| {
                panel
                    .spawn(Node {
                        align_items: AlignItems::Center,
                        column_gap: px(4),
                        ..default()
                    })
                    .with_children(|header| {
                        header.spawn((
                            Summary,
                            theme::text(hud.summary(), Size::Label, theme::INK_WARM),
                            Node {
                                flex_grow: 1.0,
                                flex_shrink: 1.0,
                                ..default()
                            },
                        ));
                        let usable = hud.usable(Request::Arm);
                        theme::button_with(
                            header,
                            (Request::Arm, Enabled(usable)),
                            "Arm / Handback",
                            Size::Label,
                        )
                        .insert((
                            Node {
                                flex_shrink: 0.0,
                                padding: UiRect::axes(px(8), px(4)),
                                ..default()
                            },
                            BackgroundColor(theme::button(usable, false, Interaction::None)),
                        ));
                    });
                panel
                    .spawn(Node {
                        display: Display::Grid,
                        grid_template_columns: vec![GridTrack::flex(1.0); 3],
                        column_gap: px(3),
                        row_gap: px(3),
                        ..default()
                    })
                    .with_children(|grid| {
                        for choice in GoalChoice::ALL {
                            theme::button_with(
                                grid,
                                (Request::Goal(choice), Enabled(true)),
                                choice.label(),
                                Size::Label,
                            )
                            .insert(Node {
                                padding: UiRect::all(px(4)),
                                justify_content: JustifyContent::Center,
                                align_items: AlignItems::Center,
                                ..default()
                            });
                        }
                    });
            });
        });
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::clicks::{LeftButton, track};
    use bevy::input::ButtonState;

    struct Panel {
        world: World,
        frame: Schedule,
        window: Entity,
    }

    impl Panel {
        fn shown() -> Self {
            let mut world = World::new();
            world.init_resource::<Messages<MouseButtonInput>>();
            world.init_resource::<ButtonInput<MouseButton>>();
            world.init_resource::<LeftButton>();
            world.init_resource::<Hud>();
            let window = world.spawn(PrimaryWindow).id();
            let mut frame = Schedule::default();
            frame.add_systems((track, receive, present).chain());
            frame.run(&mut world);
            assert!(world.query::<&Strip>().iter(&world).next().is_none());
            world.resource_mut::<Hud>().visible = true;
            world.resource_mut::<Hud>().goal = "Rest".into();
            frame.run(&mut world);
            Self {
                world,
                frame,
                window,
            }
        }

        fn edge(&mut self, request: Request, state: ButtonState, native: bool) -> Option<Request> {
            let world = &mut self.world;
            if native {
                world.write_message(MouseButtonInput {
                    button: MouseButton::Left,
                    state,
                    window: self.window,
                });
            }
            let mut mouse = world.resource_mut::<ButtonInput<MouseButton>>();
            mouse.clear();
            if state.is_pressed() {
                mouse.press(MouseButton::Left);
            } else {
                mouse.release(MouseButton::Left);
            }
            for (button, mut interaction) in world
                .query::<(&Request, &mut Interaction)>()
                .iter_mut(world)
            {
                *interaction = if *button != request {
                    Interaction::None
                } else if state.is_pressed() {
                    Interaction::Pressed
                } else {
                    Interaction::Hovered
                };
            }
            self.frame.run(world);
            world.resource_mut::<Hud>().request.take()
        }
    }

    #[test]
    fn an_armed_panel_shows_missing_evidence_until_observation_resumes() {
        let mut panel = Panel::shown();
        let world = &mut panel.world;
        world.resource_mut::<Hud>().armed = true;
        let mut summary = |pause| {
            world.resource_mut::<Hud>().pause = pause;
            panel.frame.run(world);
            world
                .query_filtered::<&Text, With<Summary>>()
                .single(world)
                .unwrap()
                .0
                .clone()
        };
        assert!(summary(Some(Pause::Scene)).contains("Waiting for scene data"));
        let gap = eq_client_agent::ObservationGap::UnlistedThreats(1);
        let blocked = summary(Some(Pause::Evidence(gap)));
        assert!(blocked.contains("UnlistedThreats(1)") && !blocked.contains("Active"));
        assert_eq!(summary(None), "Agent   |   Active   |   Rest");
    }

    #[test]
    fn each_goal_requires_the_same_control_at_release_and_never_arms() {
        let mut panel = Panel::shown();
        for goal in GoalChoice::ALL {
            let request = Request::Goal(goal);
            assert_eq!(panel.edge(request, ButtonState::Pressed, true), None);
            assert_eq!(
                panel.edge(request, ButtonState::Released, true),
                Some(request)
            );
            assert!(!panel.world.resource::<Hud>().armed);
        }
        assert_eq!(panel.edge(Request::Arm, ButtonState::Pressed, true), None);
        assert_eq!(
            panel.edge(Request::Goal(GoalChoice::Idle), ButtonState::Released, true),
            None
        );
    }

    #[test]
    fn handback_requires_native_edges_and_a_press_while_paused() {
        let mut panel = Panel::shown();
        for (press, release) in [(false, false), (true, false), (false, true)] {
            assert_eq!(panel.edge(Request::Arm, ButtonState::Pressed, press), None);
            assert_eq!(
                panel.edge(Request::Arm, ButtonState::Released, release),
                None
            );
        }
        panel.world.resource_mut::<Hud>().armed = true;
        panel.frame.run(&mut panel.world);
        // The press takes over even before the HUD processes this frame.
        panel.world.resource_mut::<Hud>().armed = false;
        assert_eq!(panel.edge(Request::Arm, ButtonState::Pressed, true), None);
        assert_eq!(panel.edge(Request::Arm, ButtonState::Released, true), None);
        assert_eq!(panel.edge(Request::Arm, ButtonState::Pressed, true), None);
        assert_eq!(
            panel.edge(Request::Arm, ButtonState::Released, true),
            Some(Request::Arm)
        );
    }

    #[test]
    fn hiding_removes_the_hit_surface_and_cancels_a_held_press() {
        let mut panel = Panel::shown();
        assert_eq!(panel.edge(Request::Arm, ButtonState::Pressed, true), None);
        let world = &mut panel.world;
        world.resource_mut::<Hud>().visible = false;
        panel.frame.run(world);
        assert!(world.query::<&KeepsPress>().iter(world).next().is_none());
        assert!(world.query::<&Request>().iter(world).next().is_none());
        world.resource_mut::<Hud>().visible = true;
        panel.frame.run(world);
        assert_eq!(panel.edge(Request::Arm, ButtonState::Released, true), None);
    }
}
