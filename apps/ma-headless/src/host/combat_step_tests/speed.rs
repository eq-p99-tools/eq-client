//! A policy sees the character once in two frames. The speed it reads has to
//! fit the way between the two places it reads, however late the session
//! answers a step.
use super::*;

#[test]
fn a_stationary_fighter_does_not_inherit_a_stalled_walk() {
    let mut rig = Rig::new(
        16,
        &["--policy", "ipc://127.0.0.1:5000", "--eq-dir", "fixture"],
    );
    let mut cache = ready_zone();
    admitted(&mut rig);
    rig.host.prepare(Some(&mut cache), rig.now, &mut rig.output);
    acknowledge_speed(&mut rig, true);
    for _ in 0..2 {
        rig.host.motion.test_controls().sample.recent.record(
            rig.now,
            glam::Vec3::X,
            glam::Vec3::ZERO,
        );
        rig.now += Duration::from_millis(50);
    }
    rig.host.motion.test_clock(rig.now);
    rig.host.prepare(Some(&mut cache), rig.now, &mut rig.output);
    let step = rig.host.decide(rig.now, None, &mut rig.output).unwrap();
    assert!(step.obs.target.as_ref().unwrap().combat.is_hitting_me);
    assert!(!step.obs.self_state.status.stuck);
}

/// Walk for `walking` decisions, then stand. Returns each decision's place
/// and speed. With `late`, the answers wait for every second frame.
fn decisions(walking: u32, late: bool) -> Vec<([f32; 3], [f32; 3])> {
    let mut rig = Rig::new(
        16,
        &["--policy", "ipc://127.0.0.1:5000", "--eq-dir", "fixture"],
    );
    let mut cache = ready_zone();
    admitted(&mut rig);
    rig.host.prepare(Some(&mut cache), rig.now, &mut rig.output);
    acknowledge_speed(&mut rig, true);
    let (mut held, mut seen) = (Vec::new(), Vec::new());
    for frame in 0..60 {
        rig.now += Duration::from_millis(50);
        let now = rig.now;
        rig.host.motion.test_clock(now);
        if !late || frame % 2 == 1 {
            for answer in held.drain(..) {
                rig.receive(answer);
            }
        }
        rig.host.prepare(Some(&mut cache), now, &mut rig.output);
        if frame % 2 == 0
            && let Some(row) = rig.host.decide(now, None, &mut rig.output)
        {
            let me = &row.obs.self_state;
            seen.push((me.pos, me.vel));
            let reply = AgentActionReply {
                agent_id: row.agent_id,
                session_id: row.session_id,
                control_epoch: row.control_epoch,
                tick_id: row.tick_id,
                policy_version: 1,
                intent: AgentIntent {
                    locomotion: LocomotionIntent::Steer {
                        forward: f32::from(u8::from(frame / 2 < walking)),
                        strafe: 0.,
                        turn: 0.,
                    },
                    ..AgentIntent::default()
                },
            };
            assert!(rig.host.apply_reply(now, reply, &mut rig.output));
        }
        rig.host.advance(now);
        for command in rig.sent.try_iter() {
            let ClientCommand::Step(step) = command else {
                continue;
            };
            let StepCommand::Ground { request, .. } = step.command else {
                panic!("expected a grounded step");
            };
            held.push(ClientEvent::World(motion(MotionAnswer::Sent {
                created: step.stamp.created,
                position: request.position,
                refused: None,
            })));
        }
    }
    seen
}

#[test]
fn the_speed_a_policy_sees_fits_the_way_since_the_last_decision() {
    for late in [false, true] {
        // A run, and a step as short as those in melee.
        for walking in [15, 1] {
            let seen = decisions(walking, late);
            assert!(seen.len() > 25);
            for pair in seen.windows(2) {
                let [(from, _), (to, speed)] = pair else {
                    unreachable!()
                };
                for axis in 0..3 {
                    let moved = (to[axis] - from[axis]) / 0.1;
                    assert!(
                        (speed[axis] - moved).abs() < 0.01,
                        "late {late}, walking {walking}: {pair:?}"
                    );
                }
            }
            let moving = seen.iter().filter(|(_, speed)| speed[1] > 0.5).count();
            assert!(moving >= usize::try_from(walking).unwrap(), "{seen:?}");
            assert_eq!(seen.last().unwrap().1, [0.; 3]);
        }
    }
}

#[test]
fn a_long_pause_does_not_average_into_the_next_speed() {
    let world = {
        let mut world = eq_client_core::world::ClientWorld::default();
        for update in entry() {
            world.apply(&update, Instant::now(), &eq_client_core::world::NoSpells);
        }
        world
    };
    let start = Instant::now();
    let mut decisions = crate::host::motion::DecisionSpeed::default();
    decisions.decide(&world, start, start);
    assert_eq!(decisions.speed, None);
    decisions.decide(&world, start, start + Duration::from_millis(500));
    assert_eq!(decisions.speed, Some([0.; 3]));
    decisions.decide(&world, start, start + Duration::from_millis(1001));
    assert_eq!(decisions.speed, None);
}
