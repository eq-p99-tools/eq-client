//! Drive the host with its actual body query and a delayed route worker.
use super::*;
use eq_client_agent::AgentMovement;
use eq_client_movement::{driver::GuidanceFailure, fixtures::HeldRoutes};
use std::sync::Arc;

fn navigate(rig: &mut Rig) {
    let row = rig.host.decide(rig.now, None, &mut rig.output).unwrap();
    let locomotion = LocomotionIntent::NavigateTo {
        x: 0.,
        y: 20.,
        z: 0.,
        stop_radius: 1.,
    };
    let reply = AgentActionReply {
        agent_id: row.agent_id,
        session_id: row.session_id,
        control_epoch: row.control_epoch,
        tick_id: row.tick_id,
        policy_version: 1,
        intent: AgentIntent {
            locomotion: locomotion.clone(),
            ..AgentIntent::default()
        },
    };
    assert!(rig.host.apply_reply(rig.now, reply, &mut rig.output));
    assert_eq!(
        rig.host.controller.as_mut().unwrap().motion(rig.now),
        &locomotion
    );
}

#[test]
fn a_slow_frame_releases_steering_but_keeps_the_windowless_search() {
    for enclosed in [false, true] {
        let jobs = Arc::new(HeldRoutes::default());
        let mut rig = Rig::new(
            32,
            &["--policy", "ipc://127.0.0.1:5000", "--eq-dir", "fixture"],
        );
        let mut cache = zone::cache::tests::route_zone(enclosed);
        admitted(&mut rig);
        rig.host.prepare(Some(&mut cache), rig.now, &mut rig.output);
        acknowledge_speed(&mut rig, true);
        *rig.host.motion.test_driver() = AgentMovement::with_background(jobs.clone());
        let start = rig.now;
        for ms in [50, 100, 310, 570, 600] {
            rig.now = start + Duration::from_millis(ms);
            rig.host.motion.test_clock(rig.now);
            rig.host.prepare(Some(&mut cache), rig.now, &mut rig.output);
            if ms == 50 || ms == 310 {
                navigate(&mut rig);
            }
            rig.host.advance(rig.now);
            let driver = rig.host.motion.test_driver();
            assert!(driver.searching() && !driver.blocked());
            assert!(driver.failure().is_none());
        }
        assert_eq!(
            rig.host.controller.as_mut().unwrap().motion(rig.now),
            &LocomotionIntent::Idle
        );
        assert_eq!(jobs.run(), 1);
        // A failed grounded route may retry with fall edges.
        for ms in [620, 670, 720] {
            rig.now = start + Duration::from_millis(ms);
            rig.host.motion.test_clock(rig.now);
            rig.host.prepare(Some(&mut cache), rig.now, &mut rig.output);
            if ms == 620 {
                navigate(&mut rig);
            }
            rig.host.advance(rig.now);
            let driver = rig.host.motion.test_driver();
            if !enclosed {
                assert!(!driver.searching() && !driver.blocked());
                assert!(driver.failure().is_none());
                assert_eq!(jobs.run(), 0);
                break;
            }
            if driver.blocked() {
                assert!(
                    matches!(driver.failure(), Some(GuidanceFailure::Route(reason)) if !reason.is_empty())
                );
                // The host already consumed this slot's warning.
                assert!(driver.warning(rig.now).is_none());
                break;
            }
            jobs.run();
        }
        assert_eq!(rig.host.motion.test_driver().blocked(), enclosed);
    }
}

/// A flat floor with a three-sided trunk that leans over the walker's way.
/// The walking capsule slides past it. The body that takes the steps catches
/// under the lean.
fn leaning_trunk() -> Vec<[[f32; 3]; 3]> {
    let mut faces =
        eq_client_movement::fixtures::solid_box([-60., -3., -60.].into(), [60., 0., 60.].into());
    let ring = |x: f32, y: f32, radius: f32| {
        [60., 180., 300_f32].map(|turn| {
            let (sin, cos) = turn.to_radians().sin_cos();
            [x + radius * cos, y, radius * sin]
        })
    };
    let (foot, top) = (ring(14., 0., 3.4), ring(8., 24., 1.5));
    for side in 0..3 {
        let next = (side + 1) % 3;
        faces.push([foot[side], top[side], foot[next]]);
        faces.push([top[side], top[next], foot[next]]);
    }
    faces
}

#[test]
fn a_chaser_walks_round_a_leaning_trunk() {
    for aside in [-2., -1., 0., 1., 2.] {
        let mut rig = Rig::new(
            32,
            &["--policy", "ipc://127.0.0.1:5000", "--eq-dir", "fixture"],
        );
        let mut cache = zone::cache::tests::meshed_zone(leaning_trunk());
        admit_fight(&mut rig, 0, |me, enemy| {
            (me.position.x, enemy.position.x) = (aside, aside);
            enemy.position.y = 40.;
        });
        rig.host.prepare(Some(&mut cache), rig.now, &mut rig.output);
        acknowledge_speed_at(&mut rig, true, 44.);
        let jobs = Arc::new(HeldRoutes::default());
        *rig.host.motion.test_driver() = AgentMovement::with_background(jobs.clone());
        let revision = rig.host.world.spawn(42).unwrap().revision;
        let mut gap = f32::MAX;
        for _ in 0..200 {
            rig.now += Duration::from_millis(50);
            let now = rig.now;
            rig.host.motion.test_clock(now);
            rig.host.prepare(Some(&mut cache), now, &mut rig.output);
            if let Some(row) = rig.host.decide(now, None, &mut rig.output) {
                let reply = AgentActionReply {
                    agent_id: row.agent_id,
                    session_id: row.session_id,
                    control_epoch: row.control_epoch,
                    tick_id: row.tick_id,
                    policy_version: 1,
                    intent: AgentIntent {
                        locomotion: LocomotionIntent::StickTarget {
                            spawn_id: 42,
                            revision,
                            desired_range: 8.,
                            behind: false,
                        },
                        ..AgentIntent::default()
                    },
                };
                assert!(rig.host.apply_reply(now, reply, &mut rig.output));
            }
            rig.host.advance(now);
            let sent: Vec<_> = rig.sent.try_iter().collect();
            for command in sent {
                let ClientCommand::Step(step) = command else {
                    continue;
                };
                let (StepCommand::Ground { request, .. } | StepCommand::Move(request)) =
                    step.command
                else {
                    continue;
                };
                rig.receive(ClientEvent::World(motion(MotionAnswer::Sent {
                    created: step.stamp.created,
                    position: request.position,
                    refused: None,
                })));
            }
            let at = rig.host.world.player().unwrap().position;
            gap = (at.x - aside).hypot(at.y - 40.);
            if gap <= 8.5 {
                break;
            }
            jobs.run();
        }
        assert!(
            gap <= 8.5,
            "{aside} aside, stopped {gap} away at {:?}",
            rig.host.world.player().unwrap().position
        );
    }
}
