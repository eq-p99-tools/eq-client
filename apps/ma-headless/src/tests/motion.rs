#[path = "approach.rs"]
mod approach;
use super::*;
use eq_client_core::{
    BaseAttributes, Capability, Coins, PostureState, SpeedInputAcceptance, SpeedInputState,
    StepCommand,
    inventory::InventoryUpdate,
    movement::{MotionAnswer, MotionCommand},
    stamp::Admitted,
    zones::{WeatherOdds, ZoneDescription},
};

fn answer(event: MotionAnswer) -> WorldEvent {
    WorldEvent::MotionAnswer(Admitted {
        session_id: 7,
        event,
    })
}

fn report(rig: &mut Rig, event: WorldEvent) {
    rig.host.test_clock(rig.now);
    rig.host.receive(ClientEvent::World(event), rig.now);
}

fn tick(rig: &mut Rig) {
    rig.now += Duration::from_millis(50);
    rig.host.test_clock(rig.now);
    assert_eq!(rig.host.tick(rig.now), None);
}

fn equipped() -> (Rig, SpeedInputAcceptance) {
    equipped_with(&[])
}

fn equipped_with(extra: &[Capability]) -> (Rig, SpeedInputAcceptance) {
    let mut rig = Rig::new();
    rig.host.enable_movement();
    let ClientEvent::World(mut entry) = entered(7) else {
        unreachable!()
    };
    let WorldEvent::Entered {
        player,
        capabilities,
        zone_id,
        ..
    } = &mut entry
    else {
        unreachable!()
    };
    capabilities.extend([Capability::Moving, Capability::Talking]);
    capabilities.extend_from_slice(extra);
    player.base_attributes = Some(BaseAttributes {
        strength: 90,
        ..BaseAttributes::default()
    });
    player.size = 6.;
    player.position.z = 3.75;
    player.posture = Some(PostureState::Standing);
    *zone_id = 2;
    report(&mut rig, entry);
    rig.host
        .receive(ClientEvent::Progress(ConnectionStage::Ready), rig.now);
    for event in [
        WorldEvent::ZoneDescription(ZoneDescription {
            long_name: "Example".into(),
            zone_type: 0,
            gravity: 0.4,
            safe_point: [0.; 3],
            max_z: 1000.,
            underworld: -1000.,
            min_clip: 50.,
            max_clip: 800.,
            experience_multiplier: 1.,
            weather: [WeatherOdds::default(); 4],
            music: None,
            sky_lock: None,
            graveyard_minutes: None,
            classic_model_scale_flag: Some(0),
        }),
        WorldEvent::BuffSnapshot(vec![]),
        WorldEvent::Inventory(InventoryUpdate::Snapshot(vec![])),
        WorldEvent::Coins(Coins::default()),
        WorldEvent::CoinsElsewhere {
            cursor: Coins::default(),
            bank: Coins::default(),
            given: Coins::default(),
            offered: Coins::default(),
        },
        answer(MotionAnswer::SpeedInputsRequired { revision: 1 }),
    ] {
        report(&mut rig, event);
    }
    tick(&mut rig);
    assert!(rig.sent.try_recv().is_err());
    rig.host.test_floor();
    tick(&mut rig);
    assert!(rig.sent.try_recv().is_err());
    assert_eq!(rig.poll()["session"]["zone"]["body"], false);
    report(
        &mut rig,
        WorldEvent::Posture {
            spawn_id: 9,
            posture: PostureState::Standing,
        },
    );
    tick(&mut rig);
    let status = rig.poll();
    let Ok(ClientCommand::Motion(command)) = rig.sent.try_recv() else {
        panic!("missing speed inputs: {status}")
    };
    let MotionCommand::SpeedInputs {
        revision,
        report_id,
        state: SpeedInputState::Ready(inputs),
    } = command.command
    else {
        panic!("expected exact report")
    };
    assert_eq!(command.stamp.session_id, 7);
    assert_eq!(status["session"]["movement"]["state"], "unavailable");
    (
        rig,
        SpeedInputAcceptance {
            session_id: 7,
            revision,
            report_id,
            inputs,
            granted: true,
        },
    )
}

fn grant(rig: &mut Rig) {
    report(
        rig,
        answer(MotionAnswer::State {
            swim: None,
            diagonal: eq_client_core::DiagonalRates::default(),
            units_per_second: Some(6.),
            backward_units_per_second: Some(2.),
            walk_units_per_second: None,
            strafe_units_per_second: Some(3.),
            strafe_walk_units_per_second: None,
            swim_backward_units_per_second: None,
            falls: true,
            jump_factor: 1.,
        }),
    );
}

#[test]
fn a_positive_speed_alone_cannot_authorize_our_posted_report() {
    let (mut rig, receipt) = equipped();
    grant(&mut rig);
    report(
        &mut rig,
        WorldEvent::SpeedInputsAccepted(SpeedInputAcceptance {
            report_id: 0,
            ..receipt
        }),
    );
    assert_eq!(rig.poll()["session"]["movement"]["state"], "unavailable");
    report(&mut rig, WorldEvent::SpeedInputsAccepted(receipt));
    assert_eq!(rig.poll()["session"]["movement"]["state"], "ready");
    report(
        &mut rig,
        answer(MotionAnswer::SpeedInputsRequired { revision: 2 }),
    );
    assert_eq!(rig.poll()["session"]["movement"]["state"], "unavailable");
}

fn begin(direction: &str) -> Rig {
    let (mut rig, receipt) = equipped();
    grant(&mut rig);
    report(&mut rig, WorldEvent::SpeedInputsAccepted(receipt));
    let status = rig.poll();
    assert_eq!(status["session"]["movement"]["state"], "ready");
    let mut request = camp(&status, 1);
    request["action"] = json!({"kind":"move","direction":direction,"duration_ms":500});
    let accepted = rig.request(&request);
    assert_eq!(
        accepted["last_request"]["outcome"], "accepted",
        "{accepted}"
    );
    assert_eq!(accepted["run"]["phase"], "running");
    assert_eq!(accepted["session"]["capabilities"], json!([]));
    rig
}

fn proposal(rig: &Rig) -> Option<(Instant, WorldPosition)> {
    let mut proposed = None;
    for command in rig.sent.try_iter() {
        match command {
            ClientCommand::Motion(m) if matches!(m.command, MotionCommand::ClimbReach { .. }) => {}
            ClientCommand::Step(step) => {
                assert!(proposed.is_none());
                assert_eq!(step.stamp.session_id, 7);
                let position = match step.command {
                    StepCommand::Move(request) | StepCommand::Ground { request, .. } => {
                        request.position
                    }
                    StepCommand::Turn { heading, .. } => WorldPosition {
                        z: 3.75,
                        heading,
                        ..WorldPosition::default()
                    },
                    StepCommand::Swim { .. } => panic!("wet request"),
                };
                proposed = Some((step.stamp.created, position));
            }
            _ => panic!("unexpected command"),
        }
    }
    proposed
}

#[test]
fn a_dry_forward_move_releases_and_needs_matching_worker_results() {
    let mut rig = begin("forward");
    let mut progress = false;
    for _ in 0..40 {
        tick(&mut rig);
        if let Some((created, position)) = proposal(&rig) {
            assert!((position.z - 3.75).abs() < 0.01, "{position:?}");
            progress |= position.x.hypot(position.y) > 0.05;
            report(
                &mut rig,
                answer(MotionAnswer::Sent {
                    created,
                    position,
                    refused: None,
                }),
            );
        }
        let status = rig.poll();
        if status["run"]["phase"] != "running" {
            assert_eq!(status["run"]["phase"], "completed", "{status}");
            assert_eq!(status["run"]["evidence"], "local_worker_motion");
            assert!(progress);
            tick(&mut rig);
            assert!(rig.sent.try_recv().is_err());
            return;
        }
    }
    panic!("did not release");
}

#[test]
fn automatic_attack_stop_preserves_the_moving_run_and_its_worker_reply() {
    use super::attack::{attack, selected, sent};
    for refused in [false, true] {
        let (mut rig, receipt) = equipped_with(&[Capability::Combat]);
        grant(&mut rig);
        report(&mut rig, WorldEvent::SpeedInputsAccepted(receipt));
        report(&mut rig, WorldEvent::Spawns(vec![super::target::spawn(5)]));
        selected(&mut rig, Some(5), 1);
        let on = attack(&rig.poll(), 1, true);
        assert_eq!(rig.request(&on)["last_request"]["outcome"], "accepted");
        sent(&rig, true);
        let mut request = camp(&rig.poll(), 2);
        request["action"] = json!({"kind":"move","direction":"forward","duration_ms":500});
        let start = rig.request(&request);
        assert_eq!(start["run"]["id"], 2);
        assert_eq!(start["run"]["phase"], "running");
        let (created, position) = first(&mut rig);
        for id in [3, 4] {
            let combat = attack(&rig.poll(), id, id == 3);
            let busy = rig.request(&combat);
            assert_eq!(busy["last_request"]["code"], "movement_pending");
            assert_eq!(busy["run"]["id"], 2);
            assert_eq!(busy["run"]["phase"], "running");
            assert_eq!(busy["agent"]["combat"]["attack_on"], true);
            assert_eq!(busy["agent"]["combat"]["can_attack"], false);
            assert_eq!(busy["session"]["capabilities"], json!([]));
            assert!(rig.sent.try_recv().is_err());
        }
        report(&mut rig, WorldEvent::Despawn(5));
        report(
            &mut rig,
            answer(MotionAnswer::Sent {
                created,
                position,
                refused: refused.then(|| "refused".into()),
            }),
        );
        assert_eq!(rig.poll()["agent"]["combat"]["off_pending"], true);
        tick(&mut rig);
        sent(&rig, false);
        for _ in 0..24 {
            if let Some((created, position)) = proposal(&rig) {
                report(
                    &mut rig,
                    answer(MotionAnswer::Sent {
                        created,
                        position,
                        refused: None,
                    }),
                );
            }
            tick(&mut rig);
        }
        let status = rig.poll();
        assert!(rig.sent.try_recv().is_err());
        assert_eq!(status["run"]["id"], 2);
        if refused {
            assert_eq!(status["run"]["phase"], "failed");
            assert!(status["run"]["evidence"].is_null());
        } else {
            assert_eq!(status["run"]["phase"], "completed");
            assert_eq!(status["run"]["evidence"], "local_worker_motion");
        }
        let combat = &status["agent"]["combat"];
        assert_eq!(combat["can_attack"], true);
        assert_eq!(combat["attack_on"], false);
        assert_eq!(combat["off_pending"], false);
    }
}

fn first(rig: &mut Rig) -> (Instant, WorldPosition) {
    for _ in 0..10 {
        tick(rig);
        if let Some(sent) = proposal(rig) {
            return sent;
        }
    }
    panic!("expected movement proposal: {}", rig.poll());
}

#[test]
fn a_refusal_timeout_or_world_change_cannot_acknowledge_the_move() {
    for outcome in ["refused", "silent", "posture", "admission"] {
        let mut rig = begin("forward");
        let (created, position) = first(&mut rig);
        let stale = answer(MotionAnswer::Sent {
            created: created + Duration::from_millis(1),
            position,
            refused: None,
        });
        report(&mut rig, stale);
        assert_eq!(rig.poll()["run"]["phase"], "running");
        match outcome {
            "refused" => report(
                &mut rig,
                answer(MotionAnswer::Sent {
                    created,
                    position: WorldPosition {
                        z: 3.75,
                        ..WorldPosition::default()
                    },
                    refused: Some("refused".into()),
                }),
            ),
            "posture" => report(
                &mut rig,
                WorldEvent::Posture {
                    spawn_id: 9,
                    posture: PostureState::Sitting,
                },
            ),
            "admission" => rig.host.receive(entered(8), rig.now),
            "silent" => {
                for _ in 0..50 {
                    tick(&mut rig);
                    let _ = proposal(&rig);
                }
            }
            _ => unreachable!(),
        }
        if outcome != "admission" {
            tick(&mut rig);
        }
        let status = rig.poll();
        assert_eq!(status["run"]["phase"], "failed", "{outcome}: {status}");
        assert!(status["run"]["evidence"].is_null());
        assert_ne!(status["session"]["movement"]["state"], "ready");
        assert!(rig.sent.try_recv().is_err());
    }
}

#[test]
fn each_supported_character_direction_advances_only_after_local_replies() {
    for direction in [
        "back",
        "strafe_left",
        "strafe_right",
        "turn_left",
        "turn_right",
    ] {
        let mut rig = begin(direction);
        for _ in 0..32 {
            tick(&mut rig);
            if let Some((created, position)) = proposal(&rig) {
                report(
                    &mut rig,
                    answer(MotionAnswer::Sent {
                        created,
                        position,
                        refused: None,
                    }),
                );
            }
        }
        let status = rig.poll();
        assert_eq!(status["run"]["phase"], "completed", "{direction}: {status}");
        assert_eq!(status["session"]["movement"]["state"], "ready");
    }
}

#[test]
fn a_real_wall_limits_the_same_forward_request() {
    let mut distances = Vec::new();
    for wall in [false, true] {
        let mut rig = begin("forward");
        if wall {
            let point = |x, z| {
                eq_client_core::render_position(WorldPosition {
                    x,
                    y: 2.3,
                    z,
                    heading: 0.,
                })
            };
            let [a, b, c, d] = [
                point(-20., 0.),
                point(20., 0.),
                point(20., 12.),
                point(-20., 12.),
            ];
            rig.host.test_scene(
                eq_client_assets::regions::ZoneRegions::test_region_above(-1.),
                vec![[a, b, c], [a, c, d], [c, b, a], [d, c, a]],
            );
        }
        let mut furthest = 0.0_f32;
        for _ in 0..32 {
            tick(&mut rig);
            if let Some((created, position)) = proposal(&rig) {
                furthest = furthest.max(position.y);
                report(
                    &mut rig,
                    answer(MotionAnswer::Sent {
                        created,
                        position,
                        refused: None,
                    }),
                );
            }
        }
        distances.push(furthest);
    }
    assert!(distances[0] > 2.3, "{distances:?}");
    assert!(distances[1] > 0.0 && distances[1] < 2.3, "{distances:?}");
}

#[test]
fn water_or_an_observed_door_withdraws_static_terrain_control() {
    use eq_client_assets::regions::{Liquid, ZoneRegions};
    use eq_client_core::doors::{Door, DoorUpdate};
    for water in [true, false] {
        let (mut rig, receipt) = equipped();
        grant(&mut rig);
        report(&mut rig, WorldEvent::SpeedInputsAccepted(receipt));
        let status = rig.poll();
        assert_eq!(status["session"]["movement"]["state"], "ready");
        if water {
            rig.host
                .test_scene(ZoneRegions::test_liquid_surface(10., Liquid::Water), vec![]);
        } else {
            let door = Door {
                id: 1,
                model: "DOOR1".into(),
                position: WorldPosition::default(),
                incline: 0,
                size: 100,
                open_type: 5,
                state_at_spawn: 0,
                invert_state: 0,
                parameter: 0,
                action: None,
            };
            report(&mut rig, WorldEvent::Doors(DoorUpdate::Spawn(vec![door])));
        }
        let mut req = camp(&status, 2);
        req["action"] = json!({"kind":"move","direction":"forward","duration_ms":300});
        let result = rig.request(&req);
        assert_eq!(result["last_request"]["outcome"], "rejected");
        assert_eq!(result["session"]["movement"]["state"], "unavailable");
        assert!(rig.sent.try_recv().is_err());
    }
}

#[test]
fn a_new_report_identity_invalidates_an_unexpired_move_even_at_identical_speed() {
    let (mut rig, first) = equipped();
    grant(&mut rig);
    report(&mut rig, WorldEvent::SpeedInputsAccepted(first));
    let status = rig.poll();
    assert_eq!(status["session"]["movement"]["state"], "ready");
    report(
        &mut rig,
        answer(MotionAnswer::SpeedInputsRequired { revision: 2 }),
    );
    tick(&mut rig);
    let ClientCommand::Motion(second) = rig.sent.try_recv().unwrap() else {
        panic!("report")
    };
    let MotionCommand::SpeedInputs {
        revision,
        report_id,
        state: SpeedInputState::Ready(inputs),
    } = second.command
    else {
        panic!("exact inputs")
    };
    assert_ne!(report_id, first.report_id);
    assert_eq!(inputs, first.inputs);
    report(
        &mut rig,
        WorldEvent::SpeedInputsAccepted(SpeedInputAcceptance {
            revision,
            report_id,
            ..first
        }),
    );
    let fresh = rig.poll();
    assert_eq!(fresh["session"]["movement"]["state"], "ready");
    let mut req = camp(&status, 2);
    req["action"] = json!({"kind":"move","direction":"forward","duration_ms":300});
    assert_eq!(
        rig.request(&req)["last_request"]["code"],
        "movement_unavailable"
    );
    assert!(rig.sent.try_recv().is_err());
    req["id"] = json!(3);
    req["observed_revision"] = fresh["revision"].clone();
    assert_eq!(rig.request(&req)["last_request"]["outcome"], "accepted");
    let mut duplicate = req.clone();
    duplicate["id"] = json!(4);
    assert_eq!(
        rig.request(&duplicate)["last_request"]["code"],
        "movement_pending"
    );
    assert_eq!(rig.request(&req)["last_processed_id"], 4);
    let _ = self::first(&mut rig);
}

#[test]
fn a_matching_stop_releases_the_keys_without_replacing_or_completing_the_run() {
    let mut rig = begin("forward");
    let (created, position) = first(&mut rig);
    let mut request =
        json!({"version":1,"op":"stop","instance":rig.poll()["instance"],"id":2,"run_id":9});
    let wrong = rig.request(&request);
    assert_eq!(wrong["last_request"]["outcome"], "rejected");
    request["run_id"] = json!(1);
    request["id"] = json!(3);
    let stopping = rig.request(&request);
    assert_eq!(stopping["last_request"]["outcome"], "stop_requested");
    assert_eq!(stopping["last_request"]["run_id"], 1);
    assert_eq!(stopping["run"]["phase"], "running");
    report(
        &mut rig,
        answer(MotionAnswer::Sent {
            created,
            position,
            refused: None,
        }),
    );
    for _ in 0..24 {
        tick(&mut rig);
        if let Some((created, position)) = proposal(&rig) {
            report(
                &mut rig,
                answer(MotionAnswer::Sent {
                    created,
                    position,
                    refused: None,
                }),
            );
        }
    }
    let stopped = rig.poll();
    assert_eq!(stopped["run"]["phase"], "stopped", "{stopped}");
    assert_eq!(stopped["run"]["id"], 1);
    assert!(stopped["run"]["evidence"].is_null());
    assert_eq!(stopped["session"]["movement"]["state"], "ready");
    request["id"] = json!(4);
    assert_eq!(rig.request(&request)["last_request"]["outcome"], "rejected");
}

#[test]
fn a_move_keeps_its_run_when_speech_is_requested() {
    let mut rig = begin("forward");
    let mut other = camp(&rig.poll(), 2);
    other["action"] = json!({"kind":"say","text":"Hello"});
    let status = rig.request(&other);
    assert_eq!(status["last_request"]["code"], "movement_pending");
    assert_eq!(status["run"]["id"], 1);
    assert_eq!(status["run"]["phase"], "running");
    assert_eq!(status["session"]["capabilities"], json!([]));
    assert!(rig.sent.try_recv().is_err());
}

fn facing(heading: u16) -> Rig {
    let (mut rig, receipt) = equipped();
    grant(&mut rig);
    report(&mut rig, WorldEvent::SpeedInputsAccepted(receipt));
    let status = rig.poll();
    assert!(
        status["session"]["capabilities"]
            .as_array()
            .unwrap()
            .contains(&json!("face"))
    );
    let mut request = camp(&status, 1);
    request["action"] = json!({"kind":"face","heading":heading});
    let accepted = rig.request(&request);
    assert_eq!(
        accepted["last_request"]["outcome"], "accepted",
        "{accepted}"
    );
    assert_eq!(accepted["run"]["phase"], "running");
    assert_eq!(accepted["session"]["capabilities"], json!([]));
    rig
}

#[test]
fn face_uses_only_real_turns_and_requires_the_requested_heading() {
    for heading in [0, 1, 128, 256, 390, 511] {
        let mut rig = facing(heading);
        let mut turns = 0;
        for _ in 0..145 {
            tick(&mut rig);
            if let Some((created, position)) = proposal(&rig) {
                if turns == 0 {
                    assert_eq!(rig.poll()["agent"]["player"]["heading"], 0.);
                }
                assert_eq!((position.x, position.y), (0., 0.));
                turns += 1;
                report(
                    &mut rig,
                    answer(MotionAnswer::Sent {
                        created,
                        position,
                        refused: None,
                    }),
                );
            }
            let status = rig.poll();
            if status["run"]["phase"] != "running" {
                assert_eq!(status["run"]["phase"], "completed", "{heading}: {status}");
                assert_eq!(turns == 0, heading == 0);
                assert_eq!(
                    status["run"]["evidence"],
                    if heading == 0 {
                        "observed_heading"
                    } else {
                        "local_worker_motion"
                    }
                );
                let at = status["agent"]["player"]["heading"].as_f64().unwrap();
                assert!(((at - f64::from(heading) + 256.).rem_euclid(512.) - 256.).abs() <= 0.5);
                break;
            }
        }
        assert_eq!(rig.poll()["run"]["phase"], "completed");
    }
}

#[test]
fn face_never_completes_from_a_partial_turn_or_silence() {
    for silent in [false, true] {
        let mut rig = facing(128);
        let mut attempts = 0;
        for _ in 0..105 {
            tick(&mut rig);
            if let Some((created, mut position)) = proposal(&rig) {
                attempts += 1;
                if !silent {
                    position.heading = 5.;
                    report(
                        &mut rig,
                        answer(MotionAnswer::Sent {
                            created,
                            position,
                            refused: None,
                        }),
                    );
                }
            }
        }
        let status = rig.poll();
        assert!(attempts > 0);
        assert_eq!(
            status["agent"]["player"]["heading"],
            if silent { 0. } else { 5. }
        );
        assert_eq!(status["run"]["phase"], "failed", "{status}");
        assert!(status["run"]["evidence"].is_null());
        assert_eq!(status["session"]["movement"]["state"], "interrupted");
    }
}

#[test]
fn face_stop_waits_for_its_turn_reply_without_claiming_arrival() {
    let mut rig = facing(256);
    let (created, position) = first(&mut rig);
    let status = rig.poll();
    assert_eq!(status["agent"]["player"]["heading"], 0.);
    let stop = json!({"version":1,"op":"stop","instance":status["instance"],"id":2,"run_id":1});
    assert_eq!(
        rig.request(&stop)["last_request"]["outcome"],
        "stop_requested"
    );
    for _ in 0..6 {
        tick(&mut rig);
        if let Some((later, at)) = proposal(&rig) {
            report(
                &mut rig,
                answer(MotionAnswer::Sent {
                    created: later,
                    position: at,
                    refused: None,
                }),
            );
        }
        assert_eq!(rig.poll()["run"]["phase"], "running");
    }
    report(
        &mut rig,
        answer(MotionAnswer::Sent {
            created,
            position,
            refused: None,
        }),
    );
    for _ in 0..10 {
        tick(&mut rig);
        if let Some((created, position)) = proposal(&rig) {
            report(
                &mut rig,
                answer(MotionAnswer::Sent {
                    created,
                    position,
                    refused: None,
                }),
            );
        }
    }
    let result = rig.poll();
    assert_eq!(result["run"]["phase"], "stopped", "{result}");
    assert!(result["run"]["evidence"].is_null());
}

#[test]
fn face_requires_an_observed_current_move_permit() {
    let mut rig = Rig::new();
    rig.host.enable_movement();
    let status = rig.ready();
    let mut request = camp(&status, 1);
    request["action"] = json!({"kind":"face","heading":90});
    assert_eq!(
        rig.request(&request)["last_request"]["code"],
        "movement_not_observed"
    );
    assert!(rig.sent.try_recv().is_err());
}
