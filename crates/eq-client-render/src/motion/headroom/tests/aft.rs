//! Actual movement input on the installed Erud's Crossing aft deck.
use super::*;

fn player(app: &App) -> eq_client_core::WorldPosition {
    app.world()
        .resource::<online::OnlineState>()
        .world()
        .player()
        .unwrap()
        .position
}

fn prepare() -> (App, mpsc::Receiver<ClientCommand>) {
    let (mut app, receiver) = app(InstalledClient::Titanium, 100.0);
    let (_, ship) = crate::probes::sails::ship();
    let pose = eq_client_core::WorldPosition {
        x: 612.0,
        y: -1781.0,
        z: -17.25,
        heading: 0.0,
    };
    let mut npc = testing::pet(96, 7);
    npc.race = 72;
    npc.pet_owner = None;
    npc.position = pose;
    let mut start = eq_client_core::WorldPosition {
        x: 611.2,
        y: -1792.0,
        z: 5.0,
        heading: 256.0,
    };
    let (_, deck) = ship
        .spawn_floor(
            Vec3::from_array(eq_client_core::render_position(start)),
            2.0,
            2.0,
        )
        .unwrap();
    start.z = deck + HUMAN.feet_offset;
    app.insert_resource(Collision(Some(ship)));
    let world = app.world_mut();
    let mut online = world.resource_mut::<online::OnlineState>();
    testing::spawns(&mut online, vec![npc]);
    testing::place(&mut online, start);
    let mut body = world.query_filtered::<&mut Transform, With<Player>>();
    let mut body = body.single_mut(world).unwrap();
    body.translation = Vec3::from_array(eq_client_core::render_position(start));
    body.rotation = Quat::from_rotation_y(eq_client_core::render_heading(start.heading));
    world
        .query::<&mut crate::OrbitCamera>()
        .single_mut(world)
        .unwrap()
        .yaw = eq_client_core::render_heading(start.heading) + std::f32::consts::PI;
    let mut options = world.resource_mut::<crate::options::OptionsState>();
    assert!(options.options.allow_auto_duck);
    options.options.allow_auto_stand = false;
    let mut controls = world.resource_mut::<Controls>();
    controls.test.sampling.span = Some(0.05);
    controls.granted.speed = Some(12.8);
    controls.vertical.airborne = Some(AirborneController::default());
    (app, receiver)
}

#[test]
#[ignore = "requires EQ_PROBE_INSTALL"]
fn the_aft_refusal_ducks_then_holds_in_the_lower_rigging_and_stands_back_on_open_deck() {
    let (mut app, receiver) = prepare();
    let start = Instant::now();
    let mut first_refusal = None;
    let mut ducked = None;
    let mut deep_refusal = None;
    let mut stood = None;
    for frame in 0..120 {
        app.world_mut().resource_mut::<Controls>().test.now =
            Some(start + Duration::from_millis(frame * 50));
        let before = player(&app);
        app.update();
        let blocked = app.world().resource::<Controls>().vertical.headroom_refused;
        let requested = accepted_commands(&mut app, &receiver);
        let after = player(&app);
        let controls = app.world().resource::<Controls>();
        println!(
            "frame={frame} before={before:?} after={after:?} blocked={blocked} request={requested:?} held={:?} linked={:?}",
            controls.sample.held, controls.carrier.boat
        );
        let world = app.world_mut();
        let mut shown = world.query_filtered::<&mut Transform, With<Player>>();
        shown.single_mut(world).unwrap().translation =
            Vec3::from_array(eq_client_core::render_position(after));
        if blocked {
            assert_eq!((after.x, after.y), (before.x, before.y));
            if ducked.is_none() {
                first_refusal.get_or_insert(frame);
            } else {
                if after.y < ducked.unwrap() {
                    deep_refusal.get_or_insert(after.y);
                }
            }
        }
        for request in requested {
            match request {
                Posture::Ducking => {
                    assert_eq!(Some(frame - 1), first_refusal);
                    assert!(ducked.replace(after.y).is_none());
                    posture(&mut app, PostureState::Ducking);
                }
                Posture::Standing => {
                    assert!(frame > first_refusal.unwrap() + 40);
                    assert!(after.y > ducked.unwrap());
                    stood = Some(after.y);
                    posture(&mut app, PostureState::Standing);
                }
                Posture::Sitting => panic!("unexpected sit"),
            }
        }
        // Hold for more than two seconds inside the low opening, then
        // back out on the same deck. The clock alone cannot stand the rider.
        if frame == 60 {
            assert!(stood.is_none());
            assert!(
                deep_refusal.is_some(),
                "{first_refusal:?} {ducked:?} {after:?}"
            );
            let mut keys = app.world_mut().resource_mut::<ButtonInput<KeyCode>>();
            keys.release(KeyCode::KeyW);
            keys.press(KeyCode::KeyS);
        }
        if stood.is_some() {
            break;
        }
    }
    assert!(
        stood.is_some(),
        "{first_refusal:?} {ducked:?} {deep_refusal:?} end={:?}",
        player(&app)
    );
}
