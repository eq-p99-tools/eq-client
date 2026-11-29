//! Pose and skinning for the classic rigid-per-vertex character format.

use std::{
    collections::HashMap,
    fs::File,
    path::{Path, PathBuf},
};

use glam::{Mat4, Vec3};
use libeq::{
    pfs::PfsReader,
    wld::parser::{DmSprite, DmSpriteDef2, HierarchicalSpriteDef, Track, WldDoc},
};

use super::{invalid, resolve};
use crate::skeleton::{LocalTransform, Rest, Skeleton, Skin, compose_hierarchy};
use crate::{LoadError, MaterialMode, ZonePrimitive, ZoneTexture, load_texture, stage_mesh};

#[path = "appearance.rs"]
mod appearance;
pub use appearance::{
    CreationAppearance, load_creation_character, load_luclin_character, luclin_source,
};
#[path = "eqg_model.rs"]
mod eqg_model;
#[path = "eqg_rig.rs"]
mod eqg_rig;
pub(super) use eqg_model::load as load_eqg;
pub(crate) use eqg_model::read_item as load_eqg_item;
pub use eqg_rig::Influences;

/// The clip a model plays standing still.
pub const STANDING_CLIP: &str = "P01";

/// A renderer-independent character with original bone-local mesh data.
#[derive(Clone, Debug)]
pub struct CharacterAsset {
    /// Model identifier such as HUM.
    pub name: String,
    /// Material-grouped geometry, initially in its base pose.
    pub primitives: Vec<ZonePrimitive>,
    /// Locally decoded diffuse textures.
    pub textures: Vec<ZoneTexture>,
    /// Per primitive, the selected material in upper case, such as
    /// `HUMCH0001_MDF`; initially the model's base look.
    pub materials: Vec<Option<String>>,
    /// Per primitive, the piece of the model it belongs to.
    pub pieces: Vec<Piece>,
    /// The archive the model came from, for the textures of other looks.
    source: PathBuf,
    /// Whether it is a newer (Luclin) player model, which the classic
    /// dressing rules don't describe.
    luclin: bool,
    /// Every material in that archive by name: its texture file and blending.
    catalog: HashMap<String, (Option<String>, MaterialMode)>,
    parents: Vec<Option<usize>>,
    base_pose: Vec<LocalTransform>,
    clips: HashMap<String, Vec<Option<AnimationTrack>>>,
    skins: Vec<Skin>,
    /// Bones held items attach to, in [`Attachment`] order.
    attachments: [Option<usize>; 3],
    cosmetics: [Option<usize>; 2],
    head: Option<usize>,
    eqg: Option<eqg_rig::Rig>,
}

/// Which interchangeable piece of a classic model a mesh is. Models swap
/// whole bodies (`HUM01`, the robe body, beside `HUM`) and heads (`HUMHE01` to
/// `HUMHE03`, the helmed heads, beside the bare `HUMHE00`); the number in the
/// mesh's name says which.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum Piece {
    /// A body; 0 is the base body.
    Body(u8),
    /// A head; 0 is the bare head.
    Head(u8),
    /// Any other mesh, always drawn.
    Fixed,
}

impl Piece {
    /// Reads a mesh name such as `HUMHE02_DMSPRITEDEF` for the model `HUM`.
    fn of(model: &str, mesh: &str) -> Self {
        let number = |digits: &str| {
            (digits.len() == 2 && digits.bytes().all(|byte| byte.is_ascii_digit()))
                .then(|| digits.parse().ok())
                .flatten()
        };
        let Some(rest) = mesh
            .strip_suffix("_DMSPRITEDEF")
            .and_then(|stem| stem.strip_prefix(model))
        else {
            return Self::Fixed;
        };
        if rest.is_empty() {
            Self::Body(0)
        } else if let Some(head) = rest.strip_prefix("HE").and_then(number) {
            Self::Head(head)
        } else {
            number(rest).map_or(Self::Fixed, Self::Body)
        }
    }

    /// Whether the piece is drawn in the model's base look.
    #[must_use]
    pub const fn base(self) -> bool {
        matches!(self, Self::Body(0) | Self::Head(0) | Self::Fixed)
    }
}

/// Where a classic skeleton holds items.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum Attachment {
    /// The right hand (`R_POINT`), for the primary item.
    RightHand,
    /// The left hand (`L_POINT`), for an off-hand item that is not a shield.
    LeftHand,
    /// The forearm's shield point (`SHIELD_POINT`).
    Shield,
}

impl Attachment {
    /// Index into [`CharacterAsset::pose_with_attachments`]'s attachments.
    #[must_use]
    pub const fn index(self) -> usize {
        self as usize
    }

    /// The bone name this point uses, after the model prefix.
    const fn bone(self) -> &'static str {
        match self {
            Self::RightHand => "R_POINT",
            Self::LeftHand => "L_POINT",
            Self::Shield => "SHIELD_POINT",
        }
    }
}

/// The bone for an attachment point: a track or DAG name such as
/// `HUMR_POINT_TRACK` for the model `HUM`.
fn attachment_bone(bones: &[&str], model: &str, point: Attachment) -> Option<usize> {
    bones.iter().position(|bone| {
        let bone = bone.to_ascii_uppercase();
        let stem = bone
            .strip_suffix("_TRACK")
            .or_else(|| bone.strip_suffix("_DAG"))
            .unwrap_or(&bone);
        stem.strip_prefix(model) == Some(point.bone())
    })
}

/// Interpolated vertex data for a single draw primitive.
#[derive(Clone, Debug)]
pub struct CharacterPose {
    /// Posed Y-up positions.
    pub positions: Vec<[f32; 3]>,
    /// Posed Y-up unit normals.
    pub normals: Vec<[f32; 3]>,
}

/// A primitive's vertices as their bones hold them, for skinning wherever
/// it is drawn: each vertex is placed by its one bone's transform from
/// [`CharacterAsset::joints`], as [`CharacterAsset::pose`] places it.
#[derive(Clone, Copy, Debug)]
pub struct SkinBind<'a> {
    /// Bone-local positions, in the renderer's frame.
    pub positions: &'a [[f32; 3]],
    /// Bone-local unit normals, in the renderer's frame.
    pub normals: &'a [[f32; 3]],
    /// Each vertex's bone, an index into the joints.
    pub bones: &'a [usize],
    /// Weighted EQG data, when the vertices are in model space.
    pub influences: Option<&'a [Influences]>,
}

#[derive(Clone, Debug)]
struct AnimationTrack {
    frames: Vec<LocalTransform>,
    interval: f32,
}

impl CharacterAsset {
    /// Applies a material selection to this private model copy, decoding only
    /// changed textures. Call off the frame thread before uploading a preview.
    ///
    /// # Errors
    /// Returns an error if an installed replacement texture cannot be read.
    pub fn dress_materials(&mut self, choose: impl Fn(&str) -> String) -> Result<(), LoadError> {
        let mut replaced = HashMap::new();
        for index in 0..self.primitives.len() {
            let Some(base) = &self.materials[index] else {
                continue;
            };
            let name = choose(base);
            if name == *base || !self.has_material(&name) {
                continue;
            }
            let texture = if let Some(value) = replaced.get(&name) {
                *value
            } else if let Some((texture, mode)) = self.material_texture(&name)? {
                let index = self.textures.len();
                self.textures.push(texture);
                replaced.insert(name.clone(), (index, mode));
                (index, mode)
            } else {
                continue;
            };
            self.primitives[index].texture = Some(texture.0);
            self.primitives[index].material_mode = texture.1;
            self.materials[index] = Some(name);
        }
        Ok(())
    }

    /// Height of the base-pose mesh in native EQ world units.
    pub fn height(&self) -> f32 {
        self.span().map_or(1.0, |(min, max)| (max - min).max(1.0))
    }

    /// The lowest and highest points of the base-pose mesh, such as the
    /// soles and the top of the head, in native EQ world units; None for a
    /// model without base pieces.
    #[must_use]
    pub fn span(&self) -> Option<(f32, f32)> {
        let (min, max) = self
            .primitives
            .iter()
            .zip(&self.pieces)
            .filter(|(_, piece)| piece.base())
            .flat_map(|(p, _)| &p.positions)
            .fold((f32::INFINITY, f32::NEG_INFINITY), |(min, max), p| {
                (min.min(p[1]), max.max(p[1]))
            });
        (min <= max).then_some((min, max))
    }

    /// The lowest point the base pieces reach while the model stands: the
    /// lowest of its standing clip's (`P01`) bottoms over the clip's frames
    /// at 30 a second, in the renderer's frame; the base pose's bottom for a
    /// model without that clip, and None without base pieces. A standing
    /// model is drawn in that clip, not in its base pose, so its soles are
    /// hung by this point.
    #[must_use]
    pub fn standing_bottom(&self) -> Option<f32> {
        let (bottom, _) = self.span()?;
        let Some(length) = self.clip_seconds(STANDING_CLIP) else {
            return Some(bottom);
        };
        let lowest = |seconds: f32| {
            self.bottom(&self.joints(STANDING_CLIP, seconds, true))
                .map(|point| point.y)
        };
        std::iter::successors(Some(0.0_f32), |seconds| {
            Some(seconds + 1.0 / 30.0).filter(|next| *next < length)
        })
        .filter_map(lowest)
        .reduce(f32::min)
        .or(Some(bottom))
    }

    /// The lowest point of the base pieces placed by these joints, in the
    /// joints' frame: the model's own for [`Self::joints`], the world's for
    /// joints already hung where the model is drawn. None without base
    /// pieces.
    #[must_use]
    pub fn bottom(&self, joints: &[Mat4]) -> Option<Vec3> {
        let joints = self.skin_joints(joints);
        let joints = joints.as_ref();
        self.skins
            .iter()
            .zip(&self.pieces)
            .filter(|(_, piece)| piece.base())
            .flat_map(|(skin, _)| {
                (0..skin.positions.len()).filter_map(move |index| skin.point(index, joints))
            })
            .reduce(|lowest, point| if point.y < lowest.y { point } else { lowest })
    }

    /// How far the base pieces placed by these joints reach along `axis`, a
    /// unit direction in the joints' frame: the least and the greatest of
    /// their points' distances along it from the frame's origin, such as how
    /// far behind and ahead of its soles a body lies. None without base
    /// pieces.
    #[must_use]
    pub fn extent(&self, joints: &[Mat4], axis: Vec3) -> Option<(f32, f32)> {
        let joints = self.skin_joints(joints);
        let joints = joints.as_ref();
        self.skins
            .iter()
            .zip(&self.pieces)
            .filter(|(_, piece)| piece.base())
            .flat_map(|(skin, _)| {
                (0..skin.positions.len()).filter_map(move |index| skin.point(index, joints))
            })
            .map(|point| point.dot(axis))
            .fold(None, |extent, along| match extent {
                None => Some((along, along)),
                Some((least, most)) => Some((f32::min(least, along), f32::max(most, along))),
            })
    }

    /// The top of the head with these joints: the highest point of the
    /// drawn head pieces (those `shown` marks), or of everything drawn for a
    /// model without one, in the renderer's frame; None when nothing is
    /// drawn. Only those pieces' positions are placed.
    #[must_use]
    pub fn top(&self, joints: &[Mat4], shown: &[bool]) -> Option<f32> {
        let joints = self.skin_joints(joints);
        let joints = joints.as_ref();
        let drawn = || {
            self.skins
                .iter()
                .zip(&self.pieces)
                .zip(shown)
                .filter_map(|(drawn, shown)| shown.then_some(drawn))
        };
        let head = drawn().any(|(_, piece)| matches!(piece, Piece::Head(_)));
        drawn()
            .filter(|(_, piece)| !head || matches!(piece, Piece::Head(_)))
            .flat_map(|(skin, _)| {
                (0..skin.positions.len()).filter_map(move |index| skin.point(index, joints))
            })
            .map(|point| point.y)
            .reduce(f32::max)
    }

    /// Posed vertices of the bare head and its attached hair/beard. Luclin
    /// meshes share body vertices, so follow the head's bone descendants and
    /// the primitive's actual indices instead of treating a whole mesh as head.
    #[must_use]
    pub fn head_points(&self, joints: &[Mat4]) -> Vec<Vec3> {
        let joints = self.skin_joints(joints);
        let joints = &joints;
        let belongs = |mut bone| {
            loop {
                if Some(bone) == self.head {
                    return true;
                }
                let Some(parent) = self.parents.get(bone).copied().flatten() else {
                    return false;
                };
                bone = parent;
            }
        };
        self.primitives
            .iter()
            .zip(&self.skins)
            .zip(&self.pieces)
            .filter(|(_, piece)| piece.base())
            .flat_map(|((primitive, skin), piece)| {
                primitive.indices.iter().filter_map(move |index| {
                    let index = *index as usize;
                    let bone = *skin.bones.get(index)?;
                    if !matches!(piece, Piece::Head(0)) && !belongs(bone) {
                        return None;
                    }
                    skin.point(index, joints)
                })
            })
            .collect()
    }

    /// How many bones the skeleton has, which is how many joints
    /// [`Self::joints`] gives.
    #[must_use]
    pub fn bone_count(&self) -> usize {
        self.parents.len()
    }

    /// A primitive's vertices as their bones hold them; None past the last
    /// primitive.
    #[must_use]
    pub fn skin(&self, primitive: usize) -> Option<SkinBind<'_>> {
        self.skins.get(primitive).map(|skin| SkinBind {
            positions: &skin.positions,
            normals: &skin.normals,
            bones: &skin.bones,
            influences: skin.influences.as_deref(),
        })
    }

    /// Inverse bind matrices for model-space skins. Classic vertices already
    /// live in each bone's frame and therefore use identity binds.
    pub fn inverse_bind(&self) -> Option<&[Mat4]> {
        self.eqg.as_ref().map(|rig| rig.inverse_bind.as_slice())
    }

    /// Installed, bone-resolved EQG model emitters.
    pub fn actor_emitters(&self) -> &[crate::items::ItemEmitter] {
        self.eqg.as_ref().map_or(&[], |rig| rig.emitters.as_slice())
    }

    pub(crate) fn eqg_bones(&self) -> &[String] {
        self.eqg.as_ref().map_or(&[], |rig| rig.names.as_slice())
    }

    fn skin_joints<'a>(&self, joints: &'a [Mat4]) -> std::borrow::Cow<'a, [Mat4]> {
        self.inverse_bind().map_or_else(
            || std::borrow::Cow::Borrowed(joints),
            |binds| {
                std::borrow::Cow::Owned(
                    joints
                        .iter()
                        .zip(binds)
                        .map(|(joint, bind)| *joint * *bind)
                        .collect(),
                )
            },
        )
    }

    /// The archive the model came from.
    #[must_use]
    pub fn source(&self) -> &Path {
        &self.source
    }

    /// Whether it is a newer (Luclin) player model
    /// ([`super::load_luclin_character`]), which the classic dressing rules
    /// (worn materials, robe bodies, helm heads) don't describe.
    #[must_use]
    pub const fn luclin(&self) -> bool {
        self.luclin
    }

    /// Marks the model as a newer (Luclin) player model, or not.
    pub const fn set_luclin(&mut self, luclin: bool) {
        self.luclin = luclin;
    }

    /// Whether the model's archive has this material, such as `HUMCH0201_MDF`.
    #[must_use]
    pub fn has_material(&self, material: &str) -> bool {
        self.catalog.contains_key(&material.to_ascii_uppercase())
    }

    /// The texture and blending of another material in the model's archive,
    /// such as `HUMCH0201_MDF` for a chain tunic; None when the archive has no
    /// such material or it draws without a texture.
    ///
    /// # Errors
    /// Returns [`LoadError`] when the archive or the texture cannot be read.
    pub fn material_texture(
        &self,
        material: &str,
    ) -> Result<Option<(ZoneTexture, MaterialMode)>, LoadError> {
        let Some((Some(texture), mode)) = self.catalog.get(&material.to_ascii_uppercase()) else {
            return Ok(None);
        };
        let file = File::open(&self.source).map_err(|source| LoadError::OpenArchive {
            path: self.source.clone(),
            source,
        })?;
        let mut archive = PfsReader::open(file)?;
        let mut textures = Vec::new();
        let loaded = load_texture(&mut archive, texture, &mut textures, &mut HashMap::new())?;
        Ok(loaded
            .and_then(|_| textures.pop())
            .map(|texture| (texture, *mode)))
    }

    /// Available animation codes as stored in this archive, in deterministic order.
    pub fn animation_codes(&self) -> Vec<&str> {
        let mut codes: Vec<_> = if let Some(rig) = &self.eqg {
            rig.codes().collect()
        } else {
            self.clips.keys().map(String::as_str).collect()
        };
        codes.sort_unstable();
        codes
    }

    /// How long a clip takes to play once, such as `C05`: its longest
    /// track's frames times their interval. None where the model lacks it.
    #[must_use]
    #[allow(
        clippy::cast_precision_loss,
        reason = "a track has far fewer frames than an f32 counts exactly"
    )]
    pub fn clip_seconds(&self, animation: &str) -> Option<f32> {
        if let Some(rig) = &self.eqg {
            return rig.length(animation);
        }
        self.clips
            .get(animation)?
            .iter()
            .flatten()
            .map(|track| track.frames.len() as f32 * track.interval)
            .reduce(f32::max)
    }

    /// Whether a clip, such as `L01`, moves the body: it has a track for a
    /// bone below the root. A clip with only its root's track leaves every
    /// other bone in its base pose. False where the model lacks the clip.
    #[must_use]
    pub fn clip_moves_body(&self, animation: &str) -> bool {
        if let Some(rig) = &self.eqg {
            return rig.moves_body(animation);
        }
        self.clips.get(animation).is_some_and(|clip| {
            clip.iter()
                .zip(&self.parents)
                .any(|(track, parent)| track.is_some() && parent.is_some())
        })
    }

    /// Samples a clip, or the base pose when the clip is unavailable.
    /// No root motion is applied to the entity; movement remains owned by simulation.
    pub fn pose(&self, animation: &str, seconds: f32) -> Vec<CharacterPose> {
        self.skin_all(&self.joints(animation, seconds, true))
    }

    /// Plays a transition once and holds its final frame instead of looping it.
    pub fn pose_held(&self, animation: &str, seconds: f32) -> Vec<CharacterPose> {
        self.skin_all(&self.joints(animation, seconds, false))
    }

    /// Samples a clip, looping or held as [`Self::pose`] and [`Self::pose_held`]
    /// do, for the primitives `shown` marks (the others get None), and also
    /// returns where each held item attaches, in the renderer's frame like
    /// the pose, for the attachment points this skeleton has.
    pub fn pose_with_attachments(
        &self,
        animation: &str,
        seconds: f32,
        looping: bool,
        shown: &[bool],
    ) -> (Vec<Option<CharacterPose>>, [Option<Mat4>; 3]) {
        let joints = self.joints(animation, seconds, looping);
        let skin_joints = self.skin_joints(&joints);
        let poses = self
            .skins
            .iter()
            .enumerate()
            .map(|(index, skin)| {
                shown
                    .get(index)
                    .copied()
                    .unwrap_or(false)
                    .then(|| skin.pose(&skin_joints))
            })
            .collect();
        (poses, self.attachments(&joints))
    }

    /// Each bone's transform for a clip, looping or held as [`Self::pose`]
    /// and [`Self::pose_held`] do, acting on the renderer's frame: placed by
    /// its bone's joint, a vertex of [`Self::skin`] lands where the pose puts
    /// it.
    #[must_use]
    pub fn joints(&self, animation: &str, seconds: f32, looping: bool) -> Vec<Mat4> {
        if let Some(rig) = &self.eqg {
            return rig.joints(animation, seconds, looping);
        }
        self.bones(animation, seconds, looping)
            .into_iter()
            .map(eq_client_axes::wld_transform)
            .collect()
    }

    /// Where each held item attaches with these joints, in [`Attachment`]
    /// order, for the attachment points this skeleton has.
    #[must_use]
    pub fn attachments(&self, joints: &[Mat4]) -> [Option<Mat4>; 3] {
        self.attachments
            .map(|bone| bone.and_then(|bone| joints.get(bone)).copied())
    }

    /// Each bone's transform in native Z-up WLD space for a clip.
    #[allow(
        clippy::cast_possible_truncation,
        clippy::cast_sign_loss,
        clippy::cast_precision_loss
    )]
    fn bones(&self, animation: &str, seconds: f32, looping: bool) -> Vec<Mat4> {
        let clip = self.clips.get(animation);
        let local: Vec<_> = self
            .base_pose
            .iter()
            .enumerate()
            .map(|(index, base)| {
                let Some(track) = clip.and_then(|clip| clip[index].as_ref()) else {
                    return base.matrix();
                };
                let time = if seconds.is_finite() {
                    seconds.max(0.0)
                } else {
                    0.0
                };
                let frame = if looping {
                    (time / track.interval) % track.frames.len() as f32
                } else {
                    (time / track.interval).min((track.frames.len() - 1) as f32)
                };
                let a = track.frames[frame as usize];
                let next = if looping {
                    (frame as usize + 1) % track.frames.len()
                } else {
                    (frame as usize + 1).min(track.frames.len() - 1)
                };
                let b = track.frames[next];
                let fraction = frame.fract();
                LocalTransform {
                    translation: if self.parents[index].is_none() {
                        base.translation
                    } else {
                        a.translation.lerp(b.translation, fraction)
                    },
                    rotation: a.rotation.slerp(b.rotation, fraction),
                    scale: a.scale + (b.scale - a.scale) * fraction,
                }
                .matrix()
            })
            .collect();
        compose_hierarchy(&local, &self.parents)
    }

    /// Skins every primitive with these joints.
    fn skin_all(&self, joints: &[Mat4]) -> Vec<CharacterPose> {
        let joints = self.skin_joints(joints);
        self.skins.iter().map(|skin| skin.pose(&joints)).collect()
    }
}

#[cfg(feature = "testing")]
use glam::Quat;

#[cfg(feature = "testing")]
impl CharacterAsset {
    /// A one-triangle model for tests: a root bone and a child bone the
    /// triangle hangs from, one unit up, whose `P01` turns it a quarter turn
    /// about WLD up over a second and back. `C05` thrusts the child forward;
    /// `D05` lays it on the ground behind the soles. Its catalog has one
    /// synthetic helmet entry for testing texture selection and fallback.
    #[must_use]
    pub fn testing() -> Self {
        let still = LocalTransform {
            translation: Vec3::ZERO,
            rotation: Quat::IDENTITY,
            scale: 1.0,
        };
        let raised = LocalTransform {
            translation: Vec3::Z,
            ..still
        };
        let turned = LocalTransform {
            rotation: Quat::from_rotation_z(std::f32::consts::FRAC_PI_2),
            ..raised
        };
        let swung = LocalTransform {
            translation: Vec3::new(2.0, 0.0, 1.0),
            ..raised
        };
        let lain = LocalTransform {
            translation: Vec3::new(-3.0, 0.0, 0.0),
            ..still
        };
        let positions = vec![[-1.0, 0.0, 0.0], [1.0, 0.0, 0.0], [0.0, 1.0, 0.0]];
        let normals = vec![[0.0, 0.0, 1.0]; 3];
        let mut asset = Self {
            name: "TST".into(),
            primitives: vec![ZonePrimitive {
                positions: positions.clone(),
                normals: normals.clone(),
                texture_coordinates: Vec::new(),
                indices: vec![0, 1, 2],
                texture: None,
                material_mode: MaterialMode::Opaque,
                light: Vec::new(),
            }],
            textures: Vec::new(),
            materials: vec![None],
            pieces: vec![Piece::Body(0)],
            source: PathBuf::new(),
            luclin: false,
            catalog: HashMap::from([("TSTHE0301_MDF".into(), (None, MaterialMode::Opaque))]),
            parents: vec![None, Some(0)],
            base_pose: vec![still, raised],
            clips: HashMap::from([
                (
                    "P01".into(),
                    vec![
                        None,
                        Some(AnimationTrack {
                            frames: vec![raised, turned],
                            interval: 1.0,
                        }),
                    ],
                ),
                (
                    "C05".into(),
                    vec![
                        None,
                        Some(AnimationTrack {
                            frames: vec![raised, swung],
                            interval: 0.25,
                        }),
                    ],
                ),
                (
                    "D05".into(),
                    vec![
                        None,
                        Some(AnimationTrack {
                            frames: vec![raised, lain],
                            interval: 0.5,
                        }),
                    ],
                ),
            ]),
            skins: vec![Skin {
                influences: None,
                positions,
                normals,
                bones: vec![1; 3],
            }],
            attachments: [Some(1), None, None],
            cosmetics: [None; 2],
            head: None,
            eqg: None,
        };
        let pose = asset.pose("", 0.0);
        for (primitive, pose) in asset.primitives.iter_mut().zip(pose) {
            primitive.positions = pose.positions;
            primitive.normals = pose.normals;
        }
        asset
    }

    /// The test model with additional named clips using its animated child
    /// bone. This exercises renderer selection and joint updates without
    /// depending on installed game assets.
    pub fn testing_animations(codes: &[&str]) -> Self {
        let mut asset = Self::testing();
        for code in codes {
            asset
                .clips
                .insert((*code).into(), asset.clips["P01"].clone());
        }
        asset
    }

    /// The [`testing`](Self::testing) model with its triangle repeated, once
    /// for each of `pieces`, so tests can see which pieces show.
    #[must_use]
    pub fn testing_pieces(pieces: &[Piece]) -> Self {
        let mut asset = Self::testing();
        let (primitive, skin) = (asset.primitives[0].clone(), asset.skins[0].clone());
        asset.primitives = vec![primitive; pieces.len()];
        asset.skins = vec![skin; pieces.len()];
        asset.materials = vec![None; pieces.len()];
        asset.pieces = pieces.to_vec();
        asset
    }
}

/// Loads one classic model from an explicitly selected local character archive.
///
/// # Errors
/// Rejects missing models, unsupported legacy skins/tracks, invalid hierarchies,
/// or skin groups that do not cover the mesh. It never fabricates missing bones.
pub fn load_character(path: &Path, model: &str) -> Result<CharacterAsset, LoadError> {
    load_with_donors(path, model, &[], &super::DonorArchives::default())
}

/// Loads a model as [`load_character`] does, reading its donor's animation
/// tracks from the first of `donor_archives` that has them when the model's
/// own archive has none. Each of those archives is parsed once per `parsed`
/// handle; archives that cannot be read are skipped.
///
/// # Errors
/// As [`load_character`], for the model's own archive only.
pub(super) fn load_with_donors(
    path: &Path,
    model: &str,
    donor_archives: &[PathBuf],
    parsed: &super::DonorArchives,
) -> Result<CharacterAsset, LoadError> {
    load_with_source(
        path,
        model,
        donor_archives,
        parsed,
        animation_source(&model.to_ascii_uppercase()),
    )
}

// Classic and Luclin models have different skeleton families. The caller that
// selects a model generation also selects its animation source.
#[allow(clippy::too_many_lines)]
pub(super) fn load_with_source(
    path: &Path,
    model: &str,
    donor_archives: &[PathBuf],
    parsed: &super::DonorArchives,
    source: Option<&str>,
) -> Result<CharacterAsset, LoadError> {
    let (mut archive, bytes) = open_world(path)?;
    let doc = WldDoc::parse(&bytes)
        .map_err(|errors| invalid(&format!("WLD ({} parse errors)", errors.len())))?;
    let name = model.to_ascii_uppercase();
    let identifier = format!("{name}_HS_DEF");
    let skeleton = doc
        .fragment_iter::<HierarchicalSpriteDef>()
        .find(|s| doc.get_string(s.name_reference) == Some(identifier.as_str()))
        .ok_or_else(|| invalid(&format!("unknown model {name}")))?;
    let bones = Skeleton::read(&doc, skeleton)?;
    let base_pose = bones
        .rest
        .iter()
        .map(|rest| match rest {
            Rest::Frame(frame) => Ok(*frame),
            Rest::Untracked => Err(invalid("fragment type")),
            Rest::NoDefinition => Err(invalid("base track")),
            Rest::NoFrames { .. } => Err(invalid("unsupported base transform")),
        })
        .collect::<Result<Vec<_>, _>>()?;
    let bone_names = bones
        .names
        .iter()
        .map(|name| name.ok_or_else(|| invalid("track name")))
        .collect::<Result<Vec<_>, _>>()?;
    let parents = bones.parents;
    let mut clips = HashMap::new();
    let borrowed = gather_clips(&doc, &name, &bone_names, source, true, &mut clips);
    // A donor kept in another archive (the dwarf's movements in global_chr for
    // a zone's Coldain) lends its tracks from there.
    if let Some(source) = source
        && borrowed == 0
    {
        for other in donor_archives {
            let lent = parsed.with(other, |doc| {
                gather_clips(doc, &name, &bone_names, Some(source), false, &mut clips)
            });
            if lent.is_some_and(|tracks| tracks > 0) {
                break;
            }
        }
    }
    let world = libeq::wld::load(&bytes).map_err(|error| invalid(&error.to_string()))?;
    let catalog = world
        .materials()
        .filter_map(|material| {
            let name = material.name()?.to_ascii_uppercase();
            let mode = crate::material_mode(*material.render_method())?;
            let texture = material
                .base_color_texture()
                .and_then(|texture| texture.source());
            Some((name, (texture, mode)))
        })
        .collect();
    let mut textures = Vec::new();
    let mut texture_indices = HashMap::new();
    let mut primitives = Vec::new();
    let mut materials = Vec::new();
    let mut pieces = Vec::new();
    let mut skins = Vec::new();
    // The skeleton's own meshes, then the bodies and heads that can replace
    // them, which share its bones.
    let mut sprites = Vec::new();
    for reference in skeleton.dm_sprites.as_deref().unwrap_or_default() {
        let sprite: &DmSprite = resolve(&doc, *reference)?;
        let raw: &DmSpriteDef2 = doc
            .get(&sprite.reference)
            .ok_or_else(|| invalid("legacy skin is not yet renderable"))?;
        sprites.push(raw);
    }
    let attached: Vec<_> = sprites
        .iter()
        .filter_map(|raw| doc.get_string(raw.name_reference))
        .collect();
    let others: Vec<&DmSpriteDef2> = doc
        .fragment_iter::<DmSpriteDef2>()
        .filter(|raw| {
            doc.get_string(raw.name_reference)
                .is_some_and(|mesh| !attached.contains(&mesh) && !Piece::of(&name, mesh).base())
        })
        .collect();
    sprites.extend(others);
    for raw in sprites {
        let mesh_name = doc
            .get_string(raw.name_reference)
            .ok_or_else(|| invalid("mesh name"))?;
        let mesh = world
            .meshes()
            .find(|mesh| mesh.name() == Some(mesh_name))
            .ok_or_else(|| invalid("mesh"))?;
        let bones: Vec<_> = raw
            .skin_assignment_groups
            .iter()
            .flat_map(|(count, bone)| std::iter::repeat_n(usize::from(*bone), usize::from(*count)))
            .collect();
        if bones.len() != raw.positions.len() || bones.iter().any(|bone| *bone >= parents.len()) {
            return Err(invalid("skin bone assignments"));
        }
        let piece = Piece::of(&name, mesh_name);
        for staged in stage_mesh(&mesh, &[], None) {
            let material = staged.material.clone();
            // Bone-local, in the renderer's frame, where the joints act.
            skins.push(Skin {
                influences: None,
                positions: staged
                    .positions
                    .iter()
                    .copied()
                    .map(crate::render)
                    .collect(),
                normals: staged.normals.iter().copied().map(crate::render).collect(),
                bones: bones.clone(),
            });
            primitives.push(staged.realize(&mut archive, &mut textures, &mut texture_indices)?);
            materials.push(material);
            pieces.push(piece);
        }
    }
    if primitives.is_empty() {
        return Err(invalid("model has no renderable skins"));
    }
    let attachments = [
        Attachment::RightHand,
        Attachment::LeftHand,
        Attachment::Shield,
    ]
    .map(|point| attachment_bone(&bone_names, &name, point));
    let cosmetics = ["HAIR_POINT", "BEARD_POINT"].map(|point| {
        let track = format!("{name}{point}_TRACK");
        bone_names
            .iter()
            .position(|name| name.eq_ignore_ascii_case(&track))
    });
    let head = bone_names
        .iter()
        .position(|bone| bone.eq_ignore_ascii_case(&format!("{name}HEHEAD_TRACK")));
    let mut asset = CharacterAsset {
        name,
        primitives,
        textures,
        materials,
        pieces,
        source: path.to_owned(),
        luclin: false,
        catalog,
        parents,
        base_pose,
        clips,
        skins,
        attachments,
        cosmetics,
        head,
        eqg: None,
    };
    let pose = asset.pose("", 0.0);
    for (primitive, pose) in asset.primitives.iter_mut().zip(pose) {
        primitive.positions = pose.positions;
        primitive.normals = pose.normals;
    }
    Ok(asset)
}

/// Opens an archive and reads its WLD, named after the archive.
fn open_world(path: &Path) -> Result<(PfsReader<File>, Vec<u8>), LoadError> {
    let file = File::open(path).map_err(|source| LoadError::OpenArchive {
        path: path.to_owned(),
        source,
    })?;
    let mut archive = PfsReader::open(file)?;
    let stem = path
        .file_stem()
        .and_then(|name| name.to_str())
        .ok_or_else(|| invalid("archive name"))?;
    let world_name = format!("{stem}.wld");
    let bytes = archive
        .get(&world_name)?
        .ok_or(LoadError::MissingWorld(world_name))?;
    Ok((archive, bytes))
}

/// Parses another archive's WLD, for its animation tracks only.
pub(super) fn read_world(path: &Path) -> Result<WldDoc, LoadError> {
    let (_, bytes) = open_world(path)?;
    WldDoc::parse(&bytes).map_err(|errors| invalid(&format!("WLD ({} parse errors)", errors.len())))
}

/// Adds a WLD's animation tracks for the bones of model `name`: the model's
/// own when `own` is set, and those of its donor `source` under the same bone
/// names. The model's own tracks win over inherited ones regardless of
/// fragment order. Returns how many donor tracks it found.
fn gather_clips(
    doc: &WldDoc,
    name: &str,
    bone_names: &[&str],
    source: Option<&str>,
    own: bool,
    clips: &mut HashMap<String, Vec<Option<AnimationTrack>>>,
) -> usize {
    let mut borrowed = 0;
    for track in doc.fragment_iter::<Track>() {
        let Some(track_name) = doc.get_string(track.name_reference) else {
            continue;
        };
        let Some((code, tail)) = track_name.split_at_checked(3) else {
            continue;
        };
        // Luclin adds a variant letter after the three-character action
        // (P01AHUM...); use its A variant for the ordinary standing/action clip.
        let suffix =
            if tail.starts_with(name) || source.is_some_and(|source| tail.starts_with(source)) {
                tail
            } else if let Some(tail) = tail.strip_prefix('A') {
                tail
            } else {
                continue;
            };
        let inherited = source.is_some_and(|source| suffix.starts_with(source));
        let Some(index) = bone_names.iter().position(|bone| {
            (own && *bone == suffix)
                || source.is_some_and(|source| {
                    bone.strip_prefix(name)
                        .zip(suffix.strip_prefix(source))
                        .is_some_and(|(own, donor)| own == donor)
                })
        }) else {
            continue;
        };
        let Some(definition) = doc.get(&track.reference) else {
            continue;
        };
        let Some(frames) = &definition.frame_transforms else {
            continue;
        };
        if frames.is_empty() {
            continue;
        }
        let interval = u16::try_from(track.sleep.unwrap_or(100))
            .unwrap_or(100)
            .max(1);
        borrowed += usize::from(inherited);
        let track = AnimationTrack {
            frames: frames.iter().map(LocalTransform::decode).collect(),
            interval: f32::from(interval) / 1000.0,
        };
        place_track(clips, bone_names.len(), code, index, inherited, track);
    }
    borrowed
}

/// Puts one bone's track in its clip. An inherited track only fills a slot
/// nothing holds yet, so the model's own tracks win whichever comes first.
fn place_track(
    clips: &mut HashMap<String, Vec<Option<AnimationTrack>>>,
    bones: usize,
    code: &str,
    bone: usize,
    inherited: bool,
    track: AnimationTrack,
) {
    let tracks = clips
        .entry(code.to_owned())
        .or_insert_with(|| vec![None; bones]);
    if !(inherited && tracks[bone].is_some()) {
        tracks[bone] = Some(track);
    }
}

// The table below comes from LanternExtractor, under this notice:
//
// MIT License
//
// Copyright (c) 2024 LanternEQ
//
// Permission is hereby granted, free of charge, to any person obtaining a copy
// of this software and associated documentation files (the "Software"), to deal
// in the Software without restriction, including without limitation the rights
// to use, copy, modify, merge, publish, distribute, sublicense, and/or sell
// copies of the Software, and to permit persons to whom the Software is
// furnished to do so, subject to the following conditions:
//
// The above copyright notice and this permission notice shall be included in all
// copies or substantial portions of the Software.
//
// THE SOFTWARE IS PROVIDED "AS IS", WITHOUT WARRANTY OF ANY KIND, EXPRESS OR
// IMPLIED, INCLUDING BUT NOT LIMITED TO THE WARRANTIES OF MERCHANTABILITY,
// FITNESS FOR A PARTICULAR PURPOSE AND NONINFRINGEMENT. IN NO EVENT SHALL THE
// AUTHORS OR COPYRIGHT HOLDERS BE LIABLE FOR ANY CLAIM, DAMAGES OR OTHER
// LIABILITY, WHETHER IN AN ACTION OF CONTRACT, TORT OR OTHERWISE, ARISING FROM,
// OUT OF OR IN CONNECTION WITH THE SOFTWARE OR THE USE OR OTHER DEALINGS IN THE
// SOFTWARE.

/// The model whose animations a model plays when it has none of its own,
/// from `LanternExtractor`'s `animationsources.txt`
/// (<https://github.com/LanternEQ/LanternExtractor/blob/main/LanternExtractor/ClientData/animationsources.txt>).
/// Its two rows with two-letter models (`CL`, `KA`) name no model and are
/// left out.
///
/// Inferred: a community reading of the original client, which keeps this
/// pairing in its program rather than its files; recording item 6.228.
fn animation_source(model: &str) -> Option<&'static str> {
    Some(match model {
        "CPF" => "CPM",
        "SDE" => "DML",
        "GDR" | "WUR" => "DRA",
        "FMO" | "GRI" | "SPH" => "DRK",
        "CLF" | "COF" | "GNF" | "HOF" | "KAF" | "RIF" => "DWF",
        "BRI" | "CLM" | "COK" | "COM" | "GNM" | "HOM" | "KAM" | "RIM" => "DWM",
        "ABH" | "BAF" | "BRF" | "DAF" | "ERF" | "ERO" | "FEF" | "GFF" | "HAF" | "HAG" | "HIF"
        | "HLF" | "HUF" | "QCF" | "SIR" | "ZOF" => "ELF",
        "BAM" | "BGM" | "BRM" | "DAM" | "EGM" | "ENA" | "ERM" | "FEM" | "FPM" | "GFM" | "HAM"
        | "HHM" | "HIM" | "HLM" | "HUM" | "NGM" | "QCM" | "SKE" | "TRI" | "ZOM" => "ELM",
        "PIF" => "FAF",
        "FDF" => "FDR",
        "FRG" => "FRO",
        "FRF" => "FRM",
        "STG" => "FSG",
        "GAM" | "IMP" => "GAR",
        "GOL" | "GOM" => "GIA",
        "MIN" | "YAK" => "GNN",
        "GHU" => "GOB",
        "ICF" | "ICM" | "ICN" | "IKF" | "IKS" => "IKM",
        "BGG" => "KGO",
        "LIF" | "PUM" | "STC" | "TIG" => "LIM",
        "GRF" | "GRM" | "OGM" | "OKF" | "OKM" | "TRF" | "TRM" => "OGF",
        "ARM" | "SKU" => "RAT",
        "IKH" => "REA",
        "BTM" => "RHI",
        "TOT" => "SCA",
        "SPC" => "SPE",
        "BET" => "SPI",
        "SSK" => "SRW",
        "BWD" | "CCD" | "DR2" | "PRI" => "TRK",
        "VRF" => "VRM",
        "KOB" => "WER",
        _ => return None,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    #[cfg(not(feature = "testing"))]
    use glam::Quat;
    use libeq::wld::parser::FrameTransform;

    #[test]
    fn models_without_movements_borrow_from_the_listed_model() {
        assert_eq!(animation_source("COM"), Some("DWM"));
        assert_eq!(animation_source("COF"), Some("DWF"));
        assert_eq!(animation_source("COK"), Some("DWM"));
        assert_eq!(animation_source("KOB"), Some("WER"));
        assert_eq!(animation_source("HUM"), Some("ELM"));
        assert_eq!(animation_source("FRF"), Some("FRM"));
        assert_eq!(animation_source("GNN"), None);
        assert_eq!(animation_source("CL"), None);
    }

    #[test]
    fn every_donor_has_movements_of_its_own() {
        let models = (b'A'..=b'Z').flat_map(|a| {
            (b'A'..=b'Z').flat_map(move |b| {
                (b'0'..=b'Z').map(move |c| String::from_utf8(vec![a, b, c]).unwrap())
            })
        });
        let mut rows = 0;
        for model in models {
            if let Some(donor) = animation_source(&model) {
                rows += 1;
                assert_eq!(donor.len(), 3, "{model}");
                assert_ne!(donor, model);
                assert_eq!(animation_source(donor), None, "{model} -> {donor}");
            }
        }
        assert_eq!(rows, 100);
    }

    #[test]
    fn own_tracks_win_and_borrowed_ones_fill_only_empty_bones() {
        let track = |angle: f32| AnimationTrack {
            frames: vec![LocalTransform {
                translation: Vec3::ZERO,
                rotation: Quat::from_rotation_z(angle),
                scale: 1.0,
            }],
            interval: 0.1,
        };
        let angle = |clips: &HashMap<String, Vec<Option<AnimationTrack>>>, bone: usize| {
            clips["L01"][bone]
                .as_ref()
                .map(|track| track.frames[0].rotation.to_axis_angle().1)
        };
        let mut clips = HashMap::new();
        // Inherited first, then the model's own: the own track replaces it.
        place_track(&mut clips, 3, "L01", 0, true, track(1.0));
        place_track(&mut clips, 3, "L01", 0, false, track(2.0));
        // Own first, then inherited: the own track stays.
        place_track(&mut clips, 3, "L01", 1, false, track(2.0));
        place_track(&mut clips, 3, "L01", 1, true, track(1.0));
        // A later archive's donor fills only the bone nothing holds.
        place_track(&mut clips, 3, "L01", 2, true, track(1.0));
        for (bone, expected) in [(0, 2.0), (1, 2.0), (2, 1.0)] {
            assert!((angle(&clips, bone).unwrap() - expected).abs() < 0.0001);
        }
    }

    #[test]
    fn held_pose_keeps_final_frame_while_locomotion_still_loops() {
        let base = LocalTransform {
            translation: Vec3::ZERO,
            rotation: Quat::IDENTITY,
            scale: 1.0,
        };
        let final_frame = LocalTransform {
            rotation: Quat::from_rotation_z(std::f32::consts::PI),
            ..base
        };
        let asset = CharacterAsset {
            name: "synthetic".into(),
            primitives: Vec::new(),
            textures: Vec::new(),
            materials: Vec::new(),
            pieces: Vec::new(),
            source: PathBuf::new(),
            luclin: false,
            catalog: HashMap::new(),
            parents: vec![None],
            base_pose: vec![base],
            clips: HashMap::from([(
                "P02".into(),
                vec![Some(AnimationTrack {
                    frames: vec![base, final_frame],
                    interval: 1.0,
                })],
            )]),
            skins: vec![Skin {
                influences: None,
                positions: vec![[1.0, 0.0, 0.0]],
                normals: vec![[1.0, 0.0, 0.0]],
                bones: vec![0],
            }],
            attachments: [Some(0), None, None],
            cosmetics: [None; 2],
            head: None,
            eqg: None,
        };
        for time in [1.0, 1.5, 2.0, 10.0] {
            assert!((asset.pose_held("P02", time)[0].positions[0][0] + 1.0).abs() < 0.0001);
        }
        assert!((asset.pose("P02", 2.0)[0].positions[0][0] - 1.0).abs() < 0.0001);
        for time in [-1.0, f32::NAN] {
            assert!((asset.pose_held("P02", time)[0].positions[0][0] - 1.0).abs() < 0.0001);
        }
        assert!((asset.pose_held("missing", 10.0)[0].positions[0][0] - 1.0).abs() < 0.0001);
    }

    #[test]
    fn a_clip_lasts_as_long_as_its_longest_track() {
        let still = LocalTransform {
            translation: Vec3::ZERO,
            rotation: Quat::IDENTITY,
            scale: 1.0,
        };
        let track = |frames: usize, interval: f32| {
            Some(AnimationTrack {
                frames: vec![still; frames],
                interval,
            })
        };
        let asset = CharacterAsset {
            name: "synthetic".into(),
            primitives: Vec::new(),
            textures: Vec::new(),
            materials: Vec::new(),
            pieces: Vec::new(),
            source: PathBuf::new(),
            luclin: false,
            catalog: HashMap::new(),
            parents: vec![None, Some(0), Some(0)],
            base_pose: vec![still; 3],
            clips: HashMap::from([
                ("C05".into(), vec![track(4, 0.1), None, track(10, 0.08)]),
                ("P01".into(), vec![None, None, None]),
            ]),
            skins: Vec::new(),
            attachments: [None; 3],
            cosmetics: [None; 2],
            head: None,
            eqg: None,
        };
        assert!((asset.clip_seconds("C05").unwrap() - 0.8).abs() < 0.0001);
        // A clip with no tracks, or none at all, has no length.
        assert_eq!(asset.clip_seconds("P01"), None);
        assert_eq!(asset.clip_seconds("C08"), None);
    }

    #[test]
    fn a_clip_moves_the_body_only_with_a_track_below_the_root() {
        let still = LocalTransform {
            translation: Vec3::ZERO,
            rotation: Quat::IDENTITY,
            scale: 1.0,
        };
        let track = || {
            Some(AnimationTrack {
                frames: vec![still; 2],
                interval: 0.1,
            })
        };
        let asset = CharacterAsset {
            name: "synthetic".into(),
            primitives: Vec::new(),
            textures: Vec::new(),
            materials: Vec::new(),
            pieces: Vec::new(),
            source: PathBuf::new(),
            luclin: false,
            catalog: HashMap::new(),
            parents: vec![None, Some(0), Some(1)],
            base_pose: vec![still; 3],
            clips: HashMap::from([
                // The root's track only, as a gnoll's walk.
                ("L01".into(), vec![track(), None, None]),
                ("L02".into(), vec![track(), None, track()]),
            ]),
            skins: Vec::new(),
            attachments: [None; 3],
            cosmetics: [None; 2],
            head: None,
            eqg: None,
        };
        assert!(!asset.clip_moves_body("L01"));
        assert!(asset.clip_moves_body("L02"));
        assert!(!asset.clip_moves_body("L09"));
    }

    #[test]
    fn fixed_point_translation_and_quaternion_have_independent_scales() {
        let frame = FrameTransform {
            rotate_denominator: 100,
            rotate_x_numerator: 0,
            rotate_y_numerator: 0,
            rotate_z_numerator: 100,
            shift_x_numerator: 512,
            shift_y_numerator: 0,
            shift_z_numerator: 0,
            shift_denominator: 128,
        };
        let point = LocalTransform::decode(&frame)
            .matrix()
            .transform_point3(Vec3::X);
        assert!((point - Vec3::new(2.0, 0.5, 0.0)).length() < 0.0001);
    }

    #[test]
    fn attachment_points_are_found_by_bone_name_for_this_model() {
        let bones = [
            "HUMPE_TRACK",
            "HUMR_POINT_TRACK",
            "HUML_POINT_DAG",
            "HUMSHIELD_POINT_TRACK",
            "ELMR_POINT_TRACK",
        ];
        assert_eq!(
            attachment_bone(&bones, "HUM", Attachment::RightHand),
            Some(1)
        );
        assert_eq!(
            attachment_bone(&bones, "HUM", Attachment::LeftHand),
            Some(2)
        );
        assert_eq!(attachment_bone(&bones, "HUM", Attachment::Shield), Some(3));
        assert_eq!(
            attachment_bone(&bones, "ELM", Attachment::RightHand),
            Some(4)
        );
        assert_eq!(attachment_bone(&bones, "ELM", Attachment::Shield), None);
    }

    #[test]
    fn attachments_come_in_the_poses_frame() {
        // A bone raised along WLD up (Z) holds its item up the renderer's Y.
        let base = LocalTransform {
            translation: Vec3::new(0.0, 0.0, 5.0),
            rotation: Quat::IDENTITY,
            scale: 1.0,
        };
        let asset = CharacterAsset {
            name: "synthetic".into(),
            primitives: Vec::new(),
            textures: Vec::new(),
            materials: Vec::new(),
            pieces: Vec::new(),
            source: PathBuf::new(),
            luclin: false,
            catalog: HashMap::new(),
            parents: vec![None],
            base_pose: vec![base],
            clips: HashMap::new(),
            skins: Vec::new(),
            attachments: [Some(0), None, None],
            cosmetics: [None; 2],
            head: None,
            eqg: None,
        };
        let (_, attachments) = asset.pose_with_attachments("", 0.0, true, &[]);
        let hand = attachments[Attachment::RightHand.index()].unwrap();
        assert!((hand.transform_point3(Vec3::ZERO) - Vec3::new(0.0, 5.0, 0.0)).length() < 0.0001);
        assert!(attachments[Attachment::Shield.index()].is_none());
    }

    #[test]
    fn the_top_is_the_drawn_heads_else_the_highest_drawn_point() {
        let at = |heights: &[f32]| Skin {
            influences: None,
            positions: heights.iter().map(|y| [0.0, *y, 0.0]).collect(),
            normals: vec![[0.0, 1.0, 0.0]; heights.len()],
            bones: vec![0; heights.len()],
        };
        let asset = CharacterAsset {
            name: "synthetic".into(),
            primitives: Vec::new(),
            textures: Vec::new(),
            materials: Vec::new(),
            pieces: vec![Piece::Body(0), Piece::Head(0), Piece::Head(1)],
            source: PathBuf::new(),
            luclin: false,
            catalog: HashMap::new(),
            parents: vec![None],
            base_pose: Vec::new(),
            clips: HashMap::new(),
            skins: vec![at(&[0.0, 6.0]), at(&[3.0, 4.5]), at(&[5.0])],
            attachments: [None; 3],
            cosmetics: [None; 2],
            head: None,
            eqg: None,
        };
        let still = [Mat4::IDENTITY];
        // Arms raised over a lowered head: the name stays with the head.
        assert_eq!(asset.top(&still, &[true, true, false]), Some(4.5));
        // A helmed head drawn instead of the bare one.
        assert_eq!(asset.top(&still, &[true, false, true]), Some(5.0));
        // No head drawn: the top of what is.
        assert_eq!(asset.top(&still, &[true, false, false]), Some(6.0));
        assert_eq!(asset.top(&still, &[false, false, false]), None);
        // The joints place the points: a head lifted by 2.
        let lifted = [Mat4::from_translation(Vec3::Y * 2.0)];
        assert_eq!(asset.top(&lifted, &[true, true, false]), Some(6.5));
    }

    #[test]
    fn a_model_stands_on_the_lowest_point_its_standing_clip_reaches() {
        // A foot hung a unit under a hip bone, which the standing clip
        // lowers by half a unit and back.
        let hip = LocalTransform {
            translation: Vec3::ZERO,
            rotation: Quat::IDENTITY,
            scale: 1.0,
        };
        let lowered = LocalTransform {
            translation: Vec3::NEG_Z * 0.5,
            ..hip
        };
        // In the renderer's frame, where skins hold their vertices.
        let foot = [0.0, -1.0, 0.0];
        let model = |clips: HashMap<String, Vec<Option<AnimationTrack>>>| {
            let mut asset = CharacterAsset {
                name: "synthetic".into(),
                primitives: vec![ZonePrimitive {
                    positions: vec![[0.0; 3]],
                    normals: vec![[0.0, 1.0, 0.0]],
                    texture_coordinates: Vec::new(),
                    indices: Vec::new(),
                    texture: None,
                    material_mode: MaterialMode::Opaque,
                    light: Vec::new(),
                }],
                textures: Vec::new(),
                materials: vec![None],
                pieces: vec![Piece::Body(0)],
                source: PathBuf::new(),
                luclin: false,
                catalog: HashMap::new(),
                parents: vec![None, Some(0)],
                base_pose: vec![hip, hip],
                clips,
                skins: vec![Skin {
                    influences: None,
                    positions: vec![foot],
                    normals: vec![[0.0, 1.0, 0.0]],
                    bones: vec![1],
                }],
                attachments: [None; 3],
                cosmetics: [None; 2],
                head: None,
                eqg: None,
            };
            let pose = asset.pose("", 0.0);
            asset.primitives[0].positions = pose[0].positions.clone();
            asset
        };
        let standing = HashMap::from([(
            STANDING_CLIP.into(),
            vec![
                None,
                Some(AnimationTrack {
                    frames: vec![hip, lowered],
                    interval: 1.0,
                }),
            ],
        )]);
        let asset = model(standing);
        assert_eq!(asset.span().map(|(bottom, _)| bottom), Some(-1.0));
        let soles = asset.standing_bottom().unwrap();
        assert!((soles + 1.5).abs() < 1e-5, "{soles}");
        // Without a standing clip, the base pose's bottom.
        assert_eq!(model(HashMap::new()).standing_bottom(), Some(-1.0));
    }

    #[test]
    fn joints_place_the_bind_vertices_where_wld_skinning_puts_them() {
        // One bone turned, scaled and moved in WLD space, as a track frame is.
        let bone = LocalTransform {
            translation: Vec3::new(1.0, -2.0, 3.0),
            rotation: Quat::from_rotation_z(0.7) * Quat::from_rotation_x(-0.4),
            scale: 1.5,
        };
        let libeq_position = [0.3, -1.2, 2.5];
        let libeq_normal = [0.0, 0.6, 0.8];
        let asset = CharacterAsset {
            name: "synthetic".into(),
            primitives: Vec::new(),
            textures: Vec::new(),
            materials: Vec::new(),
            pieces: vec![Piece::Body(0)],
            source: PathBuf::new(),
            luclin: false,
            catalog: HashMap::new(),
            parents: vec![None],
            base_pose: vec![bone],
            clips: HashMap::new(),
            skins: vec![Skin {
                influences: None,
                positions: vec![crate::render(libeq_position)],
                normals: vec![crate::render(libeq_normal)],
                bones: vec![0],
            }],
            attachments: [None; 3],
            cosmetics: [None; 2],
            head: None,
            eqg: None,
        };
        // Skinning in WLD space, then converting to the renderer's frame.
        let wld = bone.matrix();
        let expected_position =
            eq_client_axes::from_wld(wld.transform_point3(crate::wld(libeq_position)));
        let expected_normal =
            eq_client_axes::from_wld(wld.transform_vector3(crate::wld(libeq_normal)).normalize());
        let joints = asset.joints("", 0.0, true);
        assert_eq!(asset.bone_count(), 1);
        let skin = asset.skin(0).unwrap();
        let placed = joints[skin.bones[0]].transform_point3(Vec3::from_array(skin.positions[0]));
        assert!((placed - expected_position).length() < 1e-5);
        let pose = &asset.pose("", 0.0)[0];
        assert!((Vec3::from_array(pose.positions[0]) - expected_position).length() < 1e-5);
        assert!((Vec3::from_array(pose.normals[0]) - expected_normal).length() < 1e-5);
        // A joint is a turn, a uniform scale and a move, which a transform
        // holds as it is.
        let (scale, _, _) = joints[0].to_scale_rotation_translation();
        assert!((scale - Vec3::splat(1.5)).length() < 1e-5);
        assert!(asset.skin(1).is_none());
    }

    #[test]
    fn mesh_names_say_which_body_or_head_they_are() {
        assert_eq!(Piece::of("HUM", "HUM_DMSPRITEDEF"), Piece::Body(0));
        assert_eq!(Piece::of("HUM", "HUM01_DMSPRITEDEF"), Piece::Body(1));
        assert_eq!(Piece::of("HUM", "HUMHE00_DMSPRITEDEF"), Piece::Head(0));
        assert_eq!(Piece::of("HUM", "HUMHE03_DMSPRITEDEF"), Piece::Head(3));
        for other in [
            "ELF_DMSPRITEDEF",
            "HUMHE3_DMSPRITEDEF",
            "HUMXX_DMSPRITEDEF",
            "HUM1A_DMSPRITEDEF",
            "HUM01",
        ] {
            assert_eq!(Piece::of("HUM", other), Piece::Fixed, "{other}");
        }
        assert!(Piece::Fixed.base() && Piece::Head(0).base() && !Piece::Body(1).base());
    }

    #[test]
    fn child_inherits_parent_rotation_and_translation() {
        let local = [
            Mat4::from_translation(Vec3::X),
            Mat4::from_rotation_z(std::f32::consts::FRAC_PI_2),
        ];
        let world = compose_hierarchy(&local, &[Some(1), None]);
        assert!((world[0].transform_point3(Vec3::ZERO) - Vec3::Y).length() < 0.0001);
    }
}
