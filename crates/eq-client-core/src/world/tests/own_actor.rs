use super::*;
use crate::outfit::{Features, TextureSlot, WearChange};
use eq_network_game::appearance::{AppearanceChange, Illusion};
use std::time::Duration;

pub(super) fn place_player(world: &mut ClientWorld, position: WorldPosition) {
    game(
        world,
        WorldEvent::Position {
            spawn_id: 9,
            position,
            velocity: [1., 2., 3.],
            forward: 4.,
            turn: 0.,
        },
    );
}

fn arrive(world: &mut ClientWorld) {
    game(
        world,
        WorldEvent::Spawns(vec![SpawnState {
            kind: SpawnKind::Player,
            ..spawn(9)
        }]),
    );
}

#[test]
fn a_receipt_updates_both_places_without_a_server_placement() {
    let mut world = admitted();
    arrive(&mut world);
    place_player(&mut world, WorldPosition::default());
    for (x, refused) in [(8., None), (3., Some("refused".to_owned()))] {
        let position = WorldPosition {
            x,
            ..WorldPosition::default()
        };
        let changes = game(
            &mut world,
            WorldEvent::MotionAnswer(Admitted {
                session_id: 1,
                event: MotionAnswer::Sent {
                    created: Instant::now(),
                    position,
                    refused: refused.clone(),
                },
            }),
        );
        assert_eq!(changes.moved.unwrap().refused, refused);
        assert_eq!(changes.placed, None);
        world.tick(Instant::now(), &NoSpells);
        let own = world.spawn(9).unwrap();
        assert_eq!(world.player().unwrap().position, position);
        assert_eq!(own.state.position, position);
        assert_eq!(own.reported_position(), position);
        // Scripted chase samples an interval, death samples a clock time.
        let later = Duration::from_secs(1);
        assert_eq!(
            own.carried_since(world.generation(), later).position,
            position
        );
        assert_eq!(
            own.carried(world.generation(), Instant::now() + later),
            position
        );
        assert_eq!(own.state.velocity, [1., 2., 3.]);
        assert_eq!(own.state.forward.to_bits(), 4_f32.to_bits());
        assert_eq!(
            world.spawn(5).unwrap().state.position,
            WorldPosition::default()
        );
    }
}

#[test]
fn death_before_corpse_placement_keeps_the_last_receipt() {
    let mut world = admitted();
    arrive(&mut world);
    place_player(&mut world, WorldPosition::default());
    let created = Instant::now();
    let position = WorldPosition {
        x: 32.,
        ..WorldPosition::default()
    };
    game(
        &mut world,
        WorldEvent::MotionAnswer(Admitted {
            session_id: 1,
            event: MotionAnswer::Sent {
                created,
                position,
                refused: None,
            },
        }),
    );
    let death = WorldEvent::Death(Death {
        spawn_id: 9,
        killer_id: 5,
        corpse_id: 9,
        bind_zone_id: 0,
        killing_blow: None,
        corpse_name: None,
    });
    let died = created + Duration::from_secs(1);
    world.apply(&WorldUpdate::Game(death), died, &NoSpells);
    let corpse = world.spawn(9).unwrap();
    assert!(corpse.is_corpse());
    assert_eq!(corpse.state.position, position);
    world.apply(
        &WorldUpdate::Game(WorldEvent::BecameCorpse {
            spawn_id: 9,
            position: [40., 0., 0.],
        }),
        died + Duration::from_millis(50),
        &NoSpells,
    );
    assert_eq!(
        world.spawn(9).unwrap().state.position,
        WorldPosition { x: 40., ..position }
    );
    assert_eq!(world.player().unwrap().position, position);
}

#[test]
fn a_size_update_keeps_the_race_reported_by_each_zone_entry() {
    let mut world = admitted();
    for race in [128, 330] {
        game(
            &mut world,
            WorldEvent::Spawns(vec![SpawnState {
                kind: SpawnKind::Player,
                race,
                ..spawn(9)
            }]),
        );
        world.tick_spawns(Instant::now());
        assert_eq!(world.spawn(9).unwrap().state.race, race);
        game(
            &mut world,
            WorldEvent::Appearance {
                spawn_id: 9,
                change: AppearanceChange::Size(7.),
            },
        );
        world.tick_spawns(Instant::now());
        let own = &world.spawn(9).unwrap().state;
        assert_eq!((own.race, own.size), (race, 7.));
        assert_eq!(world.player_form(), Some((1, 0, 7.)));
    }
}

#[test]
fn the_live_spawn_joins_the_current_player_even_after_an_illusion() {
    let mut world = admitted();
    world.carry_as(crate::GameDialect::Titanium);
    let position = WorldPosition {
        y: 20.,
        ..WorldPosition::default()
    };
    place_player(&mut world, position);
    game(
        &mut world,
        WorldEvent::Appearance {
            spawn_id: 9,
            change: AppearanceChange::Illusion(Illusion {
                race: 8,
                gender: u8::MAX,
                size: 7.,
                texture: None,
                helm_texture: None,
                features: Features::default(),
            }),
        },
    );
    assert!(world.spawn(9).is_none());
    arrive(&mut world);
    game(
        &mut world,
        WorldEvent::FaceChanged {
            spawn_id: Some(9),
            features: Features {
                face: 3,
                ..Features::default()
            },
            eye_colors: None,
        },
    );
    game(
        &mut world,
        WorldEvent::WearChange(WearChange {
            spawn_id: 9,
            slot: TextureSlot::Head,
            material: 42,
            tint: None,
        }),
    );
    game(
        &mut world,
        WorldEvent::Visibility {
            spawn_id: 9,
            state: crate::vision::Invisibility::Titanium(1),
        },
    );
    for replace in [false, true] {
        if replace {
            arrive(&mut world);
        }
        world.tick_spawns(Instant::now());
        let player = world.player().unwrap();
        let own = &world.spawn(9).unwrap().state;
        assert_eq!(own.position, position);
        assert_eq!(player.race, 1);
        assert_eq!((own.race, own.gender, own.size), (8, 0, 7.));
        assert_eq!(own.appearance, player.appearance);
        assert_eq!(own.appearance.face, 3);
        assert_eq!(own.appearance.material(TextureSlot::Head), 42);
        assert_eq!(player.appearance.titanium_invisibility, Some(1));
        assert!(own.invisible);
    }
}

#[cfg(debug_assertions)]
#[test]
#[should_panic(expected = "own position")]
fn a_tick_catches_a_one_sided_write() {
    let mut world = admitted();
    arrive(&mut world);
    world.player.as_mut().unwrap().position.x = 10.;
    world.tick(Instant::now(), &NoSpells);
}

#[cfg(debug_assertions)]
#[test]
#[should_panic(expected = "own velocity")]
fn a_spawn_tick_catches_motion_drift() {
    let mut world = admitted();
    arrive(&mut world);
    world.zone.spawns.get_mut(&9).unwrap().state.velocity[0] = 1.;
    world.tick_spawns(Instant::now());
}
