//! The spellbook's Meditate button, whether the skin supplies it or not.
use crate::{
    chat::{ChatState, system_line},
    clicks::Clicks,
    controls_base::Interaction,
    online::OnlineState,
    outbox::Outbox,
    skinned::{SkinId, Standing},
    theme,
    windows::{Shown, WindowId},
};
use bevy::prelude::*;
use eq_client_assets::sidl::Element;

pub(super) const ID: &str = "MeditateButton";

#[derive(Component, Clone, Debug)]
pub(super) struct Meditate;

/// A skin can park a control at one pixel instead of leaving it out.
pub(super) fn usable(piece: &Element) -> Option<bool> {
    match piece {
        Element::Button(button) if button.id.as_deref() == Some(ID) => {
            Some(button.area.width > 1. && button.area.height > 1.)
        }
        _ => None,
    }
}

/// Labelled departure `meditate-footer`: keep the same button in the footer
/// when the book supplies no usable one.
pub(super) fn footer(row: &mut ChildSpawnerCommands) {
    theme::button_with(
        row,
        (
            Meditate,
            SkinId {
                window: WindowId::Spellbook,
                id: ID.into(),
            },
        ),
        "Meditate",
        theme::Size::Small,
    );
}

/// After title and Done clicks have closed any book they close, release
/// before the seat's normal close notification goes to the session.
pub(crate) fn update(
    shown: Res<Shown>,
    mut online: ResMut<OnlineState>,
    outbox: Res<Outbox>,
    clicks: Clicks<Meditate>,
    mut chat: ResMut<ChatState>,
    mut controls: Query<
        (
            &mut Node,
            &Interaction,
            Option<&mut Standing>,
            Option<&mut BackgroundColor>,
        ),
        With<Meditate>,
    >,
) {
    let visible = online.world().offers_meditation();
    let open = shown.is_open(WindowId::Spellbook);
    let clicked = shown.displayed(WindowId::Spellbook) && clicks.any();
    let down = online
        .world
        .meditate(open, clicked, &*outbox)
        .unwrap_or_else(|line| {
            chat.receive(system_line(line), &online);
            false
        });
    for (mut node, interaction, standing, color) in &mut controls {
        let display = if visible {
            Display::Flex
        } else {
            Display::None
        };
        if node.display != display {
            node.display = display;
        }
        if let Some(mut standing) = standing {
            standing.set_if_neq(Standing::on(down));
        } else if let Some(mut color) = color {
            color.set_if_neq(BackgroundColor(theme::button(true, down, *interaction)));
        }
    }
}
