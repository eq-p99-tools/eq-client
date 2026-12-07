use super::{description, display};
use crate::{
    hud::messages::Messages,
    online::{OnlineState, testing},
    purchases::Titles,
    spellbook::SpellNames,
};
use eq_client_assets::spells::{Definitions, Layout};

fn spell() -> String {
    let mut fields = vec!["0"; 203];
    for (index, value) in [
        (0, "801"),
        (1, "Test Aria"),
        (13, "1250"),
        (15, "9000"),
        (16, "7"),
        (17, "20"),
        (19, "25"),
        (20, "-8"),
        (44, "-17"),
        (70, "100"),
        (85, "2"),
        (86, "3"),
        (98, "6"),
        (100, "5"),
        (104, "8"),
        (144, "41"),
        (155, "199"),
        (169, "543"),
    ] {
        fields[index] = value;
    }
    fields.join("^")
}

#[test]
fn spell_information_uses_description_reference_and_dialect_specific_columns() {
    let line = spell();
    let ti = Definitions::parse(&line, &Layout::TITANIUM);
    let mac = Definitions::parse(&line, &Layout::EQMAC);
    let fields = |table: &Definitions| {
        let s = table.get(801).unwrap();
        (s.description_id, s.skill, s.resist_type)
    };
    assert_eq!(fields(&ti), (Some(199), Some(5), Some(2)));
    assert_eq!(fields(&mac), (None, None, None));
}

#[test]
fn spell_information_expands_indexed_magnitude_and_duration_tokens() {
    let table = Definitions::parse(&spell(), &Layout::TITANIUM);
    let value = table.get(801).unwrap();
    assert_eq!(
        description::expand("From #1 to @1 over %z; 25% chance. Voilà.", value, 20),
        "From 8 to 17 over 0:02:00; 25% chance. Voilà."
    );
}

#[test]
fn spell_information_item_effect_uses_the_received_id_and_type_six_text() {
    use bevy::{ecs::system::RunSystemOnce, prelude::*};
    let mut app = App::new();
    let mut online = OnlineState::new(true);
    testing::admit(&mut online, 7, testing::player(7));
    app.insert_resource(online)
        .insert_resource(SpellNames::parse(&spell()))
        .insert_resource(Titles::parse(
            "801^6^wrong identity\n199^4^wrong type\n199^6^Restores #1",
        ))
        .insert_resource(crate::hud::messages::Messages::parse(
            "EQST0002\n0 0\n8507 Effect %1",
        ));
    let rows = app
        .world_mut()
        .run_system_once(|info: super::ItemEffects| {
            [
                info.property("Click spell", 801),
                info.property("Damage", 801),
            ]
        })
        .unwrap();
    assert_eq!(
        rows,
        ["Click spell: Test Aria\nEffect Restores 8", "Damage: 801"]
    );
}

#[test]
fn spell_information_uses_installed_strings_and_local_player_fields() {
    let names = SpellNames::parse(&spell());
    let mut online = OnlineState::new(true);
    let mut player = testing::player(7);
    player.class = Some(1);
    testing::admit(&mut online, 27, player);
    let messages = Messages::parse(
        "EQST0002\n0 0\n3101 Abilities:\n506 Rank %1\n3006 Power %1\n3107 Seconds %1\n9234 Recovery %1\n6816 Personal\n13103 Recipient\n5855 [%1] %2",
    );
    let shown = display(
        online.world(),
        801,
        &names,
        &messages,
        &Titles::default(),
        false,
    )
    .unwrap();
    assert_eq!(
        (shown.id, shown.session, shown.icon, shown.transient),
        (801, 27, Some(41), false)
    );
    for text in [
        "Abilities: Test Aria",
        "Rank 8",
        "Power 25",
        "Seconds 1.2",
        "Recovery 9.0",
        "[Recipient] Personal",
    ] {
        assert!(
            shown.text.contains(text),
            "missing {text} in {}",
            shown.text
        );
    }
}
