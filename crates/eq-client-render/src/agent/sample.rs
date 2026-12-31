//! Graphical observations use accepted player positions and the current scene.
//! This system parameter reads no online state of its own. The host passes the
//! same world to sampling and to the decision it is about to validate.

use crate::{
    Collision, Player, PlayerBody, ViewerSettings,
    character::AnimatedCharacter,
    entities::{DrawnSpawn, NearbyEntities, RemoteEntity},
    motion::{Controls, Liquid},
    options::OptionsState,
    zone_navmesh::ZoneNavMesh,
};
use bevy::{ecs::system::SystemParam, prelude::*};
use eq_client_agent::{
    ModelRadius, NavHintObs, ObservationInput, PositionHistory, clearance, target_sight,
};
use eq_client_assets::body::collision_factor;
use eq_client_core::{
    axes,
    locks::lock,
    world::{ClientWorld, Spawn},
};
use std::{
    collections::HashMap,
    sync::{Arc, Mutex, OnceLock},
    time::{Duration, Instant},
};

type Models<'w, 's> = Query<
    'w,
    's,
    (
        &'static RemoteEntity,
        Option<&'static AnimatedCharacter>,
        &'static Transform,
    ),
>;

/// The decision system's read-only view of the rendered scene.
#[derive(SystemParam)]
pub(super) struct Sample<'w, 's> {
    collision: Option<Res<'w, Collision>>,
    meshes: Option<Res<'w, ZoneNavMesh>>,
    player: Query<'w, 's, &'static PlayerBody, With<Player>>,
    controls: Option<Res<'w, Controls>>,
    liquid: Liquid<'w, 's>,
    options: Option<Res<'w, OptionsState>>,
    settings: Option<Res<'w, ViewerSettings>>,
    nearby: Option<Res<'w, NearbyEntities>>,
    models: Models<'w, 's>,
    metadata: Local<'s, Metadata>,
    previous: Local<'s, Mutex<PositionHistory>>,
}

impl Sample<'_, '_> {
    /// Read one tick. A new admission or a placement needs a second point
    /// before there is a velocity to report.
    pub(super) fn tick(
        &self,
        world: &ClientWorld,
        now: Instant,
        elapsed: Duration,
    ) -> Option<ObservationInput> {
        let settings = &self.settings.as_ref()?.0;
        if crate::generations::installed(settings.installed_client).body_definitions
            && let Some(directory) = settings.eq_directory.as_deref()
        {
            self.metadata.start(directory);
        }
        let at = world.player()?.position;
        let point = Vec3::new(at.x, at.y, at.z);
        let velocity = lock(&self.previous).sample(world, now.checked_sub(elapsed)?, now)?;
        let collision = self.collision.as_ref()?.0.as_ref()?;
        let body = *self.player.single().ok()?;
        let navmesh_ready = self.meshes.as_ref().is_some_and(|mesh| {
            let size = mesh.walker_size(body, settings.installed_client);
            mesh.for_zone_walker(world.zone(), size).is_ok()
        });
        // Never pair this admission's actor list with the previous model scale.
        if self
            .nearby
            .as_ref()
            .is_some_and(|n| n.scaled_by != world.classic_model_scale_flag())
        {
            return None;
        }
        let recent = self.controls.as_ref()?.sample.recent.last_second(now);
        let sight = target_sight(world, collision, now);
        Some(ObservationInput {
            now,
            elapsed,
            velocity,
            stuck: recent.samples > 1 && recent.asked > 0.0 && recent.moved <= f32::EPSILON,
            // The shared observer also checks auto attack and current victims.
            in_combat: world.attack_off_waits(),
            assisted: None,
            nav_hint: NavHintObs {
                navmesh_ready,
                target_los: sight.map(|(_, clear)| clear),
                target_reachable: None,
                clearance_rays: clearance(collision, axes::from_world(point), at.heading),
            },
            water: Some(eq_client_movement::driver::SwimCheck {
                collision: collision.clone(),
                client: settings.installed_client,
                height: body.height,
            }),
            nav_target: sight.map(|(key, _)| key),
        })
    }

    /// Keep the model identity and scale of the drawn instance, including
    /// stand-ins. Markers and unresolved collision volumes have no radius.
    pub(super) fn radius(&self, spawn: &Spawn) -> ModelRadius {
        self.resolve(spawn).unwrap_or(ModelRadius::Pending)
    }

    fn resolve(&self, spawn: &Spawn) -> Option<ModelRadius> {
        let id = spawn.state.spawn_id;
        let nearby = self.nearby.as_ref()?;
        nearby.scaled_by?;
        if nearby.revisions.get(&id)? != &DrawnSpawn::of(spawn) {
            return None;
        }
        let (remote, actor, root) = self.models.get(*nearby.rendered.get(&id)?).ok()?;
        if remote.id != id {
            return None;
        }
        // A current rendered marker is a completed resolution. A spawn
        // still waiting on a model has no matching root in rendered yet.
        if remote.feet().is_none() {
            return Some(ModelRadius::Unavailable);
        }
        let actor = actor?;
        if root.scale != Vec3::splat(root.scale.x) {
            return None;
        }
        let Some(definition) = actor.asset.collision_definition() else {
            return Some(ModelRadius::Unavailable);
        };
        let factor = self.metadata.factor(&actor.asset.name)?;
        definition
            .scaled(factor, root.scale.x)
            .map(ModelRadius::Known)
    }
    pub(super) fn swimming(&self, world: &ClientWorld) -> bool {
        self.collision
            .as_ref()
            .and_then(|c| c.0.as_ref())
            .zip(self.player.single().ok())
            .zip(world.player())
            .is_some_and(|((collision, body), player)| body.swimming(collision, player.position))
    }

    pub(super) fn in_liquid(&self, world: &ClientWorld) -> bool {
        self.liquid.feet_in(world)
    }

    /// Refuse agent assistance until the player's preference is known.
    pub(super) fn attack_on_assist(&self) -> bool {
        self.options
            .as_ref()
            .is_none_or(|options| options.options.attack_on_assist)
    }
}

/// Read the installed model metadata once off the frame thread, only for
/// configured sessions. Missing metadata is distinct from an absent key in
/// a successfully read file.
#[derive(Default)]
struct Metadata {
    started: OnceLock<()>,
    text: Arc<OnceLock<String>>,
    factors: Mutex<HashMap<String, Option<f32>>>,
}

impl Metadata {
    fn start(&self, directory: &std::path::Path) {
        self.started.get_or_init(|| {
            let file = directory.join("Resources").join("moddat.ini");
            let text = Arc::clone(&self.text);
            bevy::tasks::IoTaskPool::get()
                .spawn(async move {
                    if let Ok(data) = std::fs::read_to_string(file) {
                        let _ = text.set(data);
                    }
                })
                .detach();
        });
    }

    fn factor(&self, model: &str) -> Option<f32> {
        let text = self.text.get()?;
        let mut factors = lock(&self.factors);
        if let Some(&cached) = factors.get(model) {
            return cached;
        }
        let factor = collision_factor(text, model);
        factors.insert(model.to_owned(), factor);
        factor
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn no_model_factor_before_metadata_or_for_invalid_entries() {
        let source = Metadata::default();
        assert!(source.factor("RAT").is_none());
        source
            .text
            .set("[RAT]\nCOFactor=0.25\n[BAT]\nCOFactor=-1".into())
            .unwrap();
        assert!(source.factor("BAT").is_none());
        assert!((source.factor("RAT").unwrap() - 0.25).abs() < f32::EPSILON);
        assert!((source.factor("DOG").unwrap() - 1.0).abs() < f32::EPSILON);
    }
}
