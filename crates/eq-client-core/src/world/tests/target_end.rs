use super::*;
use crate::GameDialect;

fn death(id: u16) -> WorldEvent {
    WorldEvent::Death(Death {
        spawn_id: u32::from(id),
        killer_id: 9,
        corpse_id: u32::from(id),
        bind_zone_id: 0,
        killing_blow: None,
        corpse_name: None,
    })
}

#[test]
fn received_target_death_or_despawn_ends_attack_once_and_clears_only_that_target() {
    for dialect in [GameDialect::Titanium, GameDialect::EqMac, GameDialect::Rof2] {
        for event in [
            death(5),
            corpse_summary(5, SpawnKind::NpcCorpse),
            WorldEvent::Despawn(5),
        ] {
            let mut world = admitted();
            world.generation = dialect;
            world.select_target(Some(5));
            let changes = game(&mut world, event.clone());
            assert!(changes.attack_ended, "{dialect:?} {event:?}");
            assert_eq!(world.target().selected, None);
            assert!(
                !world.target().sent,
                "the target clear uses ordinary session reconciliation"
            );
            assert!(!game(&mut world, event).attack_ended);
        }
    }
}

#[test]
fn unrelated_removals_and_plain_clear_do_not_report_an_attack_end() {
    for event in [death(6), WorldEvent::Despawn(6)] {
        let mut world = admitted();
        world.select_target(Some(5));
        assert!(!game(&mut world, event).attack_ended);
        assert_eq!(world.target().selected, Some(5));
    }
    let mut world = admitted();
    world.select_target(Some(5));
    world.select_target(None);
    // A plain target change has its own one-second/native exception rule;
    // this fix does not invent the currently unread character/name-list gate.
    assert!(!game(&mut world, death(5)).attack_ended);
}

fn corpse_summary(id: u16, kind: SpawnKind) -> WorldEvent {
    let mut corpse = spawn(id);
    corpse.kind = kind;
    WorldEvent::Spawns(vec![corpse])
}

#[test]
fn a_corpse_that_comes_before_the_death_stops_the_attack_once() {
    for (living, dead) in [
        (SpawnKind::Npc, SpawnKind::NpcCorpse),
        (SpawnKind::Player, SpawnKind::PlayerCorpse),
    ] {
        let mut world = admitted();
        let mut victim = spawn(5);
        victim.kind = living;
        game(&mut world, WorldEvent::Spawns(vec![victim]));
        world.select_target(Some(5));
        world.attack_sent(true);
        assert!(game(&mut world, corpse_summary(5, dead)).attack_ended);
        assert_eq!(world.target().selected, None);
        assert!(!world.attack().on() && world.attack_off_waits());
        // The session's own answer and the death change nothing more.
        game(&mut world, target_changed(1, 1, 2, Some(5), false));
        assert_eq!(world.target().selected, None);
        assert!(!world.attack_off_left(), "quiet off");
        assert!(!game(&mut world, death(5)).attack_ended);
        assert!(!world.attack().on() && !world.attack_off_waits());
    }
}

#[test]
fn an_explicit_clear_a_different_target_and_a_reused_id_leave_attack_on() {
    for selected in [None, Some(6), Some(5)] {
        let mut world = admitted();
        game(&mut world, WorldEvent::Spawns(vec![spawn(6)]));
        world.select_target(Some(5));
        world.attack_sent(true);
        if selected == Some(5) {
            // A different living NPC has already taken the number.
            game(&mut world, WorldEvent::Spawns(vec![spawn(5)]));
            assert!(world.target_stale());
        } else {
            world.select_target(selected);
        }
        assert!(!game(&mut world, corpse_summary(5, SpawnKind::NpcCorpse)).attack_ended);
        assert_eq!(world.target().selected, selected);
        assert!(world.attack().on());
        assert!(!world.attack_off_waits());
    }
}

#[test]
fn a_late_death_cannot_end_a_new_attack_after_the_corpse_clear() {
    let mut world = admitted();
    world.select_target(Some(5));
    world.attack_sent(true);
    game(&mut world, corpse_summary(5, SpawnKind::NpcCorpse));
    assert!(!world.attack_off_left());
    game(&mut world, WorldEvent::Spawns(vec![spawn(6)]));
    world.select_target(Some(6));
    world.attack_sent(true);
    assert!(!game(&mut world, death(5)).attack_ended);
    assert!(world.attack().on());
    assert_eq!(world.target().selected, Some(6));
}

#[test]
fn only_a_witnessed_titanium_conversion_clears_inherited_flight() {
    use crate::outfit::FlyMode;
    for (dialect, clears) in [
        (GameDialect::Titanium, true),
        (GameDialect::EqMac, false),
        (GameDialect::Rof2, false),
    ] {
        for (kind, corpse) in [
            (SpawnKind::Player, SpawnKind::PlayerCorpse),
            (SpawnKind::Npc, SpawnKind::NpcCorpse),
            (SpawnKind::PlayerCorpse, SpawnKind::PlayerCorpse),
            (SpawnKind::NpcCorpse, SpawnKind::NpcCorpse),
            (SpawnKind::Unknown(9), SpawnKind::Unknown(9)),
        ] {
            for mode in [
                FlyMode::Off,
                FlyMode::Flying,
                FlyMode::Levitating,
                FlyMode::Water,
                FlyMode::Floating,
                FlyMode::LevitatingWhileRunning,
                FlyMode::Other(9),
            ] {
                let mut world = admitted();
                world.carry_as(dialect);
                let mut actor = spawn(5);
                actor.kind = kind;
                actor.race = 34;
                actor.gender = 2;
                actor.position.z = 40.;
                actor.appearance.fly_mode = mode;
                game(&mut world, WorldEvent::Spawns(vec![actor.clone()]));
                let incarnation = world.spawn(5).unwrap().incarnation;
                let own = world.player().cloned();
                game(&mut world, death(5));
                let drawn = world.spawn(5).unwrap();
                let expected = if clears && kind != corpse {
                    FlyMode::Off
                } else {
                    mode
                };
                assert_eq!(
                    drawn.state.appearance.fly_mode, expected,
                    "{dialect:?} {kind:?} {mode:?}"
                );
                assert_eq!(drawn.state.kind, corpse);
                assert_eq!(drawn.state.position, actor.position);
                assert_eq!(drawn.incarnation, incarnation);
                assert_eq!(world.player(), own.as_ref());
                assert_eq!(
                    actor.appearance.fly_mode, mode,
                    "received input is unchanged"
                );
            }
        }
    }
}

#[test]
fn repeated_death_keeps_a_later_corpse_flight_update_and_the_first_death_time() {
    use crate::outfit::FlyMode;
    use eq_network_game::appearance::AppearanceChange;
    for mode in [FlyMode::Off, FlyMode::Flying, FlyMode::Other(9)] {
        let mut world = admitted();
        let mut actor = spawn(5);
        actor.appearance.fly_mode = FlyMode::Flying;
        game(&mut world, WorldEvent::Spawns(vec![actor]));
        game(&mut world, death(5));
        assert_eq!(
            world.spawn(5).unwrap().state.appearance.fly_mode,
            FlyMode::Off
        );
        let fell = world.died_at(5);
        assert!(fell.is_some());
        game(
            &mut world,
            WorldEvent::Appearance {
                spawn_id: 5,
                change: AppearanceChange::FlyMode(mode),
            },
        );
        let before = world.spawn(5).unwrap().clone();
        game(&mut world, death(5));
        let after = world.spawn(5).unwrap();
        assert_eq!(after.state.appearance.fly_mode, mode);
        assert_eq!(after.state.position, before.state.position);
        assert_eq!(after.motion_report().at, before.motion_report().at);
        assert_eq!(after.incarnation, before.incarnation);
        assert_eq!(world.died_at(5), fell);
    }
}

#[test]
fn a_fresh_corpse_summary_replaces_witnessed_death_without_inheriting_its_mode() {
    use crate::outfit::FlyMode;
    let mut world = admitted();
    game(&mut world, death(5));
    let observed = world.spawn(5).unwrap().clone();
    assert!(world.died_at(5).is_some());
    let mut summary = observed.state.clone();
    summary.appearance.fly_mode = FlyMode::Flying;
    game(&mut world, WorldEvent::Spawns(vec![summary.clone()]));
    let fresh = world.spawn(5).unwrap();
    assert_ne!(fresh.incarnation, observed.incarnation);
    assert_eq!(fresh.state.appearance.fly_mode, summary.appearance.fly_mode);
    assert_eq!(world.died_at(5), None);
    game(&mut world, death(5));
    assert_eq!(
        world.spawn(5).unwrap().state.appearance.fly_mode,
        FlyMode::Flying
    );
    assert_eq!(
        world.died_at(5),
        None,
        "a duplicate is not a witnessed living death"
    );
}
