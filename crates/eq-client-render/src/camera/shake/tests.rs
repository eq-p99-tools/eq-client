use super::*;

#[test]
fn camera_shake_samples_three_axes_then_restores_the_moving_camera_pose() {
    let mut app = App::new();
    install(&mut app);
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
    let mut shake = app.world_mut().resource_mut::<Shake>();
    shake.receive(Duration::from_secs(20), 4., Instant::now());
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
    app.world_mut().resource_mut::<Shake>().clear();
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
    let start = shake.epoch;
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
