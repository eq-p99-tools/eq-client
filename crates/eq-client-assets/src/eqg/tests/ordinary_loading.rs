//! Ordinary Bazaar source, mandatory geometry, and image-free solids.
use super::*;

fn ordinary_descriptor() -> Vec<u8> {
    let (table, at) = strings(&[
        "root.ter",
        "bench.mod",
        "root_instance",
        "bench_instance",
        "ATP_01_synthetic",
    ]);
    let mut bytes = b"EQGZ".to_vec();
    words(
        &mut bytes,
        &[1, u32::try_from(table.len()).unwrap(), 2, 2, 1, 0],
    );
    bytes.extend(table);
    words(&mut bytes, &at[..2]);
    // The root descriptor record is not an actor placement; preserve raw root.
    words(&mut bytes, &[0, at[2]]);
    floats(&mut bytes, &[90., 100., 110., 0.3, 0.5, 0.7, 1.]);
    words(&mut bytes, &[1, at[3]]);
    floats(&mut bytes, &[7., 11., 13., 0.3, -0.5, 1.1, 2.]);
    words(&mut bytes, &[at[4]]);
    floats(&mut bytes, &[10., 20., 30., 0., 0., 0., 2., 4., 8.]);
    bytes
}

fn ordinary_install(image: &[u8], include_model: bool) -> tempfile_dir::Dir {
    let descriptor = ordinary_descriptor();
    let terrain = mesh(*b"EQGT");
    let model = mesh(*b"EQGM");
    let mut files = vec![
        ("bazaar.zon", descriptor.as_slice()),
        ("root.ter", terrain.as_slice()),
        ("wall.dds", image),
    ];
    if include_model {
        files.push(("bench.mod", model.as_slice()));
    }
    let dir = install(&files);
    std::fs::rename(
        dir.path().join("example.eqg"),
        dir.path().join("bazaar.eqg"),
    )
    .unwrap();
    dir
}

fn classic_archive(directory: &Path, name: &str) {
    use crate::test_world::{Coordinates, OLD_FORMAT, WorldFile, material, palette, triangle};
    let mut world = WorldFile::new(OLD_FORMAT);
    let m = world.name("M_MDF");
    let p = world.name("P_MP");
    let t = world.name("T_DMSPRITEDEF");
    let material = world.fragment(0x30, material(m, 0x8000_0001));
    let palette = world.fragment(0x31, palette(p, material));
    let coordinates = Coordinates::Old([(0, 0), (256, 0), (0, 256)]);
    world.fragment(0x36, triangle(t, palette, &coordinates, 1));
    crate::test_world::write_archive(
        directory,
        &format!("{name}.s3d"),
        &[(&format!("{name}.wld"), world.bytes())],
    );
}

type ModelSolids = Vec<(String, Vec<[[f32; 3]; 3]>)>;
type Poses = Vec<(usize, [f32; 3], [f32; 4], [f32; 3])>;

fn model_solids(zone: &ZoneAsset) -> ModelSolids {
    zone.models
        .iter()
        .map(|model| (model.name.clone(), model.collision.clone()))
        .collect()
}

fn poses(zone: &ZoneAsset) -> Poses {
    zone.objects
        .iter()
        .map(|object| {
            (
                object.model,
                object.translation,
                object.rotation,
                object.scale,
            )
        })
        .collect()
}

#[test]
fn ordinary_bazaar_scene_solids_and_regions_select_one_complete_eqgz1() {
    use crate::regions::ZoneLine;
    let dir = ordinary_install(&texture(), true);
    let whole = crate::load_zone(dir.path(), "bazaar").unwrap();
    let solids = crate::load_zone_collision(dir.path(), "bazaar").unwrap();
    let regions = crate::load_zone_regions(dir.path(), "bazaar").unwrap();
    assert_eq!(whole.collision.len(), 2);
    assert_eq!(solids.collision, whole.collision);
    assert_eq!(model_solids(&solids), model_solids(&whole));
    assert_eq!(poses(&solids), poses(&whole));
    assert_eq!(whole.objects.len(), 1);
    assert!(solids.primitives.is_empty() && solids.textures.is_empty());
    assert!(solids.point_lights.is_empty() && solids.day_ambient.is_none());
    assert!(
        solids
            .models
            .iter()
            .all(|model| model.primitives.is_empty())
    );
    let point = render([10., 20., 30.]);
    for regions in [&whole.regions, &solids.regions, &regions] {
        assert_eq!(regions.zone_line_at(point), Some(ZoneLine::Reference(10)));
    }
    // The actual rendered collision assembly / native equation is a separate
    // renderer control using object_transform, not an invented loader transform.
}

#[test]
fn ordinary_bazaar_collision_and_regions_never_decode_diffuse_images() {
    let dir = ordinary_install(b"present but not a supported image", true);
    assert!(matches!(
        crate::load_zone(dir.path(), "bazaar"),
        Err(LoadError::DecodeTexture { .. })
    ));
    let solids = crate::load_zone_collision(dir.path(), "bazaar").unwrap();
    assert_eq!(solids.collision.len(), 2);
    assert_eq!(solids.objects.len(), 1);
    assert!(solids.primitives.is_empty() && solids.textures.is_empty());
    assert!(
        solids
            .models
            .iter()
            .all(|model| model.primitives.is_empty())
    );
    assert_eq!(
        crate::load_zone_regions(dir.path(), "bazaar")
            .unwrap()
            .boundary_region_count(),
        1
    );
}

#[test]
fn ordinary_bazaar_missing_model_never_returns_a_partial_world() {
    let dir = ordinary_install(&texture(), false);
    classic_archive(dir.path(), "bazaar");
    for result in [
        crate::load_zone(dir.path(), "bazaar"),
        crate::load_zone_collision(dir.path(), "bazaar"),
    ] {
        assert!(matches!(result, Err(LoadError::Unreadable { .. })));
    }
    assert!(matches!(
        crate::load_zone_regions(dir.path(), "bazaar"),
        Err(LoadError::Unreadable { .. })
    ));
    // The old explicit-reader missing-model behavior is a separate historical
    // compatibility control. Do not assert it was a complete ordinary fixture.
}

#[test]
fn ordinary_bazaar_prefers_complete_eqg_over_a_different_classic_world() {
    let dir = ordinary_install(&texture(), true);
    classic_archive(dir.path(), "bazaar");
    let zone = crate::load_zone(dir.path(), "bazaar").unwrap();
    assert_eq!(zone.collision.len(), 2);
    assert_eq!(zone.objects.len(), 1);
    assert_eq!(zone.regions.boundary_region_count(), 1);
    assert_eq!(
        crate::load_zone_collision(dir.path(), "bazaar")
            .unwrap()
            .collision,
        zone.collision
    );
    assert_eq!(
        crate::load_zone_regions(dir.path(), "bazaar")
            .unwrap()
            .boundary_region_count(),
        1
    );
    std::fs::remove_file(dir.path().join("bazaar.eqg")).unwrap();
    let classic = crate::load_zone(dir.path(), "bazaar").unwrap();
    assert_eq!(classic.collision.len(), 1);
    assert!(classic.objects.is_empty());
    assert_eq!(classic.regions.boundary_region_count(), 0);
}

#[test]
fn ordinary_bazaar_malformed_eqg_does_not_silently_choose_classic() {
    let dir = ordinary_install(&texture(), true);
    classic_archive(dir.path(), "bazaar");
    std::fs::write(dir.path().join("bazaar.eqg"), b"not a PFS archive").unwrap();
    assert!(crate::load_zone(dir.path(), "bazaar").is_err());
    assert!(crate::load_zone_collision(dir.path(), "bazaar").is_err());
    assert!(crate::load_zone_regions(dir.path(), "bazaar").is_err());
    // Safe ordinary policy, not an assertion of native aggregate fallback.
}

#[test]
fn unrelated_eqgs_do_not_replace_or_break_classic_zones() {
    let dir = ordinary_install(&texture(), true);
    classic_archive(dir.path(), "ecommons");
    let before = crate::load_zone(dir.path(), "ecommons").unwrap();
    std::fs::copy(
        dir.path().join("bazaar.eqg"),
        dir.path().join("ecommons.eqg"),
    )
    .unwrap();
    let after = crate::load_zone(dir.path(), "ecommons").unwrap();
    assert_eq!(after.collision, before.collision);
    assert_eq!(model_solids(&after), model_solids(&before));
    assert_eq!(poses(&after), poses(&before));
    std::fs::write(dir.path().join("ecommons.eqg"), b"not a PFS archive").unwrap();
    assert_eq!(
        crate::load_zone_collision(dir.path(), "ecommons")
            .unwrap()
            .collision,
        before.collision
    );
    let descriptor = ordinary_descriptor();
    let root = mesh(*b"EQGT");
    let model = mesh(*b"EQGM");
    let image = texture();
    let mut writer = PfsWriter::create(Cursor::new(Vec::new())).unwrap();
    for (name, bytes) in [
        ("ecommons.zon", descriptor.as_slice()),
        ("root.ter", root.as_slice()),
        ("bench.mod", model.as_slice()),
        ("wall.dds", image.as_slice()),
    ] {
        writer.insert(name, bytes).unwrap();
    }
    std::fs::write(
        dir.path().join("ecommons.eqg"),
        writer.finish().unwrap().into_inner(),
    )
    .unwrap();
    assert_eq!(
        crate::load_zone(dir.path(), "ecommons").unwrap().collision,
        before.collision
    );
    std::fs::remove_file(dir.path().join("ecommons.s3d")).unwrap();
    assert!(matches!(
        crate::load_zone(dir.path(), "ecommons"),
        Err(LoadError::OpenArchive { .. })
    ));
}

fn overwrite_bazaar(directory: &Path, files: &[(&str, &[u8])]) {
    let mut writer = PfsWriter::create(Cursor::new(Vec::new())).unwrap();
    for (name, bytes) in files {
        writer.insert(*name, *bytes).unwrap();
    }
    std::fs::write(
        directory.join("bazaar.eqg"),
        writer.finish().unwrap().into_inner(),
    )
    .unwrap();
}

#[test]
fn ordinary_bazaar_actor_catalog_never_invents_a_static_placement() {
    let dir = ordinary_install(&texture(), true);
    let descriptor = ordinary_descriptor();
    let terrain = mesh(*b"EQGT");
    let model = mesh(*b"EQGM");
    let png = texture();
    overwrite_bazaar(
        dir.path(),
        &[
            ("bazaar.zon", &descriptor),
            ("root.ter", &terrain),
            ("bench.mod", &model),
            ("onlydoor.mod", &model),
            ("wall.dds", &png),
        ],
    );
    for zone in [
        crate::load_zone(dir.path(), "bazaar").unwrap(),
        crate::load_zone_collision(dir.path(), "bazaar").unwrap(),
    ] {
        assert_eq!(zone.models.len(), 2);
        let door = zone
            .models
            .iter()
            .position(|model| model.name == "ONLYDOOR")
            .unwrap();
        assert_eq!(zone.objects.len(), 1);
        assert!(zone.objects.iter().all(|object| object.model != door));
        assert_eq!(zone.collision.len(), 2);
        assert_eq!(zone.objects_unplaced, 0);
    }
}

#[test]
fn ordinary_bazaar_refuses_unread_geometry_in_every_consumer() {
    for reason in [
        "skeletal",
        "version",
        "flags",
        "suffix",
        "nonfinite",
        "actor-list",
        "null-placement",
        "region",
        "descriptor-suffix",
    ] {
        let dir = ordinary_install(&texture(), true);
        let mut descriptor = ordinary_descriptor();
        let terrain = mesh(*b"EQGT");
        let mut model = mesh(*b"EQGM");
        match reason {
            "skeletal" => model[24..28].copy_from_slice(&1_u32.to_le_bytes()),
            "version" => model[4..8].copy_from_slice(&3_u32.to_le_bytes()),
            "flags" => {
                let at = model.len() - 4;
                model[at..].copy_from_slice(&4_u32.to_le_bytes());
            }
            "suffix" => model.push(1),
            "nonfinite" => {
                let bytes = f32::NAN.to_le_bytes();
                // The mesh fixture's first vertex follows its material records.
                let table = u32::from_le_bytes(model[8..12].try_into().unwrap()) as usize;
                let at = 28 + table + 28 + 16;
                model[at..at + 4].copy_from_slice(&bytes);
            }
            "null-placement" => {
                let strings = u32::from_le_bytes(descriptor[8..12].try_into().unwrap()) as usize;
                let at = 28 + strings + 8 + 36;
                descriptor[at..at + 4].copy_from_slice(&u32::MAX.to_le_bytes());
            }
            "region" => {
                let offset = descriptor
                    .windows(6)
                    .position(|bytes| bytes == b"ATP_01")
                    .unwrap();
                descriptor[offset..offset + 3].copy_from_slice(b"UNK");
            }
            "descriptor-suffix" => descriptor.push(1),
            "actor-list" => {}
            _ => unreachable!(),
        }
        let png = texture();
        let mut files = vec![
            ("bazaar.zon", descriptor.as_slice()),
            ("root.ter", terrain.as_slice()),
            ("bench.mod", model.as_slice()),
            ("wall.dds", png.as_slice()),
        ];
        if reason == "actor-list" {
            files.push(("bench.lod", b"EQLOD\n"));
        }
        overwrite_bazaar(dir.path(), &files);
        classic_archive(dir.path(), "bazaar");
        assert!(
            matches!(
                crate::load_zone(dir.path(), "bazaar"),
                Err(LoadError::Unreadable { .. })
            ),
            "{reason}"
        );
        assert!(
            matches!(
                crate::load_zone_collision(dir.path(), "bazaar"),
                Err(LoadError::Unreadable { .. })
            ),
            "{reason}"
        );
        assert!(
            matches!(
                crate::load_zone_regions(dir.path(), "bazaar"),
                Err(LoadError::Unreadable { .. })
            ),
            "{reason}"
        );
    }
}

#[test]
#[ignore = "requires EQ_PROBE_INSTALL with genuine EQGZ1 Bazaar assets"]
fn installed_bazaar_ordinary_consumers_share_complete_static_geometry_and_routes() {
    use crate::regions::ZoneLine;
    let directory = std::path::PathBuf::from(std::env::var_os("EQ_PROBE_INSTALL").unwrap());
    let whole = crate::load_zone(&directory, "bazaar").unwrap();
    let solids = crate::load_zone_collision(&directory, "bazaar").unwrap();
    let boundaries = crate::load_zone_regions(&directory, "bazaar").unwrap();
    let explicit = load_eqg_zone(&directory, "bazaar").unwrap();
    assert_eq!(whole.models.len(), 46);
    assert_eq!(whole.objects.len(), 839);
    assert_eq!(whole.objects_unplaced, 0);
    assert_eq!(whole.point_lights.len(), 237);
    assert_eq!(whole.regions.boundary_region_count(), 4);
    assert_eq!(whole.collision, explicit.collision);
    assert_eq!(solids.collision, whole.collision);
    assert_eq!(model_solids(&solids), model_solids(&whole));
    assert_eq!(poses(&solids), poses(&whole));
    assert!(solids.primitives.is_empty() && solids.textures.is_empty());
    assert!(solids.point_lights.is_empty() && solids.day_ambient.is_none());
    assert!(
        solids
            .models
            .iter()
            .all(|model| model.primitives.is_empty())
    );
    for name in [
        "BAZAARDOOR",
        "POK_DOOR",
        "PORCH",
        "PORCH_LONG",
        "PORCH_SHORT",
        "PORTAL_DISC",
    ] {
        let index = whole
            .models
            .iter()
            .position(|model| model.name == name)
            .unwrap();
        assert!(whole.objects.iter().all(|object| object.model != index));
    }
    let mut archive = PfsReader::open(File::open(directory.join("bazaar.eqg")).unwrap()).unwrap();
    let bytes = archive.get("bazaar.zon").unwrap().unwrap();
    let descriptor = zone::parse(&bytes).unwrap();
    for region in &descriptor.regions {
        let [x, y, z, ..] = region.data.map(f32::from_bits);
        let point = render([x, y, z]);
        let expected = whole.regions.zone_line_at(point);
        assert!(matches!(expected, Some(ZoneLine::Reference(_))));
        assert_eq!(solids.regions.zone_line_at(point), expected);
        assert_eq!(boundaries.zone_line_at(point), expected);
    }
}
