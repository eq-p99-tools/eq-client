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
        atomic::{AtomicBool, Ordering},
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
    cancel_mesh: Arc<AtomicBool>,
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

/// The cache owns the build. The builder itself holds the assets and
/// therefore cannot use their last reference as the cancellation signal.
/// Both escape scales can share this cell. If eviction beats publication,
/// the loader drops the last cell reference as soon as it publishes.
struct Resident(Arc<ZoneAssets>);

impl Drop for Resident {
    fn drop(&mut self) {
        self.0.cancel_mesh.store(true, Ordering::Relaxed);
    }
}

type Scene = Arc<OnceLock<Option<Resident>>>;
type Loader = fn(&Path, &str, bool) -> Option<(Arc<ZoneAssets>, Receiver<ModelRequest>)>;
const KEEP_UNUSED: usize = 2;
const RETIRING_WORKERS: usize = 2;

/// Shared by all sessions using this installation. Only the loading worker
/// reads archives. A second entrant joins the same pending load.
pub(crate) struct ZoneCache {
    pub(in crate::host) spells: crate::host::spells::Spells,
    path: PathBuf,
    zones: BTreeMap<(String, bool), Scene>,
    escape: Option<String>,
    unused: Vec<String>,
    workers: Vec<thread::JoinHandle<()>>,
    loader: Loader,
}

impl ZoneCache {
    pub(crate) fn new(path: PathBuf) -> Self {
        Self {
            spells: crate::host::spells::Spells::read(&path),
            path,
            zones: BTreeMap::new(),
            escape: None,
            unused: Vec::new(),
            workers: Vec::new(),
            loader: load,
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
        // A mesh in progress holds the model sender, so its zone worker
        // stays alive too. Retry on the next frame if old loads are draining.
        if !self.zones.contains_key(&key) {
            self.workers.retain(|worker| !worker.is_finished());
            if self.workers.len() >= self.zones.len() + RETIRING_WORKERS {
                return None;
            }
        }
        Some(self.scene(key).get()?.as_ref()?.0.clone())
    }

    // All slots have advanced. Keep both scales until the arrival header
    // tells us which one applies. A refused transfer still needs its origin.
    pub(crate) fn finish_frame(&mut self, sessions: &[crate::session::Session]) {
        let needed = |name: &str| {
            self.escape.as_deref() == Some(name)
                || sessions.iter().any(|session| {
                    let host = &session.host;
                    let world = &host.world;
                    world.zone().eq_ignore_ascii_case(name)
                        || host
                            .bind_zone
                            .is_some_and(|bind| bind.eq_ignore_ascii_case(name))
                        || world
                            .pending_transfer()
                            .and_then(|offer| {
                                eq_client_core::zones::short_name(u32::from(offer.zone_id))
                            })
                            .is_some_and(|next| next.eq_ignore_ascii_case(name))
                })
        };
        self.unused.retain(|name| !needed(name));
        for (name, _) in self.zones.keys() {
            if !self.unused.contains(name) && !needed(name) {
                self.unused.push(name.clone());
            }
        }
        // The last scene cancels its mesh. Dropping the last asset
        // reference then closes the model queue. Never join here.
        let excess = self.unused.len().saturating_sub(KEEP_UNUSED);
        if excess > 0 {
            self.zones
                .retain(|(name, _), _| !self.unused[..excess].contains(name));
            self.unused.drain(..excess);
        }
    }

    // The destination's scale flag first arrives during zone-in. Prepare
    // both possibilities before login, sharing equal clearance profiles.
    pub(crate) fn prepare_escape(&mut self, zone: &str) -> Result<(), &'static str> {
        let zone = zone.to_ascii_lowercase();
        self.escape = Some(zone.clone());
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
            let loader = self.loader;
            let done = Arc::new(OnceLock::new());
            let result = done.clone();
            let path = self.path.clone();
            let started = thread::Builder::new()
                .name("agent-zone".into())
                .spawn(move || {
                    let Ok(Some((assets, rx))) =
                        std::panic::catch_unwind(|| loader(&path, &key.0, key.1))
                    else {
                        eprintln!("navmesh failed (zone assets unavailable)");
                        let _ = result.set(None);
                        return;
                    };
                    let _ = result.set(Some(Resident(assets)));
                    drop(result);
                    let archives = CharacterArchives::default();
                    while let Ok((name, out)) = rx.recv() {
                        let radius = load_installed_character(&path, &key.0, name, &archives)
                            .ok()
                            .and_then(|model| model.collision_definition());
                        let _ = out.set(radius);
                    }
                });
            if let Ok(worker) = started {
                self.workers.push(worker);
            } else {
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
        .map(|resident| resident.0.as_ref())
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
        cancel_mesh: Arc::default(),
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
                Err(_) if building.cancel_mesh.load(Ordering::Relaxed) => {}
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
        &assets.cancel_mesh,
    )
    .ok_or("build failed or was cancelled")?;
    // A complete cache hit can win the race with eviction. Do not
    // spend more time splitting a mesh no resident will use.
    if assets.cancel_mesh.load(Ordering::Relaxed) {
        return Err("zone released");
    }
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
