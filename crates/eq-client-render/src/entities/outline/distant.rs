//! Keep a model on the outline camera alone when the ordinary scene has
//! clipped it. These roots have no `RemoteEntity`, nameplate or picking entry.
use super::{MASK_LAYER, Mask, NearbyEntities, OrbitCamera, WatchState};
use crate::{
    character,
    entities::{Drawn, DrawnSpawn, Resolve},
    online::OnlineState,
};
use bevy::{
    camera::visibility::RenderLayers, light::NotShadowCaster, picking::Pickable, prelude::*,
};
use eq_client_core::{
    SpawnKind, render_position,
    world::{ClientWorld, Spawn},
};
use eq_client_world::staged::{Stages, StoreNames};

#[cfg(test)]
#[path = "distant_tests.rs"]
mod tests;

#[derive(Component)]
pub(crate) struct Distant {
    id: u16,
    source: DrawnSpawn,
    session: Option<u64>,
    zone_scale: Option<u32>,
    scale: f32,
    mark: Mark,
}

impl Distant {
    fn current(&self, world: &ClientWorld, spawn: &Spawn) -> bool {
        self.session == world.session_id()
            && self.zone_scale == world.classic_model_scale_flag()
            && self.source == DrawnSpawn::of(spawn)
    }

    fn draw(
        &self,
        commands: &mut Commands,
        view: &View,
        bounds: &character::BodyBounds,
        pose: Transform,
        mask: &mut Mask,
    ) -> Transform {
        let body = view.place(self.scale, bounds.sides, pose, mask);
        self.mark.place(commands, view, body, bounds.centre, mask);
        body
    }
}

#[derive(Resource, Clone)]
struct MarkArt {
    square: Mesh3d,
    ink: MeshMaterial3d<StandardMaterial>,
}

impl FromWorld for MarkArt {
    fn from_world(world: &mut World) -> Self {
        let square = world
            .resource_mut::<Assets<Mesh>>()
            .add(Rectangle::new(1., 1.));
        let ink = world
            .resource_mut::<Assets<StandardMaterial>>()
            .add(StandardMaterial {
                base_color: super::TRACKED_INK,
                unlit: true,
                ..default()
            });
        Self {
            square: Mesh3d(square),
            ink: MeshMaterial3d(ink),
        }
    }
}

// A wing or a slanting strip can miss every pixel centre even when its
// bounding box is several pixels wide. Fill a small square in the same
// mask before finding the edge. Both entities go away with the copy.
struct Mark {
    pivot: Entity,
    face: Entity,
}

impl Mark {
    fn spawn(commands: &mut Commands, root: Entity) -> Self {
        let pivot = commands
            .spawn((ChildOf(root), Transform::IDENTITY, Visibility::Hidden))
            .id();
        let face = commands
            .spawn((
                ChildOf(pivot),
                RenderLayers::layer(MASK_LAYER),
                NotShadowCaster,
                Pickable::IGNORE,
            ))
            .id();
        commands.queue(move |world: &mut World| {
            let art = world.get_resource_or_init::<MarkArt>().clone();
            world.entity_mut(face).insert((art.square, art.ink));
        });
        Self { pivot, face }
    }

    fn place(
        &self,
        commands: &mut Commands,
        view: &View,
        body: Transform,
        centre: Option<Vec3>,
        mask: &mut Mask,
    ) {
        let Some(centre) = centre else {
            commands.entity(self.pivot).insert(Visibility::Hidden);
            return;
        };
        // Undo the body's nonuniform scale *before* turning to the eye.
        // Otherwise a change in heading shears this square into a strip.
        let pivot = Transform::from_translation(centre).with_scale(body.scale.recip());
        let depth = view.depth(body.transform_point(centre));
        let side = 3. * 2. * depth.max(view.lens.near) * (view.lens.fov * 0.5).tan() / view.pixels;
        let face = Transform::from_rotation(body.rotation.inverse() * view.eye.rotation)
            .with_scale(Vec3::splat(side));
        commands
            .entity(self.pivot)
            .insert((pivot, Visibility::Inherited));
        commands.entity(self.face).insert(face);
        mask.reach = mask.reach.max(depth + side);
    }
}

/// Keep the same perspective, expanding only the silhouette camera's far plane.
pub(super) fn projection(view: &Projection, reach: f32) -> Projection {
    let mut copy = view.clone();
    if let Projection::Perspective(lens) = &mut copy {
        lens.far = lens.far.max(reach);
    }
    copy
}

struct View<'a> {
    eye: &'a Transform,
    lens: &'a PerspectiveProjection,
    pixels: f32,
}

impl View<'_> {
    fn depth(&self, point: Vec3) -> f32 {
        (point - self.eye.translation).dot(*self.eye.forward())
    }

    // An edge filter cannot find a silhouette that falls between samples.
    // Even a long body can vanish end on. Give each side of the mask copy
    // its own three-pixel minimum, keeping the root at the spawn's position.
    fn place(&self, scale: f32, body: Vec3, pose: Transform, mask: &mut Mask) -> Transform {
        let depth = self.depth(pose.translation);
        let view_height = 2.0 * depth * (self.lens.fov * 0.5).tan();
        // A flat base piece may have no thickness on one axis.
        let natural = (body * scale).max(Vec3::splat(0.01));
        let sides = natural.max(Vec3::splat(3.0 * view_height / self.pixels));
        mask.reach = mask.reach.max(depth + 2.0 * sides.max_element());
        pose.with_scale(scale * (sides / natural))
    }
}

fn candidate(
    world: &ClientWorld,
    spawn: &Spawn,
    reveal: bool,
    hidden: Option<&crate::corpses::HiddenCorpses>,
    tracked: bool,
) -> bool {
    let s = &spawn.state;
    tracked
        && !matches!(s.kind, SpawnKind::Unknown(_))
        && world.player().is_some_and(|p| p.spawn_id != s.spawn_id)
        && world.carriers().latest(s.spawn_id).is_none()
        && eq_client_core::races::drawn(s.race)
        && (reveal || (world.can_see(s) && !world.hides_by_body(s)))
        && !hidden.is_some_and(|list| list.hides(s.spawn_id))
}

fn create(
    commands: &mut Commands,
    (nearby, stages): (&mut NearbyEntities, &Stages),
    world: &ClientWorld,
    settings: &crate::ViewerSettings,
    spawn: &Spawn,
) -> Option<(Entity, Distant, character::BodyBounds)> {
    let s = &spawn.state;
    let client = settings.0.installed_client;
    let chosen = nearby.luclin?;
    let model = nearby.resolve(
        world,
        settings.0.eq_directory.as_deref()?,
        (s.race, s.gender, s.kind),
        chosen,
        false,
        stages,
    )?;
    let asset = model.asset?;
    let drawn = Drawn::of(client, world, (model.race, s.gender, s.size));
    let scale = drawn.scale.max(0.01);
    let feet = drawn.feet() / scale;
    let root = commands.spawn(Visibility::Inherited).id();
    character::spawn_on_layers(
        commands,
        root,
        &asset,
        feet,
        &RenderLayers::layer(MASK_LAYER),
    );
    commands.entity(root).remove::<crate::names::Overhead>();
    if matches!(s.kind, SpawnKind::PlayerCorpse | SpawnKind::NpcCorpse) {
        commands.entity(root).insert(character::Corpse {
            fell: world.died_at(s.spawn_id),
            length: asset.lying().map(|length| length * scale),
            tilt: None,
        });
    }
    Some((
        root,
        Distant {
            id: s.spawn_id,
            source: DrawnSpawn::of(spawn),
            session: world.session_id(),
            zone_scale: world.classic_model_scale_flag(),
            scale,
            mark: Mark::spawn(commands, root),
        },
        asset.body_bounds(feet),
    ))
}

type Copies<'w, 's> = Query<
    'w,
    's,
    (
        Entity,
        &'static Distant,
        &'static character::BodyBounds,
        &'static mut Transform,
    ),
    Without<OrbitCamera>,
>;

pub(super) fn update(
    mut commands: Commands,
    (online, options, watches, loading): (
        Res<OnlineState>,
        Res<crate::map::Presentation>,
        Res<WatchState>,
        Option<Res<crate::loading::Loading>>,
    ),
    (settings, config, hidden, real): (
        Res<crate::ViewerSettings>,
        Res<crate::options::OptionsState>,
        Option<Res<crate::corpses::HiddenCorpses>>,
        crate::real_clock::RealClock,
    ),
    (mut nearby, mut mask, names): (ResMut<NearbyEntities>, ResMut<Mask>, StoreNames),
    cameras: Query<(&Camera, &Transform, &Projection), With<OrbitCamera>>,
    visibility: Query<&Visibility>,
    mut copies: Copies,
) {
    mask.reach = 0.0;
    mask.replaced.clear();
    let mut old = std::collections::BTreeMap::new();
    for (entity, model, sides, pose) in &mut copies {
        old.insert(model.id, (entity, model, sides, pose));
    }
    let world = online.world();
    if super::enabled(&online, &options, &watches, loading.as_deref())
        && let Ok((camera, eye, Projection::Perspective(lens))) = cameras.single()
        && camera.is_active
    {
        let size = camera
            .physical_viewport_size()
            .and_then(super::texture_size)
            .unwrap_or(UVec2::splat(super::MAX_MASK_EDGE));
        let view = View {
            eye,
            lens,
            pixels: f32::from(u16::try_from(size.y.max(1)).expect("bounded mask height")),
        };
        let reveal = config
            .options
            .qol
            .on(eq_client_core::qol::Fix::ShowInvisible);
        // Use the ordinary loader's cache and allow at most one new model per frame.
        let mut created = false;
        let now = real.now();
        for (&id, spawn) in world.spawns() {
            if !candidate(
                world,
                spawn,
                reveal,
                hidden.as_deref(),
                watches.tracks(&spawn.state.name),
            ) {
                continue;
            }
            let at = spawn.carried(crate::generations::speaks(settings.0.installed_client), now);
            let point = Vec3::from_array(render_position(at));
            let depth = view.depth(point);
            let root = nearby.rendered.get(&id).copied();
            let shown =
                root.is_some_and(|e| visibility.get(e).is_ok_and(|v| *v != Visibility::Hidden));
            if !needs_copy(depth, lens, shown) || !at.heading.is_finite() {
                continue;
            }
            let pose = Transform::from_translation(point).with_rotation(Quat::from_rotation_y(
                eq_client_core::render_heading(at.heading),
            ));
            if old
                .get(&id)
                .is_some_and(|(_, model, ..)| model.current(world, spawn))
                && let Some((_, model, sides, mut transform)) = old.remove(&id)
            {
                // Animation can turn a long body onto a different axis. Use the
                // very pose the mask draws, including when a sample is held.
                transform.set_if_neq(model.draw(&mut commands, &view, sides, pose, &mut mask));
            } else if !created
                && let Some((entity, model, sides)) = create(
                    &mut commands,
                    (&mut nearby, &names.stages()),
                    world,
                    &settings,
                    spawn,
                )
            {
                let placed = model.draw(&mut commands, &view, &sides, pose, &mut mask);
                commands.entity(entity).insert((placed, model, sides));
                created = true;
            } else {
                continue;
            }
            mask.replaced.extend(root);
        }
    }
    for (entity, ..) in old.into_values() {
        commands.entity(entity).despawn();
    }
}

fn needs_copy(depth: f32, lens: &PerspectiveProjection, shown: bool) -> bool {
    depth.is_finite() && depth > lens.near && (!shown || depth > lens.far)
}
