//! A direct camp owns at most one attempt until the worker responds.
use super::*;
use eq_client_core::{CampEnd, CampStatus, ClientCommand};
use std::sync::mpsc::{Receiver, sync_channel};

fn dispatch(capacity: usize) -> (App, Receiver<ClientCommand>, Instant) {
    let mut app = admitted();
    let (tx, rx) = sync_channel(capacity);
    app.insert_resource(crate::outbox::Outbox::new(Some(tx)));
    let now = observe_agent(&mut app);
    let action = direct(json!({"kind":"camp"}));
    assert_eq!(request(&mut app, 1, action).code, "start_queued");
    for ms in [10, 20, 50, 100] {
        frame(&mut app, ms);
    }
    (app, rx, now)
}

fn reobserve(app: &mut App, now: Instant, revision: u64) -> Value {
    app.insert_resource(crate::real_clock::TestNow(now));
    app.world_mut()
        .resource_scope(|world, mut bridge: Mut<Bridge>| {
            let view = bridge.agent.as_mut().unwrap();
            view.record(world.resource::<OnlineState>(), revision, now, None, None);
            serde_json::from_slice(&bridge.snapshot()).unwrap()
        })
}

fn offered(status: &Value) -> bool {
    status["session"]["capabilities"]
        .as_array()
        .unwrap()
        .contains(&json!("camp"))
}

#[test]
fn direct_camp_always_sits_and_counts_down_without_changing_player_options() {
    use crate::options::OptionsState;
    use eq_client_core::{LeaveCommand, qol::Fix};
    for (choice, expected) in [
        (Fix::ExitAtOnce, LeaveCommand::AtOnce),
        (Fix::KeepCampingWhenHit, LeaveCommand::CampKeepingSeat),
    ] {
        for agent in [true, false] {
            let mut app = admitted();
            let (tx, rx) = sync_channel(2);
            app.insert_resource(crate::outbox::Outbox::new(Some(tx)))
                .init_resource::<OptionsState>();
            app.world_mut()
                .resource_mut::<OptionsState>()
                .options
                .qol
                .set(choice, true);
            let receipt = if agent {
                observe_agent(&mut app);
                request(&mut app, 1, direct(json!({"kind":"camp"})))
            } else {
                scoped(&mut app, "slash(\"camp\")\n")
            };
            assert_eq!(receipt.code, "start_queued");
            frame(&mut app, 10);
            if agent || choice != Fix::ExitAtOnce {
                assert!(matches!(rx.try_recv(), Ok(ClientCommand::Posture(_))));
            }
            let ClientCommand::Leave(leave) = rx.try_recv().unwrap() else {
                panic!("expected departure");
            };
            if agent {
                assert_eq!(leave.command, LeaveCommand::Camp);
            } else {
                assert_eq!(leave.command, expected);
            }
            assert!(
                app.world()
                    .resource::<OptionsState>()
                    .options
                    .qol
                    .on(choice)
            );
            assert!(rx.try_recv().is_err());
        }
    }
}

#[test]
fn direct_camp_requires_both_commands_before_queuing_either() {
    use eq_client_core::Capability;
    for missing in [Capability::Camping, Capability::Posture] {
        let mut app = admitted();
        let (tx, rx) = sync_channel(2);
        app.insert_resource(crate::outbox::Outbox::new(Some(tx)));
        let mut event = eq_client_script::control::play::testing::entry(session::player(9), true);
        if let WorldEvent::Entered { capabilities, .. } = &mut event {
            capabilities.retain(|capability| *capability != missing);
        }
        session::news(&mut app.world_mut().resource_mut::<OnlineState>(), [event]);
        let now = observe_agent(&mut app);
        assert!(!offered(&reobserve(&mut app, now, 4)));
        assert_eq!(
            request(&mut app, 1, direct(json!({"kind":"camp"}))).code,
            "command_unavailable"
        );
        assert!(
            !app.world()
                .resource::<OnlineState>()
                .world()
                .camp_requested()
        );
        assert!(rx.try_recv().is_err());
    }
}

#[test]
fn a_queued_camp_cannot_repeat_before_preparing_even_after_takeover() {
    for refusal in [
        CampStatus::Rejected("refused".into()),
        CampStatus::Abandoned {
            by: CampEnd::Standing,
        },
    ] {
        let (mut app, rx, now) = dispatch(2);
        assert!(matches!(rx.try_recv(), Ok(ClientCommand::Posture(_))));
        assert!(matches!(rx.try_recv(), Ok(ClientCommand::Leave(_))));
        let mut bridge = app.world_mut().resource_mut::<Bridge>();
        let view = bridge.agent.as_mut().unwrap();
        view.input(true);
        view.input(false);
        let later = now + Duration::from_secs(20);
        let status = reobserve(&mut app, later, 4);
        assert_eq!(status["session"]["phase"], "world");
        assert!(status["session"]["camp"].is_null());
        assert!(!offered(&status));
        assert_eq!(status["run"]["evidence"], "local_queue");
        let mut retry = direct(json!({"kind":"camp"}));
        retry["observed_revision"] = json!(4);
        assert_eq!(request(&mut app, 2, retry).code, "already_camping");
        assert!(rx.try_recv().is_err());
        session::news(
            &mut app.world_mut().resource_mut::<OnlineState>(),
            [WorldEvent::Camp(refusal)],
        );
        let failed = reobserve(&mut app, later, 5);
        assert!(offered(&failed));
        assert_eq!(status["run"]["camp_attempt"], 1);
        assert_eq!(status["session"]["camp_attempt"], 1);
        assert_eq!(failed["session"]["camp_refused"], 1);
        assert!(rx.try_recv().is_err());
    }
}

#[test]
fn a_partial_camp_preserves_the_queued_sit_without_claiming_logout_or_replaying() {
    for capacity in [0, 1] {
        let (mut app, rx, now) = dispatch(capacity);
        let status = reobserve(&mut app, now, 4);
        assert!(status["session"]["camp"].is_null());
        assert_eq!(status["run"]["phase"], "failed");
        assert!(
            !app.world()
                .resource::<OnlineState>()
                .world()
                .camp_requested()
        );
        if capacity == 1 {
            assert!(matches!(rx.try_recv(), Ok(ClientCommand::Posture(_))));
            assert_eq!(status["run"]["evidence"], "partial_submission");
            assert!(!offered(&status));
            let mut retry = direct(json!({"kind":"camp"}));
            retry["observed_revision"] = json!(4);
            assert_eq!(request(&mut app, 2, retry).code, "partial_submission");
            enter(
                &mut app.world_mut().resource_mut::<OnlineState>(),
                8,
                "otherzone",
            );
            assert!(offered(&reobserve(&mut app, now, 5)));
        } else {
            assert!(status["run"]["evidence"].is_null());
            assert!(offered(&status));
        }
        assert!(rx.try_recv().is_err());
    }
}
