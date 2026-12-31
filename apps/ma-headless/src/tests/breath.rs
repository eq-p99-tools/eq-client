//! Exercise the host's normal frame and outbox with an admitted swimmer.
use super::*;
use eq_client_core::{
    BaseAttributes, Buff, ItemHitPoints,
    alternate_advancement::{AdvancementAnswer, Update},
    hazards::{HazardAnswer, HazardCommand, LiquidHazard, TitaniumEnvironment},
    inventory::InventoryUpdate,
    stamp::Admitted,
};
use zone::cache::tests::{entry, ready_zone};

fn swimmer(reports: bool, buff: Option<u32>) -> Rig {
    swimmer_with(Rig::new(32, &[]), reports, buff)
}

fn swimmer_with(mut rig: Rig, reports: bool, buff: Option<u32>) -> Rig {
    rig.host.motion.spells = spells::Spells::test_spells(&[&[
        (16, "7"),
        (17, "10"),
        (20, "1"),
        (70, "100"),
        (83, "1"),
        (86, "14"),
    ]]);
    for mut update in entry() {
        if let WorldUpdate::Game(WorldEvent::Entered {
            capabilities,
            player,
            ..
        }) = &mut update
        {
            capabilities.extend([
                Capability::Inventory,
                Capability::Moving,
                Capability::Swimming,
                Capability::EnvironmentalDamage,
            ]);
            if reports {
                capabilities.push(Capability::Drowning);
            }
            player.position.z = -10.;
            player.base_attributes = Some(BaseAttributes {
                stamina: 40,
                ..BaseAttributes::default()
            });
            player.titanium_environment = Some(TitaniumEnvironment {
                zone_id: 4,
                base_fire_resistance: 25,
                base_cold_resistance: 25,
                base_magic_resistance: 25,
                base_disease_resistance: 15,
                base_poison_resistance: 15,
                base_armor_class: 0,
                base_attack: 0,
                has_alternate_advancement: false,
            });
        }
        rig.host.apply(&update, rig.now, &mut rig.output);
    }
    let buffs = buff.map(|spell_id| Buff {
        spell_id,
        caster_level: 28,
        effect_type: 2,
        bard_modifier: 10,
        duration_ticks: 100,
        counters: 0,
        caster_id: 9,
    });
    for event in [
        WorldEvent::Inventory(InventoryUpdate::Snapshot(vec![])),
        WorldEvent::AdvancementAnswer(Admitted {
            session_id: 7,
            event: AdvancementAnswer::Updated {
                updates: vec![Update::Selections(Some(vec![]))],
            },
        }),
        WorldEvent::BuffSnapshot(vec![buffs]),
        WorldEvent::HitPoints {
            spawn_id: 9,
            current: 80,
            maximum: 80,
            items: ItemHitPoints::LeftOutOfCurrent,
        },
        WorldEvent::HazardAnswer(Admitted {
            session_id: 7,
            event: HazardAnswer::LiquidRevision { revision: 19 },
        }),
    ] {
        rig.receive(ClientEvent::World(event));
    }
    rig
}

fn frame(rig: &mut Rig, cache: &mut ZoneCache, tick: u64) -> Instant {
    let now = rig.now + Duration::from_millis(tick * 1_001);
    rig.host.prepare(Some(cache), now, &mut rig.output);
    assert!(!rig.host.done());
    now
}

#[test]
fn crossings_use_remaining_air_even_when_a_surface_hop_hides_the_gauge() {
    use eq_client_core::movement::{SwimCalibration, water};
    let budget = |rig: &Rig| {
        rig.host
            .motion
            .swim_distance(&rig.host.world, &rig.host.air)
    };
    let mut cache = ready_zone();
    for buff in [None, Some(73), Some(74)] {
        let mut rig = swimmer(true, buff);
        frame(&mut rig, &mut cache, 0);
        assert_eq!(budget(&rig), None);
        rig.host.motion.test_controls().granted.swim = Some(SwimCalibration {
            forward: 1.7,
            walk: 1.46,
            strafe: 0.7,
            backward: 0.,
            set: water::LIQUID_5,
            slower: water::LIQUID_6_TO_8,
        });
        if buff.is_some() {
            assert_eq!(budget(&rig), (buff == Some(73)).then_some(f32::MAX));
            continue;
        }
        let speed =
            eq_client_movement::breath::swim_speed(rig.host.motion.test_controls()).unwrap();
        assert_eq!(budget(&rig), Some(5. * speed));
        for tick in 1..=10 {
            frame(&mut rig, &mut cache, tick);
            let left = 10 - u16::try_from(tick).unwrap();
            assert_eq!(
                budget(&rig),
                (left > 0).then_some(f32::from(left) * speed * 0.5)
            );
        }
        rig.receive(ClientEvent::World(WorldEvent::Position {
            spawn_id: 9,
            position: WorldPosition {
                z: -1.,
                ..WorldPosition::default()
            },
            velocity: [0.; 3],
            forward: 0.,
            turn: 0.,
        }));
        frame(&mut rig, &mut cache, 10);
        assert!(rig.host.air.air().is_none());
        assert_eq!(budget(&rig), None);
        frame(&mut rig, &mut cache, 11);
        assert_eq!(budget(&rig), Some(5. * speed));
    }
}

#[test]
fn a_submerged_host_reports_once_after_ten_ticks_without_changing_hp() {
    let mut rig = swimmer(true, None);
    let mut cache = ready_zone();
    for tick in 0..=10 {
        frame(&mut rig, &mut cache, tick);
    }
    assert!(rig.sent.try_recv().is_err());
    let now = frame(&mut rig, &mut cache, 11);
    let ClientCommand::Hazard(sent) = rig.sent.try_recv().expect("missing drowning report") else {
        panic!("expected hazard");
    };
    assert_eq!(sent.stamp.session_id, 7);
    let HazardCommand::Liquid {
        hazard,
        amount,
        observation,
    } = sent.command
    else {
        panic!("expected liquid hazard");
    };
    assert_eq!((hazard, amount), (LiquidHazard::Drowning, 10));
    assert_eq!(observation.revision, 19);
    assert_eq!(
        observation.position,
        rig.host.world.player().unwrap().position
    );
    assert_eq!(observation.sampled_at, now);
    assert_eq!(rig.host.world.vitals().reported_hp.unwrap().current, 80);
    frame(&mut rig, &mut cache, 11);
    assert!(rig.sent.try_recv().is_err());
}

#[test]
fn breathing_effect_unknown_spell_and_server_damage_all_withhold_reports() {
    use eq_client_core::breath::Sample;
    use eq_client_movement::breath::Unavailable;
    for (reports, buff) in [(true, Some(73)), (true, Some(74)), (false, None)] {
        let mut rig = swimmer(reports, buff);
        let mut cache = ready_zone();
        for tick in 0..=14 {
            frame(&mut rig, &mut cache, tick);
        }
        let (_, probe) = rig.host.air.probe().unwrap();
        match buff {
            Some(73) => assert_eq!(probe, Ok(Sample::CanBreathe)),
            Some(_) => assert_eq!(probe, Err(Unavailable::Effects)),
            None => assert_eq!(rig.host.air.air().unwrap().remaining, 0),
        }
        assert!(rig.sent.try_recv().is_err());
    }
}

#[test]
fn a_head_in_air_with_feet_still_wet_refills_the_reserve() {
    let mut rig = swimmer(true, None);
    let mut cache = ready_zone();
    for tick in 0..=10 {
        frame(&mut rig, &mut cache, tick);
    }
    assert_eq!(rig.host.air.air().unwrap().remaining, 0);
    for (z, tick) in [(-1., 11), (-10., 13)] {
        rig.receive(ClientEvent::World(WorldEvent::Position {
            spawn_id: 9,
            position: WorldPosition {
                z,
                ..WorldPosition::default()
            },
            velocity: [0.; 3],
            forward: 0.,
            turn: 0.,
        }));
        frame(&mut rig, &mut cache, tick);
        frame(&mut rig, &mut cache, tick + 1);
    }
    assert_eq!(rig.host.air.air().unwrap().remaining, 9);
    assert!(rig.sent.try_recv().is_err());
}

#[test]
fn drowning_during_the_countdown_is_not_an_attacker() {
    use eq_client_core::{
        CampEnd, PostureState,
        combat::{Damage, DamageOutcome},
    };

    let slot = Rig::new(
        32,
        &[
            "--policy",
            "heuristic",
            "--eq-dir",
            "fixture",
            "--goal",
            "idle",
        ],
    );
    let mut rig = swimmer_with(slot, true, None);
    let mut cache = ready_zone();
    rig.host.until = Some(rig.now);
    frame(&mut rig, &mut cache, 0);
    check_camp(&rig.sent);
    rig.receive(ClientEvent::World(WorldEvent::Camp(CampStatus::Preparing)));
    for tick in 1..=11 {
        frame(&mut rig, &mut cache, tick);
    }
    assert!(matches!(rig.sent.try_recv(), Ok(ClientCommand::Hazard(_))));
    rig.now += Duration::from_millis(11_011);
    for event in [
        WorldEvent::Damage(Damage {
            source_id: 0,
            target_id: 9,
            kind: 251,
            spell_id: None,
            outcome: DamageOutcome::Hit(10),
            push: None,
        }),
        WorldEvent::Posture {
            spawn_id: 9,
            posture: PostureState::Standing,
        },
        WorldEvent::Camp(CampStatus::Abandoned { by: CampEnd::Other }),
    ] {
        rig.receive(ClientEvent::World(event));
    }
    frame(&mut rig, &mut cache, 0);
    assert!(!rig.host.under_attack(rig.now));
    assert!(!rig.host.defending());
    assert!(rig.sent.try_recv().is_err());
}
