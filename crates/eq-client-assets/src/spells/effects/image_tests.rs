//! Synthetic texture directories exercise the public image-family reader.
use super::{EffectsError, ImageFamily, effect_image};
use std::{
    path::PathBuf,
    sync::atomic::{AtomicU64, Ordering},
};

struct Install(PathBuf);

impl Install {
    fn new() -> Self {
        static NEXT: AtomicU64 = AtomicU64::new(0);
        let path = std::env::temp_dir().join(format!(
            "eq-environment-images-{}-{}",
            std::process::id(),
            NEXT.fetch_add(1, Ordering::Relaxed)
        ));
        for directory in ["SpellEffects", "EnvEmitterEffects", "ActorEffects"] {
            std::fs::create_dir_all(path.join(directory)).unwrap();
        }
        Self(path)
    }

    fn png(&self, folder: &str, name: &str, rgba: [u8; 4]) {
        image::RgbaImage::from_pixel(2, 1, image::Rgba(rgba))
            .save(self.0.join(folder).join(name))
            .unwrap();
    }

    fn environment(&self, name: &str) -> [u8; 4] {
        ImageFamily::Environment
            .read(&self.0, name)
            .unwrap()
            .get_pixel(0, 0)
            .0
    }
}

impl Drop for Install {
    fn drop(&mut self) {
        std::fs::remove_dir_all(&self.0).unwrap();
    }
}

#[test]
fn an_environment_image_can_ship_only_in_spell_effects() {
    let install = Install::new();
    std::fs::remove_dir(install.0.join("EnvEmitterEffects")).unwrap();
    for name in ["spelra.png", "spelan.png", "spelcb.png"] {
        install.png("SpellEffects", name, [11, 22, 33, 255]);
        assert_eq!(install.environment(name), [11, 22, 33, 255]);
    }
}

#[test]
fn environment_image_precedence_matches_the_particle_directory_search() {
    let install = Install::new();
    install.png("SpellEffects", "shared.png", [1, 0, 0, 255]);
    install.png("EnvEmitterEffects", "shared.png", [0, 2, 0, 255]);
    install.png("ActorEffects", "shared.png", [0, 0, 3, 255]);
    assert_eq!(install.environment("shared.png"), [1, 0, 0, 255]);
    std::fs::remove_file(install.0.join("SpellEffects/shared.png")).unwrap();
    assert_eq!(install.environment("shared.png"), [0, 2, 0, 255]);
    std::fs::remove_file(install.0.join("EnvEmitterEffects/shared.png")).unwrap();
    assert_eq!(install.environment("shared.png"), [0, 0, 3, 255]);
}

#[test]
fn environment_lookup_matches_mixed_case_dds_names() {
    let install = Install::new();
    // An uncompressed one-pixel DDS, independent of any installed texture.
    let mut dds = vec![0_u8; 128];
    dds[..4].copy_from_slice(b"DDS ");
    for (at, value) in [
        (4, 124_u32),
        (12, 1),
        (16, 1),
        (20, 4),
        (76, 32),
        (80, 0x41),
        (88, 32),
        (92, 0xff),
        (96, 0xff00),
        (100, 0xff_0000),
        (104, 0xff00_0000),
    ] {
        dds[at..at + 4].copy_from_slice(&value.to_le_bytes());
    }
    dds.extend([7, 8, 9, 255]);
    for name in ["FireC.dds", "FlameD.dds"] {
        std::fs::write(install.0.join("SpellEffects").join(name), &dds).unwrap();
        assert_eq!(
            install.environment(&name.to_ascii_lowercase()),
            [7, 8, 9, 255]
        );
    }
    install.png("EnvEmitterEffects", "Ember.PNG", [4, 5, 6, 255]);
    assert_eq!(install.environment("ember.png"), [4, 5, 6, 255]);
}

#[test]
fn a_failed_environment_image_decode_tries_the_next_directory() {
    let install = Install::new();
    std::fs::write(install.0.join("SpellEffects/shared.png"), b"broken image").unwrap();
    install.png("EnvEmitterEffects", "shared.png", [1, 2, 3, 255]);
    assert_eq!(install.environment("shared.png"), [1, 2, 3, 255]);
    assert!(effect_image(&install.0, "shared.png").is_err());
}

#[test]
fn ordinary_spell_and_actor_images_keep_their_own_directories() {
    let install = Install::new();
    install.png("SpellEffects", "shared.png", [1, 0, 0, 255]);
    install.png("EnvEmitterEffects", "shared.png", [0, 2, 0, 255]);
    install.png("ActorEffects", "shared.png", [0, 0, 3, 255]);
    assert_eq!(
        effect_image(&install.0, "shared.png")
            .unwrap()
            .get_pixel(0, 0)
            .0,
        [1, 0, 0, 255]
    );
    assert_eq!(
        ImageFamily::Actor
            .read(&install.0, "shared.png")
            .unwrap()
            .get_pixel(0, 0)
            .0,
        [0, 0, 3, 255]
    );
    std::fs::remove_file(install.0.join("SpellEffects/shared.png")).unwrap();
    std::fs::remove_file(install.0.join("ActorEffects/shared.png")).unwrap();
    assert!(effect_image(&install.0, "shared.png").is_err());
    assert!(ImageFamily::Actor.read(&install.0, "shared.png").is_err());
}

#[test]
fn missing_or_unsafe_environment_images_remain_errors() {
    let install = Install::new();
    assert!(matches!(
        ImageFamily::Environment.read(&install.0, "missing.png"),
        Err(EffectsError::Image { .. })
    ));
    for name in ["../escape.png", "a\\b.png", "..", ""] {
        for family in [
            ImageFamily::Environment,
            ImageFamily::Spell,
            ImageFamily::Actor,
        ] {
            assert!(matches!(
                family.read(&install.0, name),
                Err(EffectsError::InvalidImage(_))
            ));
        }
    }
}
