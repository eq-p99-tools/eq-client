//! Left-click target descriptions use the installed message table.
use crate::{
    chat::{ChatState, Said, system_line},
    hud::messages::Messages,
};
use eq_client_core::{SpawnKind, SpawnState, world::ClientWorld};

/// The category label, action hint, and whether the heading includes the spawn name.
fn details(spawn: &SpawnState, own: bool, own_class: Option<u32>) -> Option<(u32, u32, bool)> {
    let gender = |male, female, neutral| match spawn.gender {
        0 => male,
        1 => female,
        _ => neutral,
    };
    Some(match spawn.kind {
        SpawnKind::Player => (
            6792,
            if own { 6795 } else { gender(6793, 6794, 6797) },
            true,
        ),
        SpawnKind::Npc if spawn.race == 141 => (6156, 6782, false),
        SpawnKind::Npc => match spawn.class {
            Some(40) => (1486, 6787, true),
            Some(41) => (1485, 6786, true),
            Some(60) => (595, 6783, true),
            Some(61) => (7551, 6784, true),
            Some(62) => (6790, 6785, false),
            Some(class @ 20..=34) if Some(u32::from(class - 19)) == own_class => {
                (1487 + u32::from(class - 20), 6788, true)
            }
            _ => (6768, gender(6798, 6799, 6789), true),
        },
        SpawnKind::NpcCorpse | SpawnKind::PlayerCorpse if spawn.race < 100 => (6767, 6781, true),
        SpawnKind::NpcCorpse | SpawnKind::PlayerCorpse => (6768, gender(6798, 6799, 6789), true),
        SpawnKind::Unknown(_) => return None,
    })
}

pub(super) fn describe(world: &ClientWorld, id: u16, messages: &Messages, chat: &mut ChatState) {
    let Some(spawn) = world.spawn(id) else { return };
    let own = world.is_player(id);
    let Some((label, hint, named)) = details(
        &spawn.state,
        own,
        world.player().and_then(|player| player.class),
    ) else {
        return;
    };
    let Some(role) = messages.argument_free(label) else {
        return;
    };
    let name = super::cleaned(&spawn.state.name);
    let mut args = vec![role.to_owned()];
    if named {
        args.push(name);
    }
    if let Some(text) = messages.formatted(if named { 6780 } else { 6791 }, &args) {
        chat.history
            .push(system_line(Said::official(text).typed(15)));
    }
    if let Some(text) = messages.formatted(hint, &[role.to_owned()]) {
        chat.history
            .push(system_line(Said::official(text).typed(15)));
    }
}
