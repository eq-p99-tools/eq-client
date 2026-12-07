use super::*;

#[test]
fn camera_shake_samples_three_axes_then_restores_the_moving_camera_pose() {
    use crate::online::{self, OnlineState, testing};
    use crate::real_clock::TestNow;
    use bevy::mesh::skinning::SkinnedMeshInverseBindposes;
    let mut app = crate::testing::app();
    let (sender, receiver) = std::sync::mpsc::channel();
    let mut state = OnlineState::new(true);
    testing::admit(&mut state, 1, testing::player(7));
    let start = Instant::now();
    app.insert_resource(state)
        .insert_resource(TestNow(start))
        .insert_resource(online::Updates(std::sync::Mutex::new(Some(receiver))))
        .init_resource::<Assets<Mesh>>()
        .init_resource::<Assets<SkinnedMeshInverseBindposes>>()
        .init_resource::<Assets<StandardMaterial>>()
        .add_systems(Update, online::receive);
    let base = Transform::from_xyz(30., 90., -14.).with_rotation(Quat::from_rotation_y(0.7));
    let orbit = OrbitCamera {
        focus: Vec3::ZERO,
        radius: 10.,
        yaw: 0.,
        pitch: 0.,
        pulled: None,
        view: default(),
        look: 0.,
    };
    let entity = app
        .world_mut()
        .spawn((base, GlobalTransform::from(base), orbit))
        .id();
    // First sample follows the native 15-bit generator with a local seed of 1.
    let mut packet = 20u32.to_le_bytes().to_vec();
    packet.extend_from_slice(&4.0f32.to_le_bytes());
    let event = eq_network_game::world::titanium_update(0x0937, &packet)
        .unwrap()
        .unwrap();
    sender
        .send(eq_client_core::WorldUpdate::Game(event))
        .unwrap();
    app.update();
    let expected = [41u16, 18467, 6334].map(|sample| (f32::from(sample) / 32767. - 0.5) * 4.);
    let offset = Vec3::from_array(eq_client_core::render_vector(expected));
    let view = app.world().get::<GlobalTransform>(entity).unwrap();
    assert!(
        view.translation()
            .abs_diff_eq(base.translation + offset, 0.0001)
    );
    assert!(view.rotation().abs_diff_eq(base.rotation, 0.0001));
    assert_eq!(*app.world().get::<Transform>(entity).unwrap(), base);
    let moved = base.with_translation(Vec3::splat(40.));
    *app.world_mut().get_mut::<Transform>(entity).unwrap() = moved;
    app.insert_resource(TestNow(start + Duration::from_millis(21)));
    app.update();
    app.insert_resource(TestNow(start + Duration::from_millis(22)));
    app.update();
    assert_eq!(
        app.world()
            .get::<GlobalTransform>(entity)
            .unwrap()
            .translation(),
        moved.translation
    );
}

#[test]
fn camera_shake_obeys_duration_and_native_overlap_priority() {
    let mut shake = Shake::default();
    let start = Instant::now();
    let ms = Duration::from_millis;
    shake.receive(ms(40), 4., start);
    assert!(shake.offset(start + ms(10)).is_some());
    assert_eq!(shake.remaining_ms, 30);
    shake.receive(ms(500), 2., start + ms(15));
    assert_eq!(shake.remaining_ms, 30);
    shake.receive(ms(20), 8., start + ms(20));
    assert!(shake.offset(start + ms(25)).is_some());
    assert_eq!(shake.remaining_ms, 15);
    shake.receive(ms(100), 8., start + ms(30));
    assert!(shake.offset(start + ms(129)).is_some());
    assert_eq!(shake.remaining_ms, 1);
    // The final poll draws its sample before checking the elapsed clock.
    assert!(shake.offset(start + ms(131)).is_some());
    assert_eq!(shake.offset(start + ms(132)), None);
    shake.receive(ms(4), 1., start + ms(133));
    assert!(shake.offset(start + ms(137)).is_some());
    assert_eq!(shake.offset(start + ms(138)), None);
}
