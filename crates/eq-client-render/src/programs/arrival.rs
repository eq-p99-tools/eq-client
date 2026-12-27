//! One render receipt per installed online zone.
use bevy::{
    camera::{
        primitives::{Aabb, Sphere},
        visibility::VisibleEntities,
    },
    pbr::SpecializedMaterialPipelineCache,
    prelude::*,
    render::{
        Extract, ExtractSchedule, Render, RenderSystems,
        render_resource::PipelineCache,
        sync_world::MainEntity,
        view::{ExtractedView, RetainedViewEntity},
    },
};
use eq_client_world::static_scene::Scenery;
use std::any::TypeId;
use std::sync::{
    Arc,
    atomic::{AtomicUsize, Ordering},
};

/// Lives on the player for this scene only. A late render from a previous
/// visit cannot signal the next one, even when returning to the same zone.
#[derive(Component, Clone)]
pub(crate) struct Arrival(Arc<AtomicUsize>);

// No render measurement yet. Zero means every nearby mesh was ready.
impl Default for Arrival {
    fn default() -> Self {
        Self(Arc::new(AtomicUsize::new(usize::MAX)))
    }
}

impl Arrival {
    pub(crate) fn ready(&self) -> bool {
        self.remaining() == Some(0)
    }

    pub(crate) fn remaining(&self) -> Option<usize> {
        let count = self.0.load(Ordering::Relaxed);
        (count != usize::MAX).then_some(count)
    }

    pub(crate) fn pending(&self, count: usize) {
        // A frame already in flight cannot withdraw a completed receipt.
        let _ = self
            .0
            .try_update(Ordering::Relaxed, Ordering::Relaxed, |old| {
                (old != 0).then_some(count)
            });
    }

    pub(crate) fn complete(&self) {
        self.0.store(0, Ordering::Relaxed);
    }
}

// Limit the cover to the player's immediate surroundings. A distant
// hillside or a program compiling for another view need not delay play.
const AROUND_PLAYER: f32 = 128.0;

#[derive(Default, Resource)]
struct Frame {
    watching: Option<(Arrival, RetainedViewEntity)>,
    parts: Vec<MainEntity>,
}

type Cameras<'w, 's> =
    Query<'w, 's, (Entity, &'static Camera, &'static VisibleEntities), With<crate::OrbitCamera>>;
type Parts<'w, 's> =
    Query<'w, 's, (&'static GlobalTransform, Option<&'static Aabb>), With<Scenery>>;

/// Terrain and batched objects can stand at the origin regardless of
/// where their vertices are. Test the transformed bounds, keeping any
/// visible part whose bounds are still unknown.
fn nearby(player: Vec3, transform: &GlobalTransform, bounds: Option<&Aabb>) -> bool {
    let area = Sphere {
        center: player.into(),
        radius: AROUND_PLAYER,
    };
    bounds.is_none_or(|bounds| area.intersects_obb(bounds, &transform.affine()))
}

fn collect(
    loading: Extract<Option<Res<crate::loading::Loading>>>,
    players: Extract<Query<(&Arrival, &GlobalTransform)>>,
    cameras: Extract<Cameras>,
    parts: Extract<Parts>,
    mut frame: ResMut<Frame>,
) {
    frame.watching = None;
    frame.parts.clear();
    if !loading.as_ref().is_some_and(|loading| loading.covered()) {
        return;
    }
    let Ok((receipt, player)) = players.single() else {
        return;
    };
    if receipt.ready() {
        return;
    }
    let Ok((view, camera, visible)) = cameras.single() else {
        return;
    };
    if !camera.is_active {
        return;
    }
    frame.watching = Some((
        receipt.clone(),
        RetainedViewEntity::new(view.into(), None, 0),
    ));
    for &entity in visible.iter(TypeId::of::<Mesh3d>()) {
        if let Ok((transform, bounds)) = parts.get(entity)
            && nearby(player.translation(), transform, bounds)
        {
            frame.parts.push(entity.into());
        }
    }
}

/// A mesh in this view gets its material pipeline ID only after Bevy
/// can prepare its mesh and material. Compilation can finish later.
/// Check those same IDs after rendering, including for custom materials.
fn finish(
    frame: Res<Frame>,
    views: Query<&ExtractedView>,
    materials: Res<SpecializedMaterialPipelineCache>,
    cache: Res<PipelineCache>,
) {
    let Some((receipt, view)) = &frame.watching else {
        return;
    };
    if !views.iter().any(|v| v.retained_view_entity == *view) {
        return;
    }
    let programs = materials.get(view);
    let pending = frame
        .parts
        .iter()
        .filter(|part| {
            programs
                .and_then(|programs| programs.get(*part))
                .and_then(|id| cache.get_render_pipeline(*id))
                .is_none()
        })
        .count();
    if pending == 0 {
        debug!(parts = frame.parts.len(), "Nearby scenery ready");
        receipt.complete();
    } else {
        receipt.pending(pending);
    }
}

pub(super) fn install(app: &mut SubApp) {
    app.init_resource::<Frame>()
        .add_systems(ExtractSchedule, collect)
        .add_systems(Render, finish.in_set(RenderSystems::Cleanup));
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn extraction_tracks_only_visible_nearby_scenery_in_the_playing_view_until_ready() {
        use bevy::{ecs::system::RunSystemOnce, render::MainWorld};
        let mut main = MainWorld::default();
        main.insert_resource(crate::loading::Loading::covering_for_tests());
        let receipt = Arrival::default();
        main.spawn((receipt.clone(), GlobalTransform::IDENTITY));
        let ground = main.spawn((Scenery, GlobalTransform::IDENTITY)).id();
        let tree = main
            .spawn((
                Scenery,
                GlobalTransform::from_translation(Vec3::X * 40.0),
                Aabb::from_min_max(-Vec3::ONE, Vec3::ONE),
            ))
            .id();
        let distant = main
            .spawn((
                Scenery,
                GlobalTransform::from_translation(Vec3::X * 800.0),
                Aabb::from_min_max(-Vec3::ONE, Vec3::ONE),
            ))
            .id();
        let actor = main.spawn(GlobalTransform::IDENTITY).id();
        let hidden = main.spawn((Scenery, GlobalTransform::IDENTITY)).id();
        let mut visible = VisibleEntities::default();
        visible
            .get_mut(TypeId::of::<Mesh3d>())
            .extend([ground, tree, distant, actor]);
        let mut other = VisibleEntities::default();
        other.get_mut(TypeId::of::<Mesh3d>()).push(hidden);
        main.spawn((Camera::default(), other));
        let camera = main
            .spawn((
                Camera::default(),
                visible,
                crate::OrbitCamera {
                    focus: Vec3::ZERO,
                    radius: 30.0,
                    yaw: 0.0,
                    pitch: 0.0,
                    pulled: None,
                    view: default(),
                    look: 0.0,
                },
            ))
            .id();
        let mut render = World::new();
        render.insert_resource(main);
        render.init_resource::<Frame>();
        render.run_system_once(collect).unwrap();
        let frame = render.resource::<Frame>();
        let (watch, view) = frame.watching.as_ref().unwrap();
        assert_eq!(*view, RetainedViewEntity::new(camera.into(), None, 0));
        assert_eq!(
            frame.parts,
            [MainEntity::from(ground), MainEntity::from(tree)]
        );
        assert!(!receipt.ready());
        watch.complete();
        assert!(receipt.ready());
        render.run_system_once(collect).unwrap();
        let frame = render.resource::<Frame>();
        assert!(frame.watching.is_none() && frame.parts.is_empty());
    }

    #[test]
    fn the_arrival_uses_world_bounds_including_batches_away_from_the_origin() {
        let player = Vec3::X * 1200.0;
        let batch = Aabb::from_min_max(player + Vec3::X * 2.0, player + Vec3::splat(600.0));
        assert!(nearby(player, &GlobalTransform::IDENTITY, Some(&batch)));
        assert!(!nearby(
            Vec3::ZERO,
            &GlobalTransform::IDENTITY,
            Some(&batch)
        ));
        let placed = GlobalTransform::from_translation(-player);
        assert!(nearby(Vec3::ZERO, &placed, Some(&batch)));
        assert!(!nearby(player, &placed, Some(&batch)));
        assert!(nearby(player, &placed, None));
    }
}
