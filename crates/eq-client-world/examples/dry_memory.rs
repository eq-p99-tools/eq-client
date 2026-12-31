//! Measures the zone-entry copies named in the DRY memory audit (`eq-phx5`,
//! findings 2, 3 and 4), character/item texture retention and GPU image size
//! growth over many distinct models, resident memory before and after each
//! entry, and repeated zone changes.
//!
//! Run only when Shiori is free of live testing:
//!
//! ```text
//! cargo run --release -p eq-client-world --example dry_memory -- \
//!     <installation> [--changes N] [--models N] [--items N] <zone>...
//! ```
//!
//! `--models` (default 30) enters the zone and meets distinct character models
//! one after the other, keeping each prepared model as `NearbyEntities` does.
//! `--items` (default 30) samples installed item models and builds their
//! textures. Output is one JSON line per entry and a final `readers` map
//! naming what reads each retained copy after loading. Bytes are counted from
//! capacities and Parry's triangle-mesh accounting; resident memory is this
//! process's working set from `sysinfo`.

use bevy::{
    ecs::system::RunSystemOnce,
    image::{CompressedImageFormatSupport, CompressedImageFormats},
    mesh::skinning::SkinnedMeshInverseBindposes,
    prelude::*,
};
use eq_client_assets::{
    ZoneAsset, ZonePrimitive, ZoneTexture, characters::CharacterArchives, items::ItemModels,
};
use eq_client_movement::PlayerBody;
use eq_client_world::{
    character::{self, PreparedCharacter},
    gpu_assets,
    staged::{Staged, Stages},
    zone::{Entry, Preparing, SceneSource},
};
use serde_json::{Value, json};
use std::{
    error::Error,
    path::{Path, PathBuf},
};

/// The player model measured alongside the zone.
const PLAYER: &str = "HUM";

struct Stores {
    images: Assets<Image>,
    meshes: Assets<Mesh>,
    materials: Assets<StandardMaterial>,
    bindposes: Assets<SkinnedMeshInverseBindposes>,
}

impl Default for Stores {
    fn default() -> Self {
        Self {
            images: Assets::default(),
            meshes: Assets::default(),
            materials: Assets::default(),
            bindposes: Assets::default(),
        }
    }
}

impl Stores {
    fn stage(&self) -> Staged {
        Stages::of(&self.images, &self.meshes, &self.materials, &self.bindposes).stage()
    }

    fn install(&mut self, staged: Staged) {
        staged.install((
            &mut self.images,
            &mut self.meshes,
            &mut self.materials,
            &mut self.bindposes,
        ));
    }

    fn image_data_bytes(&self) -> usize {
        self.images
            .iter()
            .map(|(_, image)| image.data.as_ref().map_or(0, Vec::capacity))
            .sum()
    }

    fn memory_bytes(&self) -> Value {
        let image_count = self.images.iter().count();
        let image_data = self.image_data_bytes();
        let mut mesh_count = 0;
        let mut vertices = 0;
        let mut indices = 0;
        for (_, mesh) in self.meshes.iter() {
            mesh_count += 1;
            vertices += mesh.count_vertices();
            indices += mesh.indices().map_or(0, |values| values.len());
        }
        json!({
            "images": image_count,
            "image_data_bytes": image_data,
            "meshes": mesh_count,
            "mesh_vertices": vertices,
            "mesh_indices": indices,
            // Position+normal+uv+colour and index storage, an estimate.
            "mesh_bytes_estimate": vertices * 48 + indices * 4,
            "materials": self.materials.iter().count(),
            "bindposes": self.bindposes.iter().count(),
        })
    }
}

fn rss_bytes() -> u64 {
    use sysinfo::{Pid, ProcessRefreshKind, ProcessesToUpdate, System};
    let Ok(mut system) = System::new() else {
        return 0;
    };
    let pid = Pid::from_u32(std::process::id());
    system.refresh_processes_specifics(
        ProcessesToUpdate::Some(&[pid]),
        true,
        ProcessRefreshKind::nothing().with_memory(),
    );
    system.process(pid).map_or(0, sysinfo::Process::memory)
}

fn mb(bytes: u64) -> f64 {
    bytes as f64 / (1024.0 * 1024.0)
}

/// Decoded and source-compressed texture bytes, with a BC mip-chain estimate
/// (4/3 of the top-level blocks, or of RGBA8 where no blocks exist).
fn texture_stats(textures: &[ZoneTexture]) -> Value {
    let decoded: usize = textures
        .iter()
        .map(|texture| texture.rgba8.capacity())
        .sum();
    let compressed: usize = textures
        .iter()
        .filter_map(|texture| texture.compressed.as_ref())
        .map(|blocks| blocks.blocks.capacity())
        .sum();
    let compressed_count = textures
        .iter()
        .filter(|texture| texture.compressed.is_some())
        .count();
    let bc_mip_estimate: usize = textures
        .iter()
        .map(|texture| {
            let top = texture
                .compressed
                .as_ref()
                .map_or(texture.rgba8.len(), |blocks| blocks.blocks.len());
            top * 4 / 3
        })
        .sum();
    json!({
        "textures": textures.len(),
        "decoded_bytes": decoded,
        "compressed_textures": compressed_count,
        "compressed_top_level_bytes": compressed,
        "bc_mip_estimate_bytes": bc_mip_estimate,
    })
}

fn primitives_bytes(primitives: &[ZonePrimitive]) -> usize {
    primitives
        .iter()
        .map(|primitive| {
            primitive.positions.capacity() * size_of::<[f32; 3]>()
                + primitive.normals.capacity() * size_of::<[f32; 3]>()
                + primitive.texture_coordinates.capacity() * size_of::<[f32; 2]>()
                + primitive.indices.capacity() * size_of::<u32>()
                + primitive.light.capacity() * size_of::<[u8; 4]>()
        })
        .sum()
}

fn zone_bytes(zone: &ZoneAsset) -> Value {
    let textures: usize = zone
        .textures
        .iter()
        .map(|texture| {
            texture.rgba8.capacity()
                + texture
                    .compressed
                    .as_ref()
                    .map_or(0, |blocks| blocks.blocks.capacity())
        })
        .sum();
    let primitives = primitives_bytes(&zone.primitives);
    let models: usize = zone
        .models
        .iter()
        .map(|model| primitives_bytes(&model.primitives))
        .sum();
    let model_collision: usize = zone
        .models
        .iter()
        .map(|model| {
            (model.collision.capacity() + model.no_hit_collision.capacity())
                * size_of::<[[f32; 3]; 3]>()
        })
        .sum();
    json!({
        "textures": zone.textures.len(),
        "texture_bytes": textures,
        "primitives": zone.primitives.len(),
        "primitive_bytes": primitives,
        "models": zone.models.len(),
        "model_primitive_bytes": models,
        "model_collision_bytes": model_collision,
        "objects": zone.objects.len(),
        "collision_bytes": zone.collision.capacity() * size_of::<[[f32; 3]; 3]>(),
        "regions_tree_bytes": zone.regions.tree_memory_bytes(),
        "regions_liquids_bytes": zone.regions.liquids_memory_bytes(),
        "regions_tree_handles": zone.regions.tree_handles(),
    })
}

/// The first `count` distinct race/gender character models.
fn character_models(count: usize) -> Vec<&'static str> {
    let mut names = Vec::new();
    for race in 1..=500 {
        for gender in 0..3 {
            if let Some(name) = eq_client_core::races::model(race, gender)
                && !names.contains(&name)
            {
                names.push(name);
                if names.len() >= count {
                    return names;
                }
            }
        }
    }
    names
}

/// Meets distinct character models one after another in the zone, keeping
/// each prepared model as `NearbyEntities` does for the zone visit. Reports
/// retained asset texture bytes, uploaded image bytes and RSS growth.
fn measure_character_models(
    source: &SceneSource<'_>,
    zone: &str,
    stores: &mut Stores,
    count: usize,
) -> Value {
    if count == 0 {
        return json!({ "requested": 0 });
    }
    let rss_before = mb(rss_bytes());
    let mut retained: Vec<PreparedCharacter> = Vec::new();
    let mut rows = Vec::new();
    let (mut loaded, mut failed) = (0_usize, 0_usize);
    let mut decoded_total = 0_usize;
    let mut compressed_total = 0_usize;
    let mut compressed_count = 0_usize;
    let mut bc_estimate_total = 0_usize;
    let mut gpu_total = 0_usize;
    for model in character_models(count) {
        let before_images = stores.image_data_bytes();
        let before_count = stores.images.iter().count();
        match source.character(zone, model) {
            Ok(asset) => {
                let stats = texture_stats(&asset.textures);
                let decoded = stats["decoded_bytes"].as_u64().unwrap_or(0) as usize;
                let compressed = stats["compressed_top_level_bytes"].as_u64().unwrap_or(0) as usize;
                let compressed_here = stats["compressed_textures"].as_u64().unwrap_or(0) as usize;
                let bc_estimate = stats["bc_mip_estimate_bytes"].as_u64().unwrap_or(0) as usize;
                let mut staged = stores.stage();
                let prepared = character::prepare(asset, &mut staged);
                let prepared_cpu = prepared.as_ref().map_or(0, PreparedCharacter::memory_bytes);
                stores.install(staged);
                let gpu_delta = stores.image_data_bytes().saturating_sub(before_images);
                let gpu_images = stores.images.iter().count().saturating_sub(before_count);
                decoded_total += decoded;
                compressed_total += compressed;
                compressed_count += compressed_here;
                bc_estimate_total += bc_estimate;
                gpu_total += gpu_delta;
                loaded += 1;
                rows.push(json!({
                    "model": model,
                    "textures": stats,
                    "prepared_cpu_bytes": prepared_cpu,
                    "gpu_image_count": gpu_images,
                    "gpu_image_bytes": gpu_delta,
                    "rss_mb": mb(rss_bytes()),
                }));
                if let Some(prepared) = prepared {
                    retained.push(prepared);
                } else {
                    failed += 1;
                }
            }
            Err(error) => {
                failed += 1;
                rows.push(json!({ "model": model, "error": error.to_string() }));
            }
        }
    }
    let retained_cpu: usize = retained.iter().map(PreparedCharacter::memory_bytes).sum();
    json!({
        "requested": count,
        "loaded": loaded,
        "failed": failed,
        "retained_models": retained.len(),
        "retained_cpu_bytes": retained_cpu,
        "decoded_total_bytes": decoded_total,
        "compressed_textures": compressed_count,
        "compressed_top_level_total_bytes": compressed_total,
        "bc_mip_estimate_total_bytes": bc_estimate_total,
        "gpu_image_bytes_total": gpu_total,
        "rss_before_mb": rss_before,
        "rss_after_mb": mb(rss_bytes()),
        "rss_growth_mb": mb(rss_bytes()) - rss_before,
        "models": rows,
    })
}

/// Samples installed item models, builds their textures and reports source
/// blocks, uploaded image bytes and the compressed-size estimate.
fn measure_item_models(directory: &Path, count: usize) -> Result<Value, Box<dyn Error>> {
    if count == 0 {
        return Ok(json!({ "requested": 0 }));
    }
    let mut library = ItemModels::open(directory)?;
    let mut names: Vec<String> = library.names().map(str::to_owned).collect();
    names.sort_unstable();
    let step = names.len().div_ceil(count).max(1);
    let mut stores = Stores::default();
    let mut handles = Vec::new();
    let mut rows = Vec::new();
    let (mut loaded, mut failed) = (0_usize, 0_usize);
    let (mut decoded_total, mut compressed_total, mut compressed_count) = (0, 0, 0);
    let (mut bc_estimate_total, mut gpu_total) = (0_usize, 0_usize);
    for name in names.iter().step_by(step).take(count) {
        let before_images = stores.image_data_bytes();
        let before_count = stores.images.iter().count();
        match library.model(name) {
            Ok(Some(mut model)) => {
                let stats = texture_stats(&model.textures);
                let decoded = stats["decoded_bytes"].as_u64().unwrap_or(0) as usize;
                let compressed = stats["compressed_top_level_bytes"].as_u64().unwrap_or(0) as usize;
                let compressed_here = stats["compressed_textures"].as_u64().unwrap_or(0) as usize;
                let bc_estimate = stats["bc_mip_estimate_bytes"].as_u64().unwrap_or(0) as usize;
                let built = gpu_assets::BuiltTextures::of(
                    std::mem::take(&mut model.textures),
                    "item texture",
                );
                let stored = built.store(&mut stores.images);
                handles.extend(stored);
                let gpu_delta = stores.image_data_bytes().saturating_sub(before_images);
                let gpu_images = stores.images.iter().count().saturating_sub(before_count);
                decoded_total += decoded;
                compressed_total += compressed;
                compressed_count += compressed_here;
                bc_estimate_total += bc_estimate;
                gpu_total += gpu_delta;
                loaded += 1;
                rows.push(json!({
                    "item": name,
                    "textures": stats,
                    "gpu_image_count": gpu_images,
                    "gpu_image_bytes": gpu_delta,
                }));
            }
            Ok(None) => failed += 1,
            Err(error) => {
                failed += 1;
                rows.push(json!({ "item": name, "error": error.to_string() }));
            }
        }
    }
    Ok(json!({
        "requested": count,
        "library_names": names.len(),
        "loaded": loaded,
        "failed": failed,
        "decoded_total_bytes": decoded_total,
        "compressed_textures": compressed_count,
        "compressed_top_level_total_bytes": compressed_total,
        "bc_mip_estimate_total_bytes": bc_estimate_total,
        "gpu_image_bytes_total": gpu_total,
        "kept_handles": handles.len(),
        "items": rows,
    }))
}

/// Runs one entry, returns its counts and leaves the assets installed in
/// `stores` so repeated changes reveal what those stores keep.
fn enter_zone(
    directory: &Path,
    zone: &str,
    stores: &mut Stores,
    models: usize,
    items: usize,
) -> Result<(Value, f64), Box<dyn Error>> {
    let archives = CharacterArchives::default();
    let source = SceneSource {
        texture_cache: None,
        read_ahead: None,
        directory,
        packs: &[],
        layout: eq_client_assets::ZoneLayout::default(),
        archives: &archives,
    };
    let asset = eq_client_assets::load_zone(directory, zone)?;
    let asset_sizes = zone_bytes(&asset);
    let character = source.character(zone, PLAYER)?;
    let height = character.height();
    let entry = Entry {
        zone: asset,
        character: Some(character),
        placed: Transform::IDENTITY,
        body: PlayerBody {
            feet_offset: 3.0,
            height,
            size: 6.0,
        },
        native_head: None,
        native_body: None,
        scale: 1.0,
        zone_scale: eq_client_assets::scale::ZoneScale::default(),
    };
    let preparing = Preparing {
        navmesh: true,
        titanium_swimming: true,
        terrain_only: false,
    };
    let (prepared_sizes, rss_loaded) = {
        let prepared = entry.prepare(preparing, stores.stage());
        let sizes = prepared.memory_bytes();
        let staged = prepared.staged;
        stores.install(staged);
        let mut world = World::new();
        prepared.scene.spawn(&mut world.commands());
        world.flush();
        (sizes, mb(rss_bytes()))
    };
    let character_models = measure_character_models(&source, zone, stores, models);
    let item_models = measure_item_models(directory, items)?;
    Ok((
        json!({
            "zone_asset": asset_sizes,
            "prepared_entry": prepared_sizes,
            "character_models": character_models,
            "item_models": item_models,
        }),
        rss_loaded,
    ))
}

fn main() -> Result<(), Box<dyn Error>> {
    let mut args = std::env::args().skip(1);
    let usage = "supply an EQ install directory, optional --changes/--models/--items N and zones";
    let directory = PathBuf::from(args.next().ok_or(usage)?);
    let mut changes = 1_usize;
    let mut models = 30_usize;
    let mut items = 30_usize;
    let mut zones = Vec::new();
    while let Some(arg) = args.next() {
        match arg.as_str() {
            "--changes" => changes = args.next().ok_or(usage)?.parse()?,
            "--models" => models = args.next().ok_or(usage)?.parse()?,
            "--items" => items = args.next().ok_or(usage)?.parse()?,
            _ => zones.push(arg),
        }
    }
    if zones.is_empty() {
        return Err(usage.into());
    }
    let mut world = World::new();
    world.insert_resource(CompressedImageFormatSupport(CompressedImageFormats::BC));
    world
        .run_system_once(gpu_assets::note_compressed_support)
        .map_err(|error| error.to_string())?;

    println!(
        "{}",
        json!({
            "readers": {
                "collision (PreparedEntry.collision -> Collision resource)": "movement sweeps/falls/ground, rays, doors, ZoneLiquids queries (crates/eq-client-movement, eq-client-render)",
                "bare (PreparedEntry.bare -> BareTerrain resource)": "PlayerCollision::view walk-through-objects passthrough (crates/eq-client-world/src/scene_collision.rs:56)",
                "terrain (PreparedEntry.terrain -> TerrainSurface resource)": "spell_effects level/points (crates/eq-client-render/src/spell_effects.rs:170,199; spell_effects/points.rs:17) and select preview",
                "cover (PreparedEntry.cover -> weather::Cover resource)": "rain/snow drop casts (crates/eq-client-world/src/weather.rs)",
                "navmesh input triangles": "consumed once by ZoneNavMesh::start; Source keeps its own Arc triangles + CollisionWorld for the zone visit (crates/eq-client-world/src/zone_navmesh.rs:70-79,251-271)",
                "scene CPU copies (SceneLights LitMesh/Worked, doors PickMesh/collision)": "lighting colours vertex colours on light changes (crates/eq-client-world/src/lighting.rs); door picking/aim_points (doors.rs)",
                "regions (OnlineState.regions, PreparedEntry.regions, ZoneLiquids bodies)": "liquid/zone-line/medium queries each movement step; script exit search clones; with Arc (PR #1780) clones share tree and differ only in liquids bytes",
                "process terrain index cache": "process-wide LazyLock TerrainCache in crates/eq-client-world/src/zone.rs:19-20, survives every zone leave (bound 24 / 256 MiB)",
                "character asset textures (PreparedCharacter.asset.textures, read after upload)": "graphics pack Apply: CharacterSources::capture retains Arc<CharacterAsset> from AnimatedCharacter/Model/NearbyEntities, read() calls reload_model and BuiltTextures::of(asset.textures.clone()) (crates/eq-client-world/src/character/graphics.rs:37-127,118; crates/eq-client-render/src/options_windows/pack_refresh.rs:53-60,83,136-147); pack-error retry/fallback via has_model_overlay/pack_only/reload_model (crates/eq-client-assets/src/characters/visual.rs:127-150; world/character/graphics.rs:86-91); worn gear outfit_texture retries a pack error with installed material (assets/characters/model.rs:697-712; render/outfit.rs:60-85) and tints reuse material handles (render/outfit.rs:94-118); creation/luclin dress_materials, beard/eye layers, eyes and hair attachments clone/retint decoded pixels (assets/characters/appearance.rs:137,180,249-263,356,467-495; model.rs:352-377); creation preview retains PreparedCharacter (render/creation_preview.rs:92-100)",
                "item model textures (read after upload)": "item_models::Decoded::of takes ItemModel.textures when building a shape (crates/eq-client-world/src/item_models.rs:111-115); ItemLibrary::reload_graphics on Apply (item_models.rs:198-218; render/options_windows/pack_refresh.rs:134-136); skeletal actor items retain their CharacterAsset textures beside the shape (assets/items/actor.rs:108-116; world/item_models.rs:71-76,380-393)",
            },
            "event": "readers"
        })
    );

    let mut stores = Stores::default();
    for change in 1..=changes {
        for zone in &zones {
            let rss_before = mb(rss_bytes());
            let (sizes, rss_loaded) = enter_zone(&directory, zone, &mut stores, models, items)?;
            let rss_left = mb(rss_bytes());
            let (cached_meshes, cached_bytes) = eq_client_world::zone::retained_terrain_index();
            println!(
                "{}",
                json!({
                    "event": "zone",
                    "change": change,
                    "zone": zone,
                    "rss_before_mb": rss_before,
                    "rss_loaded_mb": rss_loaded,
                    "rss_after_leave_mb": rss_left,
                    "rss_delta_during_mb": rss_loaded - rss_before,
                    "rss_retained_after_leave_mb": rss_left - rss_before,
                    "terrain_index_meshes": cached_meshes,
                    "terrain_index_bytes": cached_bytes,
                    "stores": stores.memory_bytes(),
                    "sizes": sizes,
                })
            );
        }
    }
    Ok(())
}
