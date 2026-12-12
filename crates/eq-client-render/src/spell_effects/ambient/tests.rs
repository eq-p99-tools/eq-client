use super::*;

fn definitions() -> Vec<u8> {
    let mut bytes = b"EDD\0".to_vec();
    bytes.extend(b"110\0");
    bytes.resize(8 + 416 * 3, 0);
    for (index, image) in [(1, b"first.tga"), (2, b"other.tga")] {
        let record = &mut bytes[8 + index * 416..8 + (index + 1) * 416];
        record[64..64 + image.len()].copy_from_slice(image);
        for (offset, value) in [(0x88, 20.0_f32), (0x94, 0.2), (0xcc, 1.0)] {
            record[offset..offset + 4].copy_from_slice(&value.to_le_bytes());
        }
    }
    bytes
}

#[test]
fn environment_loader_places_asymmetric_points_in_the_zone_mesh_frame() {
    let directory = std::env::temp_dir().join(format!("eq-ambient-axes-{}", std::process::id()));
    std::fs::create_dir_all(&directory).unwrap();
    std::fs::write(directory.join("EnvironmentEmittersNew.edd"), definitions()).unwrap();
    std::fs::write(
        directory.join("fixture_EnvironmentEmitters.txt"),
        "Name^EmitterDefIdx^X^Y^Z^Lifespan\nfirst^2^-30^14^-7^1500\nsecond^1^9^-22^5^2500\nbad^1^NaN^2^3^10\nmissing^9^1^2^3^10",
    )
    .unwrap();
    let loaded = placements(&directory, "fixture");
    let missing = placements(&directory, "absent");
    let unsafe_name = placements(&directory, "../fixture");
    std::fs::remove_dir_all(&directory).unwrap();
    let loaded = loaded.unwrap();
    assert_eq!(loaded.len(), 2);
    let first = loaded.first().unwrap();
    let second = loaded.last().unwrap();
    assert_eq!(first.position, Vec3::new(-30.0, -7.0, -14.0));
    assert_eq!(second.position, Vec3::new(9.0, 5.0, 22.0));
    assert!((first.seconds - 1.5).abs() < 1e-6);
    assert!((second.seconds - 2.5).abs() < 1e-6);
    assert_eq!(first.spray.emitter.image, "other.tga");
    assert_eq!(second.spray.emitter.image, "first.tga");
    assert_eq!(first.spray.family, ImageFamily::Environment);
    assert_eq!(second.spray.family, ImageFamily::Environment);
    assert!(missing.unwrap().is_empty());
    assert!(unsafe_name.unwrap().is_empty());
    // Server-world positions still use their ordinary, distinct conversion.
    assert_eq!(
        eq_client_core::render_vector([-30.0, 14.0, -7.0]),
        [14.0, -7.0, 30.0]
    );
}

fn surface_below(triangles: &[[[f32; 3]; 3]], position: Vec3) -> Option<f32> {
    triangles
        .iter()
        .filter_map(|triangle| {
            crate::target::picking::triangle_distance(
                position,
                Vec3::NEG_Y,
                triangle.map(Vec3::from_array),
                true,
            )
        })
        .min_by(f32::total_cmp)
}

#[test]
#[ignore = "requires EQ_PROBE_INSTALL with Chardok WLD geometry and environment emitters; offline CPU only"]
fn installed_chardok_environment_points_align_with_asymmetric_zone_geometry() {
    let directory = std::path::PathBuf::from(std::env::var_os("EQ_PROBE_INSTALL").unwrap());
    let zone = eq_client_assets::load_zone_collision(&directory, "chardok").unwrap();
    let list = std::fs::read_to_string(directory.join("chardok_EnvironmentEmitters.txt")).unwrap();
    let bytes = std::fs::read(directory.join("EnvironmentEmittersNew.edd")).unwrap();
    let definitions = SpellEffects::parse(&[], &bytes).unwrap();
    let rows = definitions.environment_placements(&list);
    let loaded = placements(&directory, "chardok").unwrap();
    assert!(loaded.len() >= 2);
    assert_eq!(loaded.len(), rows.len());
    for (placed, (emitter, file_point, lifespan)) in loaded.iter().zip(rows) {
        let [y, x, z] = file_point;
        assert!(
            (x - y).abs() > 1.0,
            "the installed control must distinguish axes"
        );
        assert_eq!(
            placed.position.to_array(),
            eq_client_core::render_vector([x, y, z])
        );
        assert_eq!(&placed.spray.emitter, emitter);
        assert_eq!(placed.seconds, lifespan * 0.001);
        let distance = surface_below(&zone.collision, placed.position).unwrap();
        assert!(
            distance > 0.0 && distance < 5.0,
            "emitter should be just above zone geometry: {distance}"
        );
        let old_position = Vec3::from_array(eq_client_core::render_vector(file_point));
        assert_eq!(surface_below(&zone.collision, old_position), None);
    }
}
