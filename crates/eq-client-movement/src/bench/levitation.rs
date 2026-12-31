use super::{Bench, PLAYER, floor, moved};
use crate::AirborneController;
use eq_client_core::{
    WorldEvent,
    movement::{CollisionWorld, keys::Act},
    outfit::FlyMode,
};
use eq_network_game::appearance::AppearanceChange;
use glam::Vec3;
use std::time::Duration;

mod routes;

fn run(bench: &mut Bench, frames: usize) {
    for _ in 0..frames {
        for request in bench
            .frame(Duration::from_millis(50))
            .into_iter()
            .filter_map(moved)
        {
            bench.accept(&request);
        }
    }
}

#[test]
fn own_levitation_settles_without_gravity_damage_and_expires_into_an_ordinary_fall() {
    let mut bench = Bench::new(CollisionWorld::new(floor(0.)).unwrap(), Vec3::Y * 36.7, 0.);
    bench.controls.vertical.airborne = Some(AirborneController::default());
    let appearance = |mode| WorldEvent::Appearance {
        spawn_id: PLAYER,
        change: AppearanceChange::FlyMode(mode),
    };
    bench.news([appearance(FlyMode::Levitating)]);
    run(&mut bench, 20);
    let settling = bench.origin();
    assert!((30.0..36.7).contains(&settling.y), "{settling:?}");
    bench.hold(&[Act::Forward]);
    run(&mut bench, 20);
    let steered = bench.origin();
    assert!(steered.with_y(0.0).distance(settling.with_y(0.0)) > 1.0);
    bench.release();
    assert!(bench.controls.vertical.unreported.is_none());
    bench.news([appearance(FlyMode::Off)]);
    run(&mut bench, 40);
    assert!(
        (bench.origin().y - 3.0).abs() < 0.01,
        "{:?}",
        bench.origin()
    );
}

#[test]
fn received_flight_holds_the_corrected_height_until_the_server_clears_it() {
    let mut bench = Bench::new(CollisionWorld::new(floor(0.)).unwrap(), Vec3::Y * 3., 0.);
    bench.controls.vertical.airborne = Some(AirborneController::default());
    let appearance = |mode| WorldEvent::Appearance {
        spawn_id: PLAYER,
        change: AppearanceChange::FlyMode(mode),
    };
    let mut position = bench.online.world.player().unwrap().position;
    position.z = 120.;
    bench.news([
        appearance(FlyMode::Flying),
        WorldEvent::Position {
            spawn_id: PLAYER,
            position,
            velocity: [0.; 3],
            forward: 0.,
            turn: 0.,
        },
    ]);
    run(&mut bench, 40);
    let held = bench.origin();
    assert!((held.y - 120.).abs() < 0.01, "idle flight {held:?}");
    bench.hold(&[Act::Forward]);
    run(&mut bench, 15);
    bench.release();
    let steered = bench.origin();
    assert!((steered.y - held.y).abs() < 0.01, "{steered:?}");
    assert!(steered.distance(held) > 1.);
    assert!(!bench.controls.choices.movement_options.fly);
    assert!(bench.controls.vertical.unreported.is_none());

    bench.news([appearance(FlyMode::Off)]);
    run(&mut bench, 20);
    assert!(bench.origin().y < 110.);
}

#[test]
fn another_players_flight_does_not_suspend_our_fall() {
    let mut bench = Bench::new(CollisionWorld::new(floor(0.)).unwrap(), Vec3::Y * 60., 0.);
    bench.controls.vertical.airborne = Some(AirborneController::default());
    bench.news([WorldEvent::Appearance {
        spawn_id: PLAYER + 1,
        change: AppearanceChange::FlyMode(FlyMode::Flying),
    }]);
    run(&mut bench, 20);
    assert!(bench.origin().y < 50.);
}

struct Levitate;

impl eq_client_core::world::SpellCatalog for Levitate {
    fn timing(&self, _: u32) -> Option<eq_client_core::world::SpellTiming> {
        None
    }
    fn instant_effect(&self, _: u32) -> bool {
        false
    }
    fn feigns(&self, _: u32) -> bool {
        false
    }
    fn effect_ids(&self, spell: u32) -> Option<[u32; 12]> {
        (spell == 261).then_some([57; 12])
    }
}

fn suspended(mode: FlyMode, height: f32, ground: CollisionWorld) -> Bench {
    let mut bench = super::rest::human(ground, height);
    bench.controls.granted.speed = Some(29.87);
    bench.controls.granted.strafe_speed = Some(27.0);
    bench.controls.granted.backward_speed = Some(12.0);
    suspend(&mut bench, mode);
    bench
}

fn suspend(bench: &mut Bench, mode: FlyMode) {
    if mode == FlyMode::Off {
        bench.spells = Some(&Levitate);
        bench.news([WorldEvent::SpellEffect(eq_client_core::SpellEffect {
            caster_id: 99,
            target_id: PLAYER,
            spell_id: 261,
            caster_level: 55,
            effect_flag: 4,
            spell_level: 1,
            instrument_modifier: 10,
            push: None,
        })]);
    } else {
        bench.news([WorldEvent::Appearance {
            spawn_id: PLAYER,
            change: AppearanceChange::FlyMode(mode),
        }]);
    }
    assert!(crate::levitation::active(
        bench.client,
        &bench.online.world,
        bench.spells
    ));
}

#[test]
fn suspension_keeps_the_granted_pace_on_ground_over_a_drop_and_in_the_air() {
    for mode in [FlyMode::Off, FlyMode::Levitating, FlyMode::Flying] {
        for height in [0.0, 2.25, 21.0, 74.0] {
            for (act, speed) in [
                (Act::Forward, 29.87),
                (Act::Back, 12.0),
                (Act::StrafeLeft, 27.0),
                (Act::StrafeRight, 27.0),
            ] {
                let mut ground = floor(-8.0).to_vec();
                ground.extend(floor(0.0).map(|face| face.map(|[x, y, z]| [x * 0.01, y, z * 0.01])));
                let mut bench = suspended(mode, height, CollisionWorld::new(ground).unwrap());
                run(&mut bench, 6);
                let start = bench.origin();
                bench.hold(&[act]);
                run(&mut bench, 100);
                let distance = (bench.origin() - start).with_y(0.0).length();
                assert!(
                    (distance - speed * 5.0).abs() < 0.2,
                    "{mode:?} {height} {act:?} {distance}"
                );
            }
        }
    }
}

#[test]
fn routed_forward_can_cross_a_safe_floor_while_suspended() {
    for mode in [FlyMode::Off, FlyMode::Levitating, FlyMode::Flying] {
        let mut bench = suspended(mode, 2.25, CollisionWorld::new(floor(0.0)).unwrap());
        run(&mut bench, 6);
        let start = bench.origin();
        bench.script.active = true;
        bench.script.acts = crate::ActSet::of(&[Act::Forward]);
        bench.script.walk = super::ScriptWalk::Routed;
        bench.script.drops = Some((std::sync::Arc::default(), false));
        run(&mut bench, 40);
        let delta = bench.origin() - start;
        assert!(
            (delta.x - 59.74).abs() < 0.2 && delta.y.abs() < 0.01,
            "{mode:?} {delta:?}"
        );
        let accepted = bench.origin();
        let next = bench.frames_to_move(Duration::from_millis(33), 10);
        bench.refuse(&next, "test");
        assert_eq!(bench.origin(), accepted);
        bench.script.acts = crate::ActSet::of(&[]);
        run(&mut bench, 10);
        let stopped = bench.origin();
        run(&mut bench, 10);
        assert_eq!(bench.origin(), stopped);
    }
}

#[test]
fn one_hanging_at_rest_is_told_why_no_step_may_be_taken() {
    // High over the ground, or over ground that is near.
    for (depth, told) in [(74.0, true), (14.0, false)] {
        let world = CollisionWorld::new(floor(-depth)).unwrap();
        let mut bench = suspended(FlyMode::Flying, 0.0, world);
        run(&mut bench, 6);
        // Off the ground since some step, as after a ledge.
        let feet = bench.origin().y - 3.0;
        let airborne = bench.controls.vertical.airborne.as_mut().unwrap();
        airborne.carry_from_water(0.0, Vec3::ZERO, feet);
        let start = bench.origin();
        bench.script.active = true;
        bench.script.acts = crate::ActSet::of(&[Act::Forward]);
        bench.script.walk = super::ScriptWalk::Routed;
        bench.script.drops = Some((std::sync::Arc::default(), false));
        run(&mut bench, 6);
        let refused = bench.controls.sample.script_drop_refused.as_ref();
        assert_eq!(
            refused.map(|(.., why)| *why),
            told.then_some(crate::drops::TOO_HIGH)
        );
        assert_eq!(bench.origin() == start, told);
    }
}
