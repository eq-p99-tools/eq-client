use std::path::Path;

use libeq::wld::parser::{DrawStyle, Lighting, MaterialType, RenderMethod, Shading, TextureStyle};

use super::{
    LoadError, MaterialMode, ZoneAsset, bmp_color_key, load_zone, load_zone_collision,
    material_mode,
};

#[test]
fn unparseable_world_files_are_errors_not_crashes() {
    assert!(matches!(
        super::parse_wld(b"not a world file", "broken.wld"),
        Err(LoadError::ParseWorld(_))
    ));
}

/// A world file whose one mesh claims more faces for its material than it
/// has, which libeq's model view stops on with a panic.
fn world_the_reader_stops_on() -> Vec<u8> {
    use crate::test_world::{Coordinates, OLD_FORMAT, WorldFile, material, palette, triangle};
    let mut world = WorldFile::new(OLD_FORMAT);
    let (m, p, t) = (
        world.name("M_MDF"),
        world.name("P_MP"),
        world.name("T_DMSPRITEDEF"),
    );
    let material = world.fragment(0x30, material(m, 0x8000_0001));
    let palette = world.fragment(0x31, palette(p, material));
    let coordinates = Coordinates::Old([(0, 0), (256, 0), (0, 256)]);
    world.fragment(0x36, triangle(t, palette, &coordinates, 2));
    world.bytes()
}

#[test]
fn a_zone_the_reader_stops_on_is_an_error_not_a_panic() {
    use libeq::pfs::PfsWriter;
    use std::io::Cursor;
    let install = std::env::temp_dir().join(format!("eq-zone-unreadable-{}", std::process::id()));
    std::fs::create_dir_all(&install).unwrap();
    let mut writer = PfsWriter::create(Cursor::new(Vec::new())).unwrap();
    writer
        .insert("broken.wld", world_the_reader_stops_on().as_slice())
        .unwrap();
    std::fs::write(
        install.join("broken.s3d"),
        writer.finish().unwrap().into_inner(),
    )
    .unwrap();
    let result = load_zone(&install, "broken");
    std::fs::remove_dir_all(&install).unwrap();
    let Err(LoadError::Unreadable { zone, message }) = result else {
        panic!("expected the zone to be unreadable");
    };
    assert_eq!(zone, "broken");
    assert_ne!(message, "");
}

/// A zone in the new WLD format, with an object file holding an
/// unlisted user-defined material and vertex animations of both
/// alignments.
fn write_new_format_zone(install: &Path) {
    use crate::test_world::{
        Coordinates, NEW_FORMAT, OLD_FORMAT, WorldFile, material, palette, triangle,
        vertex_animation, write_archive,
    };
    let words =
        |words: &[u32]| -> Vec<u8> { words.iter().flat_map(|word| word.to_le_bytes()).collect() };

    let mut zone = WorldFile::new(NEW_FORMAT);
    let (m, p, t) = (
        zone.name("M_MDF"),
        zone.name("P_MP"),
        zone.name("R1_DMSPRITEDEF"),
    );
    let terrain = zone.fragment(0x30, material(m, 0x8000_0001));
    let terrain_palette = zone.fragment(0x31, palette(p, terrain));
    let coordinates = Coordinates::New([(0.0, 0.0), (1.0, 0.0), (0.5, -2.25)]);
    zone.fragment(0x36, triangle(t, terrain_palette, &coordinates, 1));

    // One placement of the object: name, model, flags (a location),
    // sphere, the location, and no user data.
    let mut placements = WorldFile::new(OLD_FORMAT);
    let model = placements.name("OBJ_ACTORDEF");
    let mut placement = words(&[0, model.cast_unsigned(), 0x02, 0]);
    for value in [10.0_f32, 20.0, 30.0, 0.0, 0.0, 0.0] {
        placement.extend(value.to_le_bytes());
    }
    placement.extend(words(&[0, 0]));
    placements.fragment(0x15, placement);

    let mut objects = WorldFile::new(OLD_FORMAT);
    let (w, p, t) = (
        objects.name("W_MDF"),
        objects.name("P_MP"),
        objects.name("OBJ_DMSPRITEDEF"),
    );
    let (model, a1, a2) = (
        objects.name("OBJ_ACTORDEF"),
        objects.name("A1_DMTRACKDEF"),
        objects.name("A2_DMTRACKDEF"),
    );
    let water = objects.fragment(0x30, material(w, 0x8000_0018));
    let object_palette = objects.fragment(0x31, palette(p, water));
    let coordinates = Coordinates::Old([(0, 0), (256, 0), (0, 256)]);
    let mesh = objects.fragment(0x36, triangle(t, object_palette, &coordinates, 1));
    // A sprite naming the mesh, then the model: name, flags, callback,
    // no actions, one sprite reference, no bounds, the sprite, unknown.
    let sprite = objects.fragment(0x2d, words(&[0, mesh.cast_unsigned(), 0]));
    objects.fragment(
        0x14,
        words(&[
            model.cast_unsigned(),
            0,
            0,
            0,
            1,
            0,
            sprite.cast_unsigned(),
            0,
        ]),
    );
    // 18 + 6 bytes ends on a word; 18 + 12 is padded with two more.
    objects.fragment(0x37, vertex_animation(a1, 1));
    objects.fragment(0x37, vertex_animation(a2, 2));

    write_archive(
        install,
        "newzone.s3d",
        &[
            ("newzone.wld", zone.bytes()),
            ("objects.wld", placements.bytes()),
        ],
    );
    write_archive(
        install,
        "newzone_obj.s3d",
        &[("newzone_obj.wld", objects.bytes())],
    );
}

#[test]
fn a_new_format_zone_with_its_objects_loads_whole() {
    let install = std::env::temp_dir().join(format!("eq-zone-new-format-{}", std::process::id()));
    std::fs::create_dir_all(&install).unwrap();
    write_new_format_zone(&install);
    let result = load_zone(&install, "newzone");
    std::fs::remove_dir_all(&install).unwrap();
    let zone = result.unwrap();

    assert_eq!(zone.primitives.len(), 1);
    assert_eq!(
        zone.primitives[0].texture_coordinates,
        vec![[0.0, 0.0], [1.0, 0.0], [0.5, -2.25]]
    );
    assert_eq!(zone.models.len(), 1);
    assert_eq!(zone.models[0].name, "OBJ_ACTORDEF");
    assert_eq!(zone.models[0].primitives.len(), 1);
    // A user-defined type with no transparency mapping draws opaque.
    assert_eq!(
        zone.models[0].primitives[0].material_mode,
        MaterialMode::Opaque
    );
    assert_eq!(zone.objects.len(), 1);
    assert_eq!(zone.objects[0].model, 0);
}

/// A zone whose terrain carries baked vertex light, and whose object
/// placements carry a fitting colour track, a short one, and none.
fn write_lit_zone(install: &Path) {
    use crate::test_world::{
        Coordinates, OLD_FORMAT, WorldFile, coloured_triangle, material, palette, triangle,
        write_archive,
    };
    let words =
        |words: &[u32]| -> Vec<u8> { words.iter().flat_map(|word| word.to_le_bytes()).collect() };
    let coordinates = Coordinates::Old([(0, 0), (256, 0), (0, 256)]);

    let mut zone = WorldFile::new(OLD_FORMAT);
    let (m, p, t) = (
        zone.name("M_MDF"),
        zone.name("P_MP"),
        zone.name("R1_DMSPRITEDEF"),
    );
    let terrain = zone.fragment(0x30, material(m, 0x8000_0001));
    let terrain_palette = zone.fragment(0x31, palette(p, terrain));
    // D3DCOLORs, 0xAARRGGBB.
    zone.fragment(
        0x36,
        coloured_triangle(
            t,
            terrain_palette,
            &coordinates,
            &[0x0011_2233, 0x80FF_0000, 0xFF00_00FF],
        ),
    );

    // Two colour tracks, 0x32 definitions behind 0x33 references, then
    // three placements: name, model, flags (a location, and 0x100 for a
    // colour track), sphere, the location and its unknown word, the
    // track, and no user data.
    let mut placements = WorldFile::new(OLD_FORMAT);
    let model = placements.name("OBJ_ACTORDEF");
    let mut track = |colours: &[u32]| {
        let mut definition = words(&[0, 1, u32::try_from(colours.len()).unwrap(), 1, 200, 0]);
        definition.extend(words(colours));
        let definition = placements.fragment(0x32, definition);
        placements.fragment(0x33, words(&[0, definition.cast_unsigned(), 0]))
    };
    let fitting = track(&[0x0102_0304, 0x0506_0708, 0x090A_0B0C]);
    let short = track(&[0x0102_0304]);
    for colours in [Some(fitting), Some(short), None] {
        let flags = 0x02 | if colours.is_some() { 0x100 } else { 0 };
        let mut placement = words(&[0, model.cast_unsigned(), flags, 0]);
        for value in [10.0_f32, 20.0, 30.0, 0.0, 0.0, 0.0] {
            placement.extend(value.to_le_bytes());
        }
        placement.extend(words(&[0]));
        if let Some(track) = colours {
            placement.extend(words(&[track.cast_unsigned()]));
        }
        placement.extend(words(&[0]));
        placements.fragment(0x15, placement);
    }

    let mut objects = WorldFile::new(OLD_FORMAT);
    let (w, p, t) = (
        objects.name("W_MDF"),
        objects.name("P_MP"),
        objects.name("OBJ_DMSPRITEDEF"),
    );
    let model = objects.name("OBJ_ACTORDEF");
    let wood = objects.fragment(0x30, material(w, 0x8000_0001));
    let object_palette = objects.fragment(0x31, palette(p, wood));
    let mesh = objects.fragment(0x36, triangle(t, object_palette, &coordinates, 1));
    let sprite = objects.fragment(0x2d, words(&[0, mesh.cast_unsigned(), 0]));
    objects.fragment(
        0x14,
        words(&[
            model.cast_unsigned(),
            0,
            0,
            0,
            1,
            0,
            sprite.cast_unsigned(),
            0,
        ]),
    );

    write_archive(
        install,
        "litzone.s3d",
        &[
            ("litzone.wld", zone.bytes()),
            ("objects.wld", placements.bytes()),
        ],
    );
    write_archive(
        install,
        "litzone_obj.s3d",
        &[("litzone_obj.wld", objects.bytes())],
    );
}

#[test]
fn baked_vertex_light_loads_for_terrain_and_fitting_placements() {
    let install = std::env::temp_dir().join(format!("eq-zone-lit-{}", std::process::id()));
    std::fs::create_dir_all(&install).unwrap();
    write_lit_zone(&install);
    let result = load_zone(&install, "litzone");
    std::fs::remove_dir_all(&install).unwrap();
    let zone = result.unwrap();

    // Terrain: one RGBA per vertex, from B,G,R,A bytes.
    assert_eq!(
        zone.primitives[0].light,
        vec![
            [0x11, 0x22, 0x33, 0x00],
            [0xFF, 0, 0, 0x80],
            [0, 0, 0xFF, 0xFF]
        ]
    );
    // The model has no light of its own; its one mesh has 3 vertices.
    assert_eq!(zone.models[0].vertex_count, Some(3));
    assert_eq!(zone.models[0].primitives[0].light, [] as [[u8; 4]; 0]);
    // The fitting track is kept, the short one left out and counted.
    assert_eq!(zone.objects.len(), 3);
    assert_eq!(
        zone.objects[0].light,
        Some(vec![[2, 3, 4, 1], [6, 7, 8, 5], [0x0A, 0x0B, 0x0C, 0x09]])
    );
    assert_eq!(zone.objects[1].light, None);
    assert_eq!(zone.objects[2].light, None);
    assert_eq!(zone.object_lights_skipped, 1);
    // No program in this install: no day table.
    assert_eq!(zone.day_ambient, None);
}

/// A zone whose object archive holds a plain object, a tree built on a
/// two-bone skeleton (a rigid mesh on the second bone and a skin over
/// both), and a flame whose one bone carries no mesh; placements name
/// each, and one names nothing.
#[allow(clippy::too_many_lines)]
fn write_hierarchical_zone(install: &Path, rigid_mesh_flags: u32, populated_flame: bool) {
    use crate::test_world::{
        Coordinates, OLD_FORMAT, WorldFile, flagged_triangle, material, material_with_flags, mesh,
        palette, palette_of, skinned_triangle, triangle, write_archive,
    };
    let words =
        |words: &[u32]| -> Vec<u8> { words.iter().flat_map(|word| word.to_le_bytes()).collect() };
    let coordinates = Coordinates::Old([(0, 0), (256, 0), (0, 256)]);
    let mut zone = WorldFile::new(OLD_FORMAT);
    let (m, p, t) = (
        zone.name("M_MDF"),
        zone.name("P_MP"),
        zone.name("Z_DMSPRITEDEF"),
    );
    let terrain = zone.fragment(0x30, material(m, 0x8000_0001));
    let terrain_palette = zone.fragment(0x31, palette(p, terrain));
    zone.fragment(0x36, triangle(t, terrain_palette, &coordinates, 1));
    let mut placements = WorldFile::new(OLD_FORMAT);
    for (name, x) in [
        ("OBJ_ACTORDEF", 0.0_f32),
        ("TREE_ACTORDEF", 50.0),
        ("FLAME_ACTORDEF", 70.0),
        ("GONE_ACTORDEF", 90.0),
    ] {
        let model = placements.name(name);
        let mut placement = words(&[0, model.cast_unsigned(), 0x02, 0]);
        for value in [x, 0.0, 0.0, 0.0, 0.0, 0.0] {
            placement.extend(value.to_le_bytes());
        }
        placement.extend(words(&[0, 0]));
        placements.fragment(0x15, placement);
    }

    let mut objects = WorldFile::new(OLD_FORMAT);
    let (w, p) = (objects.name("W_MDF"), objects.name("P_MP"));
    let solid = objects.fragment(0x30, material_with_flags(w, 0x8000_0001, 0x2));
    let object_palette = objects.fragment(0x31, palette(p, solid));
    let tri = objects.name("TRI_DMSPRITEDEF");
    // Its authored radius, 7.5, after the name, flags, palette, three
    // references, centre and three unknowns.
    let mut tri_body = flagged_triangle(
        tri,
        object_palette,
        &coordinates,
        1,
        &[],
        (rigid_mesh_flags, 0),
    );
    tri_body[48..52].copy_from_slice(&7.5_f32.to_le_bytes());
    let tri = objects.fragment(0x36, tri_body);
    // The skin's first two vertices are on the root, the third on the arm.
    let skin = objects.name("SKIN_DMSPRITEDEF");
    let skin = objects.fragment(
        0x36,
        skinned_triangle(skin, object_palette, &coordinates, 1, &[(2, 0), (1, 1)]),
    );
    let tri_sprite = objects.fragment(0x2d, words(&[0, tri.cast_unsigned(), 0]));
    let skin_sprite = objects.fragment(0x2d, words(&[0, skin.cast_unsigned(), 0]));
    // A model: name, flags, callback, no actions, one sprite reference,
    // no bounds, the sprite, unknown.
    let actor = |objects: &mut WorldFile, name: &str, sprite: i32| {
        let name = objects.name(name);
        objects.fragment(
            0x14,
            words(&[
                name.cast_unsigned(),
                0,
                0,
                0,
                1,
                0,
                sprite.cast_unsigned(),
                0,
            ]),
        );
    };
    actor(&mut objects, "OBJ_ACTORDEF", tri_sprite);
    // The same triangle, its one face flagged passable (0x10) or not:
    // an object mesh as most are (flags with 0x10000), the bars the
    // engine names, and meshes with neither 0x10000 nor a +0x14
    // reference (read R49-49c's no-hit case, as every installed tree
    // is), one of them under a name the engine makes solid.
    for (actor_name, mesh_name, mesh_flags, face_flags) in [
        ("PASS_ACTORDEF", "PASS_DMSPRITEDEF", 0x0001_4003, 0x10),
        ("WALL_ACTORDEF", "WALL_DMSPRITEDEF", 0x0001_4003, 0),
        ("HHCELL_ACTORDEF", "HHCELL_DMSPRITEDEF", 0x0001_4003, 0x10),
        ("BARE_ACTORDEF", "BARE_DMSPRITEDEF", 0x4003, 0x10),
        ("TRUNK_ACTORDEF", "TRUNK_DMSPRITEDEF", 0x4003, 0),
        ("LADDER9_ACTORDEF", "LADDER9_DMSPRITEDEF", 0x4003, 0),
    ] {
        let mesh = objects.name(mesh_name);
        let mesh = objects.fragment(
            0x36,
            flagged_triangle(
                mesh,
                object_palette,
                &coordinates,
                1,
                &[],
                (mesh_flags, face_flags),
            ),
        );
        let sprite = objects.fragment(0x2d, words(&[0, mesh.cast_unsigned(), 0]));
        actor(&mut objects, actor_name, sprite);
    }
    // Base tracks of one frame: the root at rest, the arm 10 along the
    // file's x and 5 up its z (2560 / 256, 1280 / 256).
    let mut tracks = Vec::new();
    for (name, shift_x, shift_z) in [
        ("ROOT_TRACKDEF", 0_i16, 0_i16),
        ("ARM_TRACKDEF", 2560, 1280),
    ] {
        let name = objects.name(name);
        let mut body = words(&[name.cast_unsigned(), 0x08, 1]);
        for value in [16384_i16, 0, 0, 0, shift_x, 0, shift_z, 256] {
            body.extend(value.to_le_bytes());
        }
        let definition = objects.fragment(0x12, body);
        let track = objects.name("BONE_TRACK");
        tracks.push(objects.fragment(
            0x13,
            words(&[track.cast_unsigned(), definition.cast_unsigned(), 0]),
        ));
    }
    // The tree's skeleton: flags (with skins and a bounding radius), two
    // bones, no collision volume, the radius; root (its track, no mesh, the arm its child), arm (its
    // track, the rigid mesh); one skin, updated with the root.
    let bone = objects.name("BONE_DAG");
    let tree = objects.name("TREE_HS_DEF");
    let mut body = words(&[tree.cast_unsigned(), 0x202, 2, 0]);
    // Its authored bounding radius (flag 0x2).
    body.extend(12.5_f32.to_le_bytes());
    body.extend(words(&[
        bone.cast_unsigned(),
        0,
        tracks[0].cast_unsigned(),
        0,
        1,
        1,
    ]));
    body.extend(words(&[
        bone.cast_unsigned(),
        0,
        tracks[1].cast_unsigned(),
        tri_sprite.cast_unsigned(),
        0,
    ]));
    body.extend(words(&[1, skin_sprite.cast_unsigned(), 0]));
    let tree = objects.fragment(0x10, body);
    let tree_sprite = objects.name("TREE_HS");
    let tree_sprite = objects.fragment(
        0x11,
        words(&[tree_sprite.cast_unsigned(), tree.cast_unsigned(), 0]),
    );
    actor(&mut objects, "TREE_ACTORDEF", tree_sprite);
    // A flame: normally one bone with a material instead of a mesh.
    // The carrier regression can give it the rigid mesh, making an
    // actor whose only populated mesh is in the no-hit case.
    let flame = objects.name("FLAME_HS_DEF");
    let mut body = words(&[flame.cast_unsigned(), 0, 1, 0]);
    body.extend(words(&[
        bone.cast_unsigned(),
        0,
        tracks[0].cast_unsigned(),
        if populated_flame { tri_sprite } else { solid }.cast_unsigned(),
        0,
    ]));
    let flame = objects.fragment(0x10, body);
    let flame_sprite = objects.name("FLAME_HS");
    let flame_sprite = objects.fragment(
        0x11,
        words(&[flame_sprite.cast_unsigned(), flame.cast_unsigned(), 0]),
    );
    actor(&mut objects, "FLAME_ACTORDEF", flame_sprite);
    // A bush: a skin of two faces in two materials, two vertices on each
    // bone, followed by another mesh of the same name with fewer
    // vertices, which the skin doesn't name.
    let (w2, p2) = (objects.name("W2_MDF"), objects.name("P2_MP"));
    let second = objects.fragment(0x30, material_with_flags(w2, 0x8000_0001, 0x3));
    let two = objects.fragment(0x31, palette_of(p2, &[solid, second]));
    let leaf = objects.name("LEAF_DMSPRITEDEF");
    let leaf_mesh = objects.fragment(
        0x36,
        mesh(
            leaf,
            two,
            &[[0, 0, 0], [1, 0, 0], [0, 1, 0], [1, 1, 0]],
            &[[0, 1, 2], [1, 3, 2]],
            &[(1, 0), (1, 1)],
            &[(2, 0), (2, 1)],
        ),
    );
    objects.fragment(0x36, triangle(leaf, object_palette, &coordinates, 1));
    let leaf_sprite = objects.fragment(0x2d, words(&[0, leaf_mesh.cast_unsigned(), 0]));
    let bush = objects.name("BUSH_HS_DEF");
    let mut body = words(&[bush.cast_unsigned(), 0x200, 2, 0]);
    body.extend(words(&[
        bone.cast_unsigned(),
        0,
        tracks[0].cast_unsigned(),
        0,
        1,
        1,
    ]));
    body.extend(words(&[
        bone.cast_unsigned(),
        0,
        tracks[1].cast_unsigned(),
        0,
        0,
    ]));
    body.extend(words(&[1, leaf_sprite.cast_unsigned(), 0]));
    let bush = objects.fragment(0x10, body);
    let bush_sprite = objects.name("BUSH_HS");
    let bush_sprite = objects.fragment(
        0x11,
        words(&[bush_sprite.cast_unsigned(), bush.cast_unsigned(), 0]),
    );
    actor(&mut objects, "BUSH_ACTORDEF", bush_sprite);
    // A skin whose groups cover one of its three vertices, unplaced.
    let short = objects.name("SHORT_DMSPRITEDEF");
    let short = objects.fragment(
        0x36,
        skinned_triangle(short, object_palette, &coordinates, 1, &[(1, 0)]),
    );
    let short_sprite = objects.fragment(0x2d, words(&[0, short.cast_unsigned(), 0]));
    let stump = objects.name("STUMP_HS_DEF");
    let mut body = words(&[stump.cast_unsigned(), 0x200, 1, 0]);
    body.extend(words(&[
        bone.cast_unsigned(),
        0,
        tracks[0].cast_unsigned(),
        0,
        0,
    ]));
    body.extend(words(&[1, short_sprite.cast_unsigned(), 0]));
    let stump = objects.fragment(0x10, body);
    let stump_sprite = objects.name("STUMP_HS");
    let stump_sprite = objects.fragment(
        0x11,
        words(&[stump_sprite.cast_unsigned(), stump.cast_unsigned(), 0]),
    );
    actor(&mut objects, "STUMP_ACTORDEF", stump_sprite);

    write_archive(
        install,
        "hzone.s3d",
        &[
            ("hzone.wld", zone.bytes()),
            ("objects.wld", placements.bytes()),
        ],
    );
    write_archive(
        install,
        "hzone_obj.s3d",
        &[("hzone_obj.wld", objects.bytes())],
    );
}

fn load_hierarchical_zone(label: &str) -> ZoneAsset {
    let install = std::env::temp_dir().join(format!("eq-zone-{label}-{}", std::process::id()));
    std::fs::create_dir_all(&install).unwrap();
    write_hierarchical_zone(&install, 0x0001_4003, false);
    let result = load_zone(&install, "hzone");
    std::fs::remove_dir_all(&install).unwrap();
    result.unwrap()
}

#[test]
fn spawned_actor_retains_the_face_skipped_for_the_same_zone_placement() {
    let install = std::env::temp_dir().join(format!("eq-spawned-deck-{}", std::process::id()));
    std::fs::create_dir_all(&install).unwrap();
    write_hierarchical_zone(&install, 0x4003, true);
    std::fs::write(
        install.join("hzone_chr.txt"),
        "2\nTREE,hzone_obj\nFLAME,hzone_obj\n",
    )
    .unwrap();
    let actors =
        ["FLAME", "TREE"].map(|tag| crate::actors::load_installed_actor(&install, "hzone", tag));
    let zone = load_zone(&install, "hzone");
    std::fs::remove_dir_all(&install).unwrap();

    let zone = zone.unwrap();
    for actor in actors {
        let actor = actor.unwrap().model;
        let placed = zone.models.iter().find(|m| m.name == actor.name).unwrap();
        assert!(
            zone.objects
                .iter()
                .any(|o| zone.models[o.model].name == placed.name)
        );
        assert_eq!(
            placed.collision.len(),
            usize::from(actor.name == "TREE_ACTORDEF")
        );
        assert_eq!(placed.no_hit_collision.len(), 1);
        let deck = placed.no_hit_collision[0];
        assert!(!placed.collision.contains(&deck));
        assert_eq!(actor.collision.len(), placed.collision.len() + 1);
        assert!(actor.collision.contains(&deck));
        for face in &placed.collision {
            assert!(actor.collision.contains(face));
        }
        assert_eq!(actor.no_hit_collision, Vec::<[[f32; 3]; 3]>::new());
    }
}

/// The renderer's frame for libeq positions, wound as drawn.
fn rendered(triangle: [[f32; 3]; 3]) -> [[f32; 3]; 3] {
    eq_client_axes::wld_triangle(triangle).map(super::render)
}

#[test]
fn a_plain_object_loads_and_collides_as_it_always_has() {
    let zone = load_hierarchical_zone("plain-object");
    let model = zone
        .models
        .iter()
        .find(|model| model.name == "OBJ_ACTORDEF")
        .unwrap();
    // libeq gives the third vertex (0, 1, 0) as (0, 0, 1), Y and Z swapped.
    let corners = [[0.0, 0.0, 0.0], [1.0, 0.0, 0.0], [0.0, 0.0, 1.0]];
    assert_eq!(model.primitives.len(), 1);
    assert_eq!(model.primitives[0].positions, corners.map(super::render));
    assert_eq!(
        model.primitives[0].indices,
        eq_client_axes::wld_triangle([0, 1, 2])
    );
    assert_eq!(model.collision, vec![rendered(corners)]);
    let placed = zone
        .objects
        .iter()
        .find(|object| zone.models[object.model].name == "OBJ_ACTORDEF");
    assert!(placed.is_some());
}

#[test]
fn a_model_takes_its_sprites_authored_radius() {
    let zone = load_hierarchical_zone("authored-radius");
    let radius = |name: &str| {
        zone.models
            .iter()
            .find(|model| model.name == name)
            .unwrap()
            .radius
    };
    // One mesh: the 0x36 radius field, not its geometry's 1.
    assert_eq!(radius("OBJ_ACTORDEF"), Some(7.5));
    // A skeleton: the 0x10 bounding radius.
    assert_eq!(radius("TREE_ACTORDEF"), Some(12.5));
    // Neither authored: none, so a door measures its geometry.
    assert_eq!(radius("WALL_ACTORDEF"), None);
}

#[test]
fn a_walker_meets_an_object_face_as_the_engines_sweep_does() {
    let zone = load_hierarchical_zone("passable-face");
    let model = |name: &str| zone.models.iter().find(|model| model.name == name).unwrap();
    let solid = |name: &str| model(name).collision.clone();
    // Kept for a door built from the model, whose mode is unread.
    let skipped = |name: &str| model(name).no_hit_collision.clone();
    let face = vec![rendered([
        [0.0, 0.0, 0.0],
        [1.0, 0.0, 0.0],
        [0.0, 0.0, 1.0],
    ])];
    let none = Vec::<[[f32; 3]; 3]>::new();
    // Skipped as passable (0x10192400 and its kin), drawn as ever; a
    // face not flagged is met.
    assert_eq!(solid("PASS_ACTORDEF"), none);
    assert_eq!(solid("WALL_ACTORDEF"), face);
    // Made solid throughout by 0x10193510 by its name.
    assert_eq!(solid("HHCELL_ACTORDEF"), face);
    for referenced in ["PASS_ACTORDEF", "WALL_ACTORDEF", "HHCELL_ACTORDEF"] {
        assert_eq!(skipped(referenced), none, "{referenced}");
    }
    // No 0x10000 and no +0x14 reference: the sweep skips the whole mesh
    // where the zone places it (reads R49-49c, R49-49d), leaves and
    // trunks alike; a door keeps the faces the per-face rule keeps.
    assert_eq!(solid("BARE_ACTORDEF"), none);
    assert_eq!(skipped("BARE_ACTORDEF"), none);
    assert_eq!(solid("TRUNK_ACTORDEF"), none);
    assert_eq!(skipped("TRUNK_ACTORDEF"), face);
    // Even under a name the engine makes solid: the sweep's exit comes
    // first. No installed named mesh is no-hit (the bars and ladders
    // are referenced), so this pins the order only.
    assert_eq!(solid("LADDER9_ACTORDEF"), none);
    assert_eq!(skipped("LADDER9_ACTORDEF"), face);
}

#[test]
fn the_engine_names_five_models_solid_throughout() {
    for name in [
        "LADDER01_DMSPRITEDEF",
        "ladder_dmspritedef",
        "IT66_DMSPRITEDEF",
        "it661_DMSPRITEDEF",
        "SBDOOR103_DMSPRITEDEF",
        "HHCELL_DMSPRITEDEF",
        "PORT1414_DMSPRITEDEF",
    ] {
        assert!(super::solid_by_name(name), "{name}");
    }
    for name in [
        "sbdoor103_DMSPRITEDEF",
        "SBDOOR103",
        "HHCELL2_DMSPRITEDEF",
        "hhcell_dmspritedef",
        "PORT14140_DMSPRITEDEF",
        "CAMPFIRE_DMSPRITEDEF",
        "LADDE",
        "",
    ] {
        assert!(!super::solid_by_name(name), "{name}");
    }
}

#[test]
fn object_material_sidedness_survives_static_and_posed_loading() {
    let zone = load_hierarchical_zone("object-sidedness");
    let materials = |name: &str| {
        let model = zone.models.iter().find(|model| model.name == name).unwrap();
        assert_eq!(model.materials.len(), model.primitives.len());
        model
            .materials
            .iter()
            .map(|material| material.double_sided)
            .collect::<Vec<_>>()
    };
    assert_eq!(materials("OBJ_ACTORDEF"), [false]);
    // The rigid mesh and skin merge under their shared material.
    assert_eq!(materials("TREE_ACTORDEF"), [false]);
    // The skin's two materials retain their distinct bit0 values; bit1
    // is set on both and must not be interpreted as two-sided.
    assert_eq!(materials("BUSH_ACTORDEF"), [false, true]);
}

#[test]
fn an_object_on_a_skeleton_is_placed_in_its_rest_pose_and_collides() {
    let zone = load_hierarchical_zone("hierarchical-object");
    let index = zone
        .models
        .iter()
        .position(|model| model.name == "TREE_ACTORDEF")
        .expect("the tree is a model");
    let tree = &zone.models[index];
    // The rigid mesh moved by the arm; then the skin, its
    // first two vertices where the root holds them and the third moved
    // by the arm. One material, so one primitive.
    // The arm's shift up the file's z lands on libeq's second axis,
    // which libeq swaps with the third.
    let rigid = [[10.0, 5.0, 0.0], [11.0, 5.0, 0.0], [10.0, 5.0, 1.0]];
    let skinned = [[0.0, 0.0, 0.0], [1.0, 0.0, 0.0], [10.0, 5.0, 1.0]];
    assert_eq!(tree.primitives.len(), 1);
    let expected: Vec<[f32; 3]> = rigid
        .iter()
        .chain(&skinned)
        .copied()
        .map(super::render)
        .collect();
    assert_eq!(tree.primitives[0].positions, expected);
    let first = eq_client_axes::wld_triangle([0, 1, 2]);
    let second = first.map(|index| index + 3);
    assert_eq!(tree.primitives[0].indices, [first, second].concat());
    assert_eq!(tree.collision, vec![rendered(rigid), rendered(skinned)]);
    assert_eq!(
        zone.objects
            .iter()
            .filter(|object| object.model == index)
            .count(),
        1
    );
}

#[test]
fn a_skin_in_two_materials_poses_the_mesh_it_names_not_another_of_its_name() {
    let zone = load_hierarchical_zone("two-material-skin");
    let bush = zone
        .models
        .iter()
        .find(|model| model.name == "BUSH_ACTORDEF")
        .expect("the bush is a model");
    // Each material's primitive holds the whole mesh's four vertices,
    // the last two moved by the arm.
    let posed = [
        [0.0, 0.0, 0.0],
        [1.0, 0.0, 0.0],
        [10.0, 5.0, 1.0],
        [11.0, 5.0, 1.0],
    ]
    .map(super::render);
    assert_eq!(bush.primitives.len(), 2);
    for primitive in &bush.primitives {
        assert_eq!(primitive.positions, posed);
    }
    assert_eq!(bush.collision.len(), 2);
}

#[test]
fn a_bone_sprite_that_is_not_a_mesh_draws_nothing_and_unplaced_are_counted() {
    let zone = load_hierarchical_zone("unplaced-objects");
    assert!(
        zone.models
            .iter()
            .all(|model| model.name != "FLAME_ACTORDEF")
    );
    assert_eq!(zone.objects.len(), 2);
    // The flame, which draws nothing, and the placement naming no model.
    assert_eq!(zone.objects_unplaced, 2);
    // The stump's skin covers one vertex of three: left out and counted,
    // and the zone still loads.
    assert_eq!(zone.object_skins_skipped, 1);
    assert!(
        zone.models
            .iter()
            .all(|model| model.name != "STUMP_ACTORDEF")
    );
}

#[test]
fn a_zones_solids_alone_are_the_same_as_in_the_whole_zone() {
    let install = std::env::temp_dir().join(format!("eq-zone-collision-{}", std::process::id()));
    std::fs::create_dir_all(&install).unwrap();
    write_new_format_zone(&install);
    let (whole, solids) = (
        load_zone(&install, "newzone"),
        load_zone_collision(&install, "newzone"),
    );
    std::fs::remove_dir_all(&install).unwrap();
    let (whole, solids) = (whole.unwrap(), solids.unwrap());
    assert!(solids.primitives.is_empty() && solids.textures.is_empty());
    assert_eq!(solids.collision, whole.collision);
    assert_eq!(
        solids.regions.liquid_region_count(),
        whole.regions.liquid_region_count()
    );
    let models = |zone: &ZoneAsset| -> Vec<(String, Vec<[[f32; 3]; 3]>)> {
        zone.models
            .iter()
            .map(|model| (model.name.clone(), model.collision.clone()))
            .collect()
    };
    assert_eq!(models(&solids), models(&whole));
    assert!(
        solids
            .models
            .iter()
            .all(|model| model.primitives.is_empty())
    );
    // Each placement's model, translation, rotation and scale.
    let placed = |zone: &ZoneAsset| -> Vec<String> {
        zone.objects
            .iter()
            .map(|object| {
                format!(
                    "{} {:?} {:?} {:?}",
                    object.model, object.translation, object.rotation, object.scale
                )
            })
            .collect()
    };
    assert_eq!(placed(&solids), placed(&whole));
    assert_eq!(solids.objects.len(), 1);
}

#[test]
fn rejects_names_that_could_escape_the_install_directory() {
    let result = load_zone(Path::new("unused"), "../secrets");
    assert!(matches!(result, Err(LoadError::InvalidZoneName(_))));
}

#[test]
fn excludes_boundary_and_non_drawing_materials() {
    let transparent = RenderMethod::Standard {
        draw_style: DrawStyle::Transparent,
        lighting: Lighting::ZeroIntensity,
        shading: Shading::None1,
        texture_style: TextureStyle::None,
        unknown_bits: 0,
    };
    let boundary = RenderMethod::UserDefined {
        material_type: MaterialType::Boundary,
    };
    let diffuse = RenderMethod::UserDefined {
        material_type: MaterialType::Diffuse,
    };

    assert_eq!(material_mode(transparent), None);
    assert_eq!(material_mode(boundary), None);
    assert_eq!(material_mode(diffuse), Some(MaterialMode::Opaque));
}

/// The share of triangles wound counter-clockwise around their vertex
/// normals, as the renderer expects.
fn counter_clockwise_share(primitives: &[super::ZonePrimitive]) -> f64 {
    use glam::Vec3;
    let (mut agree, mut total) = (0_u32, 0_u32);
    for primitive in primitives {
        for triangle in primitive.indices.as_chunks::<3>().0 {
            let point = |index: u32| Vec3::from_array(primitive.positions[index as usize]);
            let normal: Vec3 = triangle
                .iter()
                .map(|&index| Vec3::from_array(primitive.normals[index as usize]))
                .sum();
            let [a, b, c] = triangle.map(point);
            let winding = (b - a).cross(c - a);
            if winding.length_squared() > 1e-8 && normal.length_squared() > 1e-8 {
                total += 1;
                agree += u32::from(winding.dot(normal) > 0.0);
            }
        }
    }
    f64::from(agree) / f64::from(total)
}

#[test]
#[ignore = "requires EQ_PROBE_INSTALL, a user-owned client installation"]
fn installed_triangles_wind_counter_clockwise_around_their_normals() {
    let install = std::env::var("EQ_PROBE_INSTALL").unwrap();
    let zone = load_zone(Path::new(&install), "qeytoqrg").unwrap();
    let human = crate::characters::load_installed_character(
        Path::new(&install),
        "qeynos2",
        "HUM",
        &crate::characters::DonorArchives::default(),
    )
    .unwrap();
    let (terrain, character) = (
        counter_clockwise_share(&zone.primitives),
        counter_clockwise_share(&human.primitives),
    );
    println!("counter-clockwise share: terrain {terrain:.3}, human {character:.3}");
    assert!(terrain > 0.9 && character > 0.9);
}

/// An 8-bit 4x2 BMP whose palette entry 0 is `bgr`, with these indices.
fn indexed_bmp(bgr: [u8; 3], indices: [u8; 8]) -> Vec<u8> {
    let mut bmp = vec![0_u8; 58];
    bmp[..2].copy_from_slice(b"BM");
    bmp[10..14].copy_from_slice(&58_u32.to_le_bytes());
    bmp[14..18].copy_from_slice(&40_u32.to_le_bytes());
    bmp[18..22].copy_from_slice(&4_u32.to_le_bytes());
    bmp[22..26].copy_from_slice(&2_u32.to_le_bytes());
    bmp[28..30].copy_from_slice(&8_u16.to_le_bytes());
    bmp[54..57].copy_from_slice(&bgr);
    bmp.extend_from_slice(&indices);
    bmp
}

#[test]
fn keys_an_8_bit_bmp_on_palette_zero_only_as_the_program_does() {
    // Index 0 fills a corner pair: keyed on palette entry 0.
    let corner = indexed_bmp([3, 5, 8], [1, 1, 1, 1, 1, 1, 0, 0]);
    assert_eq!(bmp_color_key(&corner), Some([8, 5, 3]));
    // Index 0 only away from the corner pairs: no key.
    let middle = indexed_bmp([3, 5, 8], [1, 0, 0, 1, 1, 0, 0, 1]);
    assert_eq!(bmp_color_key(&middle), None);
    // A magenta-like entry 0 is the key wherever index 0 is.
    let magenta = indexed_bmp([0xf8, 0x08, 0xf4], [1; 8]);
    assert_eq!(bmp_color_key(&magenta), Some([0xf4, 0x08, 0xf8]));
    // Not 8-bit, or not a bitmap: no key.
    let mut four_bit = corner.clone();
    four_bit[28..30].copy_from_slice(&4_u16.to_le_bytes());
    assert_eq!(bmp_color_key(&four_bit), None);
    assert_eq!(bmp_color_key(b"not a bitmap"), None);
}
