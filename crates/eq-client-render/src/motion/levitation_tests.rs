use super::*;
use crate::{online::testing, spellbook::SpellNames};
use eq_client_core::{SpellEffect, WorldEvent, outfit::FlyMode};
use eq_network_game::appearance::AppearanceChange;

fn spell() -> SpellNames {
    let mut fields = vec!["0"; 183];
    fields[0] = "261";
    fields[1] = "Test levitation";
    fields[16] = "7";
    fields[17] = "10";
    fields[86] = "57";
    SpellNames::parse(&fields.join("^"))
}

fn effect(target_id: u16, flag: u8) -> WorldEvent {
    WorldEvent::SpellEffect(SpellEffect {
        caster_id: 99,
        target_id,
        spell_id: 261,
        caster_level: 55,
        effect_flag: flag,
        spell_level: 1,
        instrument_modifier: 10,
        push: None,
    })
}

fn appearance(mode: FlyMode) -> WorldEvent {
    WorldEvent::Appearance {
        spawn_id: 7,
        change: AppearanceChange::FlyMode(mode),
    }
}

#[test]
fn own_levitation_uses_received_landings_and_appearance_and_ends_on_replacement() {
    let mut state = online::OnlineState::new(true);
    testing::admit(&mut state, 11, testing::player(7));
    let book = spell();
    let active = |state: &online::OnlineState| {
        eq_client_movement::levitation::active(
            InstalledClient::Titanium,
            state.world(),
            Some(&book),
        )
    };
    testing::news_with(&mut state, [effect(99, 4), effect(7, 0)], &book);
    assert!(!active(&state));
    testing::news_with(&mut state, [effect(7, 4)], &book);
    assert!(active(&state));
    testing::buffs(&mut state, std::collections::BTreeMap::new());
    assert!(!active(&state));
    testing::news(&mut state, [appearance(FlyMode::Levitating)]);
    assert!(active(&state));
    testing::news(&mut state, [appearance(FlyMode::Off)]);
    assert!(!active(&state));
}

#[test]
fn own_levitation_landing_changes_the_first_passive_step_after_an_elevated_placement() {
    fn step_after_landing(target: u16, origin: f32) -> f32 {
        let (mut app, receiver) = app();
        app.world_mut()
            .resource_mut::<ButtonInput<KeyCode>>()
            .reset_all();
        app.world_mut().resource_mut::<Controls>().vertical.airborne =
            Some(AirborneController::default());
        let book = spell();
        let mut state = app.world_mut().resource_mut::<online::OnlineState>();
        let mut player = state.world().player().unwrap().clone();
        player.position = world_position([0.0, origin, 0.0], 0.0);
        testing::admit(&mut state, 11, player);
        testing::news_with(&mut state, [effect(target, 4)], &book);
        app.insert_resource(book);
        app.update();
        receiver
            .try_iter()
            .find_map(|command| match command {
                ClientCommand::Step(Stamped {
                    command: StepCommand::Move(request),
                    ..
                }) => Some(request.position.z),
                _ => None,
            })
            .unwrap_or(origin)
    }
    let ordinary = step_after_landing(99, 36.7);
    let levitated = step_after_landing(7, 36.7);
    assert!(
        ordinary < levitated && levitated < 36.7,
        "{ordinary}, {levitated}"
    );
    assert!(36.7 - levitated < 0.5);
    assert!((step_after_landing(7, 13.0) - 13.0).abs() < 0.001);
}
