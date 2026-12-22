use super::*;
use crate::{
    character::{Held, testing as model},
    testing,
    zone_light::Sunlight,
};
use bevy::core_pipeline::tonemapping::Tonemapping;

const fn light(x: f32, radius: f32, rgb: [f32; 3]) -> PassLight {
    PassLight {
        position: [x, 0.0, 5.0],
        radius,
        rgb,
    }
}

fn inputs() -> BaseInputs {
    BaseInputs::new(
        [0.1, 0.1, 0.2],
        [0.05; 3],
        [0.0; 3],
        Some(Sunlight {
            rgb: [0.3, 0.2, 0.1],
            toward: [0.0, 0.6, 0.8],
        }),
    )
}

#[test]
fn a_tag_names_the_three_lights_strongest_where_a_character_stands() {
    let lamp = |x| light(x, 20.0, [1.0; 3]);
    let slots = |tag: u32| [0, 1, 2].map(|slot| tag >> (slot * SLOT) & 1023);
    let mut lights = vec![lamp(40.0), lamp(10.0), lamp(300.0), lamp(20.0)];
    let near = tag(Vec3::ZERO, &lights);
    assert_eq!(near & LIT, LIT);
    assert_eq!(slots(near), [3, 5, 2]);
    // A far light counts by its radius, not by whether it reaches.
    lights[2].radius = 1.0e6;
    assert_eq!(slots(tag(Vec3::ZERO, &lights)), [4, 3, 5]);
    // The last light a tag can name, and a character no light is near.
    lights = vec![lamp(500.0); MOST - 1];
    lights.push(lamp(1.0));
    assert_eq!(slots(tag(Vec3::ZERO, &lights))[0], 1023);
    assert_eq!(slots(tag(Vec3::ZERO, &[])), [0; 3]);
}

#[test]
fn a_zone_s_characters_and_what_they_hold_carry_its_light_and_a_figure_does_not() {
    let mut app = testing::app();
    let world = app.world_mut();
    model::stores(world);
    let prepared = model::prepared(world);
    let [own, other, figure] = [0, 1, 2].map(|_| model::drawn(world, &prepared));
    world.entity_mut(own).insert(Player);
    world
        .entity_mut(other)
        .insert(Transform::from_xyz(100.0, 0.0, 0.0));
    let held = world.spawn_empty().id();
    let blade = world.spawn((Mesh3d::default(), ChildOf(held))).id();
    world.get_mut::<AnimatedCharacter>(other).unwrap().held[0] = Some(Held {
        number: 10,
        entity: held,
        point: eq_client_assets::characters::Attachment::RightHand,
    });
    let mut nearby = NearbyEntities::default();
    nearby.rendered.insert(9, other);
    world.insert_resource(nearby);
    let mut scene = SceneLights::new("befallen".into(), Vec::new(), None);
    let lamp = light(100.0, 20.0, [1.0; 3]);
    scene.set_actors(Some((inputs(), vec![light(0.0, 20.0, [1.0; 3]), lamp])));
    world.insert_resource(scene);
    app.add_systems(Update, update);
    app.update();
    let part = |app: &App, root| {
        let part = app.world().get::<AnimatedCharacter>(root).unwrap().parts[0].entity;
        app.world().get::<MeshTag>(part).map(|tag| tag.value)
    };
    let pair = |first: u32, second: u32| Some(LIT | first | second << SLOT);
    assert_eq!(part(&app, own), pair(2, 3));
    assert_eq!(part(&app, other), pair(3, 2));
    assert_eq!(
        app.world().get::<MeshTag>(blade).map(|tag| tag.value),
        pair(3, 2)
    );
    assert_eq!(part(&app, figure), None);
    let picture = app.world().resource::<Assets<Image>>().get(LIGHTS.id());
    assert!(picture.is_none(), "drawn without the picture registered");

    // Outdoors, or seeing the world clearly, their textures show whole.
    app.world_mut()
        .resource_mut::<SceneLights>()
        .set_actors(None);
    app.update();
    assert_eq!(part(&app, own), Some(0));
    assert_eq!(part(&app, other), Some(0));
}

#[test]
#[ignore = "requires a GPU adapter, but no desktop window or game session"]
fn a_character_is_drawn_by_its_own_light_and_others_by_their_texture() {
    draw(bevy::render::settings::WgpuSettings::default());
    draw(testing::direct3d());
}

fn draw(settings: bevy::render::settings::WgpuSettings) {
    const SKIN: [u8; 3] = [200, 120, 80];
    let mut app = testing::gpu_app_with(settings, |app| {
        crate::shader_edits::install(app);
        app.insert_resource(ClearColor(Color::BLACK));
        app.world_mut()
            .resource_mut::<Assets<Image>>()
            .insert(LIGHTS.id(), picture(vec![0.0; ROW * ROWS]))
            .unwrap();
    });
    let target = testing::target(&mut app);
    app.world_mut().spawn((
        Camera3d::default(),
        Transform::from_xyz(0.0, 0.0, 10.0),
        bevy::camera::RenderTarget::from(target.clone()),
        Tonemapping::None,
        Msaa::Off,
    ));
    let mesh = Mesh::from(Rectangle::new(40.0, 40.0));
    let mesh = app.world_mut().resource_mut::<Assets<Mesh>>().add(mesh);
    let mut material = StandardMaterial {
        base_color: Color::srgb_u8(SKIN[0], SKIN[1], SKIN[2]),
        unlit: true,
        ..default()
    };
    takes_light(&mut material);
    let material = app
        .world_mut()
        .resource_mut::<Assets<StandardMaterial>>()
        .add(material);
    let body = app
        .world_mut()
        .spawn((Mesh3d(mesh), MeshMaterial3d(material)))
        .id();
    assert_eq!(testing::pixel(&mut app, &target)[..3], SKIN);

    // The wall faces the camera: a lamp ahead of it lights it, and one behind
    // it doesn't. The first lamp in the list is another character's.
    let ahead = light(3.0, 8.0, [0.9, 0.5, 0.1]);
    let mut behind = light(0.0, 90.0, [0.0, 1.0, 1.0]);
    behind.position[2] = -5.0;
    let lights = [light(0.0, 1.0e4, [1.0; 3]), ahead, behind];
    for (inputs, own) in [(inputs(), 1), (inputs(), 2)] {
        let rows = rows(inputs, &lights);
        app.world_mut()
            .resource_mut::<Assets<Image>>()
            .insert(LIGHTS.id(), picture(rows))
            .unwrap();
        app.world_mut()
            .entity_mut(body)
            .insert(MeshTag::new(LIT | (own + 2)));
        let facing = [0.0, 0.0, 1.0];
        let base = crate::zone_light::Effect::Model([0.0; 3]).base_light(
            [0, 0, 0, 255],
            inputs,
            Some(facing),
        );
        let lamp = crate::zone_light::point_light(&lights[own as usize], [0.0; 3], facing);
        let drawn = testing::pixel(&mut app, &target);
        println!("light {own}: {drawn:?}");
        for channel in 0..3 {
            let sum = (base[channel] + lamp[channel]).min(1.0);
            let wanted = sum * f32::from(SKIN[channel]);
            assert!(
                (f32::from(drawn[channel]) - wanted).abs() <= 2.0,
                "{} for {wanted}",
                drawn[channel]
            );
        }
    }
}
