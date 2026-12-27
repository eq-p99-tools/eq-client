//! A real dry floor, the scripted turn controller and matching worker replies.
use super::*;
use crate::tests::{attack::selected, target::spawn};

fn actor(x: f32, y: f32) -> WorldEvent {
    let mut npc = spawn(5);
    npc.position = WorldPosition {
        x,
        y,
        z: 3.75,
        heading: 0.,
    };
    WorldEvent::Spawns(vec![npc])
}

fn prepared() -> Rig {
    let (mut rig, receipt) = equipped_with(&[Capability::Targeting]);
    grant(&mut rig);
    report(&mut rig, WorldEvent::SpeedInputsAccepted(receipt));
    rig
}

fn request(view: &Value, id: u64, duration: u64) -> Value {
    let mut doc = camp(view, id);
    let target = &view["agent"]["target"];
    assert_eq!(target["spawn_id"], 5);
    doc["action"] = json!({"kind":"approach","spawn_id":5,"revision":target["revision"],
        "distance":2,"duration_ms":duration});
    doc
}

fn following(x: f32, y: f32, duration: u64) -> Rig {
    let mut rig = prepared();
    report(&mut rig, actor(x, y));
    selected(&mut rig, Some(5), 1);
    let view = rig.poll();
    assert!(
        view["session"]["capabilities"]
            .as_array()
            .unwrap()
            .contains(&json!("approach"))
    );
    let doc = request(&view, 1, duration);
    let running = rig.request(&doc);
    assert_eq!(running["last_request"]["outcome"], "accepted", "{running}");
    assert_eq!(running["run"]["phase"], "running");
    assert_eq!(running["session"]["capabilities"], json!([]));
    rig
}

fn sent(rig: &mut Rig, (created, position): (Instant, WorldPosition)) {
    report(
        rig,
        answer(MotionAnswer::Sent {
            created,
            position,
            refused: None,
        }),
    );
}

fn settle(rig: &mut Rig) -> Value {
    for _ in 0..70 {
        tick(rig);
        if let Some(step) = proposal(rig) {
            sent(rig, step);
        }
        let status = rig.poll();
        if status["run"]["phase"] != "running" {
            return status;
        }
    }
    panic!("movement did not settle: {}", rig.poll());
}

#[test]
fn approach_binds_the_observed_actor_and_the_same_selection() {
    let mut rig = prepared();
    report(&mut rig, actor(1., 0.));
    let empty = rig.poll();
    assert!(
        !empty["session"]["capabilities"]
            .as_array()
            .unwrap()
            .contains(&json!("approach"))
    );
    selected(&mut rig, Some(5), 1);
    let view = rig.poll();
    let mut guessed = request(&view, 1, 1000);
    guessed["observed_revision"] = empty["revision"].clone();
    assert_eq!(
        rig.request(&guessed)["last_request"]["code"],
        "target_changed"
    );

    // The actor revision survives the selection change.
    selected(&mut rig, None, 2);
    selected(&mut rig, Some(5), 3);
    let old = request(&view, 2, 1000);
    assert_eq!(rig.request(&old)["last_request"]["code"], "target_changed");
    let stale = request(&rig.poll(), 3, 1000);
    report(&mut rig, actor(1., 0.));
    selected(&mut rig, Some(5), 4);
    assert_eq!(
        rig.request(&stale)["last_request"]["code"],
        "target_changed"
    );
    assert!(rig.sent.try_recv().is_err());

    let fresh = request(&rig.poll(), 4, 1000);
    assert_eq!(rig.request(&fresh)["last_request"]["outcome"], "accepted");
    let done = settle(&mut rig);
    assert_eq!(done["run"]["evidence"], "observed_range");
    assert_eq!(done["agent"]["player"]["heading"], 0.);
}

#[test]
fn approach_turns_without_snapping_and_arrives_on_the_observed_floor() {
    let mut rig = following(7., 0., 5000);
    let mut turned = false;
    let mut advanced = false;
    for _ in 0..145 {
        tick(&mut rig);
        if let Some((created, position)) = proposal(&rig) {
            if position.x.hypot(position.y) > 0.01 {
                assert!(turned, "forward before turning: {position:?}");
                advanced = true;
            } else if (0.01..127.5).contains(&position.heading) {
                turned = true;
            }
            sent(&mut rig, (created, position));
        }
        let status = rig.poll();
        if status["run"]["phase"] != "running" {
            assert_eq!(status["run"]["phase"], "completed", "{status}");
            assert_eq!(status["run"]["evidence"], "observed_range");
            assert!(turned && advanced);
            let at = &status["agent"]["player"]["position"];
            assert!((at["x"].as_f64().unwrap() - 7.).hypot(at["y"].as_f64().unwrap()) <= 2.);
            tick(&mut rig);
            assert!(proposal(&rig).is_none());
            return;
        }
    }
    panic!("approach did not finish");
}

#[test]
fn approach_rechecks_the_current_position_before_the_first_input() {
    let mut rig = following(7., 0., 3000);
    report(
        &mut rig,
        WorldEvent::Position {
            spawn_id: 5,
            position: WorldPosition {
                y: 1.,
                z: 3.75,
                ..WorldPosition::default()
            },
            velocity: [0.; 3],
            forward: 0.,
            turn: 0.,
        },
    );
    for _ in 0..8 {
        tick(&mut rig);
        assert!(proposal(&rig).is_none());
    }
    assert_eq!(rig.poll()["run"]["evidence"], "observed_range");
}

#[test]
fn approach_releases_on_stop_replacement_or_loss_without_restarting() {
    for why in ["stop", "replaced", "cleared", "despawned"] {
        let mut rig = following(0., 14., 5000);
        let step = first(&mut rig);
        let view = rig.poll();
        match why {
            "stop" => {
                let cancellation =
                    json!({"version":1,"op":"stop","instance":view["instance"],"id":2,"run_id":1});
                assert_eq!(
                    rig.request(&cancellation)["last_request"]["code"],
                    "stop_requested"
                );
            }
            "replaced" => {
                report(&mut rig, actor(0., 14.));
                selected(&mut rig, Some(5), 2);
            }
            "cleared" => {
                selected(&mut rig, None, 2);
                selected(&mut rig, Some(5), 3);
            }
            "despawned" => report(&mut rig, WorldEvent::Despawn(5)),
            _ => unreachable!(),
        }
        // Release must retain the pending worker receipt, even past the settling delay.
        for _ in 0..6 {
            tick(&mut rig);
            if let Some(next) = proposal(&rig) {
                sent(&mut rig, next);
            }
            assert_eq!(rig.poll()["run"]["phase"], "running");
        }
        sent(&mut rig, step);
        let status = settle(&mut rig);
        assert_eq!(status["run"]["id"], 1);
        if why == "stop" {
            assert_eq!(status["run"]["phase"], "stopped", "{status}");
        } else {
            assert_eq!(status["run"]["phase"], "failed", "{status}");
            assert_eq!(status["run"]["message"], "target_changed");
        }
        assert!(status["run"]["evidence"].is_null());
        assert_eq!(status["session"]["movement"]["state"], "ready");
        tick(&mut rig);
        assert!(proposal(&rig).is_none());
    }
}

#[test]
fn approach_never_converts_partial_progress_or_silence_into_arrival() {
    let mut rig = following(0., 30., 500);
    let step = first(&mut rig);
    sent(&mut rig, step);
    let status = settle(&mut rig);
    assert_eq!(status["run"]["phase"], "failed", "{status}");
    assert_eq!(status["run"]["message"], "approach timed out");
    assert!(status["run"]["evidence"].is_null());
    assert_eq!(status["session"]["movement"]["state"], "ready");

    let mut silent = following(0., 30., 500);
    let _ = first(&mut silent);
    for _ in 0..52 {
        tick(&mut silent);
        let _ = proposal(&silent);
    }
    let status = silent.poll();
    assert_eq!(status["run"]["phase"], "failed");
    assert!(status["run"]["evidence"].is_null());
    assert_eq!(status["session"]["movement"]["state"], "interrupted");
}
