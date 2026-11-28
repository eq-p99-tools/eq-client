//! Authored continuous effects for rigid EQG item models.
use std::{fs::File, io, path::Path};

use glam::Vec3;
use libeq::pfs::PfsReader;

use crate::{
    LoadError,
    spells::effects::{Emitter, SpellEffects},
};

use super::{ItemModel, model_key};

const ARCHIVES: [&str; 3] = ["omensequip.eqg", "donequip.eqg", "dodequip.eqg"];
const HEADER: usize = 12;
const POINT: usize = 164;
const MAX_ROWS: usize = 256;

/// A particle definition and the attachment point in the item's render frame.
#[derive(Clone, Debug)]
pub struct ItemEmitter {
    /// Emission origin in the same axes and units as the item's geometry.
    pub offset: [f32; 3],
    /// Authored definition from `ActorEmittersNew.edd`.
    pub emitter: Emitter,
}

/// The installed global EQG equipment archives with an actor effect catalog.
/// The classic item loader retains precedence when both formats name a model.
pub struct ActorItems {
    archives: Vec<PfsReader<File>>,
    effects: SpellEffects,
}

impl ActorItems {
    /// Opens the optional actor effect catalog and installed EQG equipment.
    /// Missing data leaves this source unavailable.
    ///
    /// # Errors
    /// Returns an error if a present catalog or archive cannot be read.
    pub fn open(directory: &Path) -> Result<Option<Self>, LoadError> {
        let catalog = directory.join("ActorEmittersNew.edd");
        let bytes = match std::fs::read(&catalog) {
            Ok(bytes) => bytes,
            Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(None),
            Err(source) => {
                return Err(LoadError::OpenArchive {
                    path: catalog,
                    source,
                });
            }
        };
        let effects = SpellEffects::parse(&[], &bytes).map_err(|error| LoadError::Unreadable {
            zone: "actor equipment emitters".into(),
            message: error.to_string(),
        })?;
        let mut archives = Vec::new();
        for name in ARCHIVES {
            let path = directory.join(name);
            match File::open(&path) {
                Ok(file) => archives.push(PfsReader::open(file)?),
                Err(error) if error.kind() == io::ErrorKind::NotFound => {}
                Err(source) => return Err(LoadError::OpenArchive { path, source }),
            }
        }
        Ok(Some(Self { archives, effects }))
    }

    /// Loads a rigid model only when a matching point and continuous emitter
    /// are present in the same archive.
    ///
    /// # Errors
    /// Returns an error on archive, model geometry or texture decoding failure.
    pub fn model(&mut self, name: &str) -> Result<Option<ItemModel>, LoadError> {
        let key = model_key(name);
        let Some(number) = key.strip_prefix("IT") else {
            return Ok(None);
        };
        if number.is_empty() || !number.bytes().all(|b| b.is_ascii_digit()) {
            return Ok(None);
        }
        let stem = key.to_ascii_lowercase();
        for archive in &mut self.archives {
            let (Some(particles), Some(points)) = (
                archive.get(&format!("{stem}.prt"))?,
                archive.get(&format!("{stem}.pts"))?,
            ) else {
                continue;
            };
            let actor_emitters = attachments(&particles, &points, &self.effects);
            if actor_emitters.is_empty() {
                continue;
            }
            let Some((primitives, textures)) = crate::eqg::rigid_item(archive, &stem)? else {
                continue;
            };
            return Ok(Some(ItemModel {
                name: key,
                flat: super::flat(&primitives),
                primitives,
                textures,
                actor_emitters,
            }));
        }
        Ok(None)
    }
}

fn word(bytes: &[u8], offset: usize) -> u32 {
    u32::from_le_bytes(std::array::from_fn(|i| bytes[offset + i]))
}

fn records(bytes: &[u8], magic: [u8; 4], stride: usize) -> Option<impl Iterator<Item = &[u8]>> {
    if bytes.len() < HEADER || !bytes.starts_with(&magic) {
        return None;
    }
    let count = usize::try_from(word(bytes, 4)).ok()?;
    if count > MAX_ROWS || HEADER + count * stride != bytes.len() {
        return None;
    }
    Some(bytes[HEADER..].chunks_exact(stride))
}

fn c_string(bytes: &[u8]) -> Option<&str> {
    let end = bytes.iter().position(|byte| *byte == 0)?;
    std::str::from_utf8(&bytes[..end]).ok()
}

fn origin_point(record: &[u8]) -> Option<(&str, [f32; 3])> {
    let name = c_string(&record[..64])?;
    if !c_string(&record[64..128])?.eq_ignore_ascii_case("ATTACH_TO_ORIGIN") {
        return None;
    }
    let xyz = std::array::from_fn(|axis| f32::from_bits(word(record, 128 + axis * 4)));
    xyz.iter().all(|axis| axis.is_finite()).then(|| {
        let position = eq_client_axes::from_wld(Vec3::from_array(xyz));
        (name, position.to_array())
    })
}

fn attachments(particles: &[u8], points: &[u8], effects: &SpellEffects) -> Vec<ItemEmitter> {
    if particles.len() < HEADER || points.len() < HEADER || word(points, 8) != 1 {
        return Vec::new();
    }
    let layout = match word(particles, 8) {
        3 => 100,
        4 => 104,
        5 => 108,
        _ => return Vec::new(),
    };
    let (Some(particles), Some(points)) = (
        records(particles, *b"PTCL", layout),
        records(points, *b"EQPT", POINT),
    ) else {
        return Vec::new();
    };
    let points: Vec<_> = points.filter_map(origin_point).collect();
    particles
        .filter_map(|row| {
            // The installed Base rows have zero event, animation and delay
            // fields, and an all-ones variant selector. Leave event/variant
            // triggers and delayed births out of this idle producer.
            if row[68..88] != [0; 20] || word(row, 92) != 0 || word(row, 96) != u32::MAX {
                return None;
            }
            let point = c_string(&row[4..68])?;
            let mut candidates = points
                .iter()
                .filter(|(name, _)| name.eq_ignore_ascii_case(point));
            let offset = candidates.next()?.1;
            if candidates.next().is_some() {
                return None;
            }
            let emitter = effects.emitter(word(row, 0))?.clone();
            Some(ItemEmitter { offset, emitter })
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::spells::effects::ImageFamily;

    fn put(row: &mut [u8], offset: usize, value: u32) {
        row[offset..offset + 4].copy_from_slice(&value.to_le_bytes());
    }

    fn file(header: [u8; 4], layout: u32, stride: usize) -> Vec<u8> {
        let mut bytes = vec![0; HEADER + stride];
        bytes[..4].copy_from_slice(&header);
        put(&mut bytes, 4, 1);
        put(&mut bytes, 8, layout);
        bytes
    }

    fn catalog() -> SpellEffects {
        let mut edd = b"EDD\x00110\0".to_vec();
        edd.resize(8 + 2 * 416, 0);
        edd[8 + 416 + 64..8 + 416 + 72].copy_from_slice(b"test.tga");
        SpellEffects::parse(&[], &edd).unwrap()
    }

    #[test]
    fn a_rigid_actor_attachment_resolves_the_authored_point_and_index() {
        let mut prt = file(*b"PTCL", 4, 104);
        let mut pts = file(*b"EQPT", 1, POINT);
        let row = &mut prt[HEADER..];
        put(row, 0, 1);
        row[4..7].copy_from_slice(b"GEM");
        put(row, 96, u32::MAX);
        let point = &mut pts[HEADER..];
        point[..3].copy_from_slice(b"gem");
        point[64..80].copy_from_slice(b"ATTACH_TO_ORIGIN");
        let position = [1.0_f32, 2.0, 3.0];
        for (axis, value) in position.into_iter().enumerate() {
            put(point, 128 + axis * 4, value.to_bits());
        }
        let effects = catalog();
        let emitters = attachments(&prt, &pts, &effects);
        assert_eq!(emitters.len(), 1);
        assert_eq!(emitters[0].emitter.image, "test.tga");
        assert_eq!(
            emitters[0].offset.map(f32::to_bits),
            eq_client_axes::from_wld(Vec3::from_array(position))
                .to_array()
                .map(f32::to_bits)
        );

        let mut triggered = prt.clone();
        put(&mut triggered, HEADER + 72, 50);
        assert_eq!(attachments(&triggered, &pts, &effects).len(), 0);
        let mut variant = prt.clone();
        put(&mut variant, HEADER + 96, 3);
        assert_eq!(attachments(&variant, &pts, &effects).len(), 0);
        let mut skeletal = pts.clone();
        skeletal[HEADER + 64..HEADER + 68].copy_from_slice(b"BONE");
        assert_eq!(attachments(&prt, &skeletal, &effects).len(), 0);
        assert_eq!(attachments(&prt[..prt.len() - 1], &pts, &effects).len(), 0);
    }

    #[test]
    #[ignore = "requires EQ_PROBE_INSTALL, a user-owned Titanium client installation"]
    fn installed_rigid_held_gear_has_geometry_emitters_and_actor_textures() {
        let directory = std::path::PathBuf::from(std::env::var_os("EQ_PROBE_INSTALL").unwrap());
        let mut items = ActorItems::open(&directory).unwrap().unwrap();
        for key in ["IT10735", "IT10749", "IT10806"] {
            let item = items.model(key).unwrap().unwrap();
            assert!(!item.primitives.iter().all(|part| part.positions.is_empty()));
            assert!(
                item.actor_emitters
                    .iter()
                    .any(|emitter| emitter.emitter.rate > 0.0)
            );
            for emitter in &item.actor_emitters {
                assert!(
                    ImageFamily::Actor
                        .read(&directory, &emitter.emitter.image)
                        .is_ok()
                );
            }
        }
        // The existing EQG mesh reader does not skin this hinged item.
        assert!(items.model("IT10750").unwrap().is_none());
    }
}
