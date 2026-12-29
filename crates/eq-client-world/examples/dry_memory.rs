//! Measures the zone-entry copies named in the DRY memory audit (`eq-phx5`,
//! findings 2, 3 and 4) for a local installation, plus resident memory
//! before and after each entry and over repeated zone changes.
//!
//! Run only when Shiori is free of live testing:
//!
//! ```text
//! cargo run --release -p eq-client-world --example dry_memory -- \
//!     <installation> [--changes N] <zone>...
//! ```
//!
//! Output is one JSON line per entry and a final `readers` map naming what
//! reads each retained copy after loading. Bytes are counted from capacities
//! and Parry's triangle-mesh accounting; resident memory is this process's
//! working set from `sysinfo`.

use bevy::{
    ecs::system::RunSystemOnce,
    image::{CompressedImageFormatSupport, CompressedImageFormats},
    mesh::skinning::SkinnedMeshInverseBindposes,
    prelude::*,
};
use eq_client_assets::{ZoneAsset, ZonePrimitive, characters::CharacterArchives};
use eq_client_movement::PlayerBody;
use eq_client_world::{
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

    fn memory_bytes(&self) -> Value {
        let image_count = self.images.iter().count();
        let image_data: usize = self
            .images
            .iter()
            .map(|(_, image)| image.data.as_ref().map_or(0, Vec::capacity))
            .sum();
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

/// Runs one entry, returns its counts and leaves the assets installed in
/// `stores` so repeated changes reveal what those stores keep.
fn enter_zone(
    directory: &Path,
    zone: &str,
    stores: &mut Stores,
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
    let prepared = entry.prepare(preparing, stores.stage());
    let prepared_sizes = prepared.memory_bytes();
    let staged = prepared.staged;
    stores.install(staged);
    let mut world = World::new();
    prepared.scene.spawn(&mut world.commands());
    world.flush();
    let rss_loaded = mb(rss_bytes());
    Ok((
        json!({
            "zone_asset": asset_sizes,
            "prepared_entry": prepared_sizes,
        }),
        rss_loaded,
    ))
}

fn main() -> Result<(), Box<dyn Error>> {
    let mut args = std::env::args().skip(1);
    let usage = "supply an EQ install directory, optional --changes N and zones";
    let directory = PathBuf::from(args.next().ok_or(usage)?);
    let mut changes = 1_usize;
    let mut zones = Vec::new();
    while let Some(arg) = args.next() {
        if arg == "--changes" {
            changes = args.next().ok_or(usage)?.parse()?;
        } else {
            zones.push(arg);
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
            },
            "event": "readers"
        })
    );

    let mut stores = Stores::default();
    for change in 1..=changes {
        for zone in &zones {
            let rss_before = mb(rss_bytes());
            let (sizes, rss_loaded) = enter_zone(&directory, zone, &mut stores)?;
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
