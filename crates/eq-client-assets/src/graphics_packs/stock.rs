//! Resolve shared classic archives once, before any background reader starts.
//! An installation has one verified stock view for the process lifetime. The
//! order of native texture packs may change independently of this view.

use crate::pack_paths::{directory, invalid, metadata};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::{
    collections::BTreeMap,
    fs::{self, File},
    io::{self, Read},
    path::{Path, PathBuf},
    sync::OnceLock,
};

#[cfg(test)]
mod tests;

const CACHE: &str = ".eq-launcher-graphics";
const MAX_RECORD: u64 = 512 * 1024;

// SHA-256 over each complete, independently reviewed graphics projection of
// the stable catalog. Compact UTF-8 JSON, sorted keys and destination paths.
// Includes the profile, manifest digest, original game's selection and all
// 401 stock/active pairs. Never learn an allowed digest from the installation.
const REVIEWED: [&str; 6] = [
    "bdebfdfba7d1062abf232e509c0f55c11bc9ec3ec6bbbf0880bd1c90fb48be71",
    "05ac7c512ad94b68c44287463661eaeddc2421322658aa14d5b632645be6231d",
    "0d98ecdd2ee07cc8962bb77260fff638a3d7c1ff5864ebb03e2fa201e1759e21",
    "63d91f9c94cfa8b00ee8047952802ac7a1cc47dfa90fdda379b8caa3fb0d4df9",
    "d217e51971dfc6f06ee6690f69693e4c67d057e7a33ce8fbb85c91f779cc3bd3",
    "a505c5eabf04ea68835d5a7a7f7962c29cd9b63137d7550b9f7fa3c122166daf",
];

/// Expectations supplied by the launcher after verifying its signed catalog.
pub struct ManagedLaunch<'a> {
    /// Original game's installation profile, independent of native textures.
    pub profile: &'a str,
    /// SHA-256 of the exact catalog manifest.
    pub manifest_sha256: &'a str,
    /// SHA-256 of the verified active record before process creation.
    pub active_sha256: &'a str,
}

// Keep fields in canonical key order for the projection check.
#[derive(Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
struct Record {
    files: Vec<Row>,
    manifest_sha256: String,
    profile: String,
    schema: u64,
    #[serde(deserialize_with = "Option::deserialize")]
    selected_pack: Option<String>,
}

#[derive(Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
struct Row {
    active: Identity,
    path: String,
    stock: Identity,
}

#[derive(Deserialize, Serialize, PartialEq)]
#[serde(deny_unknown_fields)]
struct Identity {
    sha256: String,
    size: u64,
}

struct Stock {
    installation: PathBuf,
    archives: BTreeMap<String, PathBuf>,
    _lock: File,
}

// Readers include collision, regions, animation donors and late outfit
// requests. None of them should switch paths on a texture retry or logout.
static STOCK: OnceLock<Stock> = OnceLock::new();

pub(super) fn independent(root: &Path) -> io::Result<()> {
    if !absent(&root.join(CACHE))? {
        return Err(invalid(
            "start this shared installation through the launcher to verify its original archives",
        ));
    }
    Ok(())
}

pub(super) fn bind(root: &Path, launch: &ManagedLaunch<'_>) -> io::Result<()> {
    let stock = Stock::open(root, launch, &REVIEWED)?;
    STOCK
        .set(stock)
        .map_err(|_| invalid("shared installation already selected"))
}

pub(crate) fn managed(root: &Path) -> bool {
    STOCK.get().is_some_and(|stock| stock.installation == root)
}

pub(crate) fn archive(root: &Path, name: &str) -> PathBuf {
    STOCK
        .get()
        .and_then(|stock| stock.resolve(root, name))
        .unwrap_or_else(|| root.join(name))
}

fn absent(path: &Path) -> io::Result<bool> {
    match fs::symlink_metadata(path) {
        Ok(_) => Ok(false),
        Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(true),
        Err(e) => Err(e),
    }
}

fn regular(path: &Path) -> io::Result<File> {
    if !metadata(path)?.is_file() {
        return Err(invalid(
            "expected a regular file in the shared installation",
        ));
    }
    File::open(path)
}

fn hex(bytes: &[u8]) -> String {
    use std::fmt::Write as _;
    let mut out = String::with_capacity(bytes.len() * 2);
    for b in bytes {
        write!(out, "{b:02x}").expect("writing to a string");
    }
    out
}

fn sha256(bytes: &[u8]) -> String {
    hex(&Sha256::digest(bytes))
}

fn record(path: &Path, launch: &ManagedLaunch<'_>, reviewed: &[&str]) -> io::Result<Record> {
    let mut bytes = Vec::new();
    regular(path)?
        .take(MAX_RECORD + 1)
        .read_to_end(&mut bytes)?;
    if bytes.len() as u64 > MAX_RECORD || sha256(&bytes) != launch.active_sha256 {
        return Err(invalid("the graphics record changed since launch"));
    }
    let record: Record = serde_json::from_slice(&bytes)?;
    if record.schema != 1
        || record.profile != launch.profile
        || record.manifest_sha256 != launch.manifest_sha256
    {
        return Err(invalid("unexpected graphics profile or catalog"));
    }
    // A positional JSON array can deserialize as a struct. Require objects,
    // including for nested identities, before trusting any path.
    let value: serde_json::Value = serde_json::from_slice(&bytes)?;
    if value != serde_json::to_value(&record)?
        || !reviewed.contains(&sha256(&serde_json::to_vec(&record)?).as_str())
    {
        return Err(invalid(
            "unrecognized graphics inventory; check the client and launcher versions",
        ));
    }
    Ok(record)
}

impl Identity {
    fn verify(&self, path: &Path) -> io::Result<()> {
        let mut file = regular(path)?;
        let mut hash = Sha256::new();
        let mut buffer = [0_u8; 16384];
        let mut total = 0;
        while total <= self.size {
            let read = file.read(&mut buffer)?;
            if read == 0 {
                break;
            }
            total += read as u64;
            hash.update(&buffer[..read]);
        }
        if total != self.size || hex(&hash.finalize()) != self.sha256 {
            return Err(invalid(&format!(
                "shared archive did not verify: {}",
                path.display()
            )));
        }
        Ok(())
    }
}

impl Stock {
    fn open(root: &Path, launch: &ManagedLaunch<'_>, reviewed: &[&str]) -> io::Result<Self> {
        directory(root)?;
        let cache = root.join(CACHE);
        directory(&cache)?;
        let lock = regular(&cache.join("switch.lock"))?;
        lock.try_lock_shared()
            .map_err(|_| invalid("graphics switch in progress or lock unavailable"))?;
        if !absent(&cache.join("switch.json"))? {
            return Err(invalid(
                "unfinished graphics switch; run launcher recovery first",
            ));
        }
        let verified = record(&cache.join("active.json"), launch, reviewed)?;
        let originals = cache.join("original");
        if !absent(&originals)? {
            directory(&originals)?;
        }
        let mut archives = BTreeMap::new();
        for row in verified.files {
            let current = root.join(&row.path);
            row.active.verify(&current)?;
            let backup = originals.join(&row.path);
            let changed = row.active != row.stock;
            if changed || !absent(&backup)? {
                row.stock.verify(&backup)?;
            }
            archives.insert(row.path, if changed { backup } else { current });
        }
        Ok(Self {
            installation: root.to_owned(),
            archives,
            _lock: lock,
        })
    }

    fn resolve(&self, root: &Path, name: &str) -> Option<PathBuf> {
        if self.installation != root {
            return None;
        }
        self.archives.get(&name.to_ascii_lowercase()).cloned()
    }
}
