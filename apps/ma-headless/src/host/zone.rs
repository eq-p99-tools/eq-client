//! The shared installation cache contains only immutable geometry and model
//! definitions. Door placement, player shape and validity are per admission.
pub(in crate::host) mod cache;
use cache::ZoneAssets;
pub(crate) use cache::ZoneCache;
use eq_client_assets::{body::collision_factor, scale::ZoneScale, ui::InstalledClient};
use eq_client_core::{
    doors::{
        Door, Slide,
        titanium::{Turn, TurnAxis},
    },
    movement::{CollisionMesh, CollisionWorld, navmesh::NavMesh},
    render_position,
    world::{ClientWorld, Spawn},
};
use eq_client_movement::{
    Drawn, PlayerBody,
    body_model::{Identity, NativeBody, Observation},
    breath::{self, head::Basis},
    clearance,
};
use glam::{Quat, Vec3};
use std::{collections::BTreeMap, sync::Arc, time::Instant};

pub(super) struct Ground {
    assets: Arc<ZoneAssets>,
    pub client: InstalledClient,
    pub collision: CollisionWorld,
    pub body: PlayerBody,
    pub drawn: Drawn,
    pub mesh: Option<Arc<NavMesh>>,
    scale: ZoneScale,
}

impl Ground {
    pub(super) fn regions(&self) -> &eq_client_assets::regions::ZoneRegions {
        &self.assets.regions
    }

    pub(super) fn radius(&self, spawn: &Spawn) -> eq_client_agent::ModelRadius {
        use eq_client_agent::ModelRadius;
        let s = &spawn.state;
        if !eq_client_core::races::drawn(s.race) || eq_network_game::movement::carrier_race(s.race)
        {
            return ModelRadius::Unavailable;
        }
        // Use the missing-model stand-in (Titanium 0x43c84b) for collision
        // even when we know no model name and the renderer shows a marker.
        let (key, race, model) = if let Some(key) = eq_client_core::races::model(s.race, s.gender)
            && let model = self.assets.resolve(key)
            && !matches!(model, cache::Model::Missing)
        {
            (key, s.race, model)
        } else {
            let (key, race) = eq_client_core::races::stand_in(s.race, s.gender);
            (key, race, self.assets.resolve(key))
        };
        let radius = match model {
            cache::Model::Ready(radius) => radius,
            cache::Model::Pending => return ModelRadius::Pending,
            cache::Model::Missing => return ModelRadius::Unavailable,
        };
        let scale = self
            .client
            .model_scale()
            .drawn_scale(race, s.gender, s.size, self.scale);
        collision_factor(&self.assets.parameters, key)
            .and_then(|factor| radius.scaled(factor, scale))
            .into()
    }
}

#[derive(Default)]
pub(super) struct Zone {
    scope: Option<(String, u64)>,
    head: std::sync::OnceLock<Option<Basis>>,
    obstacles: BTreeMap<u8, (Pose, Arc<CollisionMesh>)>,
}

impl Zone {
    pub(super) fn matches(&self, world: &ClientWorld) -> bool {
        self.scope
            .as_ref()
            .is_some_and(|(name, id)| name == world.zone() && world.session_id() == Some(*id))
    }

    /// The regions and model metadata can be ready before the movement
    /// body, or while the slot waits for the group or a camp reply.
    pub(super) fn observe_head(
        &self,
        cache: Option<&mut ZoneCache>,
        ground: Option<&Ground>,
        world: &ClientWorld,
        player: &eq_client_core::PlayerState,
        spells: &super::spells::Spells,
    ) -> breath::Observation {
        let Some(assets) = ground
            .filter(|_| self.matches(world))
            .map(|g| g.assets.clone())
            .or_else(|| cache.and_then(|c| c.get(world)))
        else {
            return (None, Err(breath::Unavailable::SceneLoading));
        };
        // As in the window client, a missing model supplies no reference.
        // Retry while the worker is loading it. Motion resets on admission.
        let Some(key) = eq_client_core::races::model(player.race, player.gender) else {
            return (None, Err(breath::Unavailable::MissingHeadBasis));
        };
        if !eq_client_movement::water_read(assets.client)
            || (self.head.get().is_none() && assets.definition(key).is_none())
        {
            return (None, Err(breath::Unavailable::MissingHeadBasis));
        }
        let basis = self
            .head
            .get_or_init(|| Basis::from_parameters(&assets.parameters, player, key));
        breath::observe_head(world, Some(&assets.regions), *basis, spells, player)
    }

    pub(super) fn sample(
        &mut self,
        cache: &mut ZoneCache,
        world: &ClientWorld,
        now: Instant,
    ) -> Option<Ground> {
        self.at_player(cache.get(world)?, world, now)
    }

    /// An accepted step can cross a region boundary between simulation
    /// frames. Reuse only the immutable assets for this admission and scale.
    pub(super) fn resample(
        &mut self,
        previous: &Ground,
        world: &ClientWorld,
        now: Instant,
    ) -> Option<Ground> {
        if !self.matches(world)
            || (world.classic_model_scale_flag()? != 0) != previous.scale.classic_reduced
        {
            return None;
        }
        self.at_player(previous.assets.clone(), world, now)
    }

    fn at_player(
        &mut self,
        assets: Arc<ZoneAssets>,
        world: &ClientWorld,
        now: Instant,
    ) -> Option<Ground> {
        let client = assets.client;
        let session = world.session_id()?;
        let player = world.player()?;
        let origin = Vec3::from_array(render_position(player.position));
        let identity = Identity {
            session,
            class: player.class?,
            form: world.player_form()?,
        };
        let key = eq_client_core::races::model(identity.form.0, identity.form.1)?;
        let native = NativeBody::read(
            Some(assets.definition(key)?),
            &assets.parameters,
            key,
            identity,
        )?;
        let flag = world.classic_model_scale_flag();
        let body = native.dimensions(flag)?;
        let query = native.query(Observation {
            identity,
            client,
            zone_scale: flag,
            region: assets.regions.body_kind_at(origin.to_array()),
            posture: world.posture(player.spawn_id),
            zone: world.zone_number(),
        })?;
        let mut collision = query.world(&assets.collision);
        if !self.matches(world) {
            self.obstacles.clear();
            self.scope = Some((world.zone().to_owned(), session));
        }
        let doors = world.doors();
        self.obstacles
            .retain(|id, _| doors.entries().contains_key(id));
        let mut solids = Vec::new();
        for (&id, door) in doors.entries() {
            let pose = Pose::observed(door, doors.hinge_fraction(id), doors.lift_offset(id, now));
            if !self
                .obstacles
                .get(&id)
                .is_some_and(|(last, _)| last == &pose)
            {
                self.obstacles.remove(&id);
                if let Some(model) = assets.models.get(&pose.key)
                    && !model.is_empty()
                    && let Ok(mesh) =
                        CollisionMesh::new(model.iter().map(|t| t.map(|v| pose.apply(v))))
                {
                    self.obstacles.insert(id, (pose, Arc::new(mesh)));
                }
            }
            if let Some((_, mesh)) = self.obstacles.get(&id) {
                solids.push((id, mesh.clone(), doors.solidity(id)));
            }
        }
        collision.set_door_obstacles_with(solids);
        let mesh = clearance::profile_size(body, &assets.settings, client.headroom())
            .and_then(|height| assets.meshes.get()?.as_ref()?.for_height(height));
        let scale = ZoneScale {
            classic_reduced: flag? != 0,
        };
        Some(Ground {
            assets,
            client,
            collision,
            body,
            mesh,
            scale,
            drawn: Drawn {
                translation: origin,
                rotation: Quat::from_rotation_y(eq_client_core::render_heading(
                    player.position.heading,
                )),
                ..Default::default()
            },
        })
    }
}

// Use the same switch pose as the visible client: authored scale, incline
// about the local axis, then heading and live lift/slide displacement.
#[derive(PartialEq)]
struct Pose {
    key: String,
    translation: Vec3,
    rotation: Quat,
    scale: f32,
}
impl Pose {
    fn observed(door: &Door, hinge: Option<f32>, lift: Option<f32>) -> Self {
        let opened = eq_client_core::doors::titanium::endpoint(door).unwrap_or(false);
        let mut heading = door.position.heading;
        let mut incline = door.tipped();
        if let Some(turn) = Turn::of(door) {
            let by = turn.by * hinge.unwrap_or(f32::from(opened));
            match turn.axis {
                TurnAxis::Heading => heading += by,
                TurnAxis::Incline => incline += by,
            }
        }
        let mut translation = Vec3::from_array(render_position(door.position));
        translation += Vec3::from_array(eq_client_core::render_vector([
            0.,
            0.,
            lift.unwrap_or_default(),
        ]));
        if opened && let Some(slide) = Slide::of(door) {
            translation +=
                Vec3::from_array(eq_client_core::render_vector(slide.direction)) * slide.distance;
        }
        let rotation = Quat::from_rotation_y(eq_client_core::static_yaw(heading))
            * Quat::from_rotation_z(incline / eq_client_core::FULL_TURN * std::f32::consts::TAU);
        Self {
            key: eq_client_assets::model_key(&door.model),
            translation,
            rotation,
            scale: f32::from(door.size) / 100.,
        }
    }
    fn apply(&self, v: [f32; 3]) -> [f32; 3] {
        (self.translation + self.rotation * (Vec3::from_array(v) * self.scale)).to_array()
    }
}
