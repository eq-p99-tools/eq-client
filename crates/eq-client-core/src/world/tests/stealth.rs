use super::*;
use crate::abilities::Ability;
use eq_network_game::appearance::AppearanceChange;
use std::time::Duration;

fn used(id: u64) -> WorldEvent {
    WorldEvent::AbilityAnswer(Admitted {
        session_id: id,
        event: AbilityAnswer::Used {
            ability: Ability::Hide,
            ready_in: Duration::from_secs(30),
            string_id: None,
        },
    })
}

fn result(world: &mut ClientWorld, id: u32) {
    world.apply(
        &WorldUpdate::ServerMessage {
            string_id: id,
            arguments: Vec::new(),
            message_type: Some(273),
        },
        Instant::now(),
        &NoSpells,
    );
}

fn sneaking(id: u16, on: bool) -> WorldEvent {
    WorldEvent::Appearance {
        spawn_id: id,
        change: AppearanceChange::Sneaking(on),
    }
}

#[test]
fn titanium_cancels_only_active_stealth_buttons_in_native_message_order() {
    for (hide, sneak, expected) in [
        (false, false, vec![]),
        (true, false, vec![12337]),
        (false, true, vec![12338]),
        (true, true, vec![12337, 12338]),
    ] {
        let mut world = admitted();
        world.carry_as(crate::GameDialect::Titanium);
        if hide {
            game(&mut world, used(1));
        }
        game(&mut world, sneaking(9, sneak));
        game(&mut world, sneaking(5, true));
        assert_eq!(world.stealth_button_down(Ability::Hide), hide);
        assert_eq!(world.stealth_button_down(Ability::Sneak), sneak);
        let changes = game(&mut world, WorldEvent::HideAndSneakEnded);
        let ids: Vec<_> = changes
            .notices
            .iter()
            .map(|notice| match notice {
                Notice::ServerString {
                    id,
                    message_type: Some(273),
                    arguments,
                } if arguments.is_empty() => *id,
                _ => panic!("unexpected cancel notice: {notice:?}"),
            })
            .collect();
        assert_eq!(ids, expected);
        assert!(!world.stealth_button_down(Ability::Hide));
        assert!(!world.stealth_button_down(Ability::Sneak));
        assert!(world.spawn(5).unwrap().state.appearance.sneaking);
        assert_eq!(
            world.ability_wait(Ability::Hide, Instant::now()).is_some(),
            hide
        );
        assert_eq!(game(&mut world, WorldEvent::HideAndSneakEnded).notices, []);
    }
}

#[test]
fn failed_or_stale_hide_is_silent_and_cancel_preserves_spell_invisibility() {
    let mut world = admitted();
    world.carry_as(crate::GameDialect::Titanium);
    game(&mut world, WorldEvent::Spawns(vec![spawn(9)]));
    game(
        &mut world,
        WorldEvent::Visibility {
            spawn_id: 9,
            state: crate::vision::Invisibility::Titanium(1),
        },
    );
    assert!(!world.stealth_button_down(Ability::Hide));
    game(&mut world, used(99));
    assert!(!world.stealth_button_down(Ability::Hide));
    game(&mut world, used(1));
    result(&mut world, 345);
    assert_eq!(game(&mut world, WorldEvent::HideAndSneakEnded).notices, []);
    assert!(world.spawn(9).unwrap().state.invisible);
    result(&mut world, 346);
    assert!(world.stealth_button_down(Ability::Hide));
    game(&mut world, entered(2));
    assert!(!world.stealth_button_down(Ability::Hide));
}

#[test]
fn other_generations_preserve_their_own_visibility_and_feedback() {
    for generation in [crate::GameDialect::EqMac, crate::GameDialect::Rof2] {
        let mut world = admitted();
        world.carry_as(generation);
        game(&mut world, sneaking(9, true));
        game(&mut world, used(1));
        let changes = game(&mut world, WorldEvent::HideAndSneakEnded);
        assert_eq!(changes.unshown, Some("HideAndSneakEnded"));
        assert_eq!(changes.notices, []);
        assert!(world.player.as_ref().unwrap().appearance.sneaking);
    }
}

#[test]
fn stealth_cancel_uses_the_own_sneak_state_at_receipt() {
    use crate::combat::{Damage, DamageOutcome};
    // On EQEmu a damaging swing broadcasts Sneak off before sending its cancel.
    // A separate cancel can arrive while Sneak is still on. The hit itself
    // is not a reason to clear Sneak, and another spawn cannot clear ours.
    for (off_spawn, expected) in [(9, vec![12337]), (5, vec![12337, 12338])] {
        let mut world = admitted();
        world.carry_as(crate::GameDialect::Titanium);
        game(&mut world, sneaking(9, true));
        game(&mut world, sneaking(5, true));
        game(&mut world, used(1));
        result(&mut world, 346);
        assert_eq!(game(&mut world, sneaking(off_spawn, false)).notices, []);
        let damage = Damage {
            target_id: 5,
            source_id: 9,
            kind: 1,
            spell_id: None,
            outcome: DamageOutcome::Hit(5),
            push: None,
        };
        assert!(matches!(
            game(&mut world, WorldEvent::Damage(damage))
                .notices
                .as_slice(),
            [Notice::Damage { .. }]
        ));
        let notices = game(&mut world, WorldEvent::HideAndSneakEnded).notices;
        let expected: Vec<_> = expected
            .into_iter()
            .map(|id| Notice::ServerString {
                id,
                arguments: Vec::new(),
                message_type: Some(273),
            })
            .collect();
        assert_eq!(notices, expected);
        assert!(!world.player().unwrap().appearance.sneaking);
        assert_eq!(
            world.spawn(5).unwrap().state.appearance.sneaking,
            off_spawn != 5
        );
        assert_eq!(game(&mut world, WorldEvent::HideAndSneakEnded).notices, []);
    }
}
