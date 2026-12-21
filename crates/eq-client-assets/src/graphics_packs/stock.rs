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
// Includes the profile, original game's selection and all
// 401 stock/active pairs. Never learn an allowed digest from the installation.
const REVIEWED: [&str; 6] = [
    "e9d9ba72b68fa08d292bb2c2a0ad79fa6e8ac7ecdacb8adda6634ea3c4d04be2",
    "5dd3de0dda6cce605530af21d12b4440cf246597b701ed41eaa9b8c2e6b7155e",
    "a16386b90f6fa88ee1d32396c3b280a32a71a32ad5a8ff8ce992ca926e923cd0",
    "d84e4c481ac6627d6932606fe6b84e6f73e07d6191bf7e6aab3bc48d3bebd94b",
    "0a3e4ae340b8c3601348ee618a4b055ea8d4698228bd81f248a09f5b1d3fdd9e",
    "6d2f6ca96ba8d54c1a4ad25a5701f874c8add1ade1fe03bbf90ffae18e7a33ab",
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

// Authenticate the launch against its actual catalog first. Ignore only
// that digest in the independent projection pin so unrelated catalog edits
// (for example a new mirror URL) do not invalidate identical graphics.
fn projection(record: &Record) -> io::Result<String> {
    let mut value = serde_json::to_value(record)?;
    value["manifest_sha256"] = "0".repeat(64).into();
    value.sort_all_objects();
    Ok(sha256(&serde_json::to_vec(&value)?))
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
        || record.manifest_sha256.len() != 64
        || !record
            .manifest_sha256
            .bytes()
            .all(|byte| byte.is_ascii_digit() || (b'a'..=b'f').contains(&byte))
    {
        return Err(invalid("unexpected graphics profile or catalog"));
    }
    // A positional JSON array can deserialize as a struct. Require objects,
    // including for nested identities, before trusting any path.
    let value: serde_json::Value = serde_json::from_slice(&bytes)?;
    if value != serde_json::to_value(&record)? || !reviewed.contains(&projection(&record)?.as_str())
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
