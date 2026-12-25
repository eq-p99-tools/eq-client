use super::*;
use crate::online::testing as session;
use eq_client_core::{WorldEvent, maps::Watches};

fn lens() -> PerspectiveProjection {
    PerspectiveProjection {
        far: 250.0,
        ..default()
    }
}

#[test]
fn far_watch_survives_the_actor_cutoff_for_living_and_dead_spawns() {
    for kind in [
        SpawnKind::Npc,
        SpawnKind::Player,
        SpawnKind::NpcCorpse,
        SpawnKind::PlayerCorpse,
    ] {
        let mut online = OnlineState::new(true);
        session::admit(&mut online, 3, session::player(1));
        let mut record = session::pet(2, 1);
        record.race = 1;
        record.pet_owner = None;
        record.kind = kind;
        record.position.x = 2_000.0;
        session::spawns(&mut online, vec![record]);
        let world = online.world();
        let spawn = world.spawn(2).unwrap();
        // The ordinary scene really would have evicted this body.
        let visible = eq_client_core::entities::nearby(
            [&spawn.state],
            1,
            eq_client_core::WorldPosition::default(),
            &std::collections::BTreeSet::from([2]),
            lens().far,
            32,
        );
        assert_eq!(visible, [] as [u16; 0]);
        let mut names = Watches::default();
        names.add("Gabober");
        let watched = |names: &Watches, on| {
            candidate(
                world,
                spawn,
                false,
                None,
                on && names.contains(&spawn.state.name),
            )
        };
        assert!(watched(&names, true));
        assert!(needs_copy(2_000.0, &lens(), false));
        assert!(needs_copy(2_000.0, &lens(), true));
        assert!(!watched(&names, false));
        names.remove("Gabober");
        assert!(!watched(&names, true));
    }
}

#[test]
fn watching_a_spawn_does_not_grant_see_invisible_or_reveal_an_unknown_body() {
    let mut online = OnlineState::new(true);
    session::admit(&mut online, 3, session::player(1));
    let mut hidden = session::pet(2, 1);
    hidden.race = 1;
    hidden.invisible = true;
    session::spawns(&mut online, vec![hidden]);
    let world = online.world();
    let spawn = world.spawn(2).unwrap();
    assert!(!candidate(world, spawn, false, None, true));
    assert!(candidate(world, spawn, true, None, true));
    assert!(!candidate(world, spawn, true, None, false));
    let mut unknown = spawn.clone();
    unknown.state.kind = SpawnKind::Unknown(99);
    assert!(!candidate(world, &unknown, true, None, true));
}

#[test]
fn visible_near_models_stay_on_their_normal_path_and_radially_clipped_ones_get_a_mask() {
    let lens = lens();
    assert!(!needs_copy(120.0, &lens, true));
    assert!(!needs_copy(lens.far, &lens, true));
    assert!(needs_copy(120.0, &lens, false));
    for depth in [-4.0, 0.0, lens.near, f32::NAN, f32::INFINITY] {
        assert!(!needs_copy(depth, &lens, false));
    }
}

fn example(spawn: &Spawn, world: &ClientWorld) -> Distant {
    Distant {
        id: spawn.state.spawn_id,
        source: DrawnSpawn::of(spawn),
        session: world.session_id(),
        zone_scale: world.classic_model_scale_flag(),
        scale: 1.0,
        mark: Mark {
            pivot: Entity::PLACEHOLDER,
            face: Entity::PLACEHOLDER,
        },
    }
}

#[test]
fn distant_mask_does_not_follow_a_reused_id_or_another_admission() {
    let mut online = OnlineState::new(true);
    session::admit(&mut online, 3, session::player(1));
    session::spawns(&mut online, vec![session::pet(2, 1)]);
    let model = example(online.world().spawn(2).unwrap(), online.world());
    let current = |world: &ClientWorld| world.spawn(2).is_some_and(|s| model.current(world, s));
    assert!(current(online.world()));
    session::news(&mut online, [WorldEvent::Despawn(2)]);
    assert!(!current(online.world()));
    session::spawns(&mut online, vec![session::pet(2, 1)]);
    assert!(!current(online.world()));
    session::admit(&mut online, 4, session::player(1));
    session::spawns(&mut online, vec![session::pet(2, 1)]);
    assert!(!current(online.world()));
}

#[test]
fn only_the_silhouette_lens_reaches_a_distant_body_and_its_edge_is_sampled() {
    let mut online = OnlineState::new(true);
    session::admit(&mut online, 3, session::player(1));
    session::spawns(&mut online, vec![session::pet(2, 1)]);
    let model = example(online.world().spawn(2).unwrap(), online.world());
    let lens = lens();
    let eye = Transform::IDENTITY;
    let view = View {
        eye: &eye,
        lens: &lens,
        pixels: 720.0,
    };
    let scene = Projection::Perspective(lens.clone());
    let mut mask = Mask::default();
    let point = Vec3::new(120.0, 3.0, -2_000.0);
    let sides = Vec3::splat(6.0);
    let pose = view.place(
        model.scale,
        sides,
        Transform::from_translation(point),
        &mut mask,
    );
    assert_eq!(pose.translation, point);
    let height =
        sides.y * pose.scale.y * view.pixels / (2.0 * view.depth(point) * (lens.fov / 2.0).tan());
    assert!((height - 3.0).abs() < 0.001);
    assert!(crate::camera::past_far(&scene, &eye, point));
    assert!(!crate::camera::past_far(
        &projection(&scene, mask.reach),
        &eye,
        point
    ));
    assert!(crate::camera::past_far(
        &projection(&scene, 0.0),
        &eye,
        point
    ));
}

#[test]
fn flat_and_upright_distant_bodies_shrink_with_distance_down_to_three_pixels() {
    let mut online = OnlineState::new(true);
    session::admit(&mut online, 3, session::player(1));
    session::spawns(&mut online, vec![session::pet(2, 1)]);
    let mut model = example(online.world().spawn(2).unwrap(), online.world());
    let mut stores = World::new();
    character::testing::stores(&mut stores);
    let lens = lens();
    let view = View {
        eye: &Transform::IDENTITY,
        lens: &lens,
        pixels: 720.0,
    };
    model.scale = 0.5;

    for axis in 0..3 {
        let mut vertices = [[0., 0., 0.], [0., 0., 0.], [0., 1., 0.]];
        vertices[0][axis] = -6.;
        vertices[1][axis] = 6.;
        let body = eq_client_assets::characters::CharacterAsset::testing_triangle(vertices);
        let asset = character::testing::prepared_from(&mut stores, body);
        let sides = asset.body_bounds(0.).sides;
        for depth in [400.0, 800.0, 6000.0] {
            let mut mask = Mask::default();
            let point = Vec3::new(0., 0., -depth);
            let pose = view.place(
                model.scale,
                sides,
                Transform::from_translation(point),
                &mut mask,
            );
            let pixels_per_unit = view.pixels / (2.0 * depth * (lens.fov * 0.5).tan());
            let direction = Quat::from_rotation_y(eq_client_core::model_yaw()) * Vec3::AXES[axis];
            let width = 12.0 * (direction * pose.scale).length() * pixels_per_unit;
            let natural = 12.0 * model.scale * pixels_per_unit;
            assert!(
                (width - natural.max(3.0)).abs() < 0.001,
                "depth {depth}, span {width}, natural {natural}"
            );
            assert_eq!(pose.translation, point);
            assert!(pose.scale.is_finite());
            assert!(pose.scale.cmpge(Vec3::splat(model.scale)).all());
            assert!(mask.reach > depth);
        }
    }
}

fn thin_body(size: Vec3) -> Vec3 {
    let mut stores = World::new();
    character::testing::stores(&mut stores);
    // Three vertices suffice to give the base piece these box dimensions.
    let body = eq_client_assets::characters::CharacterAsset::testing_triangle([
        (-0.5 * size).to_array(),
        (0.5 * size).to_array(),
        [0.0, 0.0, 0.0],
    ]);
    let asset = character::testing::prepared_from(&mut stores, body);
    asset.body_bounds(0.).sides
}

#[test]
fn each_side_of_a_distant_body_keeps_its_natural_size_or_three_mask_pixels() {
    let lens = lens();
    let view = View {
        eye: &Transform::IDENTITY,
        lens: &lens,
        pixels: 720.0,
    };
    for axis in 0..3 {
        let mut size = Vec3::new(0.25, 0.5, 0.75);
        size[axis] = 24.0;
        let body = thin_body(size);
        let scale = 0.5;
        // The model turns inside the root. The scale acts on those turned sides.
        let sides = (Quat::from_rotation_y(eq_client_core::model_yaw()) * size).abs();
        for depth in [700.0, 1500.0, 2400.0, 6000.0] {
            let mut mask = Mask::default();
            let original =
                Transform::from_xyz(23.0, -7.0, -depth).with_rotation(Quat::from_rotation_y(0.7));
            let placed = view.place(scale, body, original, &mut mask);
            let unit = view.pixels / (2.0 * depth * (lens.fov * 0.5).tan());
            let pixels = sides * placed.scale * unit;
            let expected = (sides * scale * unit).max(Vec3::splat(3.0));
            assert!(
                pixels.abs_diff_eq(expected, 0.001),
                "axis {axis}, depth {depth}: {pixels} vs {expected}"
            );
            assert_eq!(placed.translation, original.translation);
            assert_eq!(placed.rotation, original.rotation);
            assert!(mask.reach >= depth + pixels.max_element() / unit);
        }
    }
}

#[test]
fn a_thin_box_spans_mask_samples_even_end_on_and_between_pixel_centres() {
    let body = thin_body(Vec3::new(24.0, 0.25, 0.5));
    let lens = lens();
    let view = View {
        eye: &Transform::IDENTITY,
        lens: &lens,
        pixels: 720.0,
    };
    // The long model axis faces along root Z. Check the cross section
    // through its centre, both end on and broadside, as it crosses a pixel.
    for depth in [700.0, 1500.0, 2400.0] {
        let unit = view.pixels / (2.0 * depth * (lens.fov * 0.5).tan());
        for (yaw, side, width) in [(0.0, 0, 0.5), (std::f32::consts::FRAC_PI_2, 2, 24.0)] {
            for phase in [0.0, 0.125, 0.25, 0.5, 0.875] {
                let point = Vec3::new(phase / unit, -phase / unit, -depth);
                let pose =
                    Transform::from_translation(point).with_rotation(Quat::from_rotation_y(yaw));
                let placed = view.place(0.5, body, pose, &mut Mask::default());
                let sampled = |centre: f32, span: f32| {
                    let first = (centre - span * 0.5 - 0.5).ceil() + 0.5;
                    first + 1.0 < centre + span * 0.5
                };
                assert!(
                    sampled(
                        placed.translation.x * unit,
                        width * placed.scale[side] * unit
                    ),
                    "width at depth {depth}, yaw {yaw}, phase {phase}"
                );
                assert!(
                    sampled(placed.translation.y * unit, 0.25 * placed.scale.y * unit),
                    "height at depth {depth}, yaw {yaw}, phase {phase}"
                );
            }
        }
    }
}

#[test]
fn a_turned_pose_keeps_its_long_side_shrinking_past_the_draw_range() {
    use bevy::{ecs::system::RunSystemOnce, mesh::skinning::SkinnedMesh};

    let mut world = World::new();
    character::testing::stores(&mut world);
    world.init_resource::<Time>();
    world.init_resource::<crate::spellbook::SpellNames>();
    world.insert_resource(OnlineState::new(true));
    let body = eq_client_assets::characters::CharacterAsset::testing_triangle([
        [-6., -0.125, -0.25],
        [6., -0.125, 0.25],
        [0., 0.125, 0.],
    ]);
    let asset = character::testing::prepared_from(&mut world, body.clone());
    let root = character::testing::drawn(&mut world, &asset);
    let base = asset.body_bounds(0.);
    assert!(base.sides.abs_diff_eq(Vec3::new(0.5, 0.25, 12.), 0.001));
    world.entity_mut(root).insert(base);
    // The standing clip turns the triangle through a quarter turn in one second.
    for _ in 0..10 {
        world
            .resource_mut::<Time>()
            .advance_by(std::time::Duration::from_millis(100));
        world.run_system_once(character::animate).unwrap();
    }
    let skin = world.query::<&SkinnedMesh>().single(&world).unwrap();
    let joints: Vec<_> = skin
        .joints
        .iter()
        .map(|&joint| world.get::<Transform>(joint).unwrap().to_matrix())
        .collect();
    let turn = Quat::from_rotation_y(eq_client_core::model_yaw());
    let drawn = Vec3::AXES.map(|axis| {
        let (low, high) = body.extent(&joints, turn.inverse() * axis).unwrap();
        high - low
    });
    let drawn = Vec3::from_array(drawn);
    assert!(
        drawn.abs_diff_eq(Vec3::new(12., 0.25, 0.5), 0.001),
        "{drawn}"
    );
    let sides = world.get::<character::BodyBounds>(root).unwrap().sides;
    let mut lens = lens();
    lens.far = 630.0;
    let view = View {
        eye: &Transform::IDENTITY,
        lens: &lens,
        pixels: 720.0,
    };
    let unit = |depth: f32| view.pixels / (2.0 * depth * (lens.fov * 0.5).tan());
    let mut previous = drawn.x * unit(lens.far);
    for depth in [640., 700., 1000., 1500., 2400., 6000.] {
        assert!(needs_copy(depth, &lens, true));
        let placed = view.place(
            1.0,
            sides,
            Transform::from_xyz(0., 0., -depth),
            &mut Mask::default(),
        );
        let pixels = drawn * placed.scale * unit(depth);
        assert!(
            pixels.x <= previous + 0.001,
            "{depth}: {pixels} after {previous}"
        );
        assert!(
            pixels.abs_diff_eq((drawn * unit(depth)).max(Vec3::splat(3.)), 0.001),
            "{depth}: {pixels}"
        );
        previous = pixels.x;
    }
}

// Count only pixel centres strictly inside the projected triangle. A sample
// exactly on an edge may belong to its neighbour under the raster fill rule.
fn covers_sample([first, second, third]: [Vec2; 3]) -> bool {
    let crosses = |point: Vec2| {
        let edges = [(first, second), (second, third), (third, first)]
            .map(|(start, end)| (end - start).perp_dot(point - start));
        edges.iter().all(|&d| d > 0.) || edges.iter().all(|&d| d < 0.)
    };
    (-8_i16..=8)
        .any(|x| (-8_i16..=8).any(|y| crosses(Vec2::new(f32::from(x) + 0.5, f32::from(y) + 0.5))))
}

fn marked(world: &mut World) -> (Entity, Distant) {
    let mut online = OnlineState::new(true);
    session::admit(&mut online, 3, session::player(1));
    session::spawns(&mut online, vec![session::pet(2, 1)]);
    let mut model = example(online.world().spawn(2).unwrap(), online.world());
    let root = world
        .spawn((Transform::IDENTITY, Visibility::Inherited))
        .id();
    model.mark = Mark::spawn(&mut world.commands(), root);
    world.flush();
    (root, model)
}

fn mark_triangles(world: &World, mark: &Mark, body: Transform) -> Vec<[Vec3; 3]> {
    assert_eq!(
        world.get::<Visibility>(mark.pivot),
        Some(&Visibility::Inherited)
    );
    let pivot = world.get::<Transform>(mark.pivot).unwrap();
    let face = world.get::<Transform>(mark.face).unwrap();
    let matrix = body.to_matrix() * pivot.to_matrix() * face.to_matrix();
    let handle = &world.get::<Mesh3d>(mark.face).unwrap().0;
    let mesh = world.resource::<Assets<Mesh>>().get(handle).unwrap();
    let points = mesh
        .attribute(Mesh::ATTRIBUTE_POSITION)
        .unwrap()
        .as_float3()
        .unwrap();
    let indices: Vec<_> = mesh.indices().unwrap().iter().collect();
    indices
        .as_chunks::<3>()
        .0
        .iter()
        .map(|triangle| triangle.map(|i| matrix.transform_point3(Vec3::from_array(points[i]))))
        .collect()
}

#[test]
fn a_thin_moving_sheet_covers_mask_samples_throughout_its_animation() {
    let mut world = World::new();
    character::testing::stores(&mut world);
    let (_, model) = marked(&mut world);
    let lens = lens();
    let view = View {
        eye: &Transform::IDENTITY,
        lens: &lens,
        pixels: 720.,
    };
    let body = eq_client_assets::characters::CharacterAsset::testing_triangle([
        [-6., -0.125, -0.25],
        [6., 0.125, 0.25],
        [0., 0.001, 0.],
    ]);
    let turn = Quat::from_rotation_y(eq_client_core::model_yaw());
    let focal = view.pixels / (2. * (lens.fov * 0.5).tan());
    let project = |p: Vec3| p.truncate() * (focal / -p.z);
    let mut missed = 0;
    let mut thin = 0;
    for frame in 0_u16..60 {
        // A full two-second standing cycle. Hang the raised joint at the origin.
        let time = f32::from(frame) / 30.;
        let sample = body.pose("P01", time);
        let vertices = [0, 1, 2].map(|i| turn * Vec3::from_array(sample[0].positions[i]) - Vec3::Y);
        let bounds = character::BodyBounds::measure(&body, &body.joints("P01", time, true), -1.);
        let [a, b, c] = vertices;
        let centre = (a.min(b).min(c) + a.max(b).max(c)) * 0.5;
        assert!(bounds.centre.unwrap().abs_diff_eq(centre, 0.001));
        for depth in [700., 1000., 1500., 2000., 2400.] {
            for phase in [0., 0.125, 0.25, 0.5, 0.875] {
                let offset = phase * depth / focal;
                let pose = Transform::from_xyz(offset, -offset, -depth);
                let placed = model.draw(
                    &mut world.commands(),
                    &view,
                    &bounds,
                    pose,
                    &mut Mask::default(),
                );
                world.flush();
                let mark = mark_triangles(&world, &model.mark, placed);
                let covered = mark.iter().any(|face| covers_sample(face.map(project)));
                let triangle = |root: Transform| vertices.map(|p| project(root.transform_point(p)));
                thin += usize::from(!covers_sample(triangle(pose)));
                missed += usize::from(!covered && !covers_sample(triangle(placed)));
            }
        }
    }
    assert!(thin > 0, "the fixture must exercise a body between samples");
    assert_eq!(missed, 0, "frames and pixel offsets with an empty mask");
}

#[test]
fn the_opaque_mark_faces_the_eye_at_the_pose_centre_only_on_the_mask_layer() {
    let mut world = World::new();
    character::testing::stores(&mut world);
    let (root, model) = marked(&mut world);
    let mark = &model.mark;
    assert_eq!(
        world.get::<ChildOf>(mark.face).unwrap().parent(),
        mark.pivot
    );
    assert_eq!(world.get::<ChildOf>(mark.pivot).unwrap().parent(), root);
    assert_eq!(
        world.get::<RenderLayers>(mark.face),
        Some(&RenderLayers::layer(MASK_LAYER))
    );
    assert!(world.get::<NotShadowCaster>(mark.face).is_some());
    let pick = world.get::<Pickable>(mark.face).unwrap();
    assert!(!pick.should_block_lower && !pick.is_hoverable);
    let handle = &world
        .get::<MeshMaterial3d<StandardMaterial>>(mark.face)
        .unwrap()
        .0;
    let ink = world
        .resource::<Assets<StandardMaterial>>()
        .get(handle)
        .unwrap();
    assert_eq!(ink.alpha_mode, AlphaMode::Opaque);
    assert_eq!(ink.base_color, crate::map::TRACKED_INK);
    assert!(ink.unlit);

    let lens = lens();
    let eye = Transform::from_xyz(12., 2., -15.).looking_at(Vec3::ZERO, Vec3::Y);
    let view = View {
        eye: &eye,
        lens: &lens,
        pixels: 720.,
    };
    let centre = Vec3::new(-0.1, 0.25, 5.);
    let bounds = character::BodyBounds {
        sides: Vec3::new(0.25, 0.5, 25.),
        centre: Some(centre),
    };
    for depth in [640., 1000., 2400.] {
        let pose = Transform::from_translation(eye.translation + eye.forward() * depth)
            .with_rotation(Quat::from_rotation_y(0.7));
        let mut coverage = coverage::default();
        let placed = model.draw(&mut world.commands(), &view, &bounds, pose, &mut coverage);
        world.flush();
        let middle = placed.transform_point(centre);
        assert!(coverage.reach > view.depth(middle));
        let unit = view.pixels / (2. * view.depth(middle) * (lens.fov * 0.5).tan());
        let triangles = mark_triangles(&world, mark, placed);
        assert_eq!(triangles.len(), 2);
        for point in triangles.into_iter().flatten() {
            let delta = eye.rotation.inverse() * (point - middle) * unit;
            assert!(
                delta.abs().abs_diff_eq(Vec3::new(1.5, 1.5, 0.), 0.001),
                "{delta}"
            );
        }
    }
    world.despawn(root);
    assert!(world.get_entity(mark.face).is_err());
    assert!(world.get_entity(mark.pivot).is_err());
}

#[test]
fn distant_marks_share_their_art_and_hide_without_a_measured_pose() {
    let mut world = World::new();
    character::testing::stores(&mut world);
    let (_, first) = marked(&mut world);
    let (_, second) = marked(&mut world);
    let mesh = |model: &Distant| world.get::<Mesh3d>(model.mark.face).unwrap().0.id();
    let ink = |model: &Distant| {
        world
            .get::<MeshMaterial3d<StandardMaterial>>(model.mark.face)
            .unwrap()
            .0
            .id()
    };
    assert_eq!(mesh(&first), mesh(&second));
    assert_eq!(ink(&first), ink(&second));
    let lens = lens();
    let view = View {
        eye: &Transform::IDENTITY,
        lens: &lens,
        pixels: 720.,
    };
    let pose = Transform::from_xyz(0., 0., -1500.);
    for centre in [Some(Vec3::ZERO), None, Some(Vec3::Y)] {
        let bounds = character::BodyBounds {
            sides: Vec3::ONE,
            centre,
        };
        first.draw(
            &mut world.commands(),
            &view,
            &bounds,
            pose,
            &mut Mask::default(),
        );
        world.flush();
        let visible = *world.get::<Visibility>(first.mark.pivot).unwrap() != Visibility::Hidden;
        assert_eq!(visible, centre.is_some());
    }
}
