use super::*;
use crate::online::{self, AgentEvents, OnlineState, Updates};
use bevy::mesh::skinning::SkinnedMeshInverseBindposes;
use eq_client_core::{WorldEvent, WorldUpdate};
use eq_client_script::control::events;
use std::sync::{Mutex, mpsc};

#[test]
fn only_attached_agents_receive_the_ordered_updates_in_the_published_frame() {
    for enabled in [false, true] {
        let root = temporary();
        files::prepare(&root).unwrap();
        let mut app = app();
        let mut bridge = Bridge::new(root.clone(), "test-1".into());
        assert!(!app.world().contains_resource::<AgentEvents>());
        if enabled {
            bridge.agent = Some(agent::Observations::default());
            app.init_resource::<AgentEvents>();
        }
        let (sender, receiver) = mpsc::channel();
        app.insert_resource(bridge)
            .insert_resource(Updates(Mutex::new(Some(receiver))))
            .init_resource::<Assets<Mesh>>()
            .init_resource::<Assets<SkinnedMeshInverseBindposes>>()
            .init_resource::<Assets<StandardMaterial>>()
            .add_systems(Update, online::receive)
            .add_systems(Last, publish);
        {
            let mut state = app.world_mut().resource_mut::<OnlineState>();
            state.enabled = true;
            session::admit(&mut state, 7, session::player(9));
        }
        for percent in 84 - u8::try_from(events::LIMIT).unwrap()..=84 {
            sender
                .send(WorldUpdate::Game(WorldEvent::HealthPercent {
                    spawn_id: 9,
                    percent,
                }))
                .unwrap();
        }
        frame(&mut app, 0);
        let status: Value =
            serde_json::from_slice(&app.world().resource::<Bridge>().snapshot()).unwrap();
        let state = app.world().resource::<OnlineState>();
        assert_eq!(state.world().observed_player_health(), Some(84));
        assert_eq!(app.world().contains_resource::<AgentEvents>(), enabled);
        if enabled {
            let journal = &status["agent"]["events"];
            let cursor = u64::try_from(events::LIMIT).unwrap() + 1;
            assert_eq!(status["agent"]["player"]["hp_percent"], 84);
            assert_eq!(journal["cursor"], cursor);
            assert_eq!(journal["entries"].as_array().unwrap().len(), events::LIMIT);
            assert_eq!(events::read(journal, Some(0)), Err("resync_required"));
            assert_eq!(
                events::read(journal, None).unwrap(),
                json!({"cursor":cursor,"entries":[]})
            );
            assert_eq!(
                events::read(journal, Some(cursor - 1)).unwrap()["entries"],
                json!([{"seq":cursor,"kind":"health","spawn_id":9,"percent":84}])
            );
            let events = app.world().resource::<AgentEvents>();
            assert_eq!(
                events
                    .0
                    .snapshot(state.world(), state.connection_revision + 1),
                json!({"cursor":0,"entries":[]})
            );
        } else {
            assert!(status["agent"].is_null());
        }
        drop_and_wait_for_status(app);
        clean(&root);
    }
}
