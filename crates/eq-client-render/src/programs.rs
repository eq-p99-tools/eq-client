//! Prepare the screenshot display copy and check login scene readiness in the render world.
//! Pipeline compilation and uploads can finish on different frames.
mod arrival;
pub(crate) use arrival::Arrival;

use bevy::platform::time::Instant;
use bevy::{
    pbr::{PreparedMaterial, RenderMaterialInstances},
    prelude::*,
    render::{
        Extract, ExtractSchedule, Render, RenderApp, RenderSystems,
        erased_render_asset::ErasedRenderAssets,
        mesh::RenderMesh,
        render_asset::RenderAssets,
        render_phase::ViewSortedRenderPhases,
        render_resource::{PipelineCache, SpecializedRenderPipelines},
        renderer::RenderQueue,
        sync_world::MainEntity,
        texture::GpuImage,
        view::{
            ExtractedView, ExtractedWindow, ViewTarget, screenshot::ScreenshotToScreenPipeline,
        },
    },
    ui_render::{UiBatch, UiViewTarget, clear_batches, render_pass::TransparentUi},
};
use std::sync::{Arc, Mutex};
use std::time::Duration;

/// A stalled frame should not spend the whole opening while the window
/// is still dark. Count at most 50 ms between completed painting frames.
#[derive(Default)]
struct PaintedFrames {
    previous: Option<Instant>,
    elapsed: Duration,
}

/// Each new painting owns its own receipt. A late GPU callback from an
/// earlier visit can only reach that visit's clock, and holds no images.
#[derive(Component, Clone)]
pub(crate) struct Painting {
    layers: [AssetId<Image>; 2],
    frames: Arc<Mutex<PaintedFrames>>,
}

impl Painting {
    pub(crate) fn new(layers: [AssetId<Image>; 2]) -> Self {
        Self {
            layers,
            frames: default(),
        }
    }

    pub(crate) fn complete(&self, at: Instant) {
        let mut frames = self
            .frames
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        if let Some(previous) = frames.previous {
            let Some(gap) = at.checked_duration_since(previous) else {
                return;
            };
            frames.elapsed += gap.min(Duration::from_millis(50));
        }
        frames.previous = Some(at);
    }

    #[cfg(windows)]
    pub(crate) fn restart(&mut self) {
        self.frames = default();
    }

    pub(crate) fn displayed(&self) -> Option<Duration> {
        let frames = self
            .frames
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        frames.previous.map(|_| frames.elapsed)
    }

    fn both<'a>(&self, batches: impl Iterator<Item = (&'a UiBatch, bool)>) -> bool {
        let mut seen = [false; 2];
        for (batch, compiled) in batches {
            if compiled && !batch.range.is_empty() {
                for (found, layer) in seen.iter_mut().zip(self.layers) {
                    *found |= batch.image == layer;
                }
            }
        }
        seen == [true, true]
    }
}

#[derive(Default, Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct Missing {
    pub(crate) programs: usize,
    pub(crate) meshes: usize,
    pub(crate) materials: usize,
    pub(crate) pictures: usize,
}

impl Missing {
    pub(crate) const fn total(self) -> usize {
        self.programs + self.meshes + self.materials + self.pictures
    }
}

/// Publish the four counts together, once per completed render frame.
#[derive(Resource, Clone, Default)]
pub(crate) struct Programs(Arc<Mutex<Missing>>);

impl Programs {
    pub(crate) fn missing(&self) -> Missing {
        *self
            .0
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
    }

    fn publish(&self, missing: Missing) {
        *self
            .0
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner) = missing;
    }

    #[cfg(test)]
    pub(crate) fn set(&self, waiting: usize) {
        self.publish(Missing {
            programs: waiting,
            ..default()
        });
    }
}

#[derive(Resource, Default)]
struct Picture {
    painting: Option<Painting>,
    watching: bool,
    parts: Vec<(MainEntity, AssetId<Mesh>)>,
    textures: Vec<AssetId<Image>>,
}

type Parts<'w, 's> = Query<
    'w,
    's,
    (
        Entity,
        &'static ViewVisibility,
        &'static Mesh3d,
        Option<&'static MeshMaterial3d<StandardMaterial>>,
    ),
>;

fn collect(
    scene: Extract<Option<Res<crate::login_scene::LoginScene>>>,
    #[cfg(windows)] first: Extract<Option<Res<crate::first_paint::Cover>>>,
    parts: Extract<Parts>,
    cover: Extract<Query<(&crate::login_scene::OpeningCover, &Painting)>>,
    materials: Extract<Res<Assets<StandardMaterial>>>,
    mut picture: ResMut<Picture>,
) {
    #[cfg(windows)]
    if let Some(opening) = first.as_ref() {
        opening.after_window_changes();
    }
    picture.painting = cover.iter().find_map(|(place, art)| {
        #[cfg(windows)]
        if first.is_some() {
            return Some(art.clone());
        }
        (*place == crate::login_scene::OpeningCover::Centre
            && scene.as_ref().is_some_and(|scene| !scene.held()))
        .then(|| art.clone())
    });
    picture.watching = scene.as_ref().is_some_and(|scene| scene.monitoring());
    picture.parts.clear();
    picture.textures.clear();
    if !picture.watching {
        return;
    }
    for (entity, visible, mesh, material) in &parts {
        if !visible.get() {
            continue;
        }
        picture.parts.push((entity.into(), mesh.id()));
        if let Some(material) = material.and_then(|handle| materials.get(handle.id())) {
            picture.textures.extend(
                [
                    &material.base_color_texture,
                    &material.emissive_texture,
                    &material.normal_map_texture,
                    &material.metallic_roughness_texture,
                    &material.occlusion_texture,
                ]
                .into_iter()
                .flatten()
                .map(Handle::id),
            );
        }
    }
}

fn count(
    picture: Res<Picture>,
    cache: Res<PipelineCache>,
    meshes: Res<RenderAssets<RenderMesh>>,
    instances: Res<RenderMaterialInstances>,
    materials: Res<ErasedRenderAssets<PreparedMaterial>>,
    textures: Res<RenderAssets<GpuImage>>,
    programs: Res<Programs>,
) {
    if !picture.watching {
        return;
    }
    let mut missing = Missing {
        programs: cache.waiting_pipelines().count(),
        // An empty extraction is not evidence that a scene has drawn.
        meshes: usize::from(picture.parts.is_empty()),
        pictures: picture
            .textures
            .iter()
            .filter(|id| textures.get(**id).is_none())
            .count(),
        ..default()
    };
    for (entity, mesh) in &picture.parts {
        missing.meshes += usize::from(meshes.get(*mesh).is_none());
        let prepared = instances
            .instances
            .get(entity)
            .and_then(|instance| materials.get(instance.asset_id));
        missing.materials += usize::from(prepared.is_none());
    }
    programs.publish(missing);
}

/// After Bevy submits and presents, check both textured UI batches in
/// the same view before Bevy clears them. GPU completion is the closest
/// signal we have to display; the desktop compositor is outside the client.
fn painting(
    picture: Res<Picture>,
    views: Query<(&ExtractedView, &UiViewTarget)>,
    targets: Query<&ViewTarget>,
    phases: Res<ViewSortedRenderPhases<TransparentUi>>,
    batches: Query<&UiBatch>,
    cache: Res<PipelineCache>,
    queue: Res<RenderQueue>,
) {
    let Some(art) = &picture.painting else { return };
    for (view, target) in &views {
        if !targets.get(target.0).is_ok_and(ViewTarget::needs_present) {
            continue;
        }
        let Some(phase) = phases.get(&view.retained_view_entity) else {
            continue;
        };
        if art.both(phase.items.values().filter_map(|item| {
            let batch = batches.get(item.entity.0).ok()?;
            Some((batch, cache.get_render_pipeline(item.pipeline).is_some()))
        })) {
            let art = art.clone();
            queue.on_submitted_work_done(move || art.complete(Instant::now()));
            break;
        }
    }
}

/// Bevy 0.20 prepares a capture in a separate texture. Its `render_screenshot`
/// copies that texture back to the window only if the pipeline is ready.
/// Ask the same cache for the window's view format as soon as it exists.
/// The cache reuses the entry on later frames and on the first capture.
fn prepare_screen_copy(
    windows: Query<&ExtractedWindow>,
    pipeline: Res<ScreenshotToScreenPipeline>,
    cache: Res<PipelineCache>,
    mut copies: ResMut<SpecializedRenderPipelines<ScreenshotToScreenPipeline>>,
) {
    for window in &windows {
        if let Some(format) = window.swap_chain_texture_view_format {
            copies.specialize(&cache, &pipeline, format);
        }
    }
}

pub(crate) fn install(app: &mut App) {
    let programs = Programs::default();
    if let Some(render_app) = app.get_sub_app_mut(RenderApp) {
        arrival::install(render_app);
        render_app
            .insert_resource(programs.clone())
            .init_resource::<Picture>()
            .add_systems(ExtractSchedule, collect)
            .add_systems(Render, prepare_screen_copy.in_set(RenderSystems::Queue))
            .add_systems(
                Render,
                (count, painting.before(clear_batches)).in_set(RenderSystems::Cleanup),
            );
        app.insert_resource(programs);
    }
}

#[test]
fn a_painting_needs_both_drawable_batches_and_its_own_completed_frame() {
    let mut images = Assets::<Image>::default();
    let [sky, logo, other] = std::array::from_fn(|_| UiBatch {
        image: images.add(Image::default()).id(),
        range: 0..6,
    });
    let art = Painting::new([sky.image, logo.image]);
    let blank = UiBatch {
        image: logo.image,
        range: 0..0,
    };
    for pair in [
        [(&sky, true), (&sky, true)],
        [(&other, true), (&logo, true)],
        [(&sky, true), (&blank, true)],
        [(&sky, true), (&logo, false)],
        [(&sky, false), (&logo, true)],
    ] {
        assert!(!art.both(pair.into_iter()));
    }
    assert!(art.both([(&other, true), (&logo, true), (&sky, true)].into_iter()));
    let now = Time::<Real>::default().startup();
    let later = now + std::time::Duration::from_secs(2);
    let next = Painting::new(art.layers);
    assert_eq!(art.displayed(), None);
    art.clone().complete(now);
    assert_eq!(art.displayed(), Some(Duration::ZERO));
    art.complete(later);
    art.complete(now);
    art.complete(later);
    art.complete(later + Duration::from_millis(16));
    assert_eq!(art.displayed(), Some(Duration::from_millis(66)));
    assert_eq!(next.displayed(), None);
}
