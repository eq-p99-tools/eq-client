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
    let request = match step.command {
        StepCommand::Move(request) | StepCommand::Swim { request, .. } => request,
        _ => panic!("unexpected movement"),
    };
    assert_eq!(request.mode, MovementMode::Swim);
    assert!(!request.asked);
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
    let mut rig = Rig::new(
        24,
        &[
            "--policy",
            "heuristic",
            "--eq-dir",
            "fixture",
            "--goal",
            "idle",
        ],
    );
    let mut cache = zone::cache::tests::deep_water();
    admit_with(&mut rig, &[Capability::Swimming], |player, _| {
        player.position.z = -10.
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
    for _ in 0..12 {
        frame(&mut rig, &mut cache);
        if rig.host.motion.test_controls().waiting() {
            let (stamp, drift) = step(&rig);
            if drift.position.z < -10. {
                rig.host.until = Some(rig.now);
                return (rig, cache, stamp, drift.position);
            }
            answer(&mut rig, stamp, drift.position, None);
        }
    }
    panic!("expected an unsteered dive");
}

#[test]
fn camp_waits_for_drift_then_its_stationary_receipt_and_leaves_once() {
    let (mut rig, mut cache, drift, position) = sinking();
    frame(&mut rig, &mut cache);
    assert!(rig.sent.try_recv().is_err());
    answer(&mut rig, drift, position, None);
    frame(&mut rig, &mut cache);
    let (stop, request) = step(&rig);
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
