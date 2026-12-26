//! Check the login scene against the render world that actually drew it.
//! Pipeline compilation and uploads can finish on different frames.
mod arrival;
pub(crate) use arrival::Arrival;

use bevy::{
    pbr::{PreparedMaterial, RenderMaterialInstances},
    prelude::*,
    render::{
        Extract, ExtractSchedule, Render, RenderApp, RenderSystems,
        erased_render_asset::ErasedRenderAssets, mesh::RenderMesh, render_asset::RenderAssets,
        render_resource::PipelineCache, sync_world::MainEntity, texture::GpuImage,
    },
};
use std::sync::{Arc, Mutex};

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
    parts: Extract<Parts>,
    materials: Extract<Res<Assets<StandardMaterial>>>,
    mut picture: ResMut<Picture>,
) {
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

pub(crate) fn install(app: &mut App) {
    let programs = Programs::default();
    app.insert_resource(programs.clone());
    if let Some(render_app) = app.get_sub_app_mut(RenderApp) {
        arrival::install(render_app);
        render_app
            .insert_resource(programs)
            .init_resource::<Picture>()
            .add_systems(ExtractSchedule, collect)
            .add_systems(Render, count.in_set(RenderSystems::Cleanup));
    }
}
