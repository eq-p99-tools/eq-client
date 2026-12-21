//! Shared ordinary archive selection. Other EQGs remain explicit-reader inputs.
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};

use crate::archives::Format;
use crate::{LoadError, zone_name};

/// Which of a zone's two archives its views read where the installation has
/// both. A zone installed one way is that zone under either layout.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum ZoneLayout {
    /// The classic S3D archive.
    #[default]
    Classic,
    /// The EQG archive later expansions brought, as the original program
    /// prefers.
    Revamped,
}

/// The layout of the zone on screen, shared with the session's own reads of
/// the same zone. The scene sets it as it starts loading a zone, so a choice
/// made meanwhile waits for the next one.
#[derive(Clone, Debug, Default)]
pub struct LayoutInForce(Arc<AtomicBool>);

/// Two handles are equal when they give the same layout.
impl PartialEq for LayoutInForce {
    fn eq(&self, other: &Self) -> bool {
        self.get() == other.get()
    }
}

impl LayoutInForce {
    /// The layout the zone on screen was loaded in.
    #[must_use]
    pub fn get(&self) -> ZoneLayout {
        if self.0.load(Ordering::Acquire) {
            ZoneLayout::Revamped
        } else {
            ZoneLayout::Classic
        }
    }

    /// Notes the layout a zone is about to be loaded in.
    pub fn set(&self, layout: ZoneLayout) {
        self.0
            .store(layout == ZoneLayout::Revamped, Ordering::Release);
    }
}

/// The archive selected for all ordinary views of a zone.
///
/// Selection is not validation: a present archive may still be unsupported or
/// malformed when read. An EQG is read through a bounded EQGZ1 geometry and
/// region profile.
#[derive(Debug)]
pub struct ZoneSource {
    path: PathBuf,
    eqg: bool,
    changing_format: bool,
}

impl ZoneSource {
    /// The selected archive, including the classic path when no archive exists.
    #[must_use]
    pub fn path(&self) -> &Path {
        &self.path
    }

    /// Whether the bounded EQG reader must consume this archive.
    #[must_use]
    pub fn is_eqg(&self) -> bool {
        self.eqg
    }

    /// Whether prebuild must verify its current geometry key: the zone has
    /// an EQG installed, chosen or not, so its source can differ between
    /// runs. A cache count based only on settings cannot distinguish those
    /// sources.
    #[must_use]
    pub fn requires_geometry_key(&self) -> bool {
        self.changing_format
    }
}

/// Selects the ordinary scene, collision and region archive without decoding it.
///
/// The choice is made from the installed files and the layout alone, the same
/// way for every zone: the layout's archive when installed, else the other.
/// An unreadable or
/// unsupported selected EQG never silently loads a different world. This
/// conservative policy does not reproduce the original program's aggregate
/// success after partial archive failures.
///
/// # Errors
/// Returns [`LoadError`] for unsafe names or an inaccessible selected EQG.
pub fn zone_source(
    directory: &Path,
    name: &str,
    layout: ZoneLayout,
) -> Result<ZoneSource, LoadError> {
    let name = zone_name(name)?;
    let file = crate::archives::zone_file(directory, name, layout)
        .map_err(|(path, source)| LoadError::OpenArchive { path, source })?;
    Ok(ZoneSource {
        path: file.path,
        eqg: file.format == Format::Eqg,
        changing_format: file.has_eqg,
    })
}
