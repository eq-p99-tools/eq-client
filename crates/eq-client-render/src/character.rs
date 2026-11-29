//! Skinning for the small classic models: the GPU places each vertex by its
//! bone's joint, so animating moves only the joints and never a mesh; asset
//! and pose math stay renderer independent.

use bevy::{
    asset::RenderAssetUsages,
    camera::{primitives::Aabb, visibility::NoAutoAabb},
    mesh::{
        VertexAttributeValues,
        skinning::{SkinnedMesh, SkinnedMeshInverseBindposes},
    },
    prelude::*,
};
use eq_client_assets::characters::{CharacterAsset, STANDING_CLIP};
use eq_client_core::world::Motion;

#[cfg(test)]
mod own_jump_tests;
use std::sync::Arc;

use super::{create_render_primitives, create_texture_images};

#[derive(Component)]
pub(super) struct AnimatedCharacter {
    pub(super) asset: Arc<CharacterAsset>,
    /// The entities its bones' joints are, in bone order: what the GPU
    /// places its vertices by.
    joints: Vec<Entity>,
    /// The entities drawing the primitives.
    pub(super) parts: Vec<Part>,
    /// The gear last drawn and whether its helm showed, if dressed yet.
    pub(super) dressed: Option<(eq_client_core::outfit::Appearance, bool)>,
    /// The entity the parts hang from; held items hang from it too.
    pub(super) model: Entity,
    /// The render layers the model draws on.
    pub(super) layers: bevy::camera::visibility::RenderLayers,
    /// Items in the primary and secondary hands.
    pub(super) held: [Option<Held>; 2],
    /// Where held items attach in the latest pose, in `Attachment` order.
    pub(super) attachments: [Option<Mat4>; 3],
    /// Per asset primitive, whether its piece is drawn; hidden ones are not
    /// posed.
    pub(super) shown: Vec<bool>,
    elapsed: f32,
    since_pose: f32,
    moving_for: f32,
    /// Where it stood when last posed, and the boat or lift it stood on then; none
    /// before its first pose, so a character newly drawn at its place is not
    /// taken for moving there.
    previous_position: Option<Footing>,
    clip: (&'static str, bool),
    /// While it stands up from sitting: the time in the sitting clip it is
    /// drawn at, running back towards the clip's start. See [`rising`].
    rise: Option<f32>,
    /// The swings the server sent for the spawn drawn.
    swings: Swings,
    /// Whether the last sampled pose showed a one-shot gesture.
    showing_gesture: bool,
    /// How far the model hangs above its root, in the root's units: what
    /// lifts a pose's top to the root's [`super::names::Overhead`].
    lift: f32,
    /// How many times its authored size the model is drawn under its root:
    /// 1 where the root itself carries the drawn scale (spawns drawn by
    /// [`spawn_prepared`]), the drawn scale for the player's own model,
    /// whose root is its movement body.
    scale: f32,
    /// Where its soles are in the model's own frame: the lowest point it
    /// reaches standing.
    pub(super) soles: f32,
    /// How far under its root its soles hang, in the root's units.
    feet: f32,
    /// How fast its clip plays, times its own speed: the swim clip's goes
    /// with the swimmer's speed ([`swim_rate`]).
    rate: f32,
    /// How much longer it counts as moving across for the swim, as
    /// `moving_for` holds the walk ([`held_swim`]).
    swimming_for: f32,
    /// When its soles were last logged while it stood still.
    measured: Option<std::time::Instant>,
}

/// A corpse: drawn with its race's model, falling from when it died if the
/// player saw it die, else lying as it fell; where the setting is on, along
/// the floor under it ([`lie`]).
#[derive(Component, Clone, Copy, Debug, Default)]
pub(super) struct Corpse {
    /// When it died, for a death the player saw.
    pub(super) fell: Option<std::time::Instant>,
    /// How far its body lies from its soles along the way it faces, in
    /// world units, negative where it lies behind them
    /// ([`PreparedCharacter::lying`] scaled as drawn); None for a model
    /// without a death clip, which never leans.
    pub(super) length: Option<f32>,
    /// How it leans to lie along the floor under it, found when it is first
    /// drawn and again when a report moves it; None until then, or without
    /// a floor to find it on.
    pub(super) tilt: Option<eq_client_core::Tilt>,
}

impl Corpse {
    /// Seconds since it fell: for one that arrived dead, a time long past,
    /// so it lies rather than falling each time it is drawn.
    fn lying(self, now: std::time::Instant) -> f32 {
        self.fell.map_or(1.0e6, |fell| {
            now.saturating_duration_since(fell).as_secs_f32()
        })
    }
}

impl Corpse {
    /// How much of its lean it shows: it leans into the floor as it falls,
    /// over the death clip's `seconds`, and one that arrived dead leans all
    /// the way from its first frame.
    fn leaning(self, now: std::time::Instant, seconds: Option<f32>) -> f32 {
        let lying = self.lying(now);
        seconds
            .filter(|seconds| *seconds > 0.0)
            .map_or(1.0, |seconds| (lying / seconds).clamp(0.0, 1.0))
    }
}

/// The death clip, whose last frame is the body lying on the ground.
const DEATH: (&str, bool) = ("D05", true);

/// How high over a corpse's position its name shows.
pub(super) const CORPSE_NAME_HEIGHT: f32 = 1.5;

/// One drawn primitive of a character instance.
pub(super) struct Part {
    /// Index into the asset's primitives and base material names.
    pub(super) index: usize,
    /// The entity drawing it.
    pub(super) entity: Entity,
    /// Its material in the base look.
    pub(super) base: Handle<StandardMaterial>,
}

/// An item drawn in a hand.
pub(super) struct Held {
    /// The item's model number, such as 10 for `IT10`.
    pub(super) number: u32,
    /// The entity drawing it.
    pub(super) entity: Entity,
    /// Where it attaches.
    pub(super) point: eq_client_assets::characters::Attachment,
}

/// Marks a held item's entity, which follows its attachment point.
#[derive(Component)]
pub(super) struct HeldItem;

/// Marks a bone's joint, which animation moves.
#[derive(Component)]
pub(super) struct Joint;

/// Joints, moved by their character's animation.
type Joints<'w, 's> = Query<
    'w,
    's,
    &'static mut Transform,
    (With<Joint>, Without<AnimatedCharacter>, Without<HeldItem>),
>;

/// Held items, placed and shown by their character's animation.
type HeldItems<'w, 's> = Query<
    'w,
    's,
    (&'static mut Transform, &'static mut Visibility),
    (With<HeldItem>, Without<AnimatedCharacter>),
>;

/// Where the models were last placed, and the zone's floors: what a look's
/// debug lines measure the drawn soles by.
type Placed<'w, 's> = (
    Query<'w, 's, &'static GlobalTransform>,
    Option<Res<'w, super::Collision>>,
);

/// The model a movement root wears, for views that draw it again elsewhere.
#[derive(Component)]
pub(super) struct Model(pub PreparedCharacter);

/// Attaches the model to the movement root while keeping feet at terrain
/// height: `feet_offset` under the root in the root's units, the model drawn
/// at `scale` times its authored size. The root is the player's movement
/// body, so it stays unscaled and the model alone carries the scale.
pub(super) fn spawn(
    commands: &mut Commands,
    parent: Entity,
    prepared: PreparedCharacter,
    feet_offset: f32,
    scale: f32,
) {
    hang(
        commands,
        parent,
        &prepared,
        (feet_offset, scale),
        &bevy::camera::visibility::RenderLayers::default(),
    );
    commands.entity(parent).insert(Model(prepared));
}

/// Shared immutable model, mesh, texture, and material data for nearby
/// instances: every instance draws the same meshes, each placed by its own
/// joints.
#[derive(Clone)]
pub(super) struct PreparedCharacter {
    asset: Arc<CharacterAsset>,
    /// Drawable primitives, each with the index of its asset primitive, which
    /// also indexes its skin and base material name.
    primitives: Vec<(usize, Handle<Mesh>, Handle<StandardMaterial>)>,
    /// The model's inverse bind poses: identities, as its vertices are
    /// already bone-local.
    bindposes: Handle<SkinnedMeshInverseBindposes>,
    /// The lowest point its base pieces reach standing, which its soles
    /// hang by.
    soles: f32,
    /// How far its body lies from its soles along the way it faces, in
    /// model units, in the death clip's last frame ([`lying_length`]).
    lying: Option<f32>,
    /// A box every pose stays inside ([`posed_bounds`]).
    bounds: Aabb,
}

/// The stores a model's textures, meshes, materials and bind poses go in.
pub(super) type ModelStores<'a> = (
    &'a mut Assets<Image>,
    &'a mut Assets<Mesh>,
    &'a mut Assets<StandardMaterial>,
    &'a mut Assets<SkinnedMeshInverseBindposes>,
);

impl PreparedCharacter {
    pub fn height(&self) -> f32 {
        self.asset.height()
    }

    /// How far its body lies from its soles along the way it faces, in
    /// model units, negative where it lies behind them, read once from the
    /// death clip's last frame; None for a model without that clip.
    pub fn lying(&self) -> Option<f32> {
        self.lying
    }
}

/// How far a model's body lies from its soles along the way it faces, in
/// model units, in the death clip's last frame: of the base pieces' reach
/// behind and ahead along the heading axis in the model's frame, from its
/// soles' vertical, the farther, negative where that is behind. The pose
/// says which way the body falls, not an assumption. None for a model
/// without the death clip, or with no reach either way.
fn lying_length(asset: &CharacterAsset) -> Option<f32> {
    let (clip, _) = DEATH;
    let seconds = asset.clip_seconds(clip)?;
    // The model is turned by `model_yaw` to face its root's +Z.
    let axis = Quat::from_rotation_y(-eq_client_core::model_yaw()) * Vec3::Z;
    let (behind, ahead) = asset.extent(&asset.joints(clip, seconds, false), axis)?;
    let length = if ahead >= -behind { ahead } else { behind };
    (length.is_finite() && length != 0.0).then_some(length)
}

/// Where the meshes of models hung under a spawn, its body and the items it
/// holds, keep their data: in the main world as well as for drawing, since
/// clicks are picked against them there.
pub(super) const ON_A_SPAWN: RenderAssetUsages =
    RenderAssetUsages::MAIN_WORLD.union(RenderAssetUsages::RENDER_WORLD);

/// Uploads a model's textures and meshes once, each mesh holding its
/// vertices bone-local with the bone that places them. None, with a
/// warning, for a model the GPU cannot skin: more bones than a skin may
/// have joints, or a skin that does not match its mesh.
pub(super) fn prepare(
    asset: CharacterAsset,
    (images, meshes, materials, bindposes): ModelStores,
) -> Option<PreparedCharacter> {
    let bones = asset.bone_count();
    if bones > bevy::pbr::MAX_JOINTS {
        warn!(
            model = asset.name,
            bones, "Model not drawn: more bones than a skin may have joints"
        );
        return None;
    }
    let textures = create_texture_images(asset.textures.clone(), images);
    // Empty primitives draw nothing; the rest keep their asset index.
    let drawn: Vec<usize> = (0..asset.primitives.len())
        .filter(|index| {
            let primitive = &asset.primitives[*index];
            !primitive.indices.is_empty() && !primitive.positions.is_empty()
        })
        .collect();
    let rendered = create_render_primitives(
        drawn
            .iter()
            .map(|index| asset.primitives[*index].clone())
            .collect(),
        &[],
        &textures,
        meshes,
        materials,
        true,
        ON_A_SPAWN,
    );
    for (index, (handle, _)) in drawn.iter().zip(&rendered) {
        let skinned = meshes
            .get_mut(handle)
            .and_then(|mut mesh| asset.skin(*index).and_then(|skin| bind(&mut mesh, skin)));
        if skinned.is_none() {
            warn!(
                model = asset.name,
                primitive = index,
                "Model not drawn: a skin does not match its mesh"
            );
            for (handle, _) in &rendered {
                meshes.remove(handle);
            }
            return None;
        }
    }
    let soles = asset.standing_bottom().unwrap_or_default();
    let lying = lying_length(&asset);
    let bounds = posed_bounds(&asset);
    let inverse = asset
        .inverse_bind()
        .map_or_else(|| vec![Mat4::IDENTITY; bones], <[Mat4]>::to_vec);
    Some(PreparedCharacter {
        soles,
        lying,
        bounds,
        asset: Arc::new(asset),
        primitives: drawn
            .into_iter()
            .zip(rendered)
            .map(|(index, (mesh, material))| (index, mesh, material))
            .collect(),
        bindposes: bindposes.add(SkinnedMeshInverseBindposes::from(inverse)),
    })
}

/// Gives a mesh its skin: its vertices bone-local, each with its one bone
/// at full weight, and the bounds the joints carry it within. None when the
/// skin and the mesh differ in their vertices.
pub(super) fn bind(mesh: &mut Mesh, skin: eq_client_assets::characters::SkinBind) -> Option<()> {
    let vertices = mesh.count_vertices();
    let normals = mesh.contains_attribute(Mesh::ATTRIBUTE_NORMAL);
    if skin.positions.len() != vertices
        || skin.bones.len() < vertices
        || (normals && skin.normals.len() != vertices)
    {
        return None;
    }
    let (joints, weights) = if let Some(influences) = skin.influences {
        if influences.len() != vertices {
            return None;
        }
        influences
            .iter()
            .map(|vertex| (vertex.joints, vertex.weights))
            .unzip()
    } else {
        let joints = skin.bones[..vertices]
            .iter()
            .map(|bone| Some([u16::try_from(*bone).ok()?, 0, 0, 0]))
            .collect::<Option<Vec<_>>>()?;
        (joints, vec![[1.0_f32, 0.0, 0.0, 0.0]; vertices])
    };
    mesh.insert_attribute(Mesh::ATTRIBUTE_POSITION, skin.positions.to_vec());
    if normals {
        mesh.insert_attribute(Mesh::ATTRIBUTE_NORMAL, skin.normals.to_vec());
    }
    mesh.insert_attribute(
        Mesh::ATTRIBUTE_JOINT_INDEX,
        VertexAttributeValues::Uint16x4(joints),
    );
    mesh.insert_attribute(Mesh::ATTRIBUTE_JOINT_WEIGHT, weights);
    mesh.generate_skinned_mesh_bounds().ok()
}

/// Creates an independently animated instance sharing its model's meshes,
/// textures and materials.
pub(super) fn spawn_prepared(
    commands: &mut Commands,
    parent: Entity,
    prepared: &PreparedCharacter,
    feet_offset: f32,
) {
    spawn_on_layers(
        commands,
        parent,
        prepared,
        feet_offset,
        &bevy::camera::visibility::RenderLayers::default(),
    );
}

/// As [`spawn_prepared`], drawn only by cameras that see one of `layers`.
pub(super) fn spawn_on_layers(
    commands: &mut Commands,
    parent: Entity,
    prepared: &PreparedCharacter,
    feet_offset: f32,
    layers: &bevy::camera::visibility::RenderLayers,
) {
    hang(commands, parent, prepared, (feet_offset, 1.0), layers);
}

/// A box every pose of the model stays inside, about its origin: the
/// farthest any joint reaches in any clip, sampled fifteen times a second,
/// plus the farthest any vertex sits from its bone, with a tenth to spare
/// between samples. Working each part's box from its joints every frame,
/// as Bevy can, cost more than half a millisecond in a busy zone.
fn posed_bounds(asset: &CharacterAsset) -> Aabb {
    const STEP: f32 = 1.0 / 15.0;
    let body = (0..asset.primitives.len())
        .filter_map(|index| asset.skin(index))
        .flat_map(|skin| skin.positions)
        .map(|position| Vec3::from(*position).length())
        .fold(0.0, f32::max);
    let reach = |mut joints: Vec<Mat4>| {
        if let Some(inverse) = asset.inverse_bind() {
            for (joint, bind) in joints.iter_mut().zip(inverse) {
                *joint *= *bind;
            }
        }
        joints
            .iter()
            .map(|joint| {
                let scale = joint
                    .x_axis
                    .truncate()
                    .length()
                    .max(joint.y_axis.truncate().length())
                    .max(joint.z_axis.truncate().length());
                joint.w_axis.truncate().length() + body * scale
            })
            .fold(0.0, f32::max)
    };
    let mut farthest = reach(asset.joints("", 0.0, true));
    for code in asset.animation_codes() {
        let length = asset.clip_seconds(code).unwrap_or_default();
        let mut seconds: f32 = 0.0;
        loop {
            farthest = farthest.max(reach(asset.joints(code, seconds.min(length), false)));
            if seconds >= length {
                break;
            }
            seconds += STEP;
        }
    }
    let farthest = farthest * 1.1;
    Aabb::from_min_max(Vec3::splat(-farthest), Vec3::splat(farthest))
}

/// Hangs the model under `parent` with its soles `feet_offset` under it, in
/// the parent's units, drawn at `scale` times its authored size.
fn hang(
    commands: &mut Commands,
    parent: Entity,
    prepared: &PreparedCharacter,
    (feet_offset, scale): (f32, f32),
    layers: &bevy::camera::visibility::RenderLayers,
) {
    let asset = prepared.asset.clone();
    let (_, top) = asset.span().unwrap_or_default();
    let bounds = prepared.bounds;
    // The soles hang by the lowest point the model reaches standing, as it
    // is drawn, not by its base pose's (inferred, item 6.277).
    let lift = -feet_offset - prepared.soles * scale;
    // Until gear says otherwise, only the base body and bare head show.
    let shown: Vec<bool> = asset.pieces.iter().map(|piece| piece.base()).collect();
    let mut parts = Vec::with_capacity(prepared.primitives.len());
    let mut joints = Vec::with_capacity(asset.bone_count());
    let child = commands
        .spawn((
            // Classic character meshes face heading 0 as stored, like all WLD
            // geometry (installed HUM/ERM/ELM/DWM toes extend along it), not
            // the movement root's +Z. Keep protocol heading on the root and
            // turn the model once here.
            Transform::from_xyz(0.0, lift, 0.0)
                .with_rotation(Quat::from_rotation_y(eq_client_core::model_yaw()))
                .with_scale(Vec3::splat(scale)),
            Visibility::Inherited,
        ))
        .with_children(|parent| {
            // The joints hang from the model beside its parts, in the base
            // pose until the first pose moves them.
            for joint in asset.joints("", 0.0, true) {
                joints.push(parent.spawn((Joint, Transform::from_matrix(joint))).id());
            }
            for (index, mesh, material) in &prepared.primitives {
                let visibility = if shown.get(*index).copied().unwrap_or(true) {
                    Visibility::Inherited
                } else {
                    Visibility::Hidden
                };
                let part = parent
                    .spawn((
                        Mesh3d(mesh.clone()),
                        MeshMaterial3d(material.clone()),
                        SkinnedMesh {
                            inverse_bindposes: prepared.bindposes.clone(),
                            joints: joints.clone(),
                        },
                        // NoAutoAabb keeps the box: Bevy would put the mesh's own back.
                        (bounds, NoAutoAabb),
                        visibility,
                        layers.clone(),
                    ))
                    .id();
                parts.push(Part {
                    index: *index,
                    entity: part,
                    base: material.clone(),
                });
            }
        })
        .id();
    commands
        .entity(parent)
        .add_child(child)
        // The model hangs with its soles at the feet, so its top is this far
        // above the root until the first pose places it.
        .insert(super::names::Overhead(top * scale + lift))
        .insert(AnimatedCharacter {
            asset,
            joints,
            parts,
            dressed: None,
            model: child,
            layers: layers.clone(),
            held: [None, None],
            attachments: [None; 3],
            shown,
            elapsed: 0.0,
            since_pose: 0.0,
            moving_for: 0.0,
            feet: feet_offset,
            rate: 1.0,
            swimming_for: 0.0,
            previous_position: None,
            clip: (STANDING_CLIP, false),
            rise: None,
            swings: Swings::default(),
            showing_gesture: false,
            lift,
            scale,
            soles: prepared.soles,
            measured: None,
        });
}

/// The characters the animation poses, with what decides their clip: the
/// spawn they draw, whether they are the player, and whether a corpse and
/// when it fell; and
/// where their name goes.
type Animated<'w, 's> = Query<
    'w,
    's,
    (
        &'static Transform,
        &'static mut AnimatedCharacter,
        Option<&'static mut super::names::Overhead>,
        Option<&'static super::entities::RemoteEntity>,
        Has<super::Player>,
        Option<&'static Corpse>,
    ),
>;

type PoseContext<'w, 's> = (
    Option<Res<'w, super::Collision>>,
    Option<Res<'w, super::options::OptionsState>>,
    Query<
        'w,
        's,
        &'static Transform,
        (With<super::OrbitCamera>, Without<Joint>, Without<HeldItem>),
    >,
);

/// Updates local animation only; it cannot send movement or gameplay commands.
#[allow(clippy::needless_pass_by_value)]
#[allow(
    clippy::too_many_lines,
    reason = "keep one animation frame's death, equipment and pose ordering together"
)]
pub(super) fn animate(
    time: Res<Time>,
    (online, spells, controls): (
        Res<super::online::OnlineState>,
        Res<super::spellbook::SpellNames>,
        Option<Res<super::motion::Controls>>,
    ),
    (collision, options, camera): PoseContext,
    mut characters: Animated,
    mut held_items: HeldItems,
    (mut joints, placed): (Joints, Placed),
) {
    let now = std::time::Instant::now();
    let world = online.world();
    let measuring = bevy::log::tracing::enabled!(bevy::log::Level::DEBUG);
    let lod = options
        .as_deref()
        .map(|options| &options.options.presentation);
    let eye = camera.single().ok().map(|camera| camera.translation);
    for (transform, mut character, overhead, remote, own, corpse) in &mut characters {
        let id = remote.map(|entity| entity.id).or_else(|| {
            own.then(|| world.player().map(|player| player.spawn_id))
                .flatten()
        });
        let posture = id.and_then(|id| world.posture(id));
        let footing = Footing {
            at: transform.translation,
            carrier: own
                .then(|| {
                    controls
                        .as_deref()
                        .and_then(super::motion::Controls::drawn_carrier)
                })
                .flatten(),
            lift: own
                .then(|| {
                    controls
                        .as_deref()
                        .and_then(super::motion::Controls::drawn_lift)
                })
                .flatten(),
        };
        let drawn_moving = character
            .previous_position
            .is_some_and(|previous| moved(previous, footing) > 0.0001);
        let dt = time.delta_secs().min(0.1);
        let drawn_horizontal = character.previous_position.map_or(0.0, |previous| {
            let step = footing.at - previous.at;
            step.x.hypot(step.z) / dt.max(f32::EPSILON)
        });
        character.previous_position = Some(footing);
        // Another spawn moves or stands by its latest report, as the program
        // picks from the spawn's own velocity (read R38); one the world has
        // no record of goes by its drawn motion.
        let reported = match remote.and_then(|remote| world.spawn(remote.id)) {
            Some(spawn) if !own => Some(reported(&spawn.state)),
            _ => None,
        };
        let moving = reported.map_or(drawn_moving, |reported| reported != Reported::Still);
        // How fast it moves across, for the swim: another spawn's report;
        // the player's own wet velocity where the water step runs, as the
        // program reads the actor's own velocity (read R43), else its drawn
        // step.
        let swimming_speed = match remote.and_then(|remote| world.spawn(remote.id)) {
            Some(spawn) if !own => {
                let [x, y, _] = spawn.state.velocity;
                let speed = x.hypot(y);
                if spawn.state.forward == 0.0 {
                    speed
                } else {
                    speed.max(REPORTED_MOVING)
                }
            }
            _ => controls
                .as_deref()
                .and_then(super::motion::Controls::wet_speed)
                .unwrap_or(drawn_horizontal),
        };
        // The latest of the spawn's swing and its completed cast, which
        // plays its spell's casting gesture.
        let latest = id.and_then(|id| {
            let swing = world.motion_of(id);
            let cast = world.completed_cast_of(id).and_then(|done| {
                Some(Motion {
                    count: done.count,
                    action: spells.casting_animation(u32::from(done.spell_id))?,
                    speed: 1.0,
                })
            });
            swing
                .into_iter()
                .chain(cast)
                .max_by_key(|motion| motion.count)
        });
        let new_gesture = character.swings.follow(latest, dt);
        if posture == Some(eq_client_core::PostureState::Frozen)
            && corpse.is_none()
            && !(own && world.is_dead())
        {
            continue;
        }
        character.elapsed += dt * character.rate;
        character.since_pose += dt;
        character.moving_for = if moving {
            0.15
        } else {
            (character.moving_for - dt).max(0.0)
        };
        let (swimming_for, swim_choice) = held_swim(character.swimming_for, swimming_speed, dt);
        character.swimming_for = swimming_for;
        // A corpse seen dying falls from its death; one that arrived dead
        // lies in the death clip's last frame.
        let lying = corpse.map(|corpse| corpse.lying(now)).or_else(|| {
            if own {
                world
                    .death_since()
                    .map(|since| now.saturating_duration_since(since).as_secs_f32())
            } else {
                None
            }
        });
        let own_pose = own
            .then(|| {
                controls
                    .as_deref()
                    .and_then(super::motion::Controls::drawn_pose)
            })
            .flatten();
        let stopped = own_pose == Some(super::motion::pose::Snapshot::default())
            && matches!(character.clip.0, "L01" | "L02");
        let distance = remote
            .and(eye)
            .map(|eye| eye.distance(transform.translation));
        let pose_due = character.since_pose >= crate::display_options::pose_interval(lod, distance);
        let gesture = if (pose_due || new_gesture || character.showing_gesture)
            && lying.is_none()
            && !posed(posture)
        {
            character
                .swings
                .gesture(|clip| character.asset.clip_seconds(clip))
        } else {
            None
        };
        // Pose at a gesture's start and end even between the regular samples.
        // A short swing can otherwise expire without ever reaching the joints.
        let showing_gesture = gesture.is_some();
        let gesture_changed =
            showing_gesture != character.showing_gesture || (showing_gesture && new_gesture);
        if !pose_due && !gesture_changed && !stopped {
            continue;
        }
        character.showing_gesture = showing_gesture;
        let step = std::mem::take(&mut character.since_pose);
        let (selected, pinned) = character.next_clip(lying, posture, gesture, step);
        // In water the program swims or treads (0x44fa8f; read R43).
        let race = if own {
            world.player().map(|player| player.race)
        } else {
            remote
                .and_then(|remote| world.spawn(remote.id))
                .map(|spawn| spawn.state.race)
        };
        let water = collision
            .as_deref()
            .and_then(|collision| collision.0.as_ref())
            .map_or(Water::Dry, |collision| {
                water_at(
                    collision,
                    transform.translation,
                    character.feet * transform.scale.y,
                )
            });
        let selected = if pinned.is_none() {
            wet_clip(
                selected,
                (water, swim_choice, race),
                character.clip,
                |clip| character.asset.clip_seconds(clip).is_some(),
            )
        } else {
            selected
        };
        let selected = if own && pinned.is_none() && water == Water::Dry {
            own_pose.map_or(selected, |pose| {
                own_air_clip(selected, pose, |clip| {
                    character.asset.clip_seconds(clip).is_some()
                })
            })
        } else {
            selected
        };
        let selected = paced(
            selected,
            character.clip,
            &character.asset,
            (world, id, own, controls.as_deref()),
        );
        let selected = match reported {
            Some(Reported::Airborne(clip)) => in_the_air(selected, clip, |clip| {
                character.asset.clip_seconds(clip).is_some()
            }),
            _ => selected,
        };
        let changed = selected != character.clip;
        if changed {
            character.clip = selected;
            character.elapsed = 0.0;
        }
        character.rate = if selected.0 == SWIM_CLIP {
            swim_rate(swimming_speed)
        } else {
            1.0
        };
        if let Some(seconds) = pinned {
            character.elapsed = seconds;
        }
        let (clip, held) = selected;
        let posed = character.asset.joints(clip, character.elapsed, !held);
        if measuring {
            log_soles(
                &mut character,
                (id, id.and_then(|id| world.spawn(id)), remote),
                (&posed, &placed),
                (transform.translation, changed, now),
            );
        }
        let attachments = character.asset.attachments(&posed);
        // The name rides just over the head as the pose moves it (inferred,
        // a recording item); a corpse's stays where its lying body puts it.
        if let (Some(mut overhead), Some(top), None) = (
            overhead,
            character.asset.top(&posed, &character.shown),
            lying,
        ) {
            overhead.set_if_neq(character.overhead(top));
        }
        // Held items follow their hand or shield point, and stay hidden on a
        // skeleton without one rather than sitting at the model's origin.
        character.attachments = attachments;
        for item in character.held.iter().flatten() {
            let Ok((mut placed, mut shown)) = held_items.get_mut(item.entity) else {
                continue;
            };
            let point = attachments[item.point.index()];
            if let Some(point) = point {
                *placed = Transform::from_matrix(point);
            }
            let visibility = if point.is_some() {
                Visibility::Inherited
            } else {
                Visibility::Hidden
            };
            shown.set_if_neq(visibility);
        }
        // The GPU places the vertices by the joints; no mesh changes.
        for (entity, joint) in character.joints.iter().zip(&posed) {
            if let Ok(mut transform) = joints.get_mut(*entity) {
                transform.set_if_neq(Transform::from_matrix(*joint));
            }
        }
    }
}

impl AnimatedCharacter {
    pub(super) fn effect_pose(&self) -> (&'static str, f32, Option<f32>) {
        let (clip, held) = self.clip;
        let loop_length = (!held).then(|| self.asset.clip_seconds(clip)).flatten();
        (clip, self.elapsed, loop_length)
    }

    pub(super) fn bone_entity(&self, index: usize) -> Option<Entity> {
        self.joints.get(index).copied()
    }

    /// The clip it shows next and the time in it when that is pinned, as
    /// [`chosen_clip`] picks it, carrying a rise from sitting on by the
    /// `step` seconds since its last pose.
    fn next_clip(
        &mut self,
        lying: Option<f32>,
        posture: Option<eq_client_core::PostureState>,
        gesture: Option<Gesture>,
        step: f32,
    ) -> ((&'static str, bool), Option<f32>) {
        let moving = self.moving_for > 0.0;
        self.rise = rising(
            self.rise,
            (self.clip, self.elapsed, step),
            self.asset.clip_seconds(SITTING_CLIP.0),
            lying.is_some() || moving || gesture.is_some() || posed(posture),
        );
        chosen_clip(lying, posture, moving, gesture, self.rise)
    }

    /// The casting gesture it is playing, if any: the seconds since it began
    /// and the seconds left of its clip.
    pub(super) fn casting_gesture(&self) -> Option<(f32, f32)> {
        let (motion, since) = self.swings.latest?;
        if !(42..=44).contains(&motion.action) {
            return None;
        }
        let length = |clip: &str| self.asset.clip_seconds(clip);
        let gesture = self.swings.gesture(length)?;
        Some((since, (length(gesture.clip)? - gesture.at) / motion.speed))
    }
}

impl AnimatedCharacter {
    /// Where its name rides over its root when its pose's top is `top`, in
    /// the model's own units.
    fn overhead(&self, top: f32) -> super::names::Overhead {
        super::names::Overhead(top * self.scale + self.lift)
    }

    /// Where its model hangs from its root, leaning by `tilt` about its
    /// soles' point under the root, which stays where the root puts it.
    /// Upright, exactly as it was first hung.
    fn hung(&self, tilt: eq_client_core::Tilt) -> Transform {
        let upright = Transform::from_xyz(0.0, self.lift, 0.0)
            .with_rotation(Quat::from_rotation_y(eq_client_core::model_yaw()))
            .with_scale(Vec3::splat(self.scale));
        if tilt.upright() {
            return upright;
        }
        let turn = tilt.rotation();
        let soles = Vec3::Y * (self.lift + self.soles * self.scale);
        Transform {
            translation: soles + turn * (upright.translation - soles),
            rotation: turn * upright.rotation,
            ..upright
        }
    }
}

/// Lays each drawn corpse along the floor under it, where the
/// quality-of-life setting is on ([`Fix::CorpsesAlongGround`]): its model
/// leans about its soles by the tilt found for it, heading × pitch × roll
/// with its root's heading, a share of it while it falls. Off, or with no
/// tilt found, it lies level as before. Adam's choice (10-20); what the
/// official client does is inferred, checklist item 6.282.
///
/// [`Fix::CorpsesAlongGround`]: eq_client_core::qol::Fix::CorpsesAlongGround
#[allow(clippy::needless_pass_by_value)] // Bevy system parameters are value wrappers.
pub(super) fn lie(
    options: Res<crate::options::OptionsState>,
    corpses: Query<(&AnimatedCharacter, &Corpse)>,
    mut models: Query<&mut Transform>,
) {
    let on = options
        .options
        .qol
        .on(eq_client_core::qol::Fix::CorpsesAlongGround);
    let now = std::time::Instant::now();
    for (character, corpse) in &corpses {
        let tilt = corpse
            .tilt
            .filter(|_| on)
            .map(|tilt| tilt.share(corpse.leaning(now, character.asset.clip_seconds(DEATH.0))))
            .unwrap_or_default();
        if let Ok(mut model) = models.get_mut(character.model) {
            model.set_if_neq(character.hung(tilt));
        }
    }
}

/// Logs at debug level where a posed character's soles are drawn: on its
/// "Clip" line when its clip changed, and once a second while a remote
/// spawn stands where its latest report left it, with how far its root is
/// drawn across the ground from that report, for reading a shot taken then
/// against. It changes nothing drawn.
fn log_soles(
    character: &mut AnimatedCharacter,
    (id, spawn, remote): (
        Option<u16>,
        Option<&eq_client_core::world::Spawn>,
        Option<&super::entities::RemoteEntity>,
    ),
    (posed, (placed, collision)): (&[Mat4], &Placed),
    (root, changed, now): (Vec3, bool, std::time::Instant),
) {
    let feet = remote.and_then(super::entities::RemoteEntity::feet);
    let (clip, held) = character.clip;
    let model = placed.get(character.model).ok();
    let floors = collision
        .as_ref()
        .and_then(|collision| collision.0.as_ref());
    let soles = || {
        let reach = spawn.and(feet).unwrap_or(0.0);
        DrawnSoles::of(&character.asset, model?, posed, floors, reach)
    };
    if changed {
        // Which clip a drawn spawn plays and where its soles are drawn in
        // it, for reading a look against.
        let soles = soles();
        debug!(
            spawn = id,
            clip,
            held,
            soles = soles.as_ref().map(bevy::log::tracing::field::display),
            "Clip"
        );
    }
    let (Some(id), Some(spawn), true) = (id, spawn, feet.is_some()) else {
        return;
    };
    let since = now.saturating_duration_since(spawn.reported);
    let still = spawn.state.velocity.iter().all(|speed| *speed == 0.0);
    let due = character
        .measured
        .is_none_or(|last| now.saturating_duration_since(last) >= STILL_EVERY);
    if !(still && since <= STILL_FOR && due) {
        return;
    }
    let reported = Vec3::from_array(eq_client_core::render_position(spawn.state.position));
    let across = Vec2::new(root.x, root.z).distance(Vec2::new(reported.x, reported.z));
    let soles = soles().map_or_else(|| "none".to_owned(), |soles| soles.to_string());
    character.measured = Some(now);
    debug!(
        "spawn {id} still {:.1} s after its report in {clip}: root {across:.2} across \
         from the report, soles {soles}",
        since.as_secs_f32(),
    );
}

/// How often a still spawn's soles are logged, and for how long after its
/// latest report.
const STILL_EVERY: std::time::Duration = std::time::Duration::from_secs(1);
const STILL_FOR: std::time::Duration = std::time::Duration::from_secs(30);

/// Where a posed character's soles are drawn and the floor under them, in
/// the renderer's frame, for a debug line a look reads; it changes nothing
/// drawn.
#[derive(Clone, Copy, Debug, PartialEq)]
struct DrawnSoles {
    /// The height of the lowest point of its base pieces.
    height: f32,
    /// The collision floor nearest that point, straight under or over it,
    /// within the reach it was looked for in.
    floor: Option<f32>,
}

impl DrawnSoles {
    /// The soles of `posed` hung from the model where it was last placed
    /// (its `GlobalTransform`, as the GPU places the vertices by, one frame
    /// old), and the floor of `floors` nearest them within `reach` either
    /// way. None for a model without base pieces.
    fn of(
        asset: &CharacterAsset,
        model: &GlobalTransform,
        posed: &[Mat4],
        floors: Option<&eq_client_core::movement::CollisionWorld>,
        reach: f32,
    ) -> Option<Self> {
        let model = model.to_matrix();
        let hung: Vec<Mat4> = posed.iter().map(|joint| model * *joint).collect();
        let lowest = asset.bottom(&hung)?;
        let floor = floors.and_then(|floors| floors.nearest_ground(lowest, reach, reach));
        Some(Self {
            height: lowest.y,
            floor,
        })
    }
}

impl std::fmt::Display for DrawnSoles {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self.floor {
            Some(floor) => write!(
                f,
                "{:.2}, {:+.2} from the floor at {floor:.2}",
                self.height,
                self.height - floor
            ),
            None => write!(f, "{:.2} with no floor in reach", self.height),
        }
    }
}

/// What a character plays once over its stance and walk: a swing the
/// server sent, or the casting gesture of a cast it completed.
#[derive(Clone, Copy, Debug, PartialEq)]
struct Gesture {
    /// The clip, such as `C05`.
    clip: &'static str,
    /// Time in the clip after applying the playback speed.
    at: f32,
}

/// The swings the server sent for one character and the casts it completed,
/// as its animation follows them.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
struct Swings {
    /// Whether the character has followed the world's motions yet.
    followed: bool,
    /// The latest cue and the wall-clock seconds since it came.
    latest: Option<(Motion, f32)>,
}

impl Swings {
    /// Follows the world's latest swing or completed cast for the
    /// character over a frame of `dt` seconds. A new one starts from its
    /// beginning, two alike in a row included. Returns true for a new cue.
    /// A cue already retained when the character is first drawn is treated as over.
    fn follow(&mut self, news: Option<Motion>, dt: f32) -> bool {
        let latest = self.latest.map(|(motion, since)| (motion, since + dt));
        let news = news.filter(|motion| latest.is_none_or(|(last, _)| last.count != motion.count));
        let new = news.is_some() && self.followed;
        self.latest = if let Some(mut motion) = news {
            // Use authored timing when the cue has no usable rate.
            if !motion.speed.is_finite() || motion.speed <= 0.0 {
                motion.speed = 1.0;
            }
            let since = if new { 0.0 } else { f32::INFINITY };
            Some((motion, since))
        } else {
            latest
        };
        self.followed = true;
        new
    }

    /// What the character plays over its stance: the latest swing or
    /// casting gesture until its clip ends, in the clip the model has for it
    /// (`length` gives none for a clip the model lacks). Nothing plays
    /// during a cast, only once it completes, as the official client does
    /// (checked against it, 10-14).
    fn gesture(&self, length: impl Fn(&str) -> Option<f32>) -> Option<Gesture> {
        let (motion, since) = self.latest?;
        let clip = played_clip(motion.action, |clip| length(clip).is_some())?;
        let at = since * motion.speed;
        (at < length(clip)?).then_some(Gesture { clip, at })
    }
}

/// The sitting clip: sitting down, held on its last frame once seated.
const SITTING_CLIP: (&str, bool) = ("P02", true);

/// Whether the posture is one a character holds a clip for, which a
/// gesture does not play over.
fn posed(posture: Option<eq_client_core::PostureState>) -> bool {
    use eq_client_core::PostureState;
    matches!(
        posture,
        Some(
            PostureState::Sitting
                | PostureState::Lying
                | PostureState::Looting
                | PostureState::Ducking
        )
    )
}

/// Where a character standing up from sitting is drawn in the sitting
/// clip, if it is: the sitting clip played backwards at its own frame
/// timing, once, from the frame the sit left it on, so it rises rather than
/// popping to its stance. `previous` is the rise so far; `shown` the clip
/// last drawn, the time in it and the seconds since that pose; `length` the
/// sitting clip's, if the model has one. `held` is a posture, a gesture,
/// movement or death taking over, which ends the rise at once; sitting again
/// mid-rise resumes the sit from where the rise left it, since the clip
/// drawn is the same and runs on from there.
///
/// Adam's choice (10-20): the official client's stand is inferred to be its
/// sit reversed, at the sit's speed (recording checklist 6.281).
fn rising(
    previous: Option<f32>,
    (shown, elapsed, step): ((&'static str, bool), f32, f32),
    length: Option<f32>,
    held: bool,
) -> Option<f32> {
    if held {
        return None;
    }
    match previous {
        Some(at) => Some(at - step).filter(|at| *at > 0.0),
        None if shown == SITTING_CLIP => length
            .map(|length| elapsed.min(length))
            .filter(|at| *at > 0.0),
        None => None,
    }
}

/// The clip a character shows, and the time in it when that is pinned
/// rather than run on from when the clip was chosen. A corpse plays the
/// death clip from `corpse` seconds since it fell, staying on its last
/// frame, the body lying on the ground (a held clip stays there); one that
/// arrived dead is given a time long past, so it lies rather than falling
/// each time it is drawn (the fall is inferred). Sitting, lying, looting and
/// ducking show their posture; otherwise a swing or a completed cast's
/// gesture plays once over the stance and the walk alike, its clips being
/// the whole body's (inferred). Standing up from sitting comes after the
/// gesture: the sitting clip at the time [`rising`] gives.
fn chosen_clip(
    corpse: Option<f32>,
    posture: Option<eq_client_core::PostureState>,
    moving: bool,
    gesture: Option<Gesture>,
    rise: Option<f32>,
) -> ((&'static str, bool), Option<f32>) {
    if let Some(since) = corpse {
        return (DEATH, Some(since));
    }
    match (gesture, rise) {
        (Some(Gesture { clip, at }), _) if !posed(posture) => ((clip, true), Some(at)),
        (_, Some(at)) if !posed(posture) && !moving => (SITTING_CLIP, Some(at)),
        _ => (posture_clip(posture, moving), None),
    }
}

/// The clip each of the servers' animation numbers plays, from 1, as
/// `EQEmu` documents them (eqemu-docs-v2, docs/server/npc/animations.md);
/// TAKP numbers its animations the same. The codes are the models' own clip
/// names. Inferred: which clip the official client plays for a number is a
/// recording item.
#[rustfmt::skip]
const ACTION_CLIPS: [&str; 73] = [
    // 1 to 11: the weapon swings, kicks and the bow.
    "C01", "C02", "C03", "C04", "C05", "C06", "C07", "C08", "C09", "C10", "C11",
    // 12 to 16: struck, drowning and dying.
    "D01", "D02", "D03", "D04", "D05",
    // 17 to 26: moving about, and standing.
    "L01", "L02", "L03", "L04", "L05", "L06", "L07", "L08", "L09", "O01",
    // 27 to 31: socials.
    "S01", "S02", "S03", "S04", "S05",
    // 32 to 38: stances.
    "P01", "P02", "P03", "P04", "P05", "P06", "P07",
    // 39 to 47: the instruments, the three casting gestures and the monk
    // attacks.
    "T01", "T02", "T03", "T04", "T05", "T06", "T07", "T08", "T09",
    // 48 to 70: socials.
    "S06", "S07", "S08", "S09", "S10", "S11", "S12", "S13", "S14", "S15", "S16", "S17",
    "S18", "S19", "S20", "S21", "S22", "S23", "S24", "S25", "S26", "S27", "S28",
    // 71 to 73: stances.
    "P08", "O02", "O03",
];

/// The clip a server animation number plays; None for a number without one.
fn action_clip(action: u16) -> Option<&'static str> {
    ACTION_CLIPS
        .get(usize::from(action).checked_sub(1)?)
        .copied()
}

/// The clip a model plays for a server animation number: the table's, or
/// where the model lacks it, the lowest-numbered clip of its kind the model
/// has. An attack (1 to 11) stands in with another attack, and a casting
/// gesture (42 to 44) with another casting gesture; anything else the model
/// lacks plays nothing. Inferred, a recording item: `EQEmu`'s documentation
/// notes that a number plays differently from one race's model to
/// another's, and the gnoll's model has no clip for its own hand-to-hand
/// swing, kick or bash.
fn played_clip(action: u16, has: impl Fn(&str) -> bool) -> Option<&'static str> {
    let clip = action_clip(action)?;
    if has(clip) {
        return Some(clip);
    }
    let kin = match action {
        1..=11 => 1..=11,
        42..=44 => 42..=44,
        _ => return None,
    };
    kin.filter_map(action_clip).find(|clip| has(clip))
}

/// Where a drawn character stands: its root, and for the player the boat
/// it is drawn on with that boat's drawn pose, or its supporting lift.
#[derive(Clone, Copy, Debug)]
struct Footing {
    at: Vec3,
    carrier: Option<(
        eq_client_core::movement::CarrierSample,
        eq_client_core::WorldPosition,
    )>,
    lift: Option<u8>,
}

/// How far, squared, a character moved itself between two footings: across
/// the boat it stood on both times (the same spawn incarnation, whichever
/// report drew it), so a boat carrying a still rider is not
/// the rider walking; else across the world. A still rider stands while the
/// boat moves: the program picks moving or idle from the spawn's own
/// velocity, which for a rider leaves out the boat's (0x44fa8f, 0x4bf9b2,
/// read R38). On a supporting lift only horizontal deck travel walks the
/// player, including the step onto it; a fall without that support still
/// goes by world travel.
fn moved(previous: Footing, now: Footing) -> f32 {
    let local = |at: Vec3, pose| {
        let world = eq_client_core::world_position(at.to_array(), 0.0);
        Vec3::from_array(eq_client_core::render_position(
            eq_client_core::movement::carrier_local(pose, world),
        ))
    };
    match (previous.carrier, now.carrier) {
        (Some((was, then)), Some((is, pose)))
            if was.spawn_id == is.spawn_id && was.incarnation == is.incarnation =>
        {
            local(previous.at, then).distance_squared(local(now.at, pose))
        }
        (None, None)
            if now.lift.is_some() && (previous.lift.is_none() || previous.lift == now.lift) =>
        {
            let step = now.at - previous.at;
            step.x * step.x + step.z * step.z
        }
        _ => previous.at.distance_squared(now.at),
    }
}

/// The program's speed unit is units a 50 ms tick, 20 of them a second.
const TICKS_PER_SECOND: f32 = 20.0;

/// The least speed, in units a second, at which a spawn's report says it
/// moves: the program's moving test is a squared speed of 0.01 in units a
/// tick (0x44fa8f, 0x435b36, read R38), so 0.1 a tick.
const REPORTED_MOVING: f32 = 0.1 * TICKS_PER_SECOND;

/// What another spawn's latest report says it does, as the program's
/// picker reads the spawn's own velocity (0x44fa8f, reads R38 and R49-27
/// (b)), in units a tick: a squared speed under 0.01 is idle; at or over
/// it, with x and y both under 0.001, it moves only up or down; else it
/// moves. A rider's report leaves out the boat it stands on, so one
/// standing on a moving ferry stands.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Reported {
    Still,
    Moving,
    /// Only up or down, with the clip the picker plays for it.
    Airborne(&'static str),
}

/// [`Reported`] for another spawn's latest report. Forward input counts
/// as moving too: the movement step turns a spawn's input speed into its
/// velocity (0x4bfe0f, read R39 C), and servers that send no deltas move
/// their spawns on the input alone (inferred, recording checklist 6.481).
/// Straight up or down plays the program's animation 0x15 below a vertical
/// speed of -2.25 a tick and 0x14 otherwise, 0x13 for race 0x31; those
/// numbers are taken as the models' L05, L04 and L03, counting 0x11 as L01
/// (inferred, 6.611).
fn reported(state: &eq_client_core::SpawnState) -> Reported {
    let [x, y, z] = state.velocity.map(|speed| speed / TICKS_PER_SECOND);
    if state.forward != 0.0 {
        Reported::Moving
    } else if x * x + y * y + z * z < 0.01 {
        Reported::Still
    } else if x.abs() < 0.001 && y.abs() < 0.001 {
        Reported::Airborne(if z < -2.25 {
            "L05"
        } else if state.race == 0x31 {
            "L03"
        } else {
            "L04"
        })
    } else {
        Reported::Moving
    }
}

/// The clip a spawn moving only up or down plays: `clip` in place of the
/// walk or run it would otherwise play, or the stance where the model
/// lacks it. A posture, a gesture or death keeps its clip. The rise plays
/// once and holds its last frame; the fall repeats (inferred, 6.611).
fn in_the_air(
    selected: (&'static str, bool),
    clip: &'static str,
    has: impl Fn(&str) -> bool,
) -> (&'static str, bool) {
    match selected.0 {
        "L01" | "L02" if has(clip) => (clip, clip != "L05"),
        "L01" | "L02" => (STANDING_CLIP, false),
        _ => selected,
    }
}

/// Titanium's own-player picker (0x4868ee, read 157). Its strength is the
/// unscaled actor field, not launch speed divided by its factor. `EqMac` and
/// `RoF2` follow it provisionally; their own selectors remain unread. Unlike
/// the remote picker, moving rise is L03 and the apex uses ordinary motion.
/// Postures, gestures, water and carriers retain their existing precedence.
pub(super) fn own_air_clip(
    selected: (&'static str, bool),
    pose: super::motion::pose::Snapshot,
    has: impl Fn(&str) -> bool,
) -> (&'static str, bool) {
    if !matches!(selected.0, STANDING_CLIP | "L01" | "L02")
        || !pose.horizontal.is_finite()
        || !pose.vertical.is_finite()
    {
        return selected;
    }
    let moving = pose.horizontal.abs().max_element() >= 0.001 * TICKS_PER_SECOND;
    let strength = eq_client_assets::falls::JUMP_STRENGTH;
    let clip = if moving {
        if pose.vertical >= strength {
            "L03"
        } else if pose.vertical < -3.2 * TICKS_PER_SECOND {
            "L05"
        } else {
            return if selected.0 == STANDING_CLIP {
                ("L01", false)
            } else {
                selected
            };
        }
    } else if pose.vertical >= 0.5 * strength {
        "L04"
    } else if pose.vertical < -2.25 * TICKS_PER_SECOND {
        "L05"
    } else {
        return (STANDING_CLIP, false);
    };
    if has(clip) {
        (clip, clip != "L05")
    } else {
        // As for a missing remote airborne clip, retain a valid stance.
        (STANDING_CLIP, false)
    }
}

/// The clip a character plays at its pace ([`paced_clip`]); a change into
/// the walk or the run logs the pace it was chosen by.
fn paced(
    selected: (&'static str, bool),
    current: (&'static str, bool),
    asset: &CharacterAsset,
    (world, id, own, controls): (
        &eq_client_core::world::ClientWorld,
        Option<u16>,
        bool,
        Option<&super::motion::Controls>,
    ),
) -> (&'static str, bool) {
    use eq_client_core::movement::{record_speed, runs};
    let (speed, walk_speed, run_speed) = pace(world, id, own, controls);
    // The player moves at the pace it chose: its run, or its walk while
    // the walk toggle is on.
    let runs = if own {
        !controls.is_some_and(|controls| controls.walking)
    } else {
        runs(speed, walk_speed)
    };
    let selected = paced_clip(selected, runs, |clip| asset.clip_moves_body(clip));
    if selected != current && matches!(selected.0, "L01" | "L02") {
        debug!(
            spawn = id,
            own,
            clip = selected.0,
            speed,
            walk = record_speed(walk_speed),
            run = record_speed(run_speed),
            "Moving pace"
        );
    }
    selected
}

/// The pace a drawn character moves at, in units per second, with its
/// record's walk and run speeds: another spawn's by the speed of its latest
/// report, from which [`eq_client_core::movement::runs`] decides; the
/// player's by the speed its movement asks for (its run, or its walk while
/// walking), logged beside its choice.
fn pace(
    world: &eq_client_core::world::ClientWorld,
    id: Option<u16>,
    own: bool,
    controls: Option<&super::motion::Controls>,
) -> (f32, f32, f32) {
    use eq_client_core::movement::record_speed;
    if own {
        let walking = controls.is_some_and(|controls| controls.walking);
        let (walk, run) = world
            .player()
            .map_or((0.0, 0.0), |player| (player.walk_speed, player.run_speed));
        // The record's own speeds where it has them; else what the session
        // lets the player move at.
        let asked = if walk > 0.0 && run > walk {
            record_speed(if walking { walk } else { run })
        } else {
            controls
                .and_then(|controls| {
                    if walking {
                        controls.walk_speed
                    } else {
                        controls.speed
                    }
                })
                .unwrap_or(0.0)
        };
        return (asked, walk, run);
    }
    id.and_then(|id| world.spawn(id))
        .map_or((0.0, 0.0, 0.0), |spawn| {
            let [x, y, _] = spawn.state.velocity;
            (x.hypot(y), spawn.state.walk_speed, spawn.state.run_speed)
        })
}

/// The moving clip a character plays at its pace: the run (`L02`) when it
/// `runs`, else the walk (`L01`); either one the model has only for its root
/// gives way to the other, and a ducking walk (`L06`) the model has only for
/// its root gives way to the ducked stance (`L08`). `moves` says whether the
/// model's clip moves the body. A model lacking both moving clips shows what
/// it chose. Other clips pass unchanged. Inferred, recording checklist item
/// 6.232.
fn paced_clip(
    (clip, held): (&'static str, bool),
    runs: bool,
    moves: impl Fn(&str) -> bool,
) -> (&'static str, bool) {
    match clip {
        "L01" => {
            let (chosen, other) = if runs { ("L02", "L01") } else { ("L01", "L02") };
            let clip = if !moves(chosen) && moves(other) {
                other
            } else {
                chosen
            };
            (clip, held)
        }
        "L06" if !moves("L06") => ("L08", true),
        _ => (clip, held),
    }
}

/// The program's swim (its animation 0x25), the clip `EQEmu` numbers 37
/// (inferred, recording checklist 6.485: R43 reads the program's ids, and
/// its 0x11-0x19 run as `EQEmu`'s 17-25, L01-L09).
const SWIM_CLIP: &str = "P06";

/// Treading water (the program's 0x19, `L09`): in water, still, sinking or
/// resting on the bottom (read R43).
const TREAD_CLIP: &str = "L09";

/// Races that stand rather than tread when still in water (0x44fa8f:
/// 0x18, 0x3d and 0x4a; read R43).
const STILL_IN_WATER: [u32; 3] = [0x18, 0x3d, 0x4a];

/// How near the soles, above or below, a floor makes a body with its origin
/// out of the water a walker rather than a swimmer (inferred).
const WADING_FLOOR: f32 = 1.0;

/// How far under the soles the floor probe looks for liquid, in world
/// units (0x48b52c's probe just below the soles, read R43; the distance is
/// inferred).
const SOLE_PROBE: f32 = 0.1;

/// Where a drawn character is in liquid, for its pose (read R43).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Water {
    /// Neither its origin nor the floor under its soles is in liquid.
    Dry,
    /// Its origin is dry and its soles hang in liquid over no floor near
    /// them, as a swimmer bobbing at the surface does.
    Wading,
    /// Its origin is in liquid (the program's level 5 or more at +0xad).
    Swimming,
}

/// Where a character whose root (its origin) is at `origin`, with its soles
/// `feet` under it, is in the zone's liquid. Water and lava both count,
/// as every wet level does in the program (read R43).
fn water_at(
    collision: &eq_client_core::movement::CollisionWorld,
    origin: Vec3,
    feet: f32,
) -> Water {
    let soles = origin - Vec3::Y * feet;
    if collision.liquid_at(origin).is_some() {
        Water::Swimming
    } else if collision.liquid_at(soles - Vec3::Y * SOLE_PROBE).is_some()
        // Walking out on the bottom walks. The program lets a playing swim
        // or tread go on while any liquid is under the soles (read R43 c),
        // so the swim lasted to the waterline; Adam treats that as a bug
        // (6.673). Only soles hanging free keep it.
        && collision.ground(soles, WADING_FLOOR, WADING_FLOOR).is_none()
    {
        Water::Wading
    } else {
        Water::Dry
    }
}

/// How long a swimmer counts as moving across after its speed last
/// reached [`REPORTED_MOVING`], as the walk's `moving_for` holds, so one
/// frame whose drawn step is zero doesn't restart the swim.
const SWIM_HOLD: f32 = 0.15;

/// The swim hold left after `dt` seconds at `speed` units a second across,
/// and the speed the swim choice goes by: at least [`REPORTED_MOVING`]
/// while the hold lasts.
fn held_swim(left: f32, speed: f32, dt: f32) -> (f32, f32) {
    let left = if speed >= REPORTED_MOVING {
        SWIM_HOLD
    } else {
        (left - dt).max(0.0)
    };
    let choice = if left > 0.0 {
        speed.max(REPORTED_MOVING)
    } else {
        speed
    };
    (left, choice)
}

/// The swim clip's play rate at `speed` horizontal units a second: the
/// program's `sqrt(vx² + vy²) x 0.5 + 1` in units a tick (0x44fa8f, read
/// R43).
fn swim_rate(speed: f32) -> f32 {
    speed / 20.0 * 0.5 + 1.0
}

/// The clip a character shows in water, over the one its posture and motion
/// chose (`chosen`), as the program's picker does (0x44fa8f, read R43):
/// - origin in water and moving across: the swim, played faster the faster
///   it goes;
/// - origin in water otherwise (still, sinking or rising straight, or on
///   the bottom): treading water, except that three races stand and a
///   ducked body ducks (the program ducks on the bottom and treads ducked
///   mid-water; here a ducked body still in water ducks anywhere,
///   inferred, 6.485);
/// - origin dry with the soles hanging free in liquid (bobbing at the
///   surface): a swim or tread already playing goes on, else the dry
///   choice. Walking out on the bottom is dry ([`water_at`]);
/// - dry: the dry choice.
///
/// Only the stance and moving clips give way; sitting, lying, looting,
/// gestures and the dead keep theirs. A model without the clip keeps the
/// dry choice (the engine's own fallback is unread). Inferred (6.485): the
/// three races stand while sinking too, where the program treads on
/// motion straight up or down; and the Mac-era clients are assumed to pick
/// the same, unread.
fn wet_clip(
    chosen: (&'static str, bool),
    (water, speed, race): (Water, f32, Option<u32>),
    current: (&'static str, bool),
    has: impl Fn(&str) -> bool,
) -> (&'static str, bool) {
    if !matches!(chosen.0, "L01" | "L02" | "L06" | "L08") && chosen.0 != STANDING_CLIP {
        return chosen;
    }
    let moving = speed >= REPORTED_MOVING;
    let still = chosen == ("L08", true) || race.is_some_and(|race| STILL_IN_WATER.contains(&race));
    match water {
        Water::Wading if matches!(current.0, SWIM_CLIP | TREAD_CLIP) => current,
        Water::Swimming if moving && has(SWIM_CLIP) => (SWIM_CLIP, false),
        Water::Swimming if (moving || !still) && has(TREAD_CLIP) => (TREAD_CLIP, false),
        _ => chosen,
    }
}

/// WLD clip names documented by `EQEmu`; presentation never changes network position.
/// A moving character's walk (`L01`) is paced into its run by [`paced_clip`].
fn posture_clip(
    posture: Option<eq_client_core::PostureState>,
    moving: bool,
) -> (&'static str, bool) {
    use eq_client_core::PostureState;
    match posture {
        Some(PostureState::Sitting) => SITTING_CLIP,
        Some(PostureState::Ducking) if moving => ("L06", false),
        Some(PostureState::Ducking) => ("L08", true),
        Some(PostureState::Looting) => ("P05", true),
        Some(PostureState::Lying) => ("D05", true),
        _ if moving => ("L01", false),
        _ => (STANDING_CLIP, false),
    }
}

#[cfg(test)]
pub(crate) mod testing {
    use super::*;
    use bevy::ecs::system::RunSystemOnce;

    /// The clip selected by the real animation system for a test model.
    pub(crate) fn clip(world: &World, root: Entity) -> &'static str {
        world.get::<AnimatedCharacter>(root).unwrap().clip.0
    }

    /// Unwrapped animation time, so a test can detect a restarted clip.
    pub(crate) fn elapsed(world: &World, root: Entity) -> f32 {
        world.get::<AnimatedCharacter>(root).unwrap().elapsed
    }

    /// The stores a model goes in, empty, on an app or world.
    pub(crate) fn stores(world: &mut World) {
        world.init_resource::<Assets<Image>>();
        world.init_resource::<Assets<Mesh>>();
        world.init_resource::<Assets<StandardMaterial>>();
        world.init_resource::<Assets<SkinnedMeshInverseBindposes>>();
    }

    /// The test model, prepared in the world's stores.
    pub(crate) fn prepared(world: &mut World) -> PreparedCharacter {
        prepared_from(world, CharacterAsset::testing())
    }

    /// A model, prepared in the world's stores.
    pub(crate) fn prepared_from(world: &mut World, asset: CharacterAsset) -> PreparedCharacter {
        world
            .run_system_once(
                move |mut images: ResMut<Assets<Image>>,
                      mut meshes: ResMut<Assets<Mesh>>,
                      mut materials: ResMut<Assets<StandardMaterial>>,
                      mut bindposes: ResMut<Assets<SkinnedMeshInverseBindposes>>| {
                    prepare(
                        asset.clone(),
                        (&mut images, &mut meshes, &mut materials, &mut bindposes),
                    )
                },
            )
            .unwrap()
            .unwrap()
    }

    /// Draws the prepared model under a new root; the root.
    pub(crate) fn drawn(world: &mut World, prepared: &PreparedCharacter) -> Entity {
        let prepared = prepared.clone();
        world
            .run_system_once(move |mut commands: Commands| {
                let root = commands.spawn(Transform::IDENTITY).id();
                spawn_prepared(&mut commands, root, &prepared, 0.0);
                root
            })
            .unwrap()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn every_pose_of_a_model_stays_inside_its_box() {
        let asset = CharacterAsset::testing();
        let bounds = posed_bounds(&asset);
        let (min, max) = (Vec3::from(bounds.min()), Vec3::from(bounds.max()));
        let mut poses = 0;
        for code in asset.animation_codes() {
            let length = asset.clip_seconds(code).unwrap_or_default();
            // Between the box's own samples too.
            for step in 0..=40_u8 {
                let seconds = length * f32::from(step) / 40.0;
                for pose in asset.pose(code, seconds) {
                    for position in pose.positions {
                        let position = Vec3::from(position);
                        assert!(
                            position.cmpge(min).all() && position.cmple(max).all(),
                            "{code} at {seconds}: {position} outside {min}..{max}"
                        );
                    }
                }
                poses += 1;
            }
        }
        assert!(poses > 40, "the testing model has clips");
        // Its lying clip moves it three units: a box from the base pose alone
        // would leave it out.
        assert!(max.x >= 3.0);
        // Drawn parts keep the box rather than Bevy's.
        let mut world = World::new();
        testing::stores(&mut world);
        let prepared = testing::prepared(&mut world);
        let root = testing::drawn(&mut world, &prepared);
        let part = world.get::<AnimatedCharacter>(root).unwrap().parts[0].entity;
        assert_eq!(world.get::<Aabb>(part).copied(), Some(bounds));
        assert!(world.get::<NoAutoAabb>(part).is_some());
    }

    #[test]
    fn a_model_is_skinned_once_and_its_instances_share_its_meshes() {
        let mut world = World::new();
        testing::stores(&mut world);
        let prepared = testing::prepared(&mut world);
        let first = testing::drawn(&mut world, &prepared);
        let second = testing::drawn(&mut world, &prepared);
        let parts = |world: &mut World, root: Entity| {
            let character = world.get::<AnimatedCharacter>(root).unwrap();
            let joints = character.joints.clone();
            let parts: Vec<_> = character.parts.iter().map(|part| part.entity).collect();
            let meshes: Vec<_> = parts
                .iter()
                .map(|part| world.get::<Mesh3d>(*part).unwrap().0.clone())
                .collect();
            let skinned = world.get::<SkinnedMesh>(parts[0]).unwrap().joints.clone();
            (joints, meshes, skinned)
        };
        let (first_joints, first_meshes, first_skin) = parts(&mut world, first);
        let (second_joints, second_meshes, _) = parts(&mut world, second);
        // One mesh per piece, shared; each instance has joints of its own.
        assert_eq!(first_meshes, second_meshes);
        assert_eq!(world.resource::<Assets<Mesh>>().len(), 1);
        assert_eq!(first_joints.len(), 2);
        assert_eq!(first_skin, first_joints);
        assert!(
            first_joints
                .iter()
                .all(|joint| !second_joints.contains(joint))
        );
        // The mesh holds its vertices bone-local, each with its bone at full
        // weight, and the bounds the joints carry it within.
        let meshes = world.resource::<Assets<Mesh>>();
        let mesh = meshes.get(&first_meshes[0]).unwrap();
        let Some(VertexAttributeValues::Uint16x4(joints)) =
            mesh.attribute(Mesh::ATTRIBUTE_JOINT_INDEX)
        else {
            panic!("no joint indices");
        };
        assert_eq!(joints, &vec![[1, 0, 0, 0]; 3]);
        let Some(VertexAttributeValues::Float32x3(positions)) =
            mesh.attribute(Mesh::ATTRIBUTE_POSITION)
        else {
            panic!("no positions");
        };
        assert_eq!(positions[2], [0.0, 1.0, 0.0]);
        assert!(mesh.skinned_mesh_bounds().is_some());
    }

    #[test]
    fn animation_moves_the_joints_and_leaves_the_meshes_alone() {
        let mut app = crate::testing::app();
        testing::stores(app.world_mut());
        app.init_resource::<Time>().add_systems(Update, animate);
        let prepared = testing::prepared(app.world_mut());
        let root = testing::drawn(app.world_mut(), &prepared);
        let (joint, handle) = {
            let world = app.world();
            let character = world.get::<AnimatedCharacter>(root).unwrap();
            let part = character.parts[0].entity;
            (
                character.joints[1],
                world.get::<Mesh3d>(part).unwrap().0.clone(),
            )
        };
        let positions = |app: &App| {
            app.world()
                .resource::<Assets<Mesh>>()
                .get(&handle)
                .unwrap()
                .attribute(Mesh::ATTRIBUTE_POSITION)
                .and_then(VertexAttributeValues::as_float3)
                .unwrap()
                .to_vec()
        };
        let before = positions(&app);
        let rest = *app.world().get::<Transform>(joint).unwrap();
        app.world_mut()
            .resource_mut::<Time>()
            .advance_by(std::time::Duration::from_millis(100));
        app.update();
        // The stance turns the bone a tenth of its quarter turn in its first
        // tenth of a second; the mesh keeps its vertices as they were.
        let turned = *app.world().get::<Transform>(joint).unwrap();
        assert!(turned.rotation.angle_between(rest.rotation) > 0.1);
        assert_eq!(turned.translation, rest.translation);
        assert_eq!(positions(&app), before);
    }

    #[test]
    fn another_spawn_walks_by_its_report_and_the_player_by_its_drawn_motion() {
        use crate::online::{OnlineState, testing as session};
        use eq_client_core::WorldEvent;
        use std::time::Duration;

        let mut app = crate::testing::app();
        testing::stores(app.world_mut());
        app.add_systems(Update, animate);
        {
            let mut online = app.world_mut().resource_mut::<OnlineState>();
            session::admit(&mut online, 1, session::player(7));
            session::spawns(&mut online, vec![session::pet(5, 7)]);
        }
        let prepared = testing::prepared(app.world_mut());
        let other = testing::drawn(app.world_mut(), &prepared);
        app.world_mut()
            .entity_mut(other)
            .insert(crate::entities::RemoteEntity::new(5, None, 6.0));
        let own = testing::drawn(app.world_mut(), &prepared);
        app.world_mut().entity_mut(own).insert(crate::Player);
        // Each frame carries both roots 5 units, as a boat or a lift would.
        let frame = |app: &mut App, carry: bool| {
            if carry {
                for root in [other, own] {
                    app.world_mut()
                        .get_mut::<Transform>(root)
                        .unwrap()
                        .translation
                        .x += 5.0;
                }
            }
            app.world_mut()
                .resource_mut::<Time>()
                .advance_by(Duration::from_millis(100));
            app.update();
        };
        let clip = |app: &App, root| app.world().get::<AnimatedCharacter>(root).unwrap().clip.0;
        let walking = |clip: &str| matches!(clip, "L01" | "L02");
        frame(&mut app, false);
        for _ in 0..3 {
            frame(&mut app, true);
        }
        // The other spawn reports no motion of its own, so it stands while
        // carried; the player still goes by its drawn motion (#536).
        assert_eq!(clip(&app, other), STANDING_CLIP);
        assert!(walking(clip(&app, own)), "{}", clip(&app, own));
        // Forward input in its report walks it, drawn still or not.
        session::news(
            &mut app.world_mut().resource_mut::<OnlineState>(),
            [WorldEvent::Position {
                spawn_id: 5,
                position: eq_client_core::WorldPosition::default(),
                velocity: [0.0; 3],
                forward: 0.7,
            }],
        );
        for _ in 0..3 {
            frame(&mut app, false);
        }
        assert!(walking(clip(&app, other)), "{}", clip(&app, other));
        assert_eq!(clip(&app, own), STANDING_CLIP);
    }

    #[test]
    fn received_swings_sample_at_their_rate_return_to_idle_and_yield_to_death() {
        use crate::online::{OnlineState, testing as session};
        use eq_client_core::{Death, WorldEvent, combat::Animation};
        use std::time::{Duration, Instant};

        let mut app = crate::testing::app();
        testing::stores(app.world_mut());
        app.add_systems(Update, animate);
        session::admit(
            &mut app.world_mut().resource_mut::<OnlineState>(),
            1,
            session::player(7),
        );
        let prepared = testing::prepared(app.world_mut());
        let root = testing::drawn(app.world_mut(), &prepared);
        app.world_mut().entity_mut(root).insert(crate::Player);
        let advance = |app: &mut App, delta| {
            app.world_mut().resource_mut::<Time>().advance_by(delta);
            app.update();
        };
        let frame = |app: &mut App| advance(app, Duration::from_millis(100));
        let swing = |app: &mut App, speed| {
            session::news(
                &mut app.world_mut().resource_mut::<OnlineState>(),
                [WorldEvent::Animation(Animation {
                    spawn_id: 7,
                    action: 5,
                    speed,
                })],
            );
        };
        let pose_is = |app: &App, (clip, held): (&str, bool), at| {
            let world = app.world();
            let character = world.get::<AnimatedCharacter>(root).unwrap();
            assert_eq!(character.clip, (clip, held));
            let expected = character.asset.joints(clip, at, !held)[1];
            let joint = world.get::<Transform>(character.joints[1]).unwrap();
            assert!(joint.to_matrix().abs_diff_eq(expected, 0.0001));
        };

        frame(&mut app);
        for (speed, at) in [(0.5, 0.05), (2.0, 0.2), (0.0, 0.1)] {
            swing(&mut app, speed);
            frame(&mut app);
            pose_is(&app, ("C05", true), 0.0);
            frame(&mut app);
            pose_is(&app, ("C05", true), at);
        }

        swing(&mut app, 2.0);
        for _ in 0..4 {
            frame(&mut app);
        }
        pose_is(&app, (STANDING_CLIP, false), 0.0);

        // The previous frame just sampled idle. At 120 Hz the 19.6 ms
        // swing would be over before the next scheduled 30 Hz pose.
        let fast_frame = |app: &mut App| advance(app, Duration::from_micros(8_334));
        swing(&mut app, 25.5);
        for _ in 0..3 {
            fast_frame(&mut app);
            pose_is(&app, ("C05", true), 0.0);
        }
        fast_frame(&mut app);
        pose_is(&app, (STANDING_CLIP, false), 0.0);

        swing(&mut app, 0.5);
        fast_frame(&mut app);
        pose_is(&app, ("C05", true), 0.0);
        session::news_at(
            &mut app.world_mut().resource_mut::<OnlineState>(),
            [WorldEvent::Death(Death {
                spawn_id: 7,
                killer_id: 0,
                corpse_id: 7,
                bind_zone_id: 0,
                corpse_name: None,
            })],
            Instant::now().checked_sub(Duration::from_secs(2)).unwrap(),
        );
        fast_frame(&mut app);
        pose_is(&app, DEATH, 2.0);
        frame(&mut app);
        pose_is(&app, DEATH, 2.0);
    }

    #[test]
    fn a_skin_that_does_not_fit_its_mesh_is_refused() {
        fn skin(bones: &[usize]) -> eq_client_assets::characters::SkinBind<'_> {
            eq_client_assets::characters::SkinBind {
                positions: &[[0.0; 3]; 3],
                normals: &[],
                bones,
                influences: None,
            }
        }
        let mut meshes = Assets::<Mesh>::default();
        let mut mesh = Mesh::new(
            bevy::mesh::PrimitiveTopology::TriangleList,
            RenderAssetUsages::MAIN_WORLD,
        );
        mesh.insert_attribute(Mesh::ATTRIBUTE_POSITION, vec![[0.0_f32; 3]; 3]);
        let handle = meshes.add(mesh);
        // A bone past what a joint index holds, or too few bones, is refused.
        assert!(bind(&mut meshes.get_mut(&handle).unwrap(), skin(&[0, 70_000, 1])).is_none());
        assert!(bind(&mut meshes.get_mut(&handle).unwrap(), skin(&[0, 1])).is_none());
        assert!(bind(&mut meshes.get_mut(&handle).unwrap(), skin(&[0, 1, 1])).is_some());
    }

    #[test]
    fn a_corpse_falls_from_its_death_or_lies_in_the_death_clips_last_frame() {
        use eq_client_core::PostureState;
        let swing = Gesture {
            clip: "C05",
            at: 0.1,
        };
        // One that arrived dead lies; one seen dying falls from its death.
        let now = std::time::Instant::now();
        let arrived = Corpse::default().lying(now);
        let (clip, pinned) = chosen_clip(
            Some(arrived),
            Some(PostureState::Standing),
            true,
            Some(swing),
            None,
        );
        assert_eq!(clip, ("D05", true));
        assert!(pinned.is_some_and(|seconds| seconds > 1000.0));
        let seen = Corpse {
            fell: now.checked_sub(std::time::Duration::from_millis(400)),
            ..Corpse::default()
        };
        assert_eq!(
            chosen_clip(Some(seen.lying(now)), None, false, None, None),
            (("D05", true), Some(0.4))
        );
        assert_eq!(
            chosen_clip(None, Some(PostureState::Sitting), false, None, None),
            (("P02", true), None)
        );
    }

    #[test]
    fn a_body_lies_as_far_as_the_death_clips_last_frame_lays_it() {
        let mut world = World::new();
        testing::stores(&mut world);
        let prepared = testing::prepared(&mut world);
        // The test model falls back: its last frame lays it two to four
        // behind its soles, so it lies four behind them.
        let length = prepared.lying().unwrap();
        assert!((length + 4.0).abs() < 1e-4, "{length}");
    }

    /// The test model drawn under a root placed and turned on the floor,
    /// with `lie` laying it, and the model's upright hang.
    fn lain() -> (App, Entity, Transform) {
        let mut app = App::new();
        testing::stores(app.world_mut());
        app.init_resource::<crate::options::OptionsState>()
            .add_systems(Update, lie);
        let prepared = testing::prepared(app.world_mut());
        let root = testing::drawn(app.world_mut(), &prepared);
        app.world_mut().entity_mut(root).insert(
            Transform::from_xyz(4.0, 2.0, 7.0)
                .with_rotation(Quat::from_rotation_y(0.9))
                .with_scale(Vec3::splat(0.7)),
        );
        let model = app.world().get::<AnimatedCharacter>(root).unwrap().model;
        let upright = *app.world().get::<Transform>(model).unwrap();
        (app, root, upright)
    }

    /// The model's hang once `lie` has laid a corpse that fell then.
    fn laid(app: &mut App, root: Entity, corpse: Corpse) -> Transform {
        app.world_mut().entity_mut(root).insert(corpse);
        app.update();
        let model = app.world().get::<AnimatedCharacter>(root).unwrap().model;
        *app.world().get::<Transform>(model).unwrap()
    }

    #[test]
    fn a_corpse_seen_dying_leans_into_the_floor_as_it_falls() {
        use std::time::{Duration, Instant};
        let (mut app, root, upright) = lain();
        let tilt = eq_client_core::Tilt {
            pitch: -0.3,
            roll: 0.2,
        };
        let fell = |ago: u64| Corpse {
            fell: Instant::now().checked_sub(Duration::from_millis(ago)),
            length: Some(-4.0),
            tilt: Some(tilt),
        };
        let lean = |hung: Transform| hung.rotation * upright.rotation.inverse();
        // Just fallen it stands upright, half way through the one-second
        // death clip it leans half way, and once it lies it leans all the
        // way, as one that arrived dead does from its first frame.
        let now = lean(laid(&mut app, root, fell(0)));
        assert!(now.angle_between(Quat::IDENTITY) < 0.01, "{now}");
        let half = lean(laid(&mut app, root, fell(500)));
        assert!(
            half.angle_between(tilt.share(0.5).rotation()) < 0.02,
            "{half}"
        );
        for corpse in [
            fell(1000),
            Corpse {
                fell: None,
                ..fell(0)
            },
        ] {
            let hung = laid(&mut app, root, corpse);
            assert!(lean(hung).angle_between(tilt.rotation()) < 1e-3);
            // It leans about its soles, which stay under the root.
            let character = app.world().get::<AnimatedCharacter>(root).unwrap();
            let soles = Vec3::Y * character.soles;
            assert!((hung.transform_point(soles) - upright.transform_point(soles)).length() < 1e-5);
        }
        // A model without a death clip, or without a floor found, stays
        // upright.
        for corpse in [
            Corpse {
                tilt: None,
                ..fell(1000)
            },
            Corpse::default(),
        ] {
            assert_eq!(laid(&mut app, root, corpse), upright);
        }
    }

    #[test]
    fn with_the_setting_off_a_corpse_lies_level_as_before() {
        use eq_client_core::qol::Fix;
        let (mut app, root, upright) = lain();
        let corpse = Corpse {
            fell: None,
            length: Some(-4.0),
            tilt: Some(eq_client_core::Tilt {
                pitch: -0.3,
                roll: 0.2,
            }),
        };
        assert_ne!(laid(&mut app, root, corpse), upright);
        app.world_mut()
            .resource_mut::<crate::options::OptionsState>()
            .options
            .qol
            .set(Fix::CorpsesAlongGround, false);
        assert_eq!(laid(&mut app, root, corpse), upright);
    }

    #[test]
    fn on_flat_ground_a_corpse_lying_along_it_logs_the_same_soles() {
        use eq_client_core::qol::Fix;
        let (mut app, root, upright) = lain();
        let corners = [
            [-50.0, 2.0, -50.0],
            [50.0, 2.0, -50.0],
            [50.0, 2.0, 50.0],
            [-50.0, 2.0, 50.0],
        ];
        let floor = eq_client_core::movement::CollisionWorld::new([
            [corners[0], corners[2], corners[1]],
            [corners[0], corners[3], corners[2]],
        ])
        .unwrap();
        // Its soles hang at the root, on the floor, as `interpolate` finds
        // its tilt there.
        let placed = *app.world().get::<Transform>(root).unwrap();
        let length = -4.0 * 0.7;
        let tilt = eq_client_core::corpse_tilt(&floor, placed.translation, 0.9, length, 6.0);
        assert!(tilt.upright(), "{tilt:?}");
        let corpse = Corpse {
            fell: None,
            length: Some(length),
            tilt: Some(tilt),
        };
        let line = |app: &mut App, on: bool| {
            app.world_mut()
                .resource_mut::<crate::options::OptionsState>()
                .options
                .qol
                .set(Fix::CorpsesAlongGround, on);
            let hung = laid(app, root, corpse);
            assert_eq!(hung, upright);
            let asset = &app.world().get::<AnimatedCharacter>(root).unwrap().asset;
            let posed = asset.joints(DEATH.0, 1.0e6, false);
            let model = GlobalTransform::from(placed).mul_transform(hung);
            DrawnSoles::of(asset, &model, &posed, Some(&floor), 3.75)
                .unwrap()
                .to_string()
        };
        // The soles line reads the same with the setting on as off.
        let off = line(&mut app, false);
        assert_eq!(line(&mut app, true), off);
        assert_eq!(off, "1.30, -0.70 from the floor at 2.00");
    }

    #[test]
    fn a_moving_character_walks_or_runs_in_the_clip_that_moves_its_body() {
        let full = |clip: &str| clip != "missing";
        // Its pace picks the walk or the run.
        assert_eq!(paced_clip(("L01", false), false, full), ("L01", false));
        assert_eq!(paced_clip(("L01", false), true, full), ("L02", false));
        // A clip moving only the root gives way to the other, as a gnoll's
        // walk to its run.
        let root_walk = |clip: &str| clip != "L01";
        assert_eq!(paced_clip(("L01", false), false, root_walk), ("L02", false));
        let root_run = |clip: &str| clip != "L02";
        assert_eq!(paced_clip(("L01", false), true, root_run), ("L01", false));
        // A model with neither shows what it chose.
        let neither = |_: &str| false;
        assert_eq!(paced_clip(("L01", false), true, neither), ("L02", false));
        // A ducking walk with only the root's track ducks in place.
        assert_eq!(paced_clip(("L06", false), false, neither), ("L08", true));
        assert_eq!(paced_clip(("L06", false), true, full), ("L06", false));
        // Standing and the other clips are left as they are.
        assert_eq!(paced_clip(("P01", false), true, neither), ("P01", false));
        assert_eq!(paced_clip(("C05", true), true, full), ("C05", true));
    }

    /// Two reports of boat `id` from the network's carrier tracker, the
    /// second a later position report of the same spawn.
    fn boat_reports(
        id: u16,
    ) -> (
        eq_client_core::movement::CarrierSample,
        eq_client_core::movement::CarrierSample,
    ) {
        use eq_client_core::{SpawnKind, SpawnState, WorldEvent};
        let mut carriers = eq_client_core::movement::Carriers::default();
        let start = std::time::Instant::now();
        carriers.observe(
            &WorldEvent::Spawns(vec![SpawnState {
                body_type: None,
                spawn_id: id,
                race: 72,
                kind: SpawnKind::Npc,
                position: eq_client_core::WorldPosition::default(),
                class: None,
                name: String::new(),
                gender: 2,
                velocity: [0.0; 3],
                forward: 0.0,
                walk_speed: 0.0,
                run_speed: 0.0,
                size: 1.0,
                invisible: false,
                appearance: eq_client_core::outfit::Appearance::default(),
                level: 1,
                listing: eq_client_core::listing::Listing::default(),
                pet_owner: None,
                hp_percent: None,
                posture: None,
                name_parts: eq_client_core::names::NameParts::default(),
            }]),
            eq_client_core::GameDialect::Titanium,
            start,
        );
        let first = carriers.latest(id).unwrap().sample();
        carriers.observe(
            &WorldEvent::Position {
                spawn_id: id,
                position: eq_client_core::WorldPosition {
                    x: 5.0,
                    ..eq_client_core::WorldPosition::default()
                },
                velocity: [0.0; 3],
                forward: 0.0,
            },
            eq_client_core::GameDialect::Titanium,
            start + std::time::Duration::from_millis(250),
        );
        (first, carriers.latest(id).unwrap().sample())
    }

    #[test]
    fn another_spawn_moves_by_its_report_not_by_where_it_is_drawn() {
        use super::Reported::{Airborne, Moving, Still};
        let report = |velocity: [f32; 3], forward: f32| eq_client_core::SpawnState {
            body_type: None,
            spawn_id: 9,
            race: 1,
            kind: eq_client_core::SpawnKind::Player,
            position: eq_client_core::WorldPosition::default(),
            class: None,
            name: String::new(),
            gender: 0,
            velocity,
            forward,
            walk_speed: 0.0,
            run_speed: 0.0,
            size: 6.0,
            invisible: false,
            appearance: eq_client_core::outfit::Appearance::default(),
            level: 1,
            listing: eq_client_core::listing::Listing::default(),
            pet_owner: None,
            hp_percent: None,
            posture: None,
            name_parts: eq_client_core::names::NameParts::default(),
        };
        // A rider standing on a moving ferry reports no motion of its own.
        assert_eq!(reported(&report([0.0; 3], 0.0)), Still);
        // Servers that send no deltas move their spawns on the input alone.
        assert_eq!(reported(&report([0.0; 3], 0.7)), Moving);
        assert_eq!(reported(&report([0.0; 3], -0.7)), Moving);
        // The program's 0.1 a tick, 2 units a second, in any direction.
        assert_eq!(reported(&report([1.5, 1.5, 0.0], 0.0)), Moving);
        assert_eq!(reported(&report([1.4, 1.4, 0.0], 0.0)), Still);
        assert_eq!(reported(&report([1.4, 0.0, 1.5], 0.0)), Moving);
        // Straight up or down (under 0.001 a tick across): the rise, and
        // the fall past 2.25 a tick, 45 units a second, down (R49-27 (b)).
        assert_eq!(reported(&report([0.0, 0.0, 1.9], 0.0)), Still);
        assert_eq!(reported(&report([0.0, 0.01, 30.0], 0.0)), Airborne("L04"));
        assert_eq!(reported(&report([0.0, 0.0, -44.0], 0.0)), Airborne("L04"));
        assert_eq!(reported(&report([0.0, 0.0, -46.0], 0.0)), Airborne("L05"));
        assert_eq!(reported(&report([0.03, 0.0, -46.0], 0.0)), Moving);
        let race_49 = eq_client_core::SpawnState {
            race: 0x31,
            ..report([0.0, 0.0, 30.0], 0.0)
        };
        assert_eq!(reported(&race_49), Airborne("L03"));
        assert_eq!(
            reported(&eq_client_core::SpawnState {
                velocity: [0.0, 0.0, -46.0],
                ..race_49
            }),
            Airborne("L05")
        );
        // In place of the walk or run only, and the stance where the model
        // lacks the clip.
        assert_eq!(in_the_air(("L02", false), "L04", |_| true), ("L04", true));
        assert_eq!(in_the_air(("L01", false), "L05", |_| true), ("L05", false));
        assert_eq!(
            in_the_air(("L01", false), "L04", |_| false),
            (STANDING_CLIP, false)
        );
        assert_eq!(in_the_air(("L08", true), "L04", |_| true), ("L08", true));
    }

    #[test]
    fn a_rider_the_boat_carries_is_not_moving_but_one_walking_its_deck_is() {
        let pose = |x: f32, heading: f32| eq_client_core::WorldPosition {
            x,
            y: 0.0,
            z: 0.0,
            heading,
        };
        let on = |boat, pose, local: [f32; 3]| {
            let world = eq_client_core::movement::carrier_world(
                pose,
                eq_client_core::WorldPosition {
                    x: local[0],
                    y: local[1],
                    z: local[2],
                    heading: 0.0,
                },
            );
            Footing {
                at: Vec3::from_array(eq_client_core::render_position(world)),
                carrier: Some((boat, pose)),
                lift: None,
            }
        };
        let (first, later) = boat_reports(50);
        // Each boat report is a new sample of the same boat.
        assert_ne!(first, later);
        // The boat moves 5 and turns while the rider stands on its deck.
        let before = on(first, pose(0.0, 0.0), [3.0, 4.0, 2.0]);
        let still = on(later, pose(5.0, 20.0), [3.0, 4.0, 2.0]);
        assert!(before.at.distance_squared(still.at) > 1.0);
        assert!(moved(before, still) < 0.0001);
        // The rider walks one across the deck.
        let walked = on(later, pose(5.0, 20.0), [4.0, 4.0, 2.0]);
        assert!((moved(before, walked) - 1.0).abs() < 0.001);
        // Onto another boat, or off it, the world decides.
        let (other, _) = boat_reports(51);
        let across = on(other, pose(5.0, 20.0), [3.0, 4.0, 2.0]);
        assert!(moved(before, across) > 1.0);
        let off = Footing {
            carrier: None,
            ..still
        };
        assert!(moved(before, off) > 1.0);
    }

    #[test]
    fn a_lift_rider_stands_when_carried_and_walks_across_the_deck() {
        let at = |lift, height| Footing {
            at: Vec3::new(3.0, height, 4.0),
            carrier: None,
            lift,
        };
        let before = at(Some(4), 50.0);
        for height in [45.0, 55.0] {
            let carried = at(Some(4), height);
            assert_eq!(moved(before, carried), 0.0);
            // Forward, back and strafe all keep their deck travel while
            // the lift rises or lowers beneath them.
            for step in [Vec3::X, Vec3::NEG_X, Vec3::Z, Vec3::NEG_Z] {
                let walking = Footing {
                    at: carried.at + step,
                    ..carried
                };
                assert_eq!(moved(before, walking), 1.0);
            }
        }
        // First acquiring support, including a landing, does not mistake
        // the lift's vertical placement for a walk. Walking onto it does.
        let before = at(None, 45.0);
        let landed = at(Some(4), 50.0);
        assert_eq!(moved(before, landed), 0.0);
        assert_eq!(
            moved(
                before,
                Footing {
                    at: landed.at + Vec3::X,
                    ..landed
                }
            ),
            1.0
        );
        // A genuine fall has no supporting lift, including the first step
        // off a deck. Changing lifts also retains world travel.
        let falling = at(None, 45.0);
        assert_eq!(moved(at(None, 50.0), falling), 25.0);
        assert_eq!(moved(at(Some(4), 50.0), falling), 25.0);
        assert_eq!(moved(at(Some(4), 50.0), at(Some(5), 45.0)), 25.0);
    }

    #[test]
    fn the_servers_animation_numbers_play_eqemus_documented_clips() {
        assert_eq!(action_clip(5), Some("C05"));
        assert_eq!(action_clip(8), Some("C08"));
        assert_eq!(action_clip(43), Some("T05"));
        assert_eq!(action_clip(1), Some("C01"));
        assert_eq!(action_clip(16), Some("D05"));
        assert_eq!(action_clip(26), Some("O01"));
        assert_eq!(action_clip(48), Some("S06"));
        assert_eq!(action_clip(71), Some("P08"));
        assert_eq!(action_clip(73), Some("O03"));
        for none in [0, 74, 76, u16::MAX] {
            assert_eq!(action_clip(none), None, "{none}");
        }
        // The postures this module plays agree with the table.
        for (action, posture) in [(32, "P01"), (33, "P02"), (36, "P05"), (17, "L01")] {
            assert_eq!(action_clip(action), Some(posture));
        }
    }

    #[test]
    fn a_model_lacking_an_attack_or_gesture_plays_the_lowest_of_its_kind_it_has() {
        // A model like the Qeynos Hills gnoll's: C05, C09 and C10 its only
        // attacks, and T06 its only casting gesture.
        let gnoll = |clip: &str| ["C05", "C09", "C10", "D02", "P01", "T06"].contains(&clip);
        // Its own hand-to-hand swing, kick and bash stand in with its lowest
        // attack; the attacks it has play as they are.
        for action in [8, 1, 7, 5] {
            assert_eq!(played_clip(action, gnoll), Some("C05"), "{action}");
        }
        assert_eq!(played_clip(9, gnoll), Some("C09"));
        // Every casting gesture plays the one it has.
        for action in [42, 43, 44] {
            assert_eq!(played_clip(action, gnoll), Some("T06"), "{action}");
        }
        // Anything else it lacks, a monk's attack included, plays nothing,
        // and what it has plays.
        for action in [12, 27, 33, 39, 46, 74] {
            assert_eq!(played_clip(action, gnoll), None, "{action}");
        }
        assert_eq!(played_clip(13, gnoll), Some("D02"));
        // The lowest-numbered of a kind stands in.
        let clawed = |clip: &str| ["C02", "C03", "T05", "T06"].contains(&clip);
        assert_eq!(played_clip(8, clawed), Some("C02"));
        assert_eq!(played_clip(42, clawed), Some("T05"));
        // A model with every clip plays the table's.
        assert_eq!(played_clip(8, |_| true), Some("C08"));
        assert_eq!(played_clip(44, |_| true), Some("T06"));
        // One with no attack or gesture at all plays nothing for them.
        assert_eq!(played_clip(8, |clip| clip == "P01"), None);
        assert_eq!(played_clip(43, |clip| clip == "P01"), None);
    }

    #[test]
    fn a_swing_plays_once_over_the_stance_and_walk_but_not_over_a_posture() {
        use eq_client_core::PostureState;
        let swing = Some(Gesture {
            clip: "C05",
            at: 0.25,
        });
        for moving in [false, true] {
            assert_eq!(
                chosen_clip(None, Some(PostureState::Standing), moving, swing, None),
                (("C05", true), Some(0.25))
            );
        }
        assert_eq!(
            chosen_clip(None, None, true, swing, None),
            (("C05", true), Some(0.25))
        );
        for (posture, shown) in [
            (PostureState::Sitting, ("P02", true)),
            (PostureState::Lying, ("D05", true)),
            (PostureState::Looting, ("P05", true)),
            (PostureState::Ducking, ("L08", true)),
        ] {
            assert_eq!(
                chosen_clip(None, Some(posture), false, swing, None),
                (shown, None)
            );
        }
        // With nothing to play the stance or walk shows.
        assert_eq!(
            chosen_clip(None, Some(PostureState::Standing), true, None, None),
            (("L01", false), None)
        );
    }

    #[test]
    fn standing_up_plays_the_sit_backwards_once_from_where_the_sit_left_it() {
        use eq_client_core::PostureState;
        let sitting = SITTING_CLIP;
        let length = Some(1.0);
        // Seated (the hold long past the clip's end), it rises from the
        // clip's last frame, and runs back by each pose's step.
        let rise = rising(None, (sitting, 30.0, 0.03), length, false);
        assert_eq!(rise, Some(1.0));
        let rise = rising(rise, (sitting, 1.0, 0.25), length, false);
        assert_eq!(rise, Some(0.75));
        // Half sat, it rises from where the sit had reached.
        assert_eq!(rising(None, (sitting, 0.4, 0.03), length, false), Some(0.4));
        // It ends at the clip's start, and a standing character does not rise.
        assert_eq!(rising(Some(0.1), (sitting, 0.1, 0.25), length, false), None);
        assert_eq!(
            rising(None, ((STANDING_CLIP, false), 2.0, 0.03), length, false),
            None
        );
        // A model without the clip pops to its stance as before.
        assert_eq!(rising(None, (sitting, 30.0, 0.03), None, false), None);
        // Moving, a gesture, a posture or death ends it at once.
        assert_eq!(rising(Some(0.5), (sitting, 0.5, 0.03), length, true), None);
        // While rising the sitting clip shows at the rise's time; moving
        // cuts it to the walk.
        let standing = Some(PostureState::Standing);
        assert_eq!(
            chosen_clip(None, standing, false, None, Some(0.75)),
            (sitting, Some(0.75))
        );
        assert_eq!(
            chosen_clip(None, standing, true, None, Some(0.75)),
            (("L01", false), None)
        );
        // Sitting again mid-rise shows the sit unpinned, so it runs on from
        // the frame the rise left rather than restarting.
        assert_eq!(
            chosen_clip(None, Some(PostureState::Sitting), false, None, Some(0.75)),
            (sitting, None)
        );
    }

    #[test]
    fn a_gesture_plays_before_a_rise() {
        use eq_client_core::PostureState;
        let swing = Some(Gesture {
            clip: "C05",
            at: 0.25,
        });
        assert_eq!(
            chosen_clip(None, Some(PostureState::Standing), false, swing, Some(0.5)),
            (("C05", true), Some(0.25))
        );
        // And a gesture's start ends the rise, so the stance follows it.
        assert_eq!(
            rising(Some(0.5), (SITTING_CLIP, 0.5, 0.03), Some(1.0), true),
            None
        );
    }

    #[test]
    fn a_new_swing_or_completed_cast_plays_from_its_start_until_its_clip_ends() {
        let length = |clip: &str| match clip {
            "C05" => Some(0.8),
            "T05" => Some(1.2),
            _ => None,
        };
        let playing = |clip, at| Some(Gesture { clip, at });
        let motion = |count, action| {
            Some(Motion {
                count,
                action,
                speed: 1.0,
            })
        };
        // The swing already there when the character is first drawn is over.
        let mut swings = Swings::default();
        swings.follow(motion(3, 5), 0.0);
        assert_eq!(swings.gesture(length), None);
        // A new one plays from its start, and a second alike restarts it.
        swings.follow(motion(4, 5), 0.1);
        assert_eq!(swings.gesture(length), playing("C05", 0.0));
        swings.follow(motion(4, 5), 0.5);
        swings.follow(motion(5, 5), 0.1);
        assert_eq!(swings.gesture(length), playing("C05", 0.0));
        // It ends with its clip, and the stance shows again.
        swings.follow(motion(5, 5), 0.5);
        assert!(matches!(
            swings.gesture(length),
            Some(Gesture { at, .. }) if (at - 0.5).abs() < 0.0001
        ));
        swings.follow(motion(5, 5), 0.3);
        assert_eq!(swings.gesture(length), None);
        // A completed cast plays its gesture once the same way.
        swings.follow(motion(6, 43), 0.1);
        assert_eq!(swings.gesture(length), playing("T05", 0.0));
        swings.follow(motion(6, 43), 1.3);
        assert_eq!(swings.gesture(length), None);
        // A model without the clip plays the lowest of its kind it has.
        swings.follow(motion(7, 8), 0.1);
        assert_eq!(swings.gesture(length), playing("C05", 0.0));
        swings.follow(motion(8, 42), 0.1);
        assert_eq!(swings.gesture(length), playing("T05", 0.0));
        // One with none of its kind plays nothing for it.
        let bare = |clip: &str| (clip == "P01").then_some(1.0);
        swings.follow(motion(9, 8), 0.1);
        assert_eq!(swings.gesture(bare), None);
        // A character first drawn before any swing or cast plays the first.
        let mut fresh = Swings::default();
        fresh.follow(None, 0.1);
        fresh.follow(motion(10, 5), 0.1);
        assert!(matches!(
            fresh.gesture(length),
            Some(Gesture { clip: "C05", .. })
        ));
    }

    #[test]
    fn posture_overrides_walk_and_transition_clips_hold_their_final_pose() {
        use eq_client_core::PostureState;
        assert_eq!(
            posture_clip(Some(PostureState::Sitting), true),
            ("P02", true)
        );
        assert_eq!(
            posture_clip(Some(PostureState::Ducking), false),
            ("L08", true)
        );
        assert_eq!(
            posture_clip(Some(PostureState::Ducking), true),
            ("L06", false)
        );
        assert_eq!(
            posture_clip(Some(PostureState::Standing), true),
            ("L01", false)
        );
        assert_eq!(
            posture_clip(Some(PostureState::Unknown(999)), false),
            ("P01", false)
        );
    }

    #[test]
    fn in_water_a_character_swims_when_moving_and_treads_otherwise() {
        let all = |_: &str| true;
        let stand = (STANDING_CLIP, false);
        let walk = ("L01", false);
        let swimming = |speed| (Water::Swimming, speed, Some(1));
        // Moving across: the swim; still, sinking or on the bottom: the
        // tread (read R43). Dry, the dry choice.
        assert_eq!(
            wet_clip(walk, swimming(13.0), stand, all),
            (SWIM_CLIP, false)
        );
        assert_eq!(
            wet_clip(stand, swimming(0.0), stand, all),
            (TREAD_CLIP, false)
        );
        assert_eq!(
            wet_clip(walk, swimming(1.0), walk, all),
            (TREAD_CLIP, false)
        );
        assert_eq!(
            wet_clip(walk, (Water::Dry, 13.0, Some(1)), stand, all),
            walk
        );
        // Ducked and still in water: ducked; three races stand still.
        assert_eq!(
            wet_clip(("L08", true), swimming(0.0), stand, all),
            ("L08", true)
        );
        assert_eq!(
            wet_clip(("L06", false), swimming(13.0), stand, all),
            (SWIM_CLIP, false)
        );
        for race in STILL_IN_WATER {
            assert_eq!(
                wet_clip(stand, (Water::Swimming, 0.0, Some(race)), stand, all),
                stand
            );
        }
        // Bobbing with the origin out and no floor under the soles: a swim
        // or tread playing goes on, a walk stays a walk.
        let wading = (Water::Wading, 13.0, Some(1));
        assert_eq!(
            wet_clip(walk, wading, (SWIM_CLIP, false), all),
            (SWIM_CLIP, false)
        );
        assert_eq!(
            wet_clip(stand, wading, (TREAD_CLIP, false), all),
            (TREAD_CLIP, false)
        );
        assert_eq!(wet_clip(walk, wading, walk, all), walk);
        // Sitting, lying and gestures keep theirs.
        for kept in [SITTING_CLIP, ("D05", true), ("C01", true)] {
            assert_eq!(wet_clip(kept, swimming(13.0), stand, all), kept);
        }
        // A model without the swim treads moving; without either, the dry
        // choice.
        let tread_only = |clip: &str| clip == TREAD_CLIP;
        assert_eq!(
            wet_clip(walk, swimming(13.0), stand, tread_only),
            (TREAD_CLIP, false)
        );
        assert_eq!(wet_clip(walk, swimming(13.0), stand, |_| false), walk);
        // The swim plays faster the faster it goes: x 1.5 at a unit a tick.
        assert!((swim_rate(0.0) - 1.0).abs() < 1e-6);
        assert!((swim_rate(20.0) - 1.5).abs() < 1e-6);
    }

    #[test]
    fn a_swim_holds_through_a_still_frame_and_treads_once_slow_past_the_hold() {
        let all = |_: &str| true;
        let dt = 1.0 / 60.0;
        let mut left = 0.0;
        let mut shown = (STANDING_CLIP, false);
        let mut restarts = 0;
        let frame = |speed: f32, left: &mut f32, shown: &mut (&'static str, bool)| {
            let (hold, choice) = held_swim(*left, speed, dt);
            *left = hold;
            let next = wet_clip(
                ("L01", false),
                (Water::Swimming, choice, Some(1)),
                *shown,
                all,
            );
            let changed = next != *shown;
            *shown = next;
            changed
        };
        // Moving, one still frame, moving again: the swim plays on unbroken.
        for speed in [13.0, 13.0, 0.0, 13.0, 13.0] {
            if frame(speed, &mut left, &mut shown) {
                restarts += 1;
            }
        }
        assert_eq!(shown, (SWIM_CLIP, false));
        assert_eq!(restarts, 1, "only the first frame changes the clip");
        // Slow for longer than the hold: the tread.
        for _ in 0..10 {
            frame(1.0, &mut left, &mut shown);
        }
        assert_eq!(shown, (TREAD_CLIP, false));
    }

    #[test]
    fn the_origin_decides_swimming_and_the_soles_wading() {
        use eq_client_core::movement::Liquid;
        let pool = crate::motion::tests::liquid_pool(Liquid::Water);
        // The water's top is at 0; the soles hang 3 under the origin.
        assert_eq!(
            water_at(&pool, Vec3::new(0.0, -0.5, 0.0), 3.0),
            Water::Swimming
        );
        assert_eq!(
            water_at(&pool, Vec3::new(0.0, 1.0, 0.0), 3.0),
            Water::Wading
        );
        assert_eq!(water_at(&pool, Vec3::new(0.0, 4.0, 0.0), 3.0), Water::Dry);
        // Walking out on the bottom (the floor is at -12): the origin is out
        // and the soles are on the floor under the water, so it walks.
        assert_eq!(water_at(&pool, Vec3::new(0.0, 0.5, 0.0), 12.5), Water::Dry);
        assert_eq!(water_at(&pool, Vec3::new(0.0, 0.5, 0.0), 11.7), Water::Dry);
        let lava = crate::motion::tests::liquid_pool(Liquid::Lava);
        assert_eq!(
            water_at(&lava, Vec3::new(0.0, -0.5, 0.0), 3.0),
            Water::Swimming
        );
    }

    #[test]
    fn the_drawn_soles_are_the_lowest_placed_point_over_the_floor_under_it() {
        // The test model's triangle hangs from a bone a unit up, its lowest
        // edge on the bone; hung half size two under a root, it is drawn
        // at -1.5, 1.5 over a floor at -3.
        let asset = CharacterAsset::testing();
        let posed = asset.joints("", 0.0, true);
        let model =
            GlobalTransform::from(Transform::from_xyz(4.0, -2.0, 7.0).with_scale(Vec3::splat(0.5)));
        let floor = |y: f32| {
            let corners = [
                [-50.0, y, -50.0],
                [50.0, y, -50.0],
                [50.0, y, 50.0],
                [-50.0, y, 50.0],
            ];
            eq_client_core::movement::CollisionWorld::new([
                [corners[0], corners[2], corners[1]],
                [corners[0], corners[3], corners[2]],
            ])
            .unwrap()
        };
        let ground = floor(-3.0);
        let soles = DrawnSoles::of(&asset, &model, &posed, Some(&ground), 2.0).unwrap();
        assert!((soles.height + 1.5).abs() < 1e-4, "{soles:?}");
        assert!(
            soles.floor.is_some_and(|floor| (floor + 3.0).abs() < 1e-3),
            "{soles:?}"
        );
        assert_eq!(soles.to_string(), "-1.50, +1.50 from the floor at -3.00");
        // A floor beyond the reach either way is not the soles' floor.
        let far = DrawnSoles::of(&asset, &model, &posed, Some(&ground), 1.0).unwrap();
        assert_eq!(far.to_string(), "-1.50 with no floor in reach");
        let over = floor(-1.0);
        let sunk = DrawnSoles::of(&asset, &model, &posed, Some(&over), 2.0).unwrap();
        assert_eq!(sunk.to_string(), "-1.50, -0.50 from the floor at -1.00");
    }

    #[test]
    fn the_joints_place_a_scaled_hung_model_where_its_pose_puts_it() {
        use bevy::ecs::system::RunSystemOnce;
        let mut app = App::new();
        app.add_plugins(bevy::transform::TransformPlugin);
        testing::stores(app.world_mut());
        let prepared = testing::prepared(app.world_mut());
        let feet = 1.3;
        let root = app
            .world_mut()
            .spawn(
                Transform::from_xyz(4.0, -2.0, 7.0)
                    .with_rotation(Quat::from_rotation_y(0.9))
                    .with_scale(Vec3::splat(0.7)),
            )
            .id();
        app.world_mut()
            .run_system_once(move |mut commands: Commands| {
                spawn_prepared(&mut commands, root, &prepared, feet);
            })
            .unwrap();
        app.update();
        let world = app.world();
        let character = world.get::<AnimatedCharacter>(root).unwrap();
        let part = character.parts[0].entity;
        let skin = world.get::<SkinnedMesh>(part).unwrap();
        let mesh = world
            .resource::<Assets<Mesh>>()
            .get(&world.get::<Mesh3d>(part).unwrap().0)
            .unwrap();
        let positions = mesh
            .attribute(Mesh::ATTRIBUTE_POSITION)
            .and_then(VertexAttributeValues::as_float3)
            .unwrap();
        let Some(VertexAttributeValues::Uint16x4(bones)) =
            mesh.attribute(Mesh::ATTRIBUTE_JOINT_INDEX)
        else {
            panic!("no joint indices");
        };
        // Where the GPU puts each vertex: its joint's world transform.
        let placed: Vec<Vec3> = positions
            .iter()
            .zip(bones)
            .map(|(position, bone)| {
                world
                    .get::<GlobalTransform>(skin.joints[usize::from(bone[0])])
                    .unwrap()
                    .transform_point(Vec3::from_array(*position))
            })
            .collect();
        // Where the pose puts it, hung under the root as a mesh would be.
        let model = world.get::<GlobalTransform>(character.model).unwrap();
        let posed = &character.asset.pose("", 0.0)[0].positions;
        for (placed, posed) in placed.iter().zip(posed) {
            let expected = model.transform_point(Vec3::from_array(*posed));
            assert!((*placed - expected).length() < 1e-4, "{placed} {expected}");
        }
        // The soles sit the feet offset, scaled, under the root.
        let soles = placed.iter().map(|point| point.y).reduce(f32::min).unwrap();
        assert!((soles - (-2.0 - feet * 0.7)).abs() < 1e-4, "{soles}");
    }

    #[test]
    fn the_players_model_carries_its_scale_under_an_unscaled_root() {
        use bevy::ecs::system::RunSystemOnce;
        let mut app = App::new();
        app.add_plugins(bevy::transform::TransformPlugin);
        testing::stores(app.world_mut());
        let prepared = testing::prepared(app.world_mut());
        let unscaled = testing::prepared(app.world_mut());
        let feet = 3.75;
        let (root, plain) = (
            app.world_mut()
                .spawn(Transform::from_xyz(4.0, -2.0, 7.0))
                .id(),
            app.world_mut()
                .spawn(Transform::from_xyz(4.0, -2.0, 7.0))
                .id(),
        );
        app.world_mut()
            .run_system_once(move |mut commands: Commands| {
                spawn(&mut commands, root, prepared.clone(), feet, 1.2);
                spawn(&mut commands, plain, unscaled.clone(), feet, 1.0);
            })
            .unwrap();
        app.update();
        let world = app.world();
        // The root stays the movement body's; the model alone is scaled.
        assert_eq!(world.get::<Transform>(root).unwrap().scale, Vec3::ONE);
        let lowest = |root: Entity| {
            let character = world.get::<AnimatedCharacter>(root).unwrap();
            let model = world.get::<GlobalTransform>(character.model).unwrap();
            assert!((model.scale() - Vec3::splat(character.scale)).length() < 1e-5);
            // The soles of its model, as it hangs.
            model.transform_point(Vec3::Y * character.soles).y
        };
        for root in [root, plain] {
            assert!((lowest(root) - (-2.0 - feet)).abs() < 1e-4);
        }
        // Its name rides over the scaled model's top.
        let top = |root: Entity| world.get::<super::super::names::Overhead>(root).unwrap().0;
        assert!(top(root) - (-feet) > (top(plain) - (-feet)) * 1.19);
    }
}
