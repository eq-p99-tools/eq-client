//! Actions main-page buttons. Titanium's installed alternatives occupy the
//! same slots and are selected before painting or accepting a click.
use crate::{
    chat::ChatState, map::find::Guide, motion::Controls, online::OnlineState, outbox::Outbox,
};
use bevy::prelude::*;
use eq_client_core::{Capability, SpawnKind, world::ClientWorld};

#[derive(Component, Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Button {
    Invite,
    Follow,
    Disband,
    Pace { walking: bool },
    Find,
    EndFind,
}

impl Button {
    pub(super) fn shown(self, world: &ClientWorld, walking: bool, finding: bool) -> bool {
        let invited = world.group_invitation().is_some();
        match self {
            Self::Invite => !invited,
            Self::Follow => invited,
            Self::Pace { walking: offered } => offered != walking,
            Self::EndFind => finding,
            Self::Find => !finding,
            Self::Disband => true,
        }
    }

    pub(super) fn enabled(
        self,
        world: &ClientWorld,
        controls: Option<&Controls>,
        finding: bool,
    ) -> bool {
        if !world.in_world()
            || !self.shown(world, controls.is_some_and(|c| c.choices.walking), finding)
        {
            return false;
        }
        match self {
            Self::Find => false,
            Self::EndFind => true,
            Self::Pace { .. } => controls.is_some_and(|c| c.granted.walk_speed.is_some()),
            Self::Invite => group_actions_available(world) && invites_target(world),
            Self::Follow => world.can(Capability::Grouping),
            Self::Disband => {
                group_actions_available(world)
                    && (world.group().is_some() || world.group_invitation().is_some())
            }
        }
    }
}

fn group_actions_available(world: &ClientWorld) -> bool {
    // Titanium's update checks the active raid and its lock at 0x4d45b4
    // and 0x4d4604. An invitation's Follow has its separate acceptance path.
    world.can(Capability::Grouping) && !world.raid().is_some_and(|raid| raid.locked)
}

fn invites_target(world: &ClientWorld) -> bool {
    let Some(target) = world.target().selected else {
        return false;
    };
    !world.is_player(target)
        && world
            .spawn(target)
            .is_some_and(|spawn| spawn.state.kind == SpawnKind::Player)
        // The server describes the other group members, so five others
        // means all six places are filled.
        && world
            .group()
            .is_none_or(|group| world.leads_group() && group.members.len() < 5)
}

pub(super) fn activate(
    button: Button,
    online: &mut OnlineState,
    outbox: &Outbox,
    chat: &mut ChatState,
    qol: &eq_client_core::qol::Settings,
    (controls, guide): (Option<&mut Controls>, Option<&mut Guide>),
) {
    if !button.enabled(
        online.world(),
        controls.as_deref(),
        guide.as_deref().is_some_and(Guide::active),
    ) {
        return;
    }
    match button {
        Button::Invite => crate::chat::run_game_command("/invite", online, outbox, chat, qol),
        Button::Disband => crate::chat::run_game_command("/disband", online, outbox, chat, qol),
        Button::Follow => crate::group::accept(online.world(), outbox),
        Button::Pace { walking } => {
            if let Some(controls) = controls {
                controls.choices.walking = walking;
            }
        }
        Button::Find => {}
        Button::EndFind => {
            if let Some(guide) = guide {
                guide.end(chat);
            }
        }
    }
}

/// Apply visibility to the authored alternatives, including transparent
/// skins. Disabled art is selected by the ordinary skin buttons system.
#[allow(clippy::needless_pass_by_value)] // Bevy system parameters are value wrappers.
pub(crate) fn show(
    online: Res<OnlineState>,
    (controls, guide): (Option<Res<Controls>>, Option<Res<Guide>>),
    mut buttons: Query<(&Button, &mut Visibility)>,
) {
    let walking = controls.is_some_and(|controls| controls.choices.walking);
    let finding = guide.as_deref().is_some_and(Guide::active);
    for (button, mut visibility) in &mut buttons {
        visibility.set_if_neq(if button.shown(online.world(), walking, finding) {
            Visibility::Inherited
        } else {
            Visibility::Hidden
        });
    }
}

#[cfg(test)]
mod tests;
