use super::*;
use crate::online::testing as session;
use eq_client_core::{
    WorldEvent,
    clock::{Fog, ZoneSky},
};
use eq_network_game::appearance::AppearanceChange;

#[test]
fn a_surface_merged_with_others_writes_only_its_own_colours() {
    let mut mesh = Mesh::new(
        bevy::mesh::PrimitiveTopology::TriangleList,
        bevy::asset::RenderAssetUsages::default(),
    );
    mesh.insert_attribute(Mesh::ATTRIBUTE_POSITION, vec![[0.0_f32; 3]; 5]);
    write_colours(&mut mesh, 2, vec![[0.5; 4]; 2]);
    write_colours(&mut mesh, 0, vec![[0.25; 4]; 2]);
    let Some(bevy::mesh::VertexAttributeValues::Float32x4(colours)) =
        mesh.attribute(Mesh::ATTRIBUTE_COLOR)
    else {
        panic!("no vertex colours");
    };
    assert_eq!(
        colours,
        &[[0.25; 4], [0.25; 4], [0.5; 4], [0.5; 4], [1.0; 4]]
    );
    // So does a mesh of its own.
    write_colours(&mut mesh, 0, vec![[0.75; 4]; 5]);
    assert_eq!(mesh.attribute(Mesh::ATTRIBUTE_COLOR).unwrap().len(), 5);
}

fn colours_of(app: &App, mesh: &Handle<Mesh>) -> Vec<[f32; 4]> {
    match app
        .world()
        .resource::<Assets<Mesh>>()
        .get(mesh)
        .unwrap()
        .attribute(Mesh::ATTRIBUTE_COLOR)
    {
        Some(bevy::mesh::VertexAttributeValues::Float32x4(colours)) => colours.clone(),
        other => panic!("no vertex colours: {other:?}"),
    }
}

#[test]
#[allow(clippy::too_many_lines)] // Drive the real scene through the ordered light transitions.
fn the_scene_colours_vertices_by_baked_placed_and_carried_light() {
    let mut online = OnlineState::new(true);
    let mut own = session::player(7);
    own.appearance.light = 1;
    session::admit(&mut online, 5, own);
    session::news(
        &mut online,
        [WorldEvent::Sky(ZoneSky {
            sky: 0,
            time_type: 4,
            fog: [Fog {
                color: [0; 3],
                near: 0.0,
                far: 0.0,
            }; 4],
        })],
    );
    let placed = PlacedLight {
        position: [0.0, 10.0, 0.0],
        radius: 20.0,
        rgb: [0.9, 0.3, 0.2],
        level: 1.0,
    };
    let mut scene = SceneLights::new(online.world().zone().to_owned(), vec![placed], None);
    let mut meshes = Assets::<Mesh>::default();
    let positions = vec![[0.0, 0.0, 0.0], [100.0, 0.0, 0.0], [0.0, 0.0, 100.0]];
    let mesh = meshes.add(Mesh::new(
        bevy::mesh::PrimitiveTopology::TriangleList,
        bevy::asset::RenderAssetUsages::default(),
    ));
    // A palace vertex: light of its own, no ambient weight.
    let baked = [100, 50, 0, 0];
    scene.meshes.push(LitMesh {
        offset: 0,
        mesh: mesh.clone(),
        light: vec![baked; 3],
        placed_at: Some((positions.clone(), vec![[0.0, 1.0, 0.0]; 3])),
        additive: false,
    });

    let mut app = App::new();
    app.insert_resource(online)
        .insert_resource(scene)
        .insert_resource(meshes)
        .insert_resource(ViewerSettings(crate::ViewerConfig::default()))
        .init_resource::<OptionsState>()
        .init_resource::<NearbyEntities>()
        .add_systems(Update, update);
    app.world_mut().spawn((
        Player,
        Transform::from_xyz(0.0, 0.0, 0.0),
        PlayerBody {
            feet_offset: 0.0,
            height: 6.0,
            size: 6.0,
        },
    ));
    app.world_mut().spawn(OrbitCamera {
        focus: Vec3::ZERO,
        radius: 120.0,
        yaw: 0.0,
        pitch: -0.5,
        pulled: None,
        view: default(),
        look: 0.0,
    });

    app.world_mut()
        .resource_mut::<OptionsState>()
        .options
        .qol
        .set(eq_client_core::qol::Fix::RichLighting, false);
    let inputs = interior_inputs(4, None, Vision::Ordinary, None);
    let base = zone_light::base_light(baked, inputs);
    let expect = |lights: &[PassLight], index: usize| {
        let mut light = base;
        for (slot, pass) in lights.iter().enumerate() {
            let add = zone_light::point_light(slot, pass, positions[index], [0.0, 1.0, 0.0]);
            light = std::array::from_fn(|channel| light[channel] + add[channel]);
        }
        zone_light::vertex_colour(light)
    };
    let placed_pass = PassLight {
        position: placed.position,
        radius: placed.radius,
        rgb: placed.rgb,
    };
    let torch = carried(1).unwrap().pass(Vec3::new(0.0, 6.0 * 0.65, 0.0));

    app.update();
    // The torch is nearer the triangle than the lamp: it comes first.
    let lit = colours_of(&app, &mesh);
    for (index, colour) in lit.iter().enumerate() {
        assert_eq!(*colour, expect(&[torch, placed_pass], index));
    }

    // Putting the torch away rewrites the colours with the lamp alone.
    session::news(
        &mut app.world_mut().resource_mut::<OnlineState>(),
        [WorldEvent::Appearance {
            spawn_id: 7,
            change: AppearanceChange::Light(255),
        }],
    );
    app.update();
    assert_eq!(colours_of(&app, &mesh)[0], expect(&[placed_pass], 0));

    // Seeing the world clearly draws the plain textures.
    app.world_mut()
        .resource_mut::<OptionsState>()
        .options
        .qol
        .set(eq_client_core::qol::Fix::ClearView, true);
    app.update();
    assert_eq!(colours_of(&app, &mesh), vec![[1.0; 4]; 3]);

    app.world_mut()
        .resource_mut::<OptionsState>()
        .options
        .qol
        .set(eq_client_core::qol::Fix::ClearView, false);
    app.update();
    assert_eq!(colours_of(&app, &mesh)[0], expect(&[placed_pass], 0));
    // A zone with a sky is drawn as before.
    session::news(
        &mut app.world_mut().resource_mut::<OnlineState>(),
        [WorldEvent::Sky(ZoneSky {
            sky: 1,
            time_type: 2,
            fog: [Fog {
                color: [0; 3],
                near: 0.0,
                far: 0.0,
            }; 4],
        })],
    );
    app.update();
    assert_eq!(colours_of(&app, &mesh), vec![[1.0; 4]; 3]);
}

#[test]
fn zone_surfaces_stay_unlit_and_fogged() {
    // The colours reach the frame through an unlit material that the
    // zone's distance fog still covers.
    let mut materials = Assets::<StandardMaterial>::default();
    let handle = crate::gpu_assets::create_material(
        eq_client_assets::MaterialMode::Opaque,
        None,
        &mut materials,
        true,
    );
    let material = materials.get(&handle).unwrap();
    assert!(material.unlit);
    assert!(material.fog_enabled);
    assert_eq!(material.base_color, Color::WHITE);
}

#[test]
fn the_interior_ambient_follows_the_time_type_raised_to_the_floor() {
    // 0x441295: type 4 is 0.5 grey and the others without a table 0.1.
    assert_eq!(interior_ambient(4, None, Vision::Ordinary, None), [0.5; 3]);
    for time_type in [0, 3, 6, 255] {
        assert_eq!(
            interior_ambient(time_type, Some(0), Vision::Ordinary, None),
            [0.1; 3]
        );
    }
    // The floor is per channel: infravision lifts red above 0.1 but
    // leaves type 4's 0.5 alone.
    let infra = interior_ambient(0, None, Vision::Infra, None);
    assert_eq!(infra, [65.0 / 255.0, 50.0 / 255.0, 50.0 / 255.0]);
    assert_eq!(interior_ambient(4, None, Vision::Ultra, None), [0.5; 3]);
}

#[test]
fn time_types_one_two_and_five_follow_the_installed_day_table() {
    // A made-up table: row h is h/24 red, a fixed green and blue.
    let day: DayAmbient =
        std::array::from_fn(|hour| [f32::from(u8::try_from(hour).unwrap()) / 24.0, 0.2, 0.05]);
    for time_type in [1, 2, 5] {
        // Noon, and noon when the time isn't given.
        assert_eq!(
            zone_ambient(time_type, Some(12 * 60), Some(&day)),
            [0.5, 0.2, 0.05]
        );
        assert_eq!(zone_ambient(time_type, None, Some(&day)), [0.5, 0.2, 0.05]);
        // Raised to the floor per channel.
        assert_eq!(
            interior_ambient(time_type, Some(0), Vision::Ordinary, Some(&day)),
            [0.08, 0.2, 0.08]
        );
        // Half past six, halfway from the 6 AM row to the 7 AM one.
        let half = zone_ambient(time_type, Some(6 * 60 + 30), Some(&day));
        assert!((half[0] - 6.5 / 24.0).abs() < 1e-6);
        // 11:30 PM goes halfway toward 12 AM's row.
        let late = zone_ambient(time_type, Some(23 * 60 + 30), Some(&day));
        assert!((late[0] - 11.5 / 24.0).abs() < 1e-6);
        // Without the installed table, 0.1 grey.
        assert_eq!(zone_ambient(time_type, Some(12 * 60), None), [0.1; 3]);
    }
}

#[test]
fn an_interior_puts_out_the_sun_and_scales_the_ambient() {
    let lit = |interior| {
        let mut lit = crate::daylight::lighting(
            &ZoneSky {
                sky: 0,
                time_type: 4,
                fog: [Fog {
                    color: [0; 3],
                    near: 0.0,
                    far: 0.0,
                }; 4],
            },
            None,
            &eq_client_core::daylight::PROVISIONAL_DAY_NIGHT,
        );
        adjust(&mut lit, Vision::Ordinary, interior, 0.0);
        lit
    };
    let palace = lit(Some([0.5; 3]));
    assert_eq!(palace.sun.0, 0.0);
    assert_eq!(palace.ambient, (75.0, [1.0; 3]));
    assert_eq!(lit(Some([0.1; 3])).ambient, (15.0, [1.0; 3]));
    assert!(lit(None).sun.0 > 0.0);
}

#[test]
fn low_light_vision_comes_from_the_known_race_and_current_buffs() {
    let mut fields = ["0"; 183];
    fields[0] = "42";
    fields[16] = "7";
    fields[20] = "1";
    fields[70] = "100";
    fields[86] = "66";
    let names = SpellNames::parse(&fields.join("^"));
    let mut online = OnlineState::new(true);
    let mut own = session::player(7);
    own.race = 4;
    session::admit(&mut online, 5, own);
    assert_eq!(observer(online.world(), Some(&names)), Vision::Infra);
    let buff = eq_client_core::Buff {
        spell_id: 42,
        caster_level: 20,
        effect_type: 2,
        bard_modifier: 10,
        duration_ticks: 4,
        counters: 0,
        caster_id: 7,
    };
    session::news(
        &mut online,
        [WorldEvent::BuffSnapshot(vec![None, Some(buff)])],
    );
    assert_eq!(observer(online.world(), Some(&names)), Vision::Ultra);
    session::news(
        &mut online,
        [WorldEvent::Buff(eq_client_core::BuffUpdate {
            applies: eq_client_core::buffs::Applies::Received,
            record_type: 0,
            entity_id: 7,
            spell_id: 42,
            slot: 1,
            buff: None,
        })],
    );
    assert_eq!(observer(online.world(), Some(&names)), Vision::Infra);
}

/// Times the zone colouring while a carried light moves through a real
/// zone (opt-in; needs the player's own installation). The player walks
/// from `EQ_PROBE_FEET` to `EQ_PROBE_GOAL` (renderer X,Y,Z) by
/// `EQ_PROBE_STEP` units a frame (default 0.5), once for each light type
/// in `EQ_PROBE_LIGHTS` (default "255,2,4,6"; 255 carries none), with
/// the zone drawn as a type-4 no-sky zone. Each frame runs the lighting
/// system alone, so the time is the CPU work of choosing lights and
/// rewriting colours, not the upload of the rewritten meshes.
#[test]
#[ignore = "requires EQ_PROBE_INSTALL, EQ_PROBE_ZONE, EQ_PROBE_FEET and EQ_PROBE_GOAL"]
#[allow(
    clippy::cast_possible_truncation,
    clippy::cast_precision_loss,
    clippy::cast_sign_loss,
    clippy::too_many_lines
)] // A timing probe over a short walk.
fn time_a_carried_light_through_a_zone() {
    let point = |name: &str| {
        let values: Vec<f32> = std::env::var(name)
            .unwrap()
            .split(',')
            .map(|number| number.trim().parse().unwrap())
            .collect();
        Vec3::new(values[0], values[1], values[2])
    };
    let install = std::path::PathBuf::from(std::env::var("EQ_PROBE_INSTALL").unwrap());
    let name = std::env::var("EQ_PROBE_ZONE").unwrap();
    let (feet, goal) = (point("EQ_PROBE_FEET"), point("EQ_PROBE_GOAL"));
    let step: f32 = std::env::var("EQ_PROBE_STEP").map_or(0.5, |step| step.parse().unwrap());
    let kinds: Vec<u8> = std::env::var("EQ_PROBE_LIGHTS")
        .unwrap_or_else(|_| "255,2,4,6".into())
        .split(',')
        .map(|kind| kind.trim().parse().unwrap())
        .collect();
    let frames = ((goal - feet).length() / step).ceil().max(1.0) as usize;
    for kind in kinds {
        let zone = eq_client_assets::load_zone(&install, &name).unwrap();
        let mut online = OnlineState::new(true);
        let mut own = session::player(7);
        own.appearance.light = kind;
        session::admit(&mut online, 5, own);
        session::news(
            &mut online,
            [WorldEvent::Sky(ZoneSky {
                sky: 0,
                time_type: 4,
                fog: [Fog {
                    color: [0; 3],
                    near: 0.0,
                    far: 0.0,
                }; 4],
            })],
        );
        let mut app = App::new();
        let mut queue = bevy::ecs::world::CommandQueue::default();
        let mut images = Assets::<Image>::default();
        let mut meshes = Assets::<Mesh>::default();
        let mut materials = Assets::<StandardMaterial>::default();
        crate::spawn_static_zone(
            &mut Commands::new(&mut queue, app.world()),
            zone,
            false,
            &mut images,
            &mut meshes,
            &mut materials,
        );
        queue.apply(app.world_mut());
        let zone_name = online.world().zone().to_owned();
        let (lit_meshes, vertices) = {
            let mut scene = app.world_mut().resource_mut::<SceneLights>();
            scene.zone = zone_name;
            (
                scene.meshes.len(),
                scene
                    .meshes
                    .iter()
                    .map(|lit| lit.light.len())
                    .sum::<usize>(),
            )
        };
        app.insert_resource(online)
            .insert_resource(meshes)
            .insert_resource(ViewerSettings(crate::ViewerConfig::default()))
            .init_resource::<OptionsState>()
            .init_resource::<NearbyEntities>()
            .add_systems(Update, update);
        let player = app
            .world_mut()
            .spawn((
                Player,
                Transform::from_translation(feet),
                PlayerBody {
                    feet_offset: 0.0,
                    height: 6.0,
                    size: 6.0,
                },
            ))
            .id();
        // The first frame colours every mesh once.
        let start = std::time::Instant::now();
        app.update();
        let first = start.elapsed();
        let mut times = Vec::with_capacity(frames);
        for frame in 1..=frames {
            let at = feet.lerp(goal, frame as f32 / frames as f32);
            app.world_mut()
                .get_mut::<Transform>(player)
                .unwrap()
                .translation = at;
            let start = std::time::Instant::now();
            app.update();
            times.push(start.elapsed().as_secs_f64() * 1000.0);
        }
        times.sort_by(f64::total_cmp);
        let mean = times.iter().sum::<f64>() / times.len() as f64;
        let p95 = times[(times.len() * 95 / 100).min(times.len() - 1)];
        println!(
            "light={kind} meshes={lit_meshes} vertices={vertices} frames={frames} first_ms={:.2} mean_ms={mean:.3} p95_ms={p95:.3} max_ms={:.3}",
            first.as_secs_f64() * 1000.0,
            times.last().unwrap(),
        );
    }
}
