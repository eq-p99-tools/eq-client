//! Continuous actor effects on authored points of drawn held items.
use super::{
    Actor, Bodies, Drawing, Particles, SpellParticles, Spray, TOTAL_CAP, caster_visible, draw,
    rate_scale,
};
use bevy::{prelude::*, transform::helper::TransformHelper};
use eq_client_assets::{
    items::ItemEmitter,
    spells::effects::{ImageFamily, Placement},
    ui::InstalledClient,
};
use std::{
    collections::{HashMap, HashSet},
    sync::Arc,
};

/// A rigid item with points supplied by the same installed archive as its mesh.
#[derive(Component)]
pub(crate) struct Mounted(Arc<[ItemEmitter]>);

impl Mounted {
    pub(crate) const fn new(emitters: Arc<[ItemEmitter]>) -> Self {
        Self(emitters)
    }

    fn sprays(&self, id: Entity) -> Vec<ItemSpray> {
        self.0
            .iter()
            .enumerate()
            .map(|(index, emitter)| ItemSpray {
                offset: Vec3::from_array(emitter.offset),
                spray: Spray {
                    emitter: emitter.emitter.clone(),
                    family: ImageFamily::Actor,
                    placement: Placement::Feet,
                    floor: None,
                    source: 0,
                    caster: false,
                    until: None,
                    particles: Particles::new(
                        id.index().index() ^ u32::try_from(index).unwrap_or_default(),
                    ),
                    drawn: None,
                },
            })
            .collect()
    }
}

struct ItemSpray {
    offset: Vec3,
    spray: Spray,
}

/// Presentation ownership follows the exact item entity and current admission.
#[derive(Resource, Default)]
pub(crate) struct HeldEffects {
    scene: Option<(u64, String)>,
    items: HashMap<Entity, Vec<ItemSpray>>,
}

fn remove_sprays(commands: &mut Commands, sprays: &mut [ItemSpray]) {
    for item in sprays {
        if let Some(drawn) = item.spray.drawn.take() {
            commands.entity(drawn.entity).try_despawn();
        }
    }
}

impl HeldEffects {
    fn clear(&mut self, commands: &mut Commands) {
        for (_, mut sprays) in self.items.drain() {
            remove_sprays(commands, &mut sprays);
        }
    }
}

type Held<'w, 's> =
    Query<'w, 's, (&'static Mounted, &'static Visibility), With<crate::character::HeldItem>>;
type Models<'w, 's> = (Bodies<'w, 's>, Held<'w, 's>, TransformHelper<'w, 's>);
type ActorFrame<'w> = (
    Res<'w, crate::online::OnlineState>,
    Res<'w, crate::ViewerSettings>,
    Res<'w, crate::options::OptionsState>,
    Res<'w, Time>,
);

#[allow(clippy::needless_pass_by_value, reason = "Bevy system parameters")]
pub(crate) fn update(
    mut commands: Commands,
    (online, settings, options, time): ActorFrame,
    (mut effects, mut pictures): (ResMut<HeldEffects>, ResMut<SpellParticles>),
    (bodies, items, poses): Models,
    camera: Query<&GlobalTransform, With<crate::OrbitCamera>>,
    (mut meshes, mut materials, mut images): Drawing,
) {
    let world = online.world();
    let admission = world.session_id().filter(|_| world.connected());
    if !effects
        .scene
        .as_ref()
        .is_some_and(|(id, zone)| Some(*id) == admission && zone == world.zone())
    {
        effects.clear(&mut commands);
        effects.scene = admission.map(|id| (id, world.zone().to_owned()));
    }
    let supported = match settings.0.installed_client {
        InstalledClient::Titanium => admission.is_some(),
        InstalledClient::EqMac | InstalledClient::Rof2 => false,
    };
    let rate = rate_scale(options.options.actor_particle_density);
    let opacity = f32::from(options.options.actor_particle_opacity.min(100)) / 100.0;
    let Some(eye) = camera
        .iter()
        .next()
        .filter(|_| supported && rate > 0.0 && opacity > 0.0)
    else {
        effects.clear(&mut commands);
        return;
    };
    let near = 2.0 * f32::from(1 + options.options.actor_particle_near_clip.min(3));
    let facing = (eye.right().into(), eye.up().into());
    let paint = (opacity, Some((eye.translation(), near * near)));
    let dt = time.delta_secs().min(0.1);
    let mut live = HashSet::new();
    let mut room = TOTAL_CAP.saturating_sub(
        effects
            .items
            .values()
            .flatten()
            .map(|item| item.spray.particles.len())
            .sum(),
    );
    for (character, remote, own) in &bodies {
        let id = if own {
            world.player().map(|player| player.spawn_id)
        } else {
            remote.map(|remote| remote.id)
        };
        let Some(actor) = id.and_then(|id| Actor::of(world, id, own)) else {
            continue;
        };
        if !caster_visible(world, actor.id, options.options.actor_particle_filter) {
            continue;
        }
        for held in character.held.iter().flatten() {
            let Ok((mounted, Visibility::Inherited | Visibility::Visible)) = items.get(held.entity)
            else {
                continue;
            };
            let Ok(pose) = poses.compute_global_transform(held.entity) else {
                continue;
            };
            live.insert(held.entity);
            let sprays = effects
                .items
                .entry(held.entity)
                .or_insert_with(|| mounted.sprays(held.entity));
            for item in sprays {
                let spray = &mut item.spray;
                let position = pose.transform_point(item.offset);
                spray
                    .particles
                    .step(&spray.emitter, position, dt, rate, &mut room);
                if spray.particles.len() > 0 || spray.drawn.is_some() {
                    draw(
                        &mut commands,
                        spray,
                        (&mut pictures, &mut materials, &mut images),
                        &mut meshes,
                        (facing, &character.layers),
                        paint,
                    );
                }
            }
        }
    }
    effects.items.retain(|item, sprays| {
        if live.contains(item) {
            return true;
        }
        remove_sprays(&mut commands, sprays);
        false
    });
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{
        character::{self, HeldItem},
        online::{OnlineState, testing},
        spell_effects::Picture,
    };
    use bevy::ecs::system::RunSystemOnce;
    use eq_client_assets::{characters::Attachment, spells::effects::Emitter};
    use std::{path::PathBuf, time::Duration};

    fn scene() -> (World, Entity) {
        let mut world = World::new();
        character::testing::stores(&mut world);
        world.init_resource::<HeldEffects>();
        world.init_resource::<Time>();
        world.init_resource::<crate::ViewerSettings>();
        world.init_resource::<crate::options::OptionsState>();
        let material = world
            .resource_mut::<Assets<StandardMaterial>>()
            .add(StandardMaterial::default());
        world.insert_resource(SpellParticles {
            directory: Some(PathBuf::from("synthetic")),
            images: [(
                (ImageFamily::Actor, "test.tga".into()),
                Picture::Ready(material),
            )]
            .into_iter()
            .collect(),
            ..SpellParticles::default()
        });
        let mut online = OnlineState::new(true);
        testing::admit(&mut online, 7, testing::player(12));
        world.insert_resource(online);

        world.spawn((
            crate::OrbitCamera {
                focus: Vec3::ZERO,
                radius: 10.0,
                yaw: 0.0,
                pitch: 0.0,
                pulled: None,
                view: default(),
                look: 0.0,
            },
            GlobalTransform::IDENTITY,
        ));
        let prepared = character::testing::prepared(&mut world);
        let root = character::testing::drawn(&mut world, &prepared);
        world.entity_mut(root).insert(crate::Player);
        (world, root)
    }

    fn mount(world: &mut World, root: Entity) -> Entity {
        let item = world
            .spawn((
                HeldItem,
                Mounted::new(Arc::from([ItemEmitter {
                    offset: [1.0, 0.0, 0.0],
                    emitter: Emitter {
                        name: "Synthetic".into(),
                        image: "test.tga".into(),
                        rate: 20.0,
                        life: 1.0,
                        spread: 0.0,
                        velocity: [0.0; 3],
                        acceleration: [0.0; 3],
                        size: 0.5,
                        colors: [[255; 3]; 2],
                        cells: 1,
                    },
                }])),
                Transform::from_xyz(10.0, 0.0, 0.0),
                Visibility::Inherited,
                ChildOf(root),
            ))
            .id();
        world
            .get_mut::<character::AnimatedCharacter>(root)
            .unwrap()
            .held[0] = Some(character::Held {
            number: 10749,
            entity: item,
            point: Attachment::RightHand,
        });
        item
    }

    fn tick(world: &mut World) {
        world
            .resource_mut::<Time>()
            .advance_by(Duration::from_millis(50));
        world.run_system_once(update).unwrap();
    }

    #[test]
    fn actor_particles_follow_the_held_pose_and_clear_with_the_item_and_admission() {
        let (mut world, root) = scene();
        let item = mount(&mut world, root);
        tick(&mut world);
        let position = |world: &World| {
            world.resource::<HeldEffects>().items[&item][0]
                .spray
                .particles
                .live
                .last()
                .unwrap()
                .position
        };
        assert_eq!(position(&world), Vec3::new(11.0, 0.0, 0.0));
        let first_mesh = world.resource::<HeldEffects>().items[&item][0]
            .spray
            .drawn
            .as_ref()
            .unwrap()
            .entity;
        world.get_mut::<Transform>(item).unwrap().translation.x = 20.0;
        tick(&mut world);
        assert_eq!(position(&world), Vec3::new(21.0, 0.0, 0.0));

        world.despawn(item);
        tick(&mut world);
        assert_eq!(world.resource::<HeldEffects>().items.len(), 0);
        assert!(world.get_entity(first_mesh).is_err());

        let replacement = mount(&mut world, root);
        tick(&mut world);
        assert_eq!(world.resource::<HeldEffects>().items.len(), 1);
        testing::connect(&mut world.resource_mut::<OnlineState>(), false);
        tick(&mut world);
        assert_eq!(world.resource::<HeldEffects>().items.len(), 0);
        assert!(world.get_entity(replacement).is_ok());
    }

    #[test]
    fn actor_particle_filter_and_near_clip_use_the_owner_and_camera() {
        let (mut world, root) = scene();
        let item = mount(&mut world, root);
        // The draw origin is 4 units from the camera after its EQPT offset.
        world.get_mut::<Transform>(item).unwrap().translation.x = 3.0;
        world.entity_mut(root).remove::<crate::Player>();
        world
            .entity_mut(root)
            .insert(crate::entities::RemoteEntity::new(9, None, 6.0));
        testing::spawn_entry(
            &mut world.resource_mut::<OnlineState>(),
            9,
            testing::pet(9, 0),
        );

        world
            .resource_mut::<crate::options::OptionsState>()
            .options
            .actor_particle_near_clip = 3;
        tick(&mut world);
        let is_drawn = |world: &World| {
            world.resource::<HeldEffects>().items[&item][0]
                .spray
                .drawn
                .is_some()
        };
        assert!(!is_drawn(&world));
        world
            .resource_mut::<crate::options::OptionsState>()
            .options
            .actor_particle_near_clip = 0;
        tick(&mut world);
        assert!(is_drawn(&world));
        world
            .resource_mut::<crate::options::OptionsState>()
            .options
            .actor_particle_filter = 0;
        tick(&mut world);
        assert_eq!(world.resource::<HeldEffects>().items.len(), 0);
    }

    #[test]
    fn actor_particle_density_and_opacity_stop_the_held_producer() {
        let (mut world, root) = scene();
        mount(&mut world, root);
        tick(&mut world);
        assert_eq!(world.resource::<HeldEffects>().items.len(), 1);
        world
            .resource_mut::<crate::options::OptionsState>()
            .options
            .actor_particle_density = 0;
        tick(&mut world);
        assert_eq!(world.resource::<HeldEffects>().items.len(), 0);
        world
            .resource_mut::<crate::options::OptionsState>()
            .options
            .actor_particle_density = 3;
        world
            .resource_mut::<crate::options::OptionsState>()
            .options
            .actor_particle_opacity = 0;
        tick(&mut world);
        assert_eq!(world.resource::<HeldEffects>().items.len(), 0);
    }
}
