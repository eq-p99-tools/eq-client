//! One immutable zone and one model-loading queue for every distinct scene.
//! Actor incarnations, dynamic obstacle transforms and route progress remain local.
#[cfg(test)]
#[path = "cache_tests.rs"]
pub(in crate::host) mod tests;
use eq_client_assets::{
    body::DefinitionRadius,
    characters::{CharacterArchives, load_installed_character},
    regions::ZoneRegions,
    scale::ZoneScale,
    ui::{Detected, InstalledClient},
};
use eq_client_core::{
    file_names::default_settings_directory,
    movement::{
        CollisionWorld,
        navmesh::{Settings, SizedMeshes, cache},
    },
    world::ClientWorld,
};
use eq_client_movement::{
    clearance,
    zone::{build_collision, collision_triangles},
};
use std::{
    collections::BTreeMap,
    path::{Path, PathBuf},
    sync::{
        Arc, Mutex, OnceLock,
        atomic::AtomicBool,
        mpsc::{Receiver, SyncSender, sync_channel},
    },
    thread,
};

type Triangles = Vec<[[f32; 3]; 3]>;
type Definition = Arc<OnceLock<Option<DefinitionRadius>>>;
type Models = BTreeMap<&'static str, Definition>;
type ModelRequest = (&'static str, Definition);

pub(super) struct ZoneAssets {
    pub(super) client: InstalledClient,
    pub(super) collision: CollisionWorld,
    pub(super) regions: ZoneRegions,
    pub(super) models: BTreeMap<String, Triangles>,
    pub(super) settings: Settings,
    pub(super) meshes: OnceLock<Option<SizedMeshes>>,
    pub(super) parameters: String,
    requests: SyncSender<ModelRequest>,
    definitions: Mutex<Models>,
}

pub(super) enum Model {
    Pending,
    Missing,
    Ready(DefinitionRadius),
}

impl ZoneAssets {
    pub(super) fn definition(&self, key: &'static str) -> Option<DefinitionRadius> {
        match self.resolve(key) {
            Model::Ready(radius) => Some(radius),
            Model::Pending | Model::Missing => None,
        }
    }

    pub(super) fn resolve(&self, key: &'static str) -> Model {
        let mut models = eq_client_core::locks::lock(&self.definitions);
        if let Some(value) = models.get(key) {
            return match value.get() {
                None => Model::Pending,
                Some(None) => Model::Missing,
                Some(Some(radius)) => Model::Ready(*radius),
            };
        }
        let value = Arc::new(OnceLock::new());
        match self.requests.try_send((key, value.clone())) {
            Ok(()) => {
                models.insert(key, value);
            }
            Err(std::sync::mpsc::TrySendError::Full(_)) => {}
            Err(std::sync::mpsc::TrySendError::Disconnected(_)) => return Model::Missing,
        }
        Model::Pending
    }
}
type Scene = Arc<OnceLock<Option<Arc<ZoneAssets>>>>;

/// Shared by all sessions using this installation. Only the loading worker
/// reads archives. A second entrant joins the same pending load.
pub(crate) struct ZoneCache {
    pub(in crate::host) spells: crate::host::spells::Spells,
    path: PathBuf,
    zones: BTreeMap<(String, bool), Scene>,
}

impl ZoneCache {
    pub(crate) fn new(path: PathBuf) -> Self {
        Self {
            spells: crate::host::spells::Spells::read(&path),
            path,
            zones: BTreeMap::new(),
        }
    }

    pub(super) fn get(&mut self, world: &ClientWorld) -> Option<Arc<ZoneAssets>> {
        let key = (
            world.zone().to_ascii_lowercase(),
            world.classic_model_scale_flag()? != 0,
        );
        if key.0.is_empty() || !world.in_world() {
            return None;
        }
        self.scene(key).get()?.clone()
    }

    // The destination's scale flag first arrives during zone-in. Prepare
    // both possibilities before login, sharing equal clearance profiles.
    pub(crate) fn prepare_escape(&mut self, zone: &str) -> Result<(), &'static str> {
        let zone = zone.to_ascii_lowercase();
        let normal = self.scene((zone.clone(), false)).clone();
        let assets = ready(&normal)?;
        let reduced = clearance::settings(
            assets.client,
            ZoneScale {
                classic_reduced: true,
            },
        );
        if reduced.room.map(f32::to_bits) == assets.settings.room.map(f32::to_bits) {
            self.zones.insert((zone, true), normal);
        } else {
            ready(self.scene((zone, true)))?;
        }
        Ok(())
    }

    fn scene(&mut self, key: (String, bool)) -> &Scene {
        self.zones.entry(key.clone()).or_insert_with(|| {
            let done = Arc::new(OnceLock::new());
            let result = done.clone();
            let path = self.path.clone();
            let started = thread::Builder::new()
                .name("agent-zone".into())
                .spawn(move || {
                    let Ok(Some((assets, rx))) =
                        std::panic::catch_unwind(|| load(&path, &key.0, key.1))
                    else {
                        eprintln!("navmesh failed (zone assets unavailable)");
                        let _ = result.set(None);
                        return;
                    };
                    let _ = result.set(Some(assets));
                    drop(result);
                    let archives = CharacterArchives::default();
                    while let Ok((name, out)) = rx.recv() {
                        let radius = load_installed_character(&path, &key.0, name, &archives)
                            .ok()
                            .and_then(|model| model.collision_definition());
                        let _ = out.set(radius);
                    }
                });
            if started.is_err() {
                eprintln!("navmesh failed (could not start zone worker)");
                let _ = done.set(None);
            }
            done
        })
    }
}

fn ready(scene: &Scene) -> Result<&ZoneAssets, &'static str> {
    let assets = scene
        .wait()
        .as_ref()
        .ok_or("escape zone assets unavailable")?;
    assets
        .meshes
        .wait()
        .as_ref()
        .ok_or("escape zone navigation unavailable")?;
    Ok(assets)
}

fn load(
    path: &Path,
    zone: &str,
    classic_reduced: bool,
) -> Option<(Arc<ZoneAssets>, Receiver<ModelRequest>)> {
    let Detected::Clear(client) = InstalledClient::detect(path) else {
        return None;
    };
    let asset = eq_client_assets::load_zone_collision(path, zone).ok()?;
    let collision = build_collision(&asset)?;
    let triangles = collision_triangles(&asset);
    let parameters = std::fs::read_to_string(path.join("Resources").join("moddat.ini")).ok()?;
    let settings = clearance::settings(client, ZoneScale { classic_reduced });
    let models = asset
        .models
        .into_iter()
        .map(|m| {
            let mut faces = m.collision;
            faces.extend(m.no_hit_collision);
            (eq_client_assets::model_key(&m.name), faces)
        })
        .collect();
    let (requests, rx) = sync_channel::<ModelRequest>(128);
    let assets = Arc::new(ZoneAssets {
        client,
        collision,
        models,
        regions: asset.regions,
        settings,
        meshes: OnceLock::new(),
        parameters,
        requests,
        definitions: Mutex::default(),
    });
    // Navigation may outlive a character's stay. Mesh construction never
    // holds a simulation lock or delays the first model request.
    let building = assets.clone();
    let name = eq_client_assets::ZoneLayout::default().map_name(zone);
    let started = thread::Builder::new()
        .name("agent-nav".into())
        .spawn(move || {
            let directory = default_settings_directory();
            let loaded = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                load_mesh(directory.as_deref(), &name, &triangles, &building)
            }))
            .unwrap_or(Err("worker panicked"));
            match loaded {
                Ok(source) => eprintln!("navmesh ready for {name} ({source})"),
                Err(reason) => {
                    let _ = building.meshes.set(None);
                    eprintln!("navmesh failed for {name} ({reason})");
                }
            }
        });
    if started.is_err() {
        let _ = assets.meshes.set(None);
        eprintln!("navmesh failed for {zone} (could not start worker)");
    }
    Some((assets, rx))
}

fn load_mesh(
    directory: Option<&Path>,
    name: &str,
    triangles: &[[[f32; 3]; 3]],
    assets: &ZoneAssets,
) -> Result<&'static str, &'static str> {
    let loaded = cache::load_or_build(
        directory,
        name,
        triangles,
        Some(&assets.collision),
        &assets.settings,
        2,
        &AtomicBool::new(false),
    )
    .ok_or("build failed or was cancelled")?;
    if loaded.mesh.polygon_count() == 0 {
        return Err("no walkable polygons");
    }
    let source = match loaded.source {
        cache::Source::Cache => "cache",
        cache::Source::Built(_) if loaded.cached.is_ok() => "built and cached",
        cache::Source::Built(_) => "built, cache unavailable",
    };
    assets
        .meshes
        .set(Some(loaded.mesh.split(assets.settings.sizes)))
        .map_err(|_| "mesh already loaded")?;
    Ok(source)
}
