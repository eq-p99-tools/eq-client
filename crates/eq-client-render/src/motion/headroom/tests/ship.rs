//! Actual movement input on the installed Erud's Crossing ship.
use super::*;

fn player(app: &App) -> eq_client_core::WorldPosition {
    app.world()
        .resource::<online::OnlineState>()
        .world()
        .player()
        .unwrap()
        .position
}

fn prepare(x: f32, y: f32, heading: f32, speed: f32) -> (App, mpsc::Receiver<ClientCommand>) {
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
        x,
        y,
        z: 5.0,
        heading,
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
    let spawned = WorldEvent::Spawns(vec![npc]);
    let changes = eq_client_core::movement::Carriers::default().observe(
        &spawned,
        GameDialect::Titanium,
        Instant::now(),
    );
    testing::news(&mut online, [spawned, WorldEvent::Carriers(changes)]);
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
    controls.granted.speed = Some(speed);
    controls.vertical.airborne = Some(AirborneController::default());
    (app, receiver)
}

// The short carrier-body ceiling sweep can already stop the proposal.
// Independently test the intended ducked stride, including its actual
// deck height, even when the move-end check saw only a stationary body.
fn check_lower_opening(app: &App, at: eq_client_core::WorldPosition) {
    let world = app.world().resource::<Collision>().0.as_ref().unwrap();
    let feet = Vec3::from_array(eq_client_core::render_position(at)) - Vec3::Y * HUMAN.feet_offset;
    let next = feet + Vec3::from_array(eq_client_core::render_vector([0.0, -0.64, 0.0]));
    let (id, floor) = world.spawn_floor(next, 0.5, 0.5).unwrap();
    assert_eq!(id, 96);
    let one_step = (feet, next.with_y(floor));
    let refusal = refused(
        InstalledClient::Titanium,
        world,
        (&HUMAN, HUMAN.feet_offset),
        one_step,
        (true, false),
    )
    .expect("the intended ducked step also lacks room");
    assert_eq!(refusal.room, 5.25);
    assert!(refusal.ceiling.unwrap() - refusal.floor.unwrap() < refusal.room);
}

#[test]
#[ignore = "requires EQ_PROBE_INSTALL"]
fn the_aft_refusal_ducks_then_holds_in_the_lower_rigging_and_can_stand_on_open_deck() {
    let (mut app, receiver) = prepare(611.2, -1792.0, 256.0, 12.8);
    let clear_deck = player(&app);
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
        if !requested.is_empty() || matches!(frame, 0 | 10 | 60 | 119) {
            println!(
                "frame={frame} after={after:?} request={requested:?} held={:?} linked={:?}",
                controls.sample.held,
                controls.carrier.boat.map(|boat| boat.sample.spawn_id)
            );
        }
        if frame <= 60 {
            assert_eq!(
                controls.carrier.boat.map(|boat| boat.sample.spawn_id),
                Some(96)
            );
        }
        let world = app.world_mut();
        let mut shown = world.query_filtered::<&mut Transform, With<Player>>();
        shown.single_mut(world).unwrap().translation =
            Vec3::from_array(eq_client_core::render_position(after));
        if blocked {
            assert_eq!((after.x, after.y), (before.x, before.y));
            if ducked.is_none() {
                first_refusal.get_or_insert(frame);
            }
        }
        if ducked.is_some_and(|y| after.y < y) && after.y == before.y && deep_refusal.is_none() {
            check_lower_opening(&app, after);
            deep_refusal = Some(after.y);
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
        // Hold the actual duck in the low opening beyond its deadline.
        // Then test stand-up on the known-clear part of this same deck.
        // A same-admission placement isolates the return geometry from
        // the separate question of which path gets a rider out.
        if frame == 60 {
            assert!(stood.is_none());
            assert!(
                deep_refusal.is_some(),
                "{first_refusal:?} {ducked:?} {after:?}"
            );
            let world = app.world_mut();
            world.resource_mut::<ButtonInput<KeyCode>>().reset_all();
            testing::place(&mut world.resource_mut::<online::OnlineState>(), clear_deck);
            world.resource_mut::<Controls>().rebase();
            world
                .query_filtered::<&mut Transform, With<Player>>()
                .single_mut(world)
                .unwrap()
                .translation = Vec3::from_array(eq_client_core::render_position(clear_deck));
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

#[test]
#[ignore = "requires EQ_PROBE_INSTALL"]
fn holding_forward_through_a_bow_jump_never_strands_the_rider_without_support() {
    let (mut app, receiver) = prepare(618.75, -1703.5, 0.0, 29.87);
    let initial = player(&app);
    let start = Instant::now();
    let mut in_flight = false;
    let mut descended = false;
    let mut landed = false;
    let mut stop = None;
    let mut previous = initial;
    for frame in 0..60 {
        {
            let mut keys = app.world_mut().resource_mut::<ButtonInput<KeyCode>>();
            if frame == 2 {
                keys.press(KeyCode::Space);
            } else if frame == 3 {
                keys.release(KeyCode::Space);
            } else if frame == 42 {
                keys.release(KeyCode::KeyW);
            } else if frame == 50 {
                keys.press(KeyCode::KeyS);
            }
        }
        app.world_mut().resource_mut::<Controls>().test.now =
            Some(start + Duration::from_millis(frame * 50));
        app.update();
        for requested in accepted_commands(&mut app, &receiver) {
            match requested {
                Posture::Ducking => posture(&mut app, PostureState::Ducking),
                Posture::Standing => posture(&mut app, PostureState::Standing),
                Posture::Sitting => panic!("unexpected sit"),
            }
        }
        let at = player(&app);
        let world = app.world_mut();
        let origin = Vec3::from_array(eq_client_core::render_position(at));
        let feet = origin - Vec3::Y * HUMAN.feet_offset;
        let supported = world
            .resource::<Collision>()
            .0
            .as_ref()
            .unwrap()
            .support(feet)
            .is_some_and(|z| (z - feet.y).abs() < 0.05);
        world
            .query_filtered::<&mut Transform, With<Player>>()
            .single_mut(world)
            .unwrap()
            .translation = origin;
        if frame >= 2 && !supported {
            assert!(
                at.y != previous.y || (at.z - previous.z).abs() > 0.001,
                "held input froze unsupported feet at {at:?}"
            );
            in_flight = true;
            descended |= at.z < previous.z - 0.01;
        } else if in_flight && supported {
            landed = true;
        }
        if frame == 41 {
            assert!(
                landed && supported,
                "expected a supported stop near the bow, got {at:?}"
            );
            assert!(at.y > initial.y + 20.);
            stop = Some(at);
        }
        if (42..50).contains(&frame) {
            let stop = stop.unwrap();
            assert!((at.z - stop.z).abs() < 0.05 && (at.y - stop.y).abs() < 0.05);
        }
        previous = at;
    }
    assert!(in_flight && descended && landed);
    let stop = stop.unwrap();
    assert!(previous.y < stop.y - 2. && previous.z < stop.z);
}
