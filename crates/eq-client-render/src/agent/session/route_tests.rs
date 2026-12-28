//! Exercise the scheduled graphical input system with a selected native body.
use super::*;
use crate::{
    Collision, Player,
    motion::{
        Controls,
        body_model::{Selected, identity, tests::header},
        input,
    },
    online::testing::{admit, news},
    real_clock::TestNow,
};
use bevy::prelude::{App, ButtonInput, KeyCode, Transform, Update, With};
use eq_client_assets::{body::DefinitionRadius, regions::ZoneRegions, ui::InstalledClient};
use eq_client_core::movement::CollisionWorld;
use eq_client_movement::{
    body_model::NativeBody,
    driver::GuidanceFailure,
    fixtures::{HeldRoutes, route_scene},
};

fn scene(start: Instant, jobs: Arc<HeldRoutes>, enclosed: bool) -> App {
    let (mut app, _) = crate::motion::tests::fixture();
    let mut online = OnlineState::new(true);
    let mut player = testing::player(7);
    player.position = eq_client_core::world_position([0., 3.75, 0.], 0.);
    player.posture = Some(PostureState::Standing);
    admit(&mut online, 4, player);
    news(
        &mut online,
        [
            header(Some(0)),
            WorldEvent::BuffSnapshot(Vec::new()),
            WorldEvent::Posture {
                spawn_id: 7,
                posture: PostureState::Standing,
            },
            WorldEvent::HealthPercent {
                spawn_id: 7,
                percent: 95,
            },
            WorldEvent::ControlAnswer(Admitted {
                session_id: 4,
                event: ControlAnswer::Stun {
                    revision: 0,
                    state: StunState::Clear,
                },
            }),
        ],
    );
    online.regions = ZoneRegions::test_region_above(-100.);
    let native = NativeBody::read(
        DefinitionRadius::for_testing(3.),
        "",
        "HUM",
        identity(online.world()).unwrap(),
    )
    .unwrap();
    let selected = Selected::testing(native);
    let dimensions = selected.dimensions(online.world()).unwrap();
    let origin = bevy::prelude::Vec3::Y * dimensions.feet_offset;
    assert!(
        selected
            .query(
                InstalledClient::Titanium,
                online.world(),
                &online.regions,
                origin
            )
            .is_some()
    );
    let world = app.world_mut();
    let entity = world
        .query_filtered::<bevy::prelude::Entity, With<Player>>()
        .single(world)
        .unwrap();
    world
        .entity_mut(entity)
        .insert((selected, dimensions, Transform::from_translation(origin)));
    world.resource_mut::<ButtonInput<KeyCode>>().reset_all();
    let mut runtime = host(start);
    let session = runtime.session.as_mut().unwrap();
    session.driver = AgentMovement::with_background(jobs);
    lock(&session.controller).arm(0);
    let collision = CollisionWorld::new(route_scene(enclosed))
        .unwrap()
        .with_liquids(crate::scene_collision::ZoneLiquids(online.regions.clone()));
    app.insert_resource(online)
        .insert_resource(runtime)
        .insert_resource(Collision(Some(collision)))
        .add_systems(Update, input);
    app
}

fn navigate(app: &mut App, start: Instant, ms: u64) {
    let controller = app
        .world()
        .resource::<Runtime>()
        .session
        .as_ref()
        .unwrap()
        .controller
        .clone();
    let mut agent = lock(&controller);
    let sender = Outbox::new(None);
    let mut online = app.world_mut().resource_mut::<OnlineState>();
    let step = agent
        .beat(frame(&mut online.world, &sender, start, ms))
        .unwrap()
        .request
        .unwrap();
    let reply = AgentActionReply {
        agent_id: step.agent_id,
        session_id: step.session_id,
        control_epoch: step.control_epoch,
        tick_id: step.tick_id,
        policy_version: 1,
        intent: AgentIntent {
            locomotion: LocomotionIntent::NavigateTo {
                x: 0.,
                y: 20.,
                z: 0.,
                stop_radius: 1.,
            },
            ..AgentIntent::default()
        },
    };
    assert!(
        agent
            .reply(frame(&mut online.world, &sender, start, ms), reply)
            .unwrap()
    );
}

#[test]
fn graphical_input_keeps_one_search_across_a_long_frame_and_reports_a_blocked_route() {
    for enclosed in [false, true] {
        let jobs = Arc::new(HeldRoutes::default());
        let start = Instant::now();
        let mut app = scene(start, jobs.clone(), enclosed);
        for ms in [0, 50, 260, 520, 550, 570, 620, 670] {
            let now = start + Duration::from_millis(ms);
            app.insert_resource(TestNow(now));
            app.world_mut().resource_mut::<Controls>().test.now = Some(now);
            if matches!(ms, 0 | 260 | 570) {
                navigate(&mut app, start, ms);
            }
            app.update();
            let mut runtime = app.world_mut().resource_mut::<Runtime>();
            let session = runtime.session.as_mut().unwrap();
            let driver = &mut session.driver;
            if ms <= 550 {
                assert!(driver.searching() && !driver.blocked());
                if ms == 520 {
                    assert_eq!(
                        lock(&session.controller).motion(now),
                        &LocomotionIntent::Idle
                    );
                    assert_eq!(jobs.run(), 1);
                }
            } else if !enclosed {
                assert!(!driver.searching() && !driver.blocked());
                assert_eq!(jobs.run(), 0);
                break;
            } else if driver.blocked() {
                assert!(
                    matches!(driver.failure(), Some(GuidanceFailure::Route(reason)) if !reason.is_empty())
                );
                assert!(driver.warning(now).is_none());
                break;
            } else {
                jobs.run();
            }
        }
        let runtime = app.world().resource::<Runtime>();
        assert_eq!(runtime.session.as_ref().unwrap().driver.blocked(), enclosed);
    }
}
