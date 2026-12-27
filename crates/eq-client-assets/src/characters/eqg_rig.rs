//! Bone hierarchy, inverse binds and timed pose tracks in installed EQG assets.
//!
//! EQGM/EQGS and EQGA layouts were cross-checked against installed CWR, CWG,
//! MUR and IT10750 and the MIT Quail MOD/MDS/ANI readers.

use std::collections::HashMap;

use glam::{Mat4, Quat, Vec3};

use crate::{LoadError, skeleton::compose_hierarchy};

const BONE_BYTES: usize = 56;
const WEIGHT_BYTES: usize = 36;
const KEY_BYTES: usize = 44;
const MAX_BONES: usize = 256;
/// The longest clip a model may have. Placing a model steps through its clips.
pub(super) const MAX_CLIP_MS: u32 = 600_000;

pub(super) fn invalid(detail: &str) -> LoadError {
    LoadError::ParseWorld(format!("invalid EQG rig {detail}"))
}

/// Each vertex's authored weighted joints, normalized once during loading.
#[derive(Clone, Copy, Debug)]
pub struct Influences {
    /// Index into the rig for each weight.
    pub joints: [u16; 4],
    /// Linear blend weights in the same order.
    pub weights: [f32; 4],
}

#[derive(Clone, Copy, Debug)]
struct Local {
    position: Vec3,
    rotation: Quat,
    scale: Vec3,
}

impl Local {
    fn read(input: &mut Input<'_>) -> Option<Self> {
        let position = Vec3::from_array(input.floats()?);
        let rotation = Quat::from_array(input.floats()?);
        let scale = Vec3::from_array(input.floats()?);
        if !position.is_finite() || !rotation.is_finite() || !scale.is_finite() {
            return None;
        }
        let rotation = if rotation.length_squared() > f32::EPSILON {
            rotation.normalize().conjugate()
        } else {
            Quat::IDENTITY
        };
        Some(Self {
            position,
            rotation,
            scale,
        })
    }

    fn mix(self, next: Self, t: f32) -> Self {
        Self {
            position: self.position.lerp(next.position, t),
            rotation: self.rotation.slerp(next.rotation, t),
            scale: self.scale.lerp(next.scale, t),
        }
    }

    fn matrix(self) -> Mat4 {
        Mat4::from_scale_rotation_translation(self.scale, self.rotation, self.position)
    }
}

#[derive(Clone, Debug)]
struct Track {
    time: Vec<f32>,
    keys: Vec<Local>,
}

impl Track {
    fn sample(&self, at: f32) -> Local {
        let later = self.time.partition_point(|time| *time <= at);
        let before = later.saturating_sub(1);
        let Some(&next) = self.keys.get(later) else {
            return self.keys[before];
        };
        let span = self.time[later] - self.time[before];
        let fraction = if span > 0.0 {
            (at - self.time[before]) / span
        } else {
            0.0
        };
        self.keys[before].mix(next, fraction)
    }
}

#[derive(Clone, Debug)]
pub(super) struct Clip {
    length: f32,
    tracks: Vec<Option<Track>>,
}

#[derive(Clone, Debug)]
pub(super) struct Rig {
    pub names: Vec<String>,
    pub root_bone: bool,
    pub parents: Vec<Option<usize>>,
    pub inverse_bind: Vec<Mat4>,
    pub emitters: Vec<crate::items::ItemEmitter>,
    bind: Vec<Local>,
    clips: HashMap<String, Clip>,
}

impl Rig {
    pub fn read(bytes: &[u8], strings: &[u8], count: usize) -> Option<Self> {
        if count == 0 || count > MAX_BONES || bytes.len() != count.checked_mul(BONE_BYTES)? {
            return None;
        }
        let mut names = Vec::with_capacity(count);
        let mut root_bone = false;
        let mut hierarchy = Vec::with_capacity(count);
        let mut bind = Vec::with_capacity(count);
        for row in bytes.as_chunks::<BONE_BYTES>().0 {
            let mut input = Input::new(row);
            let bone = name(strings, input.word()?)?;
            root_bone |= super::has_root_bone([bone]);
            names.push(bone.to_ascii_uppercase());
            hierarchy.push((input.word()?, input.count()?, input.word()?));
            bind.push(Local::read(&mut input)?);
        }
        let parents = parents(&hierarchy)?;
        let rest: Vec<_> = bind.iter().map(|bone| bone.matrix()).collect();
        let inverse_bind: Vec<_> = compose_hierarchy(&rest, &parents)
            .into_iter()
            .map(|bone| eq_client_axes::wld_transform(bone.inverse()))
            .collect();
        if inverse_bind.iter().any(|matrix| !matrix.is_finite()) {
            return None;
        }
        Some(Self {
            names,
            root_bone,
            parents,
            inverse_bind,
            emitters: Vec::new(),
            bind,
            clips: HashMap::new(),
        })
    }

    pub fn add_clip(&mut self, code: &str, bytes: &[u8]) -> Option<()> {
        let mut input = Input::new(bytes);
        if input.take(4)? != b"EQGA" {
            return None;
        }
        let version = input.word()?;
        if !(1..=2).contains(&version) {
            return None;
        }
        let string_bytes = input.count()?;
        let count = input.count()?;
        if count > MAX_BONES {
            return None;
        }
        if version == 2 {
            input.word()?;
        }
        let strings = input.take(string_bytes)?;
        let mut tracks = vec![None; self.names.len()];
        let mut length: f32 = 0.0;
        for _ in 0..count {
            let frames = input.count()?;
            let bone = name(strings, input.word()?)?;
            let mut frames = Input::new(input.take(frames.checked_mul(KEY_BYTES)?)?);
            let Some(index) = self
                .names
                .iter()
                .position(|name| name.eq_ignore_ascii_case(bone))
            else {
                continue;
            };
            let track = track(&mut frames)?;
            if let Some(last) = track.time.last() {
                length = length.max(*last);
                tracks[index] = Some(track);
            }
        }
        if tracks.iter().all(Option::is_none) || !matches!(input.remaining, [] | [0, 0, 0, 0]) {
            return None;
        }
        self.clips.insert(code.to_owned(), Clip { length, tracks });
        Some(())
    }

    pub fn codes(&self) -> impl Iterator<Item = &str> {
        self.clips.keys().map(String::as_str)
    }

    pub fn length(&self, code: &str) -> Option<f32> {
        self.clips.get(code).map(|clip| clip.length)
    }

    pub fn moves_body(&self, code: &str) -> bool {
        self.clips.get(code).is_some_and(|clip| {
            clip.tracks
                .iter()
                .zip(&self.parents)
                .any(|(track, parent)| track.is_some() && parent.is_some())
        })
    }

    /// Each bone under its parent for a clip: its place, turn and size.
    pub fn locals(
        &self,
        code: &str,
        seconds: f32,
        looping: bool,
    ) -> impl Iterator<Item = (Vec3, Quat, Vec3)> + '_ {
        let clip = self.clips.get(code);
        let at = clip.map_or(0.0, |clip| {
            let seconds = if seconds.is_finite() {
                seconds.max(0.0)
            } else {
                0.0
            };
            if looping && clip.length > 0.0 {
                seconds % clip.length
            } else {
                seconds
            }
        });
        self.bind.iter().enumerate().map(move |(index, base)| {
            let mut local = clip
                .and_then(|clip| clip.tracks[index].as_ref())
                .map_or(*base, |track| track.sample(at));
            // The simulation owns root movement; authoring moves only
            // the character's pose beneath that root.
            if self.parents[index].is_none() {
                local.position = base.position;
            }
            (local.position, local.rotation, local.scale)
        })
    }
}

fn parents(hierarchy: &[(u32, usize, u32)]) -> Option<Vec<Option<usize>>> {
    let mut parents = vec![None; hierarchy.len()];
    for (parent, &(_, children, mut next)) in hierarchy.iter().enumerate() {
        if children > hierarchy.len() {
            return None;
        }
        for _ in 0..children {
            let child = usize::try_from(next).ok()?;
            next = hierarchy.get(child)?.0;
            if parents.get_mut(child)?.replace(parent).is_some() {
                return None;
            }
        }
    }
    crate::skeleton::validate_parents(&parents).ok()?;
    Some(parents)
}

#[allow(
    clippy::cast_precision_loss,
    reason = "milliseconds are bounded to ten minutes"
)]
fn track(input: &mut Input<'_>) -> Option<Track> {
    let mut time = Vec::new();
    let mut keys = Vec::new();
    let mut previous = 0;
    while !input.remaining.is_empty() {
        let ms = input.word()?;
        if ms < previous || ms > MAX_CLIP_MS {
            return None;
        }
        previous = ms;
        time.push(ms as f32 / 1000.0);
        keys.push(Local::read(input)?);
    }
    Some(Track { time, keys })
}

pub(super) fn weights(bytes: &[u8], vertices: usize, bones: usize) -> Option<Vec<Influences>> {
    if bytes.len() != vertices.checked_mul(WEIGHT_BYTES)? || bones == 0 {
        return None;
    }
    bytes
        .as_chunks::<WEIGHT_BYTES>()
        .0
        .iter()
        .map(|row| {
            let mut input = Input::new(row);
            let count = input.count()?;
            if count > 4 {
                return None;
            }
            let mut joints = [0; 4];
            let mut weights = [0.0; 4];
            for (joint, weight) in joints.iter_mut().zip(&mut weights).take(count) {
                let index = input.count()?;
                let value = f32::from_bits(input.word()?);
                if index >= bones || !value.is_finite() || value < 0.0 {
                    return None;
                }
                *joint = u16::try_from(index).ok()?;
                *weight = value;
            }
            let total: f32 = weights.iter().sum();
            if !total.is_finite() {
                return None;
            }
            if total > 0.0 {
                for weight in &mut weights {
                    *weight /= total;
                }
            } else {
                weights[0] = 1.0;
            }
            Some(Influences { joints, weights })
        })
        .collect()
}

pub(super) fn name(strings: &[u8], index: u32) -> Option<&str> {
    let string = strings.get(usize::try_from(index).ok()?..)?;
    let end = string.iter().position(|byte| *byte == 0)?;
    std::str::from_utf8(&string[..end]).ok()
}

pub(super) struct Input<'a> {
    pub remaining: &'a [u8],
}

impl<'a> Input<'a> {
    pub const fn new(remaining: &'a [u8]) -> Self {
        Self { remaining }
    }

    pub fn take(&mut self, bytes: usize) -> Option<&'a [u8]> {
        let (result, rest) = self.remaining.split_at_checked(bytes)?;
        self.remaining = rest;
        Some(result)
    }

    pub fn word(&mut self) -> Option<u32> {
        let (word, rest) = self.remaining.split_first_chunk::<4>()?;
        self.remaining = rest;
        Some(u32::from_le_bytes(*word))
    }

    pub fn count(&mut self) -> Option<usize> {
        usize::try_from(self.word()?).ok()
    }

    fn floats<const N: usize>(&mut self) -> Option<[f32; N]> {
        let mut values = [0.0; N];
        for value in &mut values {
            *value = f32::from_bits(self.word()?);
        }
        Some(values)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn animation_controller_checks_authored_names_before_normalizing_for_lookup() {
        let mut bone: Vec<u8> = [0_u32, u32::MAX, 0, u32::MAX]
            .into_iter()
            .flat_map(u32::to_le_bytes)
            .collect();
        bone.extend(
            [0_f32, 0., 0., 0., 0., 0., 1., 1., 1., 1.]
                .into_iter()
                .flat_map(f32::to_le_bytes),
        );
        for (name, root_bone) in [(b"ROOT_BONE\0", true), (b"root_bone\0", false)] {
            let rig = Rig::read(&bone, name, 1).unwrap();
            assert_eq!(rig.names, ["ROOT_BONE"]);
            assert_eq!(rig.root_bone, root_bone);
        }
    }
}
