//! One prospective zone. Character select and the transfer hint can both
//! start the read, but only the admitted entry can take it. Never carry a
//! player, session, renderer handle or mutable scene between entries.
use super::SceneSource;
use crate::gpu_assets;
use bevy::prelude::*;
use eq_client_assets::{ZoneAsset, ZoneLayout};
use eq_client_state::background::Background;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};

/// Maximum prepared texture bytes parked for a possible future admission.
const IMAGE_BUDGET: usize = 256 * 1024 * 1024;

/// The latest preview or destination the client expects to enter.
#[derive(Default, Resource)]
pub struct Warmup {
    waiting: Option<ReadAhead>,
    work: Background<()>,
}

struct Request {
    directory: PathBuf,
    zone: String,
    layout: ZoneLayout,
    packs: Vec<String>,
    // Only background readers lock this slot. An entry arriving during a
    // read joins it without making the frame thread wait for archive I/O.
    slot: Mutex<Option<Ready>>,
    // Admission claims the ticket without locking a slot busy reading files.
    // The slot, not this flag, synchronizes access to the finished zone.
    claimed: AtomicBool,
    // Dropping a background task cannot interrupt a synchronous read.
    abandoned: AtomicBool,
}

struct Ready {
    publish: bool,
    key: [u8; 32],
    zone: ZoneAsset,
}

/// A ticket given to a background entry job before it starts. Replacing
/// the request detaches the old job from the new destination.
#[derive(Clone)]
pub struct ReadAhead(Arc<Request>);

impl Warmup {
    /// Share the selection job's read with a later matching admission.
    #[must_use]
    pub fn preview(
        &mut self,
        directory: &Path,
        zone: &str,
        layout: ZoneLayout,
        packs: &[String],
    ) -> ReadAhead {
        if let Some(waiting) = &self.waiting
            && waiting.0.matches(directory, zone, packs)
            && waiting.0.layout == layout
        {
            return waiting.clone();
        }
        self.clear();
        let read = ReadAhead(Arc::new(Request {
            directory: directory.to_owned(),
            zone: zone.to_owned(),
            layout,
            packs: packs.to_owned(),
            slot: Mutex::default(),
            claimed: AtomicBool::new(false),
            abandoned: AtomicBool::new(false),
        }));
        self.waiting = Some(read.clone());
        read
    }

    /// Start archive work on a destination hint. A character preview knows
    /// the character's preferences better than a speculative hint does.
    pub fn prefetch(
        &mut self,
        directory: &Path,
        zone: &str,
        layout: ZoneLayout,
        packs: &[String],
        cache: Option<gpu_assets::ZoneCache>,
    ) {
        if self
            .waiting
            .as_ref()
            .is_some_and(|read| read.0.matches(directory, zone, packs))
        {
            return;
        }
        let read = self.preview(directory, zone, layout, packs);
        self.work.start(0, move || {
            let _ = read.0.read(Use::Hint, cache.as_ref());
        });
    }

    /// Give the worker the current read once, before the server confirms
    /// which layout to use. A different final choice will bypass it.
    pub fn take(&mut self) -> Option<ReadAhead> {
        let ticket = self.waiting.take()?;
        ticket.0.claimed.store(true, Ordering::Relaxed);
        self.work.clear();
        Some(ticket)
    }

    /// Abandon a hint when its session ends.
    pub fn clear(&mut self) {
        if let Some(read) = self.waiting.take() {
            read.0.abandoned.store(true, Ordering::Relaxed);
        }
        self.work.clear();
    }
}

#[derive(PartialEq, Eq)]
pub(super) enum Use {
    Hint,
    Preview,
    Admission,
}

impl ReadAhead {
    pub(super) fn read(
        &self,
        source: SceneSource<'_>,
        zone: &str,
        usage: Use,
    ) -> Option<ZoneAsset> {
        let request = &self.0;
        if !request.matches(source.directory, zone, source.packs) || request.layout != source.layout
        {
            return None;
        }
        request.read(usage, source.texture_cache)
    }
}

impl Request {
    fn matches(&self, directory: &Path, zone: &str, packs: &[String]) -> bool {
        self.directory == directory && self.zone == zone && self.packs == packs
    }

    fn waiting(&self) -> bool {
        !self.claimed.load(Ordering::Relaxed) && !self.abandoned.load(Ordering::Relaxed)
    }

    fn read(&self, usage: Use, cache: Option<&gpu_assets::ZoneCache>) -> Option<ZoneAsset> {
        let mut slot = eq_client_core::locks::lock(&self.slot);
        // If the admission already took the ticket before a queued hint
        // got the slot, let the ordinary loader do the only read.
        if usage == Use::Hint && !self.waiting() {
            return None;
        }
        // Do not delay a cold admission with speculative work.
        if usage == Use::Admission && slot.is_none() {
            return None;
        }
        let key =
            gpu_assets::zone_cache_key(&self.directory, &self.zone, self.layout, &self.packs)?;
        let publish = slot.as_ref().is_some_and(|ready| ready.publish);
        if let Some(mut asset) = reuse(&mut slot, key, &usage) {
            // A selection alone must never populate the disk cache.
            if usage == Use::Admission
                && publish
                && let Some(cache) = cache
            {
                gpu_assets::publish_zone(cache, &self.directory, key, &asset);
            }
            asset.day_light = eq_client_assets::lighting::day_light(&self.directory);
            // Sky files are separate from the zone and object archives.
            if !eq_client_assets::zone_source(&self.directory, &self.zone, self.layout)
                .ok()?
                .is_eqg()
            {
                asset.sky_light =
                    eq_client_assets::lighting::sky_light(&self.directory, &self.zone);
            }
            debug!(zone = self.zone, "Reused the zone read ahead of entry");
            return Some(asset);
        }
        if usage == Use::Admission {
            return None;
        }
        let read = gpu_assets::load_keyed_zone(
            &self.directory,
            &self.zone,
            self.layout,
            &self.packs,
            cache,
            key,
        )
        .ok()?;
        let asset = read.zone;
        if !read.unchanged {
            return Some(asset);
        }
        let bytes = gpu_assets::prepared_texture_bytes(&asset);
        self.finish(
            &mut slot,
            Ready {
                key,
                zone: asset,
                publish: read.publish,
            },
            usage,
            bytes,
            |faces| {
                // Retain only the immutable index. The admitted scene owns
                // error reporting and all movement and weather state.
                let _ = super::INDICES.world(faces);
            },
        )
    }

    fn finish(
        &self,
        slot: &mut Option<Ready>,
        ready: Ready,
        usage: Use,
        bytes: usize,
        mut index: impl FnMut(&[[[f32; 3]; 3]]),
    ) -> Option<ZoneAsset> {
        // A claimed ticket is no longer parked in Warmup. Pass the result
        // directly to the joining worker even if it exceeds the idle budget.
        if bytes > IMAGE_BUDGET && !self.claimed.load(Ordering::Relaxed) {
            return Some(ready.zone);
        }
        // A preview already builds its own scene. On a transfer, use the
        // remaining handshake time for the same indices. Check between
        // builds so a joining entry waits only for work already under way.
        if usage == Use::Hint && self.waiting() {
            let solids = super::collision_triangles(&ready.zone);
            if !ready.zone.collision.is_empty()
                && solids.len() > ready.zone.collision.len()
                && self.waiting()
            {
                index(&ready.zone.collision);
            }
            if !solids.is_empty() && self.waiting() {
                index(&solids);
            }
            drop(solids);
            if self.waiting() {
                let cover = crate::weather::Cover::triangles(&ready.zone);
                if !cover.is_empty() && self.waiting() {
                    index(&cover);
                }
            }
        }
        // Prepared texture data is shared. Each scene builds its own
        // animation timers, materials, meshes and collision state.
        let preview = (usage == Use::Preview).then(|| ready.zone.clone());
        *slot = Some(ready);
        preview
    }
}

fn reuse(slot: &mut Option<Ready>, key: [u8; 32], usage: &Use) -> Option<ZoneAsset> {
    let ready = slot.as_ref()?;
    if ready.key != key {
        *slot = None;
        return None;
    }
    if *usage == Use::Admission {
        return slot.take().map(|ready| ready.zone);
    }
    Some(ready.zone.clone())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn floor(y: f32) -> [[f32; 3]; 3] {
        [[-4., y, -4.], [0., y, 4.], [4., y, -4.]]
    }

    fn destination() -> Ready {
        use eq_client_assets::{MaterialMode, ZoneModel, ZoneObject, ZonePrimitive};
        Ready {
            publish: true,
            key: [9; 32],
            zone: ZoneAsset {
                collision: vec![floor(0.)],
                models: vec![ZoneModel {
                    name: "PLATFORM".into(),
                    primitives: vec![ZonePrimitive {
                        positions: floor(4.).to_vec(),
                        normals: vec![[0., 1., 0.]; 3],
                        texture_coordinates: vec![[0., 0.]; 3],
                        indices: vec![0, 1, 2],
                        texture: None,
                        material_mode: MaterialMode::Opaque,
                        light: Vec::new(),
                    }],
                    materials: vec![],
                    collision: vec![floor(1.)],
                    no_hit_collision: vec![],
                    vertex_count: None,
                    radius: None,
                }],
                objects: vec![ZoneObject {
                    model: 0,
                    translation: [0., 2., 0.],
                    rotation: [0., 0., 0., 1.],
                    scale: [1.; 3],
                    light: None,
                }],
                ..default()
            },
        }
    }

    #[test]
    fn a_hint_indexes_bare_terrain_placed_solids_and_weather_before_admission() {
        let mut work = Warmup::default();
        let read = work.preview(Path::new("game"), "nexus", ZoneLayout::Classic, &[]);
        let mut slot = eq_client_core::locks::lock(&read.0.slot);
        let mut faces = Vec::new();
        let _ = read
            .0
            .finish(&mut slot, destination(), Use::Hint, IMAGE_BUDGET, |input| {
                faces.push(input.to_vec());
            });
        assert_eq!(
            faces,
            [vec![floor(0.)], vec![floor(0.), floor(3.)], vec![floor(6.)]]
        );
        assert!(slot.as_ref().unwrap().publish);
        let _ticket = work.take().unwrap();
        assert!(reuse(&mut slot, [8; 32], &Use::Admission).is_none());
        assert!(slot.is_none());
    }

    #[test]
    fn a_preview_or_an_abandoned_hint_does_no_extra_indexing() {
        let mut work = Warmup::default();
        let read = work.preview(Path::new("game"), "nexus", ZoneLayout::Classic, &[]);
        let mut slot = eq_client_core::locks::lock(&read.0.slot);
        let preview = read
            .0
            .finish(&mut slot, destination(), Use::Preview, 0, |_| {
                panic!("preview builds its own scene")
            });
        assert!(preview.is_some());
        work.clear();
        let _ = read.0.finish(&mut slot, destination(), Use::Hint, 0, |_| {
            panic!("obsolete")
        });
    }

    #[test]
    fn taking_a_hint_during_indexing_leaves_the_rest_to_the_matching_entry() {
        let mut work = Warmup::default();
        let read = work.preview(Path::new("game"), "nexus", ZoneLayout::Classic, &[]);
        let mut slot = eq_client_core::locks::lock(&read.0.slot);
        let mut ticket = None;
        let _ = read
            .0
            .finish(&mut slot, destination(), Use::Hint, 0, |input| {
                assert_eq!(input, [floor(0.)]);
                ticket = Some(work.take().unwrap());
            });
        assert!(ticket.is_some());
        let zone = reuse(&mut slot, [9; 32], &Use::Admission).unwrap();
        assert_eq!(
            crate::scene_collision::collision_triangles(&zone),
            [floor(0.), floor(3.)]
        );
    }

    #[test]
    fn matching_preview_survives_a_layout_hint_but_not_a_different_destination() {
        let mut work = Warmup::default();
        let directory = Path::new("test-install");
        let packs = vec!["first".to_owned(), "last".to_owned()];
        let preview = work.preview(directory, "nexus", ZoneLayout::Revamped, &packs);
        work.prefetch(directory, "nexus", ZoneLayout::Classic, &packs, None);
        assert!(Arc::ptr_eq(&preview.0, &work.take().unwrap().0));
        assert!(work.take().is_none());

        let a = work.preview(directory, "nexus", ZoneLayout::Classic, &packs);
        let b = work.preview(directory, "nexus", ZoneLayout::Classic, &packs);
        assert!(Arc::ptr_eq(&a.0, &b.0));
        let c = work.preview(directory, "bazaar", ZoneLayout::Classic, &packs);
        assert!(!Arc::ptr_eq(&b.0, &c.0));
        work.clear();
        assert!(work.take().is_none());
    }

    #[test]
    fn installation_layout_and_pack_order_scope_the_read() {
        let mut work = Warmup::default();
        let packs = vec!["first".to_owned(), "last".to_owned()];
        let path = Path::new("first");
        let classic = ZoneLayout::Classic;
        let active = work.preview(path, "nexus", classic, &packs);
        let changed = work.preview(Path::new("other"), "nexus", classic, &packs);
        assert!(!Arc::ptr_eq(&active.0, &changed.0));
        let new = work.preview(path, "nexus", classic, &packs);
        let other = work.preview(path, "nexus", ZoneLayout::Revamped, &packs);
        assert!(!Arc::ptr_eq(&new.0, &other.0));
        let mut reversed = packs;
        reversed.reverse();
        let reordered = work.preview(path, "nexus", ZoneLayout::Revamped, &reversed);
        assert!(!Arc::ptr_eq(&other.0, &reordered.0));
    }

    #[test]
    fn admission_takes_the_original_once_and_discards_changed_archive_contents() {
        let key = [1; 32];
        let mut slot = Some(Ready {
            publish: false,
            key,
            zone: ZoneAsset {
                short_name: "nexus".into(),
                ..Default::default()
            },
        });
        let mut copy = reuse(&mut slot, key, &Use::Preview).unwrap();
        copy.short_name.clear();
        let admitted = reuse(&mut slot, key, &Use::Admission).unwrap();
        assert_eq!(admitted.short_name, "nexus");
        assert!(slot.is_none());
        slot = Some(Ready {
            publish: false,
            key,
            zone: admitted,
        });
        assert!(reuse(&mut slot, [2; 32], &Use::Admission).is_none());
        assert!(slot.is_none());
    }

    #[test]
    fn oversized_hint_passes_once_to_an_admission_that_joined_the_read() {
        let mut work = Warmup::default();
        let read = work.preview(Path::new("game"), "nexus", ZoneLayout::Classic, &[]);
        let key = [7; 32];
        let ready = || Ready {
            publish: false,
            key,
            zone: ZoneAsset {
                short_name: "nexus".into(),
                ..Default::default()
            },
        };
        // The worker still owns the slot while the frame thread hands off its ticket.
        let mut slot = eq_client_core::locks::lock(&read.0.slot);
        let admission = work.take().unwrap();
        assert!(work.take().is_none());
        assert!(
            read.0
                .finish(&mut slot, ready(), Use::Hint, IMAGE_BUDGET + 1, |_| panic!(
                    "already claimed"
                ))
                .is_none()
        );
        drop(slot);
        let mut slot = eq_client_core::locks::lock(&admission.0.slot);
        assert_eq!(
            reuse(&mut slot, key, &Use::Admission).unwrap().short_name,
            "nexus"
        );
        assert!(reuse(&mut slot, key, &Use::Admission).is_none());
    }

    #[test]
    fn oversized_zones_are_not_parked_for_a_possible_entry() {
        let mut work = Warmup::default();
        let read = work.preview(Path::new("game"), "nexus", ZoneLayout::Classic, &[]);
        let mut slot = eq_client_core::locks::lock(&read.0.slot);
        for usage in [Use::Hint, Use::Preview] {
            let ready = Ready {
                publish: false,
                key: [1; 32],
                zone: ZoneAsset::default(),
            };
            let _ = read
                .0
                .finish(&mut slot, ready, usage, IMAGE_BUDGET + 1, |_| {
                    panic!("over budget")
                });
            assert!(slot.is_none());
        }
        let ready = Ready {
            publish: false,
            key: [1; 32],
            zone: ZoneAsset::default(),
        };
        let _ = read
            .0
            .finish(&mut slot, ready, Use::Hint, IMAGE_BUDGET, |_| {});
        assert!(slot.is_some());
    }
}
