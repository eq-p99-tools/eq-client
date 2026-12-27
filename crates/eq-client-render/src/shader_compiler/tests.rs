use std::{cell::Cell, io::Write as _};

use super::*;

const WINDOWS: &str = "Windows' own, ";

#[test]
fn no_alternative_compiler_keeps_fxc_without_asking_the_drivers() {
    let probes = Cell::new(0);
    for (bundle, folder) in [
        (None, None),
        (None, Some(Path::new("unused"))),
        (Some(PackedCompiler(&[])), None),
    ] {
        for backends in [Backends::all(), Backends::DX12, Backends::VULKAN] {
            let (compiler, _) =
                for_installation(backends, &Dx12Compiler::Fxc, bundle, folder, |_, _| {
                    probes.set(probes.get() + 1);
                    vec![DeviceType::DiscreteGpu]
                });
            assert!(matches!(compiler, Dx12Compiler::Fxc));
        }
    }
    assert_eq!(probes.get(), 0);
}

#[test]
fn a_local_compiler_still_checks_both_backends_without_a_bundle_or_folder() {
    let local = Dx12Compiler::DynamicDxc {
        dxc_path: "local.dll".into(),
    };
    let probes = Cell::new(0);
    let (compiler, _) = for_installation(Backends::all(), &local, None, None, |backend, using| {
        probes.set(probes.get() + 1);
        if backend == Backends::VULKAN {
            assert!(matches!(using, Dx12Compiler::Fxc));
            return vec![DeviceType::IntegratedGpu];
        }
        assert_eq!(backend, Backends::DX12);
        assert!(matches!(using, Dx12Compiler::DynamicDxc { dxc_path } if dxc_path == "local.dll"));
        vec![DeviceType::DiscreteGpu]
    });
    assert!(matches!(compiler, Dx12Compiler::DynamicDxc { dxc_path } if dxc_path == "local.dll"));
    assert_eq!(probes.get(), 2);
}

#[test]
fn a_bundle_with_a_destination_still_checks_vulkan_before_unpacking() {
    let probes = Cell::new(0);
    let (compiler, reason) = for_installation(
        Backends::all(),
        &Dx12Compiler::Fxc,
        Some(PackedCompiler(&[])),
        Some(Path::new("unused")),
        |backend, _| {
            probes.set(probes.get() + 1);
            assert_eq!(backend, Backends::VULKAN);
            vec![DeviceType::DiscreteGpu]
        },
    );
    assert!(matches!(compiler, Dx12Compiler::Fxc));
    assert!(reason.contains("Vulkan"));
    assert_eq!(probes.get(), 1);
}

/// What `choose` says on a PC with these cards for Vulkan, for Direct3D 12 and
/// for Direct3D 12 with the newer compiler.
fn chosen(vulkan: &[DeviceType], old: &[DeviceType], new: &[DeviceType]) -> String {
    let (compiler, reason) = choose(
        Backends::all(),
        || Some(Ok("newer.dll".into())),
        |backends, compiler| {
            match (backends, compiler) {
                (Backends::VULKAN, _) => vulkan,
                (_, Dx12Compiler::DynamicDxc { .. }) => new,
                _ => old,
            }
            .to_vec()
        },
    );
    assert_eq!(
        matches!(compiler, Dx12Compiler::DynamicDxc { dxc_path } if dxc_path == "newer.dll"),
        !reason.starts_with(WINDOWS),
        "{reason}"
    );
    reason
}

#[test]
fn a_dedicated_card_with_vulkan_leaves_the_newer_compiler_packed() {
    let unpacked = Cell::new(false);
    let (compiler, _) = choose(
        Backends::all(),
        || {
            unpacked.set(true);
            None
        },
        |backends, _| {
            assert_eq!(backends, Backends::VULKAN);
            vec![DeviceType::IntegratedGpu, DeviceType::DiscreteGpu]
        },
    );
    assert!(matches!(compiler, Dx12Compiler::Fxc));
    assert!(!unpacked.get());
}

#[test]
fn direct3d_12_takes_the_newer_compiler_where_a_card_can() {
    use DeviceType::{Cpu, DiscreteGpu, IntegratedGpu};
    let newer = "Microsoft's newer one";
    // No Vulkan driver.
    assert_eq!(chosen(&[], &[DiscreteGpu, Cpu], &[DiscreteGpu, Cpu]), newer);
    // The dedicated card may have no Vulkan driver, unlike the other one.
    let both = [DiscreteGpu, IntegratedGpu];
    assert_eq!(chosen(&[IntegratedGpu], &both, &both), newer);
}

#[test]
fn a_card_too_old_for_the_newer_compiler_keeps_windows_own() {
    use DeviceType::{Cpu, DiscreteGpu};
    for left in [&[Cpu][..], &[]] {
        assert!(chosen(&[], &[DiscreteGpu, Cpu], left).contains("no graphics card here"));
    }
}

#[test]
fn a_build_without_the_newer_compiler_keeps_windows_own() {
    let none = |_, _| Vec::new();
    let (compiler, reason) = choose(Backends::DX12, || None, none);
    assert!(matches!(compiler, Dx12Compiler::Fxc));
    assert!(reason.starts_with(WINDOWS));
    let failing = || Some(Err(io::Error::other("disk full")));
    let (compiler, reason) = choose(Backends::DX12, failing, none);
    assert!(matches!(compiler, Dx12Compiler::Fxc));
    assert!(reason.contains("disk full"));
    let (_, reason) = choose(Backends::VULKAN, || panic!("not asked for"), none);
    assert!(reason.contains("Direct3D 12 is off"));
}

fn packed(contents: &[u8]) -> PackedCompiler {
    let mut packer = flate2::write::GzEncoder::new(Vec::new(), flate2::Compression::fast());
    packer.write_all(contents).unwrap();
    PackedCompiler(Vec::leak(packer.finish().unwrap()))
}

#[test]
fn the_unpacked_file_is_mended_and_replaces_an_older_one() {
    let settings = std::env::temp_dir().join(format!("eq-shader-compiler-{}", std::process::id()));
    let old = unpack(packed(b"last release"), &settings).unwrap();
    assert_eq!(fs::read(&old).unwrap(), b"last release");

    let release = packed(b"this release");
    let file = unpack(release, &settings).unwrap();
    assert_eq!(fs::read(&file).unwrap(), b"this release");
    assert_eq!(file.file_name().unwrap(), FILE);
    assert!(!old.parent().unwrap().exists());

    // A file that is whole is left as it is: another client may have it loaded.
    let written = fs::metadata(&file).unwrap().modified().unwrap();
    assert_eq!(unpack(release, &settings).unwrap(), file);
    assert_eq!(fs::metadata(&file).unwrap().modified().unwrap(), written);

    fs::write(&file, b"this releasf").unwrap();
    unpack(release, &settings).unwrap();
    assert_eq!(fs::read(&file).unwrap(), b"this release");
    assert_eq!(fs::read_dir(file.parent().unwrap()).unwrap().count(), 1);
    fs::remove_dir_all(settings).unwrap();
}
