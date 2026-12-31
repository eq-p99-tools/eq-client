//! A quiet swimmer has no steering, but sinks between movement receipts.
use super::*;
use eq_client_core::{
    MovementMode, MovementRequest,
    movement::{SwimCalibration, water},
};

fn frame(rig: &mut Rig, cache: &mut ZoneCache) {
    rig.now += Duration::from_millis(50);
    rig.host.motion.test_clock(rig.now);
    rig.host.prepare(Some(cache), rig.now, &mut rig.output);
    rig.host.advance(rig.now);
}

fn step(rig: &Rig) -> (Stamp, MovementRequest) {
    let command = rig.sent.try_iter().find(|command| {
        !matches!(command, ClientCommand::Motion(m) if matches!(m.command, MotionCommand::ClimbReach { .. }))
    }).expect("missing swim sample");
    let ClientCommand::Step(step) = command else {
        panic!("expected a step, got {command:?}");
    };
    let (StepCommand::Move(request) | StepCommand::Swim { request, .. }) = step.command else {
        panic!("unexpected movement");
    };
    assert_eq!(request.mode, MovementMode::Swim);
    (step.stamp, request)
}

fn answer(rig: &mut Rig, stamp: Stamp, position: WorldPosition, refused: Option<String>) {
    rig.receive(ClientEvent::World(motion(MotionAnswer::Sent {
        created: stamp.created,
        position,
        refused,
    })));
}

fn sinking() -> (Rig, ZoneCache, Stamp, WorldPosition) {
    sinking_at(-1.)
}

fn swimmer(z: f32, goal: &str) -> (Rig, ZoneCache) {
    let mut rig = Rig::new(
        24,
        &[
            "--policy",
            "heuristic",
            "--eq-dir",
            "fixture",
            "--goal",
            goal,
        ],
    );
    let mut cache = zone::cache::tests::deep_water();
    admit_with(&mut rig, &[Capability::Swimming], |player, _| {
        player.position.z = z;
    });
    rig.host.prepare(Some(&mut cache), rig.now, &mut rig.output);
    rig.host.advance(rig.now);
    grant_motion(
        &mut rig,
        true,
        22.,
        Some(SwimCalibration {
            forward: 1.7,
            walk: 1.46,
            strafe: 0.7,
            backward: 0.0,
            set: water::LIQUID_5,
            slower: water::LIQUID_6_TO_8,
        }),
    );
    (rig, cache)
}

fn sinking_at(z: f32) -> (Rig, ZoneCache, Stamp, WorldPosition) {
    let (mut rig, mut cache) = swimmer(z, "idle");
    for _ in 0..12 {
        frame(&mut rig, &mut cache);
        if rig.host.motion.test_controls().waiting() {
            let (stamp, drift) = step(&rig);
            assert!(!drift.asked);
            if drift.position.z < z {
                rig.host.until = Some(rig.now);
                return (rig, cache, stamp, drift.position);
            }
            answer(&mut rig, stamp, drift.position, None);
        }
    }
    panic!("expected an unsteered dive");
}

#[test]
fn in_water_sitting_depends_on_swimming_not_wet_feet() {
    use eq_client_agent::{CombatRequest, PostureChoice};
    for (z, can_sit) in [(3., true), (-1., false)] {
        let mut rig = Rig::new(24, &["--policy", "heuristic", "--eq-dir", "fixture"]);
        let mut cache = zone::cache::tests::deep_water();
        admit_with(&mut rig, &[Capability::Swimming], |player, _| {
            player.position.z = z;
        });
        rig.host.prepare(Some(&mut cache), rig.now, &mut rig.output);
        let ctx = rig.host.commands(rig.now).unwrap();
        assert!(ctx.in_liquid);
        let result = ctx.command(&rig.host.world, CombatRequest::Posture(PostureChoice::Sit));
        assert_eq!(result.is_ok(), can_sit, "{result:?}");
    }
}

#[test]
fn an_arrived_swimmer_comes_up_for_air_instead_of_sinking() {
    // Within the radius the policy asks for no motion.
    let (mut rig, mut cache) = swimmer(-1., "move-to:0,0,-10,30");
    rig.host.duration = Duration::from_secs(90);
    let (mut lowest, mut highest) = (-1.0_f32, -1.0_f32);
    for _ in 0..600 {
        frame(&mut rig, &mut cache);
        if rig.host.motion.test_controls().waiting() {
            let (stamp, request) = step(&rig);
            lowest = lowest.min(request.position.z);
            highest = highest.max(request.position.z);
            answer(&mut rig, stamp, request.position, None);
        }
    }
    // Thirty seconds of sinking end about 18 units down.
    assert!(lowest > -6., "sank to {lowest}");
    assert!(highest > -1., "never came up: {highest}");
    // Keeping afloat must not get in the way of the stop before camp.
    rig.host.until = Some(rig.now);
    for _ in 0..200 {
        frame(&mut rig, &mut cache);
        if rig.host.phase == CampPhase::Preparing {
            check_camp(&rig.sent);
            return;
        }
        if rig.host.motion.test_controls().waiting() {
            let (stamp, request) = step(&rig);
            answer(&mut rig, stamp, request.position, None);
        }
    }
    panic!("never camped");
}

#[test]
fn a_submerged_swimmer_surfaces_before_camping() {
    let (mut rig, mut cache, drift, mut position) = sinking_at(-10.);
    answer(&mut rig, drift, position, None);
    for _ in 0..200 {
        frame(&mut rig, &mut cache);
        if rig.host.phase == CampPhase::Preparing {
            assert!(position.z > -5., "{position:?}");
            check_camp(&rig.sent);
            return;
        }
        if rig.host.motion.test_controls().waiting() {
            let (stamp, request) = step(&rig);
            assert!(
                request.position.z > position.z || position.z > -5.,
                "{request:?} {:?}",
                rig.host.air.probe()
            );
            position = request.position;
            answer(&mut rig, stamp, position, None);
        }
    }
    panic!("never camped at {position:?}");
}

#[test]
fn a_swimmer_who_cannot_rise_still_stops_and_camps() {
    let (mut rig, mut cache, drift, position) = sinking_at(-10.);
    answer(&mut rig, drift, position, None);
    let mut rose = false;
    for _ in 0..150 {
        frame(&mut rig, &mut cache);
        if rig.host.phase == CampPhase::Preparing {
            assert!(rose);
            check_camp(&rig.sent);
            return;
        }
        if rig.host.motion.test_controls().waiting() {
            let (stamp, request) = step(&rig);
            rose |= request.position.z > position.z;
            // The accepted position stays below an obstruction.
            answer(&mut rig, stamp, position, None);
        }
    }
    panic!("camp never followed the blocked ascent");
}

#[test]
fn camp_waits_for_drift_then_its_stationary_receipt_and_leaves_once() {
    let (mut rig, mut cache, drift, position) = sinking();
    frame(&mut rig, &mut cache);
    assert!(rig.sent.try_recv().is_err());
    answer(&mut rig, drift, position, None);
    frame(&mut rig, &mut cache);
    let (stop, request) = step(&rig);
    assert!(!request.asked);
    assert_eq!(request.position, position);
    assert!(stop.created > drift.created);
    frame(&mut rig, &mut cache);
    assert!(rig.sent.try_recv().is_err());
    answer(&mut rig, stop, position, None);
    frame(&mut rig, &mut cache);
    check_camp(&rig.sent);
    for status in [
        CampStatus::Preparing,
        CampStatus::LoggingOut,
        CampStatus::Camped,
    ] {
        frame(&mut rig, &mut cache);
        rig.receive(ClientEvent::World(WorldEvent::Camp(status)));
    }
    assert_eq!(rig.host.outcome(), Ok(()));
    assert!(rig.sent.try_recv().is_err());
}

#[test]
fn a_missing_swim_receipt_times_out_as_movement() {
    let (mut rig, mut cache, _, _) = sinking();
    frame(&mut rig, &mut cache);
    rig.tick(SHUTDOWN_LIMIT.as_secs());
    assert_eq!(
        rig.host.outcome(),
        Err("movement did not stop before camp deadline")
    );
    assert!(rig.sent.try_recv().is_err());
}

#[test]
fn a_refused_swim_stop_gets_a_fresh_attempt_before_camping() {
    let (mut rig, mut cache, drift, position) = sinking();
    answer(&mut rig, drift, position, None);
    frame(&mut rig, &mut cache);
    let (first, _) = step(&rig);
    answer(&mut rig, first, position, Some("refused".into()));
    frame(&mut rig, &mut cache);
    let (second, retry) = step(&rig);
    assert!(second.created > first.created);
    assert_eq!(retry.position, position);
    assert!(rig.sent.try_recv().is_err());
    answer(&mut rig, second, position, None);
    frame(&mut rig, &mut cache);
    check_camp(&rig.sent);
    assert!(rig.sent.try_recv().is_err());
}

#[test]
fn three_refused_swim_stops_never_submit_camp() {
    let (mut rig, mut cache, drift, position) = sinking();
    answer(&mut rig, drift, position, None);
    for _ in 0..3 {
        frame(&mut rig, &mut cache);
        let (stop, _) = step(&rig);
        answer(&mut rig, stop, position, Some("refused".into()));
    }
    frame(&mut rig, &mut cache);
    assert_eq!(
        rig.host.outcome(),
        Err("three swim stops refused before camp")
    );
    assert!(rig.sent.try_recv().is_err());
}

#[test]
fn an_attacked_swimmer_still_defends_instead_of_camping() {
    let (mut rig, mut cache, drift, position) = sinking();
    answer(&mut rig, drift, position, None);
    rig.receive(ClientEvent::World(WorldEvent::Damage(Damage {
        source_id: 42,
        target_id: 9,
        kind: 4,
        spell_id: None,
        outcome: DamageOutcome::Hit(1),
        push: None,
    })));
    frame(&mut rig, &mut cache);
    assert!(rig.host.defending());
    assert!(
        rig.sent
            .try_iter()
            .all(|c| !matches!(c, ClientCommand::Leave(_)))
    );
}
