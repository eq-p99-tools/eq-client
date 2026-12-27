//! Direct actor and speech requests through the graphical receiver and driver.
use super::*;
use crate::target::{ScenePointer, Thing};
use eq_client_core::{ClientCommand, OutboundChat, inventory::InventoryUpdate};

#[test]
fn a_newly_appeared_actor_needs_an_observation_before_the_picker_can_aim() {
    for (replaced, reason) in [
        (false, "actor covered"),
        (true, "that spawn is gone or has changed"),
    ] {
        let mut app = admitted();
        let (tx, rx) = std::sync::mpsc::sync_channel(2);
        app.insert_resource(crate::outbox::Outbox::new(Some(tx)))
            .init_resource::<ScenePointer>()
            .add_systems(Last, crate::script::lease_scene);
        {
            let mut online = app.world_mut().resource_mut::<OnlineState>();
            session::inventory(&mut online, InventoryUpdate::Snapshot(vec![]));
            session::empty_carried_coins(&mut online);
        }
        let now = observe_agent(&mut app);
        let revision = {
            let mut online = app.world_mut().resource_mut::<OnlineState>();
            session::spawns(&mut online, vec![session::pet(42, 99)]);
            online.world().spawn(42).unwrap().revision
        };
        let mut target = direct(json!({"kind":"target","spawn_id":42,"revision":revision}));
        assert_eq!(
            request(&mut app, 1, target.clone()).code,
            "actor_not_observed"
        );
        assert!(!app.world().contains_resource::<Script>());
        assert!(app.world().resource::<ScenePointer>().request.is_none());

        let fresh = party_observation(&mut app, 4, now);
        assert_eq!(fresh["agent"]["nearby"][0]["revision"], revision);
        target["observed_revision"] = json!(4);
        assert_eq!(request(&mut app, 2, target).code, "start_queued");
        // The receive frame checks the cursor. Starting the step and asking
        // the scene to aim each take one further driver pass.
        frame(&mut app, 10);
        frame(&mut app, 20);
        {
            let mut scene = app.world_mut().resource_mut::<ScenePointer>();
            let aim = scene.request.take().expect("scene selection");
            assert!(matches!(aim.thing, Thing::Spawn(42)));
            assert!(aim.at.is_none());
            scene.aim = Some(if replaced {
                Ok(Vec2::new(100.0, 100.0))
            } else {
                Err("actor covered".into())
            });
        }
        frame(&mut app, 30);
        if replaced {
            // A positive aim starts the glide, but a new actor with the same
            // spawn ID must not inherit the press.
            let mut online = app.world_mut().resource_mut::<OnlineState>();
            session::spawns(&mut online, vec![session::pet(42, 99)]);
            assert_ne!(online.world().spawn(42).unwrap().revision, revision);
        }
        frame(&mut app, 40);
        frame(&mut app, 50);
        let status = app.world().resource::<RunStatus>();
        assert_eq!(status.phase(), Phase::Failed);
        assert!(status.events().back().unwrap().message.contains(reason));
        assert!(
            !app.world()
                .resource::<ButtonInput<MouseButton>>()
                .pressed(MouseButton::Left)
        );
        assert!(rx.try_recv().is_err());
    }
}

#[test]
fn a_direct_say_requires_talking_and_queues_one_admission_bound_line() {
    for enabled in [true, false] {
        let (mut app, rx, _) = combat_app(enabled);
        observe_agent(&mut app);
        let say = direct(json!({"kind":"say","text":"Hail, traveler!"}));
        let receipt = request(&mut app, 1, say.clone());
        frame(&mut app, 10);
        if enabled {
            assert_eq!(receipt.code, "start_queued");
            let Ok(ClientCommand::Chat(sent)) = rx.try_recv() else {
                panic!("expected exactly one local say");
            };
            assert_eq!(sent.stamp.session_id, 7);
            assert_eq!(
                sent.command,
                ChatCommand::InAdmission {
                    message: OutboundChat::Say("Hail, traveler!".into()),
                    tongue: eq_client_core::Tongue::COMMON,
                }
            );
        } else {
            assert_eq!(receipt.code, "command_unavailable");
        }
        assert_eq!(request(&mut app, 1, say), receipt);
        frame(&mut app, 20);
        assert!(rx.try_recv().is_err());
    }
}
