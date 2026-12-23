//! Whom a gem press casts at, from the chosen target to what goes out.
use super::*;
use std::sync::mpsc::Receiver;

const FOE: u16 = 40;

/// The installed spell in gem 1, with these fields of its line set.
fn spells(fields: &[(usize, &str)]) -> crate::spellbook::SpellNames {
    let mut line = vec!["0"; 183];
    line[0] = "73";
    line[1] = "Synthetic spell";
    for (field, value) in fields {
        line[*field] = value;
    }
    crate::spellbook::SpellNames::parse(&line.join("^"))
}

/// A press of gem 1 with this target chosen: whom the cast names, if one
/// goes, and the refusal's words.
fn press(
    names: &crate::spellbook::SpellNames,
    messages: &messages::Messages,
    chosen: Option<u16>,
    intent: impl FnOnce(PressedGem) -> GemIntent,
) -> (Option<u16>, String) {
    let mut online = admitted();
    testing::spawns(&mut online, vec![testing::pet(FOE, 0)]);
    online.select_target(chosen);
    let (tx, rx): (_, Receiver<ClientCommand>) = std::sync::mpsc::sync_channel(4);
    let mut chat = ChatState::default();
    let sent = press_gem(
        intent(PressedGem {
            gem: 0,
            spell: 73,
            target: chosen,
        }),
        (&mut chat, &mut online, &Outbox::new(Some(tx))),
        (names, messages, &crate::ViewerSettings::default()),
        (&crate::keys::KeyMap::default(), None),
        std::time::Instant::now(),
    );
    let at = rx.try_iter().find_map(|command| match command {
        ClientCommand::Casting(Stamped {
            command: CastCommand::Spell { target_id, .. },
            ..
        }) => Some(target_id),
        _ => None,
    });
    assert_eq!(sent, at.is_some());
    (at, chat.newest())
}

fn cast(song: PressedGem) -> GemIntent {
    GemIntent::Cast(song.gem)
}

#[test]
fn a_spell_that_needs_a_target_is_never_cast_at_the_caster_for_want_of_one() {
    let bolt = spells(&[(98, "5")]);
    let ours = messages::Messages::default();
    let (at, said) = press(&bolt, &ours, None, cast);
    assert_eq!(at, None);
    assert!(said.contains("That spell needs a target."), "{said}");
    // The installed line where there is one.
    let table = messages::Messages::parse("EQST0002\n0 1\n214 Synthetic target line\n");
    let (at, said) = press(&bolt, &table, None, cast);
    assert_eq!(at, None);
    assert!(said.contains("Synthetic target line"), "{said}");
    // A chosen target is named, the caster too.
    assert_eq!(press(&bolt, &ours, Some(FOE), cast).0, Some(FOE));
    assert_eq!(press(&bolt, &ours, Some(12), cast).0, Some(12));
}

#[test]
fn self_and_group_spells_go_with_no_target_named() {
    for kind in ["2", "3", "4", "6", "40", "41"] {
        let names = spells(&[(98, kind)]);
        let ours = messages::Messages::default();
        assert_eq!(press(&names, &ours, None, cast).0, Some(0), "type {kind}");
        // A song broken off for an item, sung with none chosen, is the same.
        assert_eq!(
            press(&names, &ours, None, GemIntent::Again).0,
            Some(0),
            "type {kind} again"
        );
    }
}

#[test]
fn a_spell_the_original_keeps_off_the_caster_is_refused_with_them_targeted() {
    let tap = spells(&[(98, "13"), (150, "1234")]);
    let ours = messages::Messages::default();
    let (at, said) = press(&tap, &ours, Some(12), cast);
    assert_eq!(at, None);
    assert!(said.contains("You can't cast that on yourself."), "{said}");
    assert_eq!(press(&tap, &ours, Some(FOE), cast).0, Some(FOE));
    // Without the field it goes, for the server to judge.
    let plain = spells(&[(98, "13")]);
    assert_eq!(press(&plain, &ours, Some(12), cast).0, Some(12));
}

#[test]
fn an_unread_spell_table_casts_as_before() {
    let names = crate::spellbook::SpellNames::default();
    let ours = messages::Messages::default();
    assert_eq!(press(&names, &ours, None, cast).0, Some(12));
}
