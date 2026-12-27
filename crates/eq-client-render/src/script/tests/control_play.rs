//! Shared script-control scenarios through the graphical dispatch and ordinary command owners.
use super::*;
use crate::outbox::Outbox;
use eq_client_script::control::play::testing::{self, Case, cases};
use std::sync::mpsc;

#[test]
fn graphical_speech_and_attack_match_the_shared_command_cases() {
    for case in cases() {
        let (mut app, mut sent, _) = combat_app(true);
        if case.saturated() {
            let (tx, rx) = mpsc::sync_channel(0);
            app.insert_resource(Outbox::new(Some(tx)));
            sent = rx;
        }
        let mut online = app.world_mut().resource_mut::<OnlineState>();
        session::news(&mut online, [case.entry(session::player(9))]);
        session::news(&mut online, Case::selection(session::pet(42, 99)));
        let now = observe_agent(&mut app) + case.age();
        let view: Value =
            serde_json::from_slice(&app.world().resource::<Bridge>().snapshot()).unwrap();
        let doc = direct(case.action(&view["agent"]));
        app.insert_resource(crate::real_clock::TestNow(now));
        app.world_mut().resource_mut::<Outbox>().set_test_time(now);
        session::news_at(
            &mut app.world_mut().resource_mut::<OnlineState>(),
            case.change(),
            now,
        );
        let receipt = request(&mut app, 1, doc.clone());
        frame(&mut app, 30);
        frame(&mut app, 60);
        let result = party_observation(&mut app, 4, now);
        case.check(&result, &sent, now);
        assert_eq!(request(&mut app, 1, doc), receipt);
        frame(&mut app, 90);
        assert!(sent.try_recv().is_err(), "{case:?}");

        if let Some((event, stop)) = case.stop() {
            session::news_at(
                &mut app.world_mut().resource_mut::<OnlineState>(),
                [event],
                now,
            );
            let cleared = party_observation(&mut app, 5, now);
            assert!(cleared["agent"]["target"].is_null());
            let mut off = direct(json!({"kind":"attack_off"}));
            off["observed_revision"] = json!(5);
            request(&mut app, 2, off);
            frame(&mut app, 120);
            frame(&mut app, 150);
            stop.check(&party_observation(&mut app, 6, now), &sent, now);
        }
    }
}

#[test]
fn graphical_target_checks_the_shared_identity_before_trying_a_scene_pick() {
    use crate::target::{ScenePointer, Thing};
    let mut app = admitted();
    let (tx, rx) = mpsc::sync_channel(2);
    app.insert_resource(Outbox::new(Some(tx)))
        .init_resource::<ScenePointer>()
        .add_systems(Last, crate::script::lease_scene);
    let mut online = app.world_mut().resource_mut::<OnlineState>();
    session::news(&mut online, [testing::entry(session::player(9), true)]);
    session::news(&mut online, testing::cursor());
    let now = observe_agent(&mut app);
    session::news_at(
        &mut app.world_mut().resource_mut::<OnlineState>(),
        [testing::actor(session::pet(42, 99))],
        now,
    );
    let fresh = party_observation(&mut app, 4, now);
    assert_eq!(fresh["session"]["target_method"], "scene_click");
    for (id, (revision, action, code)) in (1..).zip(testing::targets(&fresh["agent"], 3, 4)) {
        let mut doc = direct(action);
        doc["observed_revision"] = json!(revision);
        assert_eq!(request(&mut app, id, doc).code, code);
        if code != "start_queued" {
            assert!(app.world().resource::<ScenePointer>().request.is_none());
        }
    }
    frame(&mut app, 10);
    frame(&mut app, 20);
    {
        let mut scene = app.world_mut().resource_mut::<ScenePointer>();
        let pick = scene.request.take().expect("an actual scene pick");
        assert!(matches!(pick.thing, Thing::Spawn(42)));
        scene.aim = Some(Err("actor covered".into()));
    }
    frame(&mut app, 30);
    frame(&mut app, 40);
    let result = party_observation(&mut app, 5, now);
    assert_eq!(result["run"]["phase"], "failed");
    assert!(result["run"]["evidence"].is_null());
    assert!(result["agent"]["target"].is_null());
    assert!(rx.try_recv().is_err());
}

#[test]
fn graphical_camp_matches_the_shared_departure_cases() {
    use eq_client_core::CampStatus;
    for (event, evidence) in testing::departures() {
        let mut app = admitted();
        let (tx, rx) = mpsc::sync_channel(4);
        app.insert_resource(Outbox::new(Some(tx)));
        session::news(
            &mut app.world_mut().resource_mut::<OnlineState>(),
            [testing::entry(session::player(9), true)],
        );
        let now = observe_agent(&mut app);
        app.world_mut().resource_mut::<Outbox>().set_test_time(now);
        let doc = direct(json!({"kind":"camp"}));
        let receipt = request(&mut app, 1, doc.clone());
        assert_eq!(receipt.code, "start_queued");
        for ms in [10, 20, 50, 100] {
            frame(&mut app, ms);
        }
        testing::check_camp(&rx, now);
        session::news_at(
            &mut app.world_mut().resource_mut::<OnlineState>(),
            [WorldEvent::Camp(CampStatus::Preparing)],
            now,
        );
        let preparing = party_observation(&mut app, 4, now);
        assert!(preparing["session"]["camp"].is_null());
        assert_eq!(request(&mut app, 1, doc), receipt);
        session::news_at(
            &mut app.world_mut().resource_mut::<OnlineState>(),
            [WorldEvent::Camp(event)],
            now,
        );
        let closed = party_observation(&mut app, 5, now);
        assert_eq!(
            closed["session"]["camp"],
            json!({"admission_id":7,"destination":"character_select","evidence":evidence})
        );
        assert!(rx.try_recv().is_err());
    }
}
