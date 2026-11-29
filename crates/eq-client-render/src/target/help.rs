//! Left-click target descriptions use the installed message table.
use crate::{
    chat::{ChatState, Said, system_line},
    hud::messages::Messages,
};
use eq_client_core::{SpawnKind, SpawnState, world::ClientWorld};

/// The category label, action hint, and whether the heading includes the spawn name.
fn details(spawn: &SpawnState, own_class: Option<u32>) -> Option<(u32, u32, bool)> {
    let gender = |male, female, neutral| match spawn.gender {
        0 => male,
        1 => female,
        _ => neutral,
    };
    Some(match spawn.kind {
        SpawnKind::Player => (6792, gender(6793, 6794, 6797), true),
        SpawnKind::Npc if spawn.race == 141 => (6156, 6782, false),
        SpawnKind::Npc => match spawn.class {
            Some(40) => (1486, 6787, true),
            Some(41) => (1485, 6786, true),
            Some(60) => (595, 6783, true),
            Some(61) => (7551, 6784, true),
            Some(62) => (6790, 6785, false),
            Some(class @ 20..=34) if Some(u32::from(class - 19)) == own_class => (
                eq_client_core::classes::select_name_string(class),
                6788,
                true,
            ),
            _ => (6768, gender(6798, 6799, 6789), true),
        },
        SpawnKind::NpcCorpse | SpawnKind::PlayerCorpse if spawn.race < 100 => (6767, 6781, true),
        SpawnKind::NpcCorpse | SpawnKind::PlayerCorpse => (6768, gender(6798, 6799, 6789), true),
        SpawnKind::Unknown(_) => return None,
    })
}

pub(super) fn describe(world: &ClientWorld, id: u16, messages: &Messages, chat: &mut ChatState) {
    let (name, (label, hint, named)) = if world.is_player(id) {
        let Some(player) = world.player() else { return };
        (player.name.as_str(), (6792, 6795, true))
    } else {
        let Some(spawn) = world.spawn(id) else { return };
        let Some(details) = details(&spawn.state, world.player().and_then(|player| player.class))
        else {
            return;
        };
        (spawn.state.name.as_str(), details)
    };
    let Some(role) = messages.argument_free(label) else {
        return;
    };
    let mut args = vec![role.to_owned()];
    if named {
        args.push(eq_client_core::entities::display_name(name));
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

#[cfg(test)]
mod tests {
    use super::*;
    use crate::online::{OnlineState, testing};

    #[test]
    fn target_help_uses_the_profile_for_self_and_the_installed_trainer_label() {
        let mut online = OnlineState::new(true);
        let mut player = testing::player(7);
        player.name = "Ayla".into();
        player.class = Some(4);
        testing::admit(&mut online, 1, player);
        let mut trainer = testing::pet(8, 99);
        trainer.name = "Forest_Trainer01".into();
        trainer.class = Some(23);
        trainer.kind = SpawnKind::Npc;
        testing::spawns(&mut online, vec![trainer]);
        let msg = Messages::parse(
            "EQST0002\n0 1\n6780 %1 %2\n6792 Player\n6795 Self\n1491 Ranger trainer\n6788 Train\n",
        );
        let mut chat = ChatState::default();
        describe(online.world(), 7, &msg, &mut chat);
        describe(online.world(), 8, &msg, &mut chat);
        describe(online.world(), 999, &msg, &mut chat);
        let lines: Vec<_> = chat
            .history
            .lines(eq_client_core::chat::ChatTab::All)
            .into_iter()
            .map(|(_, line)| line.message.text.as_str())
            .collect();
        assert_eq!(
            lines,
            [
                "Player Ayla",
                "Self",
                "Ranger trainer Forest Trainer",
                "Train"
            ]
        );
    }
}
