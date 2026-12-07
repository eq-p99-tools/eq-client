use super::*;
use eq_network_game::{binding::BindAnswer, gm};

#[test]
fn bind_and_gm_notices_reach_chat_once_with_installed_wording_and_native_colors() {
    let (mut app, sender) = held_rules_receiver();
    app.insert_resource(crate::hud::messages::Messages::parse(
        "EQST0002\n0 4\n105 First refusal.\n259 Second refusal.\n1391 Struck: %1.\n1392 Expelled.\n",
    ));
    for id in [105, 259] {
        sender
            .send(WorldUpdate::Game(WorldEvent::BindAnswer(Admitted {
                session_id: 1,
                event: BindAnswer::Refused { string_id: id },
            })))
            .unwrap();
    }
    for (opcode, target) in [
        (gm::KICK_OPCODE, "Nobody"),
        (gm::KILL_OPCODE, "Example"),
        (gm::KICK_OPCODE, "EXAMPLE"),
    ] {
        let mut packet = [0; 129];
        packet[..target.len()].copy_from_slice(target.as_bytes());
        packet[64..69].copy_from_slice(b"Guide");
        let event = eq_network_game::world::titanium_update(opcode, &packet)
            .unwrap()
            .unwrap();
        sender.send(WorldUpdate::Game(event)).unwrap();
    }
    app.update();
    let chat = app.world().resource::<crate::chat::ChatState>();
    let rows: Vec<_> = chat
        .history
        .lines(eq_client_core::chat::ChatTab::System)
        .into_iter()
        .map(|(_, line)| (line.message.text.as_str(), line.message_type))
        .collect();
    assert_eq!(
        rows,
        [
            ("First refusal.", Some(0x121)),
            ("Second refusal.", Some(0x121)),
            ("Struck: Example.", Some(10)),
            ("Expelled.", Some(10))
        ]
    );
}
