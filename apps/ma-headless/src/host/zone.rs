//! Read only the admitted zone. Loading must not stall event reduction or camp.
use eq_client_assets::{
    characters::{CharacterArchives, load_installed_character},
    regions::ZoneRegions,
    ui::{Detected, InstalledClient},
};
use eq_client_core::{movement::CollisionWorld, render_position, world::ClientWorld};
use eq_client_movement::{
    body_model::{Identity, NativeBody, Observation, Query},
    zone::build_collision,
};
use eq_client_script::ExpectedWorld;
use glam::Vec3;
use serde_json::{Value, json};
use std::{
    path::{Path, PathBuf},
    sync::mpsc::{Receiver, TryRecvError, sync_channel},
    thread,
};

#[derive(Default)]
pub(super) enum Zone {
    #[default]
    Disabled,
    Waiting(PathBuf),
    Loading(Receiver<Option<Box<Scene>>>),
    Ready(Box<Scene>),
    Unavailable,
}

pub(super) struct Scene {
    scope: ExpectedWorld,
    collision: CollisionWorld,
    regions: ZoneRegions,
    body: Option<(InstalledClient, NativeBody)>,
}

fn identity(world: &ClientWorld) -> Option<Identity> {
    Some(Identity {
        session: world.session_id()?,
        class: world.player()?.class?,
        form: world.player_form()?,
    })
}

fn model(path: &Path, zone: &str, id: Identity) -> Option<(InstalledClient, NativeBody)> {
    let Detected::Clear(client) = InstalledClient::detect(path) else {
        return None;
    };
    let key = eq_client_core::races::model(id.form.0, id.form.1)?;
    let model = load_installed_character(path, zone, key, &CharacterArchives::default()).ok()?;
    let parameters = std::fs::read_to_string(path.join("Resources").join("moddat.ini")).ok()?;
    let body = NativeBody::read(model.collision_definition(), &parameters, key, id)?;
    Some((client, body))
}

impl Scene {
    fn read(path: &Path, scope: ExpectedWorld, id: Option<Identity>) -> Option<Box<Self>> {
        let zone = eq_client_assets::load_zone_collision(path, &scope.zone).ok()?;
        let collision = build_collision(&zone)?;
        Some(Box::new(Self {
            body: id.and_then(|id| model(path, &scope.zone, id)),
            scope,
            collision,
            regions: zone.regions,
        }))
    }

    fn matches(&self, world: &ClientWorld) -> bool {
        world.in_world()
            && world.session_id() == Some(self.scope.admission_id)
            && world.zone() == self.scope.zone
    }

    fn query(&self, world: &ClientWorld, origin: Vec3) -> Option<Query> {
        let (client, body) = self.body?;
        body.query(Observation {
            identity: identity(world)?,
            client,
            zone_scale: world.classic_model_scale_flag(),
            region: self.regions.body_kind_at(origin.to_array()),
            posture: world.posture(world.player()?.spawn_id),
            zone: world.zone_number(),
        })
    }
}

impl Zone {
    pub(super) fn start(&mut self, scope: ExpectedWorld, world: &ClientWorld) {
        let Self::Waiting(path) = self else { return };
        let path = path.clone();
        let id = identity(world);
        let (tx, rx) = sync_channel(1);
        *self = if thread::Builder::new()
            .name("zone-loader".into())
            .spawn(move || {
                let _ = tx.send(Scene::read(&path, scope, id));
            })
            .is_ok()
        {
            Self::Loading(rx)
        } else {
            Self::Unavailable
        };
    }

    pub(super) fn poll(&mut self, world: &ClientWorld) {
        if let Self::Loading(rx) = self {
            *self = match rx.try_recv() {
                Ok(Some(scene)) if scene.matches(world) => Self::Ready(scene),
                Err(TryRecvError::Empty) => return,
                _ => Self::Unavailable,
            };
        }
    }

    pub(super) fn status(&self, world: &ClientWorld) -> Value {
        let state = match self {
            Self::Disabled => "disabled",
            Self::Waiting(_) => "waiting",
            Self::Loading(_) => "loading",
            Self::Ready(scene)
                if scene.matches(world)
                    && let Some(player) = world.player() =>
            {
                let origin = Vec3::from_array(render_position(player.position));
                // Static sample below the received origin, not a floor snap.
                return json!({
                    "state":"ready", "admission_id":scene.scope.admission_id,
                    "zone":scene.scope.zone, "static_floor_z":scene.collision.ground(origin,0.0,16.0),
                    "body":scene.query(world,origin).is_some(),
                    "movement_inputs":eq_client_movement::speed::calculate(world, |_|None).is_ok_and(|terms|terms.exact),
                    "dynamic_obstacles":false, "navigation":false,
                });
            }
            Self::Ready(_) | Self::Unavailable => "unavailable",
        };
        json!({"state":state})
    }
}

impl super::Host {
    pub(crate) fn enable_zone(&mut self, path: PathBuf) {
        self.zone = Zone::Waiting(path);
    }
}

pub(super) struct Ground<'a> {
    pub client: InstalledClient,
    pub collision: CollisionWorld,
    pub regions: &'a ZoneRegions,
    pub body: eq_client_movement::PlayerBody,
    pub drawn: eq_client_movement::Drawn,
}

impl Zone {
    pub(super) fn ground(&self, world: &ClientWorld) -> Option<Ground<'_>> {
        let Self::Ready(scene) = self else {
            return None;
        };
        let (client, native) = scene.body?;
        let player = world.player()?;
        let origin = Vec3::from_array(render_position(player.position));
        if !scene.matches(world)
            || !world.doors().entries().is_empty()
            || world.carriers().reports().next().is_some()
            || scene.regions.liquid_region_count() != 0
            || scene.regions.kind_at(origin.to_array())
                != Some(eq_client_assets::regions::RegionKind::DRY)
            || scene.regions.zone_line_at(origin.to_array()).is_some()
            || eq_client_movement::levitation::active(client, world, None)
        {
            return None;
        }
        let query = scene.query(world, origin)?;
        let body = native.dimensions(world.classic_model_scale_flag())?;
        scene.collision.ground(origin, 0., body.height)?;
        Some(Ground {
            client,
            collision: query.world(&scene.collision),
            regions: &scene.regions,
            body,
            drawn: eq_client_movement::Drawn {
                translation: origin,
                rotation: glam::Quat::from_rotation_y(eq_client_core::render_heading(
                    player.position.heading,
                )),
                ..Default::default()
            },
        })
    }
}

#[cfg(test)]
impl super::Host {
    pub(crate) fn test_floor(&mut self) {
        self.test_scene(ZoneRegions::test_region_above(-1.), vec![]);
    }

    pub(crate) fn test_scene(&mut self, regions: ZoneRegions, mut collision: Vec<[[f32; 3]; 3]>) {
        let id = identity(&self.world).unwrap();
        let body = NativeBody::read(
            eq_client_assets::body::DefinitionRadius::for_testing(3.0),
            "",
            "HUM",
            id,
        )
        .unwrap();
        let offset = body.dimensions(Some(0)).unwrap().feet_offset;
        let y = self.world.player().unwrap().position.z - offset;
        collision.push([[-120., y, -120.], [0., y, 120.], [120., y, -120.]]);
        let zone = eq_client_assets::ZoneAsset {
            collision,
            regions,
            ..Default::default()
        };
        self.zone = Zone::Ready(Box::new(Scene {
            scope: self.scope().unwrap(),
            collision: build_collision(&zone).unwrap(),
            regions: zone.regions,
            body: Some((InstalledClient::default(), body)),
        }));
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use eq_client_core::{
        WorldUpdate,
        world::{Link, NoSpells},
    };
    use eq_network::client::ClientEvent;
    use std::time::Instant;

    fn admitted(id: u64) -> ClientWorld {
        let mut world = ClientWorld::default();
        let ClientEvent::World(entry) = crate::tests::entered(id) else {
            unreachable!()
        };
        world.apply(&WorldUpdate::Game(entry), Instant::now(), &NoSpells);
        world.apply(
            &WorldUpdate::Connection(Link::Connected),
            Instant::now(),
            &NoSpells,
        );
        world
    }

    fn scope() -> ExpectedWorld {
        ExpectedWorld {
            admission_id: 7,
            zone: "qeytoqrg".into(),
        }
    }

    fn floor() -> Box<Scene> {
        let zone = eq_client_assets::ZoneAsset {
            collision: vec![[[-10., -2., -10.], [0., -2., 10.], [10., -2., -10.]]],
            ..Default::default()
        };
        Box::new(Scene {
            scope: scope(),
            body: None,
            collision: build_collision(&zone).unwrap(),
            regions: zone.regions,
        })
    }

    #[test]
    fn the_floor_sample_does_not_rewrite_the_player_or_supply_missing_motion_inputs() {
        let world = admitted(7);
        let (tx, rx) = sync_channel(1);
        let mut zone = Zone::Loading(rx);
        zone.poll(&world);
        assert_eq!(zone.status(&world)["state"], "loading");
        tx.send(Some(floor())).unwrap();
        zone.poll(&world);
        let report = zone.status(&world);
        assert_eq!(report["state"], "ready");
        assert_eq!(report["admission_id"], 7);
        assert!(
            (report["static_floor_z"].as_f64().unwrap() + 2.0).abs() <= f64::from(f32::EPSILON)
        );
        assert_eq!(world.player().unwrap().position.z.to_bits(), 0);
        for key in ["body", "movement_inputs", "navigation", "dynamic_obstacles"] {
            assert_eq!(report[key], false);
        }
        assert_eq!(zone.status(&admitted(8))["state"], "unavailable");
    }

    #[test]
    fn old_or_missing_geometry_never_enters_a_new_admission() {
        let world = admitted(8);
        for result in [Some(floor()), None] {
            let (tx, rx) = sync_channel(1);
            let mut zone = Zone::Loading(rx);
            tx.send(result).unwrap();
            zone.poll(&world);
            assert_eq!(zone.status(&world)["state"], "unavailable");
        }
        let empty = tempfile::tempdir().unwrap();
        assert!(Scene::read(empty.path(), scope(), None).is_none());
        let mut invalid = scope();
        invalid.zone = "../other".into();
        assert!(Scene::read(empty.path(), invalid, None).is_none());
    }
}
