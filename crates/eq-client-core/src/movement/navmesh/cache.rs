//! Built meshes kept on disk, keyed by what they were built from, so a zone
//! entered again reads its mesh instead of building it.
//!
//! A file is `navmesh/<zone>-<key>.bin` under the settings directory. The
//! key hashes the input triangles, static collision and liquid data, build settings, the limits
//! the seams and the ways over ledges are found with, the rerecast version and this format's
//! version, so a changed install or setting gives a new key. The header repeats the key, the settings and the triangle
//! count, and a read checks them, so a hash collision or a damaged file is
//! rebuilt rather than trusted.

use super::ledges::{DROP_SPACING, MAX_CLIMB, THINNING};
use super::seams::REACH;
use super::{BuildReport, Fits, LedgeLink, Link, NavMesh, Polygon, Seam, Settings};
use crate::movement::CollisionWorld;
use crate::movement::path::{CELL, MAX_DROP};
use glam::Vec3;
use std::fs;
use std::io;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};

/// The rerecast version the mesh is built with, as pinned in Cargo.toml.
const RERECAST: &str = "1.0.0";
/// This format's version; raised whenever the bytes or the build change.
const FORMAT: u32 = 20;
const MAGIC: &[u8; 4] = b"EQNM";

/// Where a mesh came from.
#[derive(Debug)]
pub enum Source {
    /// Read from the cache.
    Cache,
    /// Built, as the report says.
    Built(BuildReport),
}

/// A zone's mesh, read or built.
#[derive(Debug)]
pub struct Loaded {
    /// The mesh.
    pub mesh: NavMesh,
    /// Where it came from.
    pub source: Source,
    /// The cache file's bytes, or why the mesh isn't kept.
    pub cached: io::Result<usize>,
}

/// The mesh for `zone` over `triangles`: read from the cache under
/// `directory` when it holds one, else built on `threads` threads, its
/// ledges' drops tried in `world` (the zone's own, when there is one), and
/// kept there. None when `cancel` is set before a build finishes; a cancelled
/// build keeps nothing.
#[must_use]
pub fn load_or_build(
    directory: Option<&Path>,
    zone: &str,
    triangles: &[[[f32; 3]; 3]],
    world: Option<&CollisionWorld>,
    settings: &Settings,
    threads: usize,
    cancel: &AtomicBool,
) -> Option<Loaded> {
    load_or_build_until(
        directory,
        zone,
        triangles,
        world,
        settings,
        threads,
        &|| cancel.load(Ordering::Relaxed),
    )
}

pub(super) fn load_or_build_until(
    directory: Option<&Path>,
    zone: &str,
    triangles: &[[[f32; 3]; 3]],
    world: Option<&CollisionWorld>,
    settings: &Settings,
    threads: usize,
    cancelled: &(dyn Fn() -> bool + Sync),
) -> Option<Loaded> {
    if let (Some(directory), Some(key)) = (directory, key(triangles, world, settings))
        && let Some(path) = path(directory, zone, key)
        && let Ok(bytes) = fs::read(path)
        && let Some(mesh) = decode(&bytes, &header(key, triangles.len(), settings))
    {
        return Some(Loaded {
            mesh,
            source: Source::Cache,
            cached: Ok(bytes.len()),
        });
    }
    let (mesh, report) = NavMesh::build_until(triangles, world, settings, threads, cancelled)?;
    let cached = directory.map_or_else(
        || Err(io::Error::other("no settings directory")),
        |directory| store(directory, zone, triangles, world, settings, &mesh),
    );
    Some(Loaded {
        mesh,
        source: Source::Built(report),
        cached,
    })
}

/// Complete build identity: geometry, static collision, liquids and settings.
/// Dynamic obstacles are excluded, as drop construction removes them. Returns
/// None when a liquid provider cannot fingerprint its data; such builds are
/// usable in memory but must not read or write the persistent cache.
#[must_use]
pub fn key(
    triangles: &[[[f32; 3]; 3]],
    world: Option<&CollisionWorld>,
    settings: &Settings,
) -> Option<u64> {
    let mut hash = Fnv::default();
    hash.write(RERECAST.as_bytes());
    hash.write(&FORMAT.to_le_bytes());
    for value in settings_values(settings).into_iter().chain(link_values()) {
        hash.write(&value.to_le_bytes());
    }
    hash.write(&(triangles.len() as u64).to_le_bytes());
    for value in triangles.iter().flatten().flatten() {
        hash.write(&value.to_le_bytes());
    }
    hash.write(&[u8::from(world.is_some())]);
    if let Some(world) = world {
        // Drops use this geometry, which need not equal the rasterized triangles.
        let mesh = &world.terrain.as_ref()?.mesh;
        hash.write(&(mesh.vertices().len() as u64).to_le_bytes());
        for point in mesh.vertices() {
            for value in [point.x, point.y, point.z] {
                hash.write(&value.to_le_bytes());
            }
        }
        hash.write(&(mesh.indices().len() as u64).to_le_bytes());
        for index in mesh.indices().iter().flatten() {
            hash.write(&index.to_le_bytes());
        }
        hash.write(&[u8::from(world.liquids.is_some())]);
        if let Some(liquids) = &world.liquids {
            hash.write(&liquids.cache_fingerprint()?.to_le_bytes());
        }
    }
    Some(hash.0)
}

/// Where the mesh for `zone` with `key` is kept under `directory`; None for
/// a zone name that isn't a plain file name.
#[must_use]
pub fn path(directory: &Path, zone: &str, key: u64) -> Option<PathBuf> {
    let plain = !zone.is_empty() && zone.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'_');
    plain.then(|| {
        directory
            .join("navmesh")
            .join(format!("{zone}-{key:016x}.bin"))
    })
}

/// The cached mesh for `zone` over `triangles`, if one is kept and its
/// header matches.
#[must_use]
pub fn load(
    directory: &Path,
    zone: &str,
    triangles: &[[[f32; 3]; 3]],
    world: Option<&CollisionWorld>,
    settings: &Settings,
) -> Option<NavMesh> {
    let key = key(triangles, world, settings)?;
    let bytes = fs::read(path(directory, zone, key)?).ok()?;
    decode(&bytes, &header(key, triangles.len(), settings))
}

/// Whether a mesh for `zone` built with `settings` is kept under `directory`,
/// judged by its format, settings and nonempty, complete coverage metadata,
/// not its geometry key, so counting never loads zone assets. A file whose
/// triangles have since changed counts until a full load rebuilds it.
#[must_use]
pub fn present(directory: &Path, zone: &str, settings: &Settings) -> bool {
    // A zone that isn't a plain file name has no file.
    if path(directory, zone, 0).is_none() {
        return false;
    }
    let Ok(entries) = fs::read_dir(directory.join("navmesh")) else {
        return false;
    };
    let expected = header(0, 0, settings);
    // The key and the triangle count sit between the format and the
    // settings.
    let format = MAGIC.len() + 4;
    entries.flatten().any(|entry| {
        let name = entry.file_name();
        let ours = name
            .to_str()
            .and_then(|name| name.strip_suffix(".bin"))
            .and_then(|stem| stem.rsplit_once('-'))
            .is_some_and(|(owner, _)| owner == zone);
        ours && read_prefix(&entry.path(), expected.len() + 8).is_some_and(|bytes| {
            let header = &bytes[..expected.len()];
            let coverage = &bytes[expected.len()..];
            header[..format] == expected[..format]
                && header[SETTINGS_AT..] == expected[SETTINGS_AT..]
                && coverage[..4] == 0_u32.to_le_bytes()
                && coverage[4..] != 0_u32.to_le_bytes()
        })
    })
}

/// The first `length` bytes of the file at `path`, when it has that many.
fn read_prefix(path: &Path, length: usize) -> Option<Vec<u8>> {
    use std::io::Read;
    let mut bytes = vec![0; length];
    fs::File::open(path).ok()?.read_exact(&mut bytes).ok()?;
    Some(bytes)
}

/// Keeps `mesh` as the cached mesh for `zone` over `triangles`, removing the
/// stale keys. Keep one other headroom profile for the same inputs.
/// Returns the number of bytes written.
///
/// # Errors
///
/// When the directory or the file can't be written, or `zone` isn't a plain
/// file name.
pub fn store(
    directory: &Path,
    zone: &str,
    triangles: &[[[f32; 3]; 3]],
    world: Option<&CollisionWorld>,
    settings: &Settings,
    mesh: &NavMesh,
) -> io::Result<usize> {
    let key = key(triangles, world, settings).ok_or_else(|| {
        io::Error::new(
            io::ErrorKind::InvalidInput,
            "liquid provider has no cache fingerprint",
        )
    })?;
    let path = path(directory, zone, key)
        .ok_or_else(|| io::Error::new(io::ErrorKind::InvalidInput, "zone name"))?;
    let folder = path.parent().unwrap_or(directory);
    let mut bytes = header(key, triangles.len(), settings);
    let header_len = bytes.len();
    encode(mesh, &mut bytes);
    crate::atomic_file::replace(&path, &bytes)?;
    crate::atomic_file::remove_stale(folder);
    prune(folder, zone, &path, |other| {
        // A different scale changes just the three headroom values. Recompute
        // its key with today's geometry, collision, liquids and build rules.
        let Some(prefix) = read_prefix(other, header_len) else {
            return false;
        };
        let Some(room) = stored_room(&prefix) else {
            return false;
        };
        if room.map(f32::to_bits) == settings.room.map(f32::to_bits) {
            return false;
        }
        let alternate = Settings { room, ..*settings };
        let Some(other_key) = self::key(triangles, world, &alternate) else {
            return false;
        };
        self::path(directory, zone, other_key).as_deref() == Some(other)
            && prefix == header(other_key, triangles.len(), &alternate)
    })?;
    Ok(bytes.len())
}

// Magic, format, key and triangle count precede settings_values.
const SETTINGS_AT: usize = MAGIC.len() + 4 + 8 + 8;

fn stored_room(prefix: &[u8]) -> Option<[f32; 3]> {
    // room follows the first nine floats in settings_values.
    const ROOM_AT: usize = SETTINGS_AT + 9 * size_of::<f32>();
    Some(Reader(prefix.get(ROOM_AT..)?).point()?.to_array())
}

fn prune(
    folder: &Path,
    zone: &str,
    current: &Path,
    matches: impl Fn(&Path) -> bool,
) -> io::Result<()> {
    let mut others = Vec::new();
    for entry in fs::read_dir(folder)?.flatten() {
        let path = entry.path();
        let Some((owner, key)) = path
            .file_stem()
            .and_then(|s| s.to_str())
            .and_then(|s| s.rsplit_once('-'))
        else {
            continue;
        };
        if owner != zone
            || key.len() != 16
            || !key.bytes().all(|b| b.is_ascii_hexdigit())
            || path == current
        {
            continue;
        }
        match path.extension().and_then(|s| s.to_str()) {
            Some("bin") => others.push((entry.metadata().and_then(|m| m.modified()).ok(), path)),
            // The old single-writer cache left these after a crash.
            Some("tmp") => remove_stale(&path)?,
            _ => {}
        }
    }
    others.sort_unstable();
    let mut kept = false;
    for (_, path) in others.into_iter().rev() {
        if !kept && matches(&path) {
            kept = true;
        } else {
            remove_stale(&path)?;
        }
    }
    Ok(())
}

// Another client can prune the same entry after read_dir yields it.
fn remove_stale(path: &Path) -> io::Result<()> {
    match fs::remove_file(path) {
        Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(()),
        result => result,
    }
}

#[test]
fn a_second_pruner_can_finish_after_the_first_removed_the_temp_file() {
    let dir = std::env::temp_dir().join(format!("prune-{}", std::process::id()));
    fs::create_dir(&dir).unwrap();
    let path = dir.join("zone-0000000000000001.tmp");
    fs::write(&path, b"partial").unwrap();
    remove_stale(&path).unwrap();
    remove_stale(&path).unwrap();
    assert!(remove_stale(&dir).is_err());
    fs::remove_dir(dir).unwrap();
}

/// The fields of `settings` that change a build.
fn settings_values(settings: &Settings) -> [f32; 15] {
    [
        settings.cell_size,
        settings.cell_height,
        settings.tile,
        settings.radius,
        settings.height,
        settings.sizes[0],
        settings.sizes[1],
        settings.sizes[2],
        settings.lift,
        settings.room[0],
        settings.room[1],
        settings.room[2],
        settings.steps_over,
        settings.climb,
        settings.floor_normal_y,
    ]
}

/// The limits the seams and the ways over ledges are found with.
const fn link_values() -> [f32; 6] {
    [MAX_DROP, MAX_CLIMB, DROP_SPACING, THINNING, CELL, REACH]
}

fn header(key: u64, triangles: usize, settings: &Settings) -> Vec<u8> {
    let mut out = MAGIC.to_vec();
    out.extend_from_slice(&FORMAT.to_le_bytes());
    out.extend_from_slice(&key.to_le_bytes());
    out.extend_from_slice(&(triangles as u64).to_le_bytes());
    for value in settings_values(settings) {
        out.extend_from_slice(&value.to_le_bytes());
    }
    out
}

fn encode(mesh: &NavMesh, out: &mut Vec<u8>) {
    let count = |out: &mut Vec<u8>, n: usize| {
        #[allow(clippy::cast_possible_truncation)] // Polygons and corners are counted in u32.
        out.extend_from_slice(&(n as u32).to_le_bytes());
    };
    let point = |out: &mut Vec<u8>, v: Vec3| {
        for f in v.to_array() {
            out.extend_from_slice(&f.to_le_bytes());
        }
    };
    out.extend_from_slice(&u32::from(mesh.incomplete).to_le_bytes());
    count(out, mesh.polygons.len());
    for polygon in &mesh.polygons {
        count(out, polygon.vertices.len());
        for &v in &polygon.vertices {
            point(out, v);
        }
        out.extend_from_slice(&u32::from(polygon.fits.0).to_le_bytes());
        count(out, polygon.links.len());
        for link in &polygon.links {
            out.extend_from_slice(&link.to.to_le_bytes());
            point(out, link.a);
            point(out, link.b);
        }
    }
    count(out, mesh.seams.len());
    for seam in &mesh.seams {
        out.extend_from_slice(&seam.from.to_le_bytes());
        out.extend_from_slice(&seam.to.to_le_bytes());
        point(out, seam.start);
        point(out, seam.end);
    }
    count(out, mesh.ledges.len());
    for link in &mesh.ledges {
        out.extend_from_slice(&link.from.to_le_bytes());
        out.extend_from_slice(&link.to.to_le_bytes());
        point(out, link.start);
        point(out, link.end);
        out.extend_from_slice(&u32::from(link.rungs.is_some()).to_le_bytes());
        if let Some(rungs) = link.rungs {
            point(out, rungs);
        }
    }
}

/// The mesh in `bytes` after `header`; None for a different header, a short
/// file, trailing bytes or a link to no polygon.
fn decode(bytes: &[u8], header: &[u8]) -> Option<NavMesh> {
    let mut reader = Reader(bytes.strip_prefix(header)?);
    let incomplete = match reader.u32()? {
        0 => false,
        1 => true,
        _ => return None,
    };
    let count = reader.u32()?;
    let mut polygons = Vec::new();
    for _ in 0..count {
        let vertices = (0..reader.u32()?)
            .map(|_| reader.point())
            .collect::<Option<_>>()?;
        let fits = u8::try_from(reader.u32()?).ok().and_then(Fits::read)?;
        let links = (0..reader.u32()?)
            .map(|_| {
                let to = reader.u32()?;
                (to < count).then_some(())?;
                Some(Link {
                    to,
                    a: reader.point()?,
                    b: reader.point()?,
                })
            })
            .collect::<Option<_>>()?;
        polygons.push(Polygon {
            vertices,
            links,
            fits,
        });
    }
    let way = |reader: &mut Reader| {
        let (from, to) = (reader.u32()?, reader.u32()?);
        (from < count && to < count).then_some(())?;
        Some(Seam {
            from,
            to,
            start: reader.point()?,
            end: reader.point()?,
        })
    };
    let seams = (0..reader.u32()?)
        .map(|_| way(&mut reader))
        .collect::<Option<_>>()?;
    let ledges = (0..reader.u32()?)
        .map(|_| {
            let Seam {
                from,
                to,
                start,
                end,
            } = way(&mut reader)?;
            let rungs = match reader.u32()? {
                0 => None,
                1 => Some(reader.point()?),
                _ => return None,
            };
            Some(LedgeLink {
                from,
                to,
                start,
                end,
                rungs,
            })
        })
        .collect::<Option<_>>()?;
    reader.0.is_empty().then(|| {
        let mut mesh = NavMesh::from_parts(polygons, seams, ledges);
        mesh.incomplete = incomplete;
        mesh
    })
}

struct Reader<'a>(&'a [u8]);

impl Reader<'_> {
    fn u32(&mut self) -> Option<u32> {
        let (word, rest) = self.0.split_first_chunk::<4>()?;
        self.0 = rest;
        Some(u32::from_le_bytes(*word))
    }

    fn point(&mut self) -> Option<Vec3> {
        Some(Vec3::new(
            f32::from_bits(self.u32()?),
            f32::from_bits(self.u32()?),
            f32::from_bits(self.u32()?),
        ))
    }
}

/// 64-bit FNV-1a.
struct Fnv(u64);

impl Default for Fnv {
    fn default() -> Self {
        Self(0xcbf2_9ce4_8422_2325)
    }
}

impl Fnv {
    fn write(&mut self, bytes: &[u8]) {
        for &b in bytes {
            self.0 = (self.0 ^ u64::from(b)).wrapping_mul(0x0100_0000_01b3);
        }
    }
}
