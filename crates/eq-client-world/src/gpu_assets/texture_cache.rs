//! Prepared static texture images. Re-read geometry and material references
//! from the installation even when every image comes from disk.
use super::{BC_TEXTURES, BuiltTextures, repeat_sampler, zone_textures};
use bevy::{
    asset::RenderAssetUsages,
    prelude::Image,
    render::render_resource::{Extent3d, TextureDimension, TextureFormat},
};
use eq_client_assets::{
    BlockFormat, LoadError, ZoneAsset, ZoneLayout,
    prepared::{self, Texture, Textures},
};
use std::{
    fs::File,
    path::Path,
    sync::{Arc, atomic::Ordering},
};

mod disk;
#[cfg(test)]
mod tests;

/// Identity of the selected static scene inputs. Loose files disable reuse.
/// Refresh lighting independently on reuse. Change the domain string when
/// image processing, material masking, pack resolution or mip rules change.
#[must_use]
pub fn zone_cache_key(
    directory: &Path,
    name: &str,
    layout: ZoneLayout,
    ids: &[String],
) -> Option<[u8; 32]> {
    let mut hash = blake3::Hasher::new();
    hash.update(b"MA zone textures v1");
    hash.update(&[u8::from(BC_TEXTURES.load(Ordering::Relaxed))]);
    for id in ids {
        hash.update(b"pack");
        hash.update(blake3::hash(id.as_bytes()).as_bytes());
    }
    let (effective, paths) = prepared::sources(directory, name, layout, ids)?;
    hash.update(&[u8::from(effective == ZoneLayout::Revamped)]);
    for path in paths {
        hash.update(b"archive");
        hash.update(blake3::hash(path.as_os_str().as_encoded_bytes()).as_bytes());
        let file = File::open(&path).ok()?;
        if !file.metadata().ok()?.is_file() {
            return None;
        }
        let mut content = blake3::Hasher::new();
        content.update_reader(file).ok()?;
        hash.update(content.finalize().as_bytes());
    }
    Some(*hash.finalize().as_bytes())
}

/// Read the zone and build its upload images. A missing or malformed cache
/// is equivalent to a cold load. Overlay errors retain the ordinary reader's
/// fallback policy at the caller.
///
/// # Errors
/// As for the ordinary zone reader.
pub fn load_zone(
    directory: &Path,
    name: &str,
    layout: ZoneLayout,
    ids: &[String],
    settings_directory: Option<&Path>,
) -> Result<ZoneAsset, LoadError> {
    read(directory, name, layout, ids, settings_directory, None).map(|(zone, _)| zone)
}

/// Load after checking a warmup slot, reusing the key already computed by
/// that lookup. The second result says whether the inputs still match and
/// the zone can be retained in that slot.
///
/// # Errors
/// As for the ordinary zone reader.
pub fn load_keyed_zone(
    directory: &Path,
    name: &str,
    layout: ZoneLayout,
    ids: &[String],
    settings_directory: Option<&Path>,
    key: [u8; 32],
) -> Result<(ZoneAsset, bool), LoadError> {
    read(directory, name, layout, ids, settings_directory, Some(key))
}

fn read(
    directory: &Path,
    name: &str,
    layout: ZoneLayout,
    ids: &[String],
    settings: Option<&Path>,
    prior: Option<[u8; 32]>,
) -> Result<(ZoneAsset, bool), LoadError> {
    let key = || zone_cache_key(directory, name, layout, ids);
    let cache = settings.and_then(|settings| {
        let source = eq_client_assets::zone_source(directory, name, layout).ok()?;
        if source.is_eqg() {
            return None;
        }
        disk::Cache::new(directory, settings, prior.or_else(key)?)
    });
    if let Some(cache) = &cache
        && let Some(table) = cache.read()
        && let Ok(zone) = table.load(directory, name, layout, ids)
        && zone.textures.is_empty()
        && !zone.prepared_textures.images.is_empty()
        && (prior.is_none() || prior == key())
    {
        return Ok((zone, true));
    }
    let mut zone = eq_client_assets::load_zone_with_graphics(directory, name, layout, ids)?;
    prepare(&mut zone);
    let unchanged = prior
        .or_else(|| cache.as_ref().map(|c| c.key))
        .is_some_and(|initial| key() == Some(initial));
    if unchanged && let Some(cache) = cache {
        cache.save(&zone.prepared_textures);
    }
    Ok((zone, unchanged))
}

/// Size of the shared texture bytes retained with a prepared zone.
#[must_use]
pub fn prepared_texture_bytes(zone: &ZoneAsset) -> usize {
    zone.prepared_textures
        .images
        .iter()
        .map(|t| t.opaque.len() + t.masked.as_ref().map_or(0, Vec::len))
        .sum()
}

fn prepare(zone: &mut ZoneAsset) {
    let names: Vec<_> = zone.textures.iter().map(|t| t.name.clone()).collect();
    let built = zone_textures::build(zone);
    zone.prepared_textures.images = Arc::new(
        names
            .into_iter()
            .zip(built.0)
            .map(|(name, (opaque, masked))| {
                let descriptor = &opaque.texture_descriptor;
                Texture {
                    name,
                    width: descriptor.size.width,
                    height: descriptor.size.height,
                    blocks: match descriptor.format {
                        TextureFormat::Bc1RgbaUnormSrgb => Some(BlockFormat::Bc1),
                        TextureFormat::Bc2RgbaUnormSrgb => Some(BlockFormat::Bc2),
                        TextureFormat::Bc3RgbaUnormSrgb => Some(BlockFormat::Bc3),
                        _ => None,
                    },
                    opaque: opaque.data.expect("built zone image has pixels"),
                    masked: masked.and_then(|m| m.data),
                }
            })
            .collect(),
    );
}

pub(super) fn built(table: Textures) -> BuiltTextures {
    BuiltTextures(
        Arc::unwrap_or_clone(table.images)
            .into_iter()
            .map(|texture| {
                let image = |data, blocks| {
                    let format = match blocks {
                        Some(BlockFormat::Bc1) => TextureFormat::Bc1RgbaUnormSrgb,
                        Some(BlockFormat::Bc2) => TextureFormat::Bc2RgbaUnormSrgb,
                        Some(BlockFormat::Bc3) => TextureFormat::Bc3RgbaUnormSrgb,
                        None => TextureFormat::Rgba8UnormSrgb,
                    };
                    let mut image = Image::new_uninit(
                        Extent3d {
                            width: texture.width,
                            height: texture.height,
                            depth_or_array_layers: 1,
                        },
                        TextureDimension::D2,
                        format,
                        RenderAssetUsages::RENDER_WORLD,
                    );
                    image.data = Some(data);
                    image.texture_descriptor.label = Some("zone texture");
                    image.texture_descriptor.mip_level_count =
                        texture.width.max(texture.height).ilog2() + 1;
                    image.sampler = repeat_sampler();
                    image
                };
                (
                    image(texture.opaque, texture.blocks),
                    texture.masked.map(|data| image(data, None)),
                )
            })
            .collect(),
    )
}
