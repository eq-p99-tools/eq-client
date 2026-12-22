//! The current zone's teleporter pads, as links a walk may take.
//!
//! A pad is a line of the installed zone that the session says lands within
//! the same zone. Where a walker steps on it comes from the floor under that
//! line, and where they come out from the session, so no zone is named here.
use super::Scope;
use crate::{PlayerBody, online::OnlineState, zone_navmesh::ZoneNavMesh};
use bevy::prelude::Vec3;
use bevy::tasks::{AsyncComputeTaskPool, Task, TaskPool, block_on, poll_once};
use eq_client_assets::regions::{ZoneLine, ZoneRegions};
use eq_client_core::{
    PadLines, WorldPosition,
    movement::{CollisionWorld, PadLink},
};
use eq_client_movement::line_destination;
use std::sync::{
    Arc,
    atomic::{AtomicBool, Ordering},
};

/// The last pad and the last server placement that moved the player within
/// the zone, by their counts.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(in crate::script) struct Moves {
    pad: Option<u64>,
    placed: Option<u64>,
}

impl Moves {
    pub(super) fn of(online: &OnlineState) -> Self {
        let world = online.world();
        Self {
            pad: world.last_local_pad().map(|pad| pad.revision),
            placed: world
                .last_same_zone_relocation()
                .map(|(revision, _)| revision),
        }
    }
}

/// The pads found for one walker in one zone visit, or the search for them.
pub(in crate::script) struct Pads {
    key: Key,
    found: Found,
}

/// What the pads found depend on.
#[derive(PartialEq)]
struct Key {
    scope: Scope,
    mesh: u64,
    lines: u64,
    stand: f32,
}

enum Found {
    Finding {
        cancelled: Arc<AtomicBool>,
        task: Task<Arc<[PadLink]>>,
    },
    Ready(Arc<[PadLink]>),
}

impl Drop for Pads {
    fn drop(&mut self) {
        if let Found::Finding { cancelled, .. } = &self.found {
            cancelled.store(true, Ordering::Relaxed);
        }
    }
}

/// The zone's pads, or None while they are looked for off the frame. A zone
/// with none is ready at once.
pub(super) fn ready(
    script: &mut crate::script::Script,
    scope: &Scope,
    online: &OnlineState,
    body: PlayerBody,
    world: &CollisionWorld,
    meshes: Option<&ZoneNavMesh>,
) -> Option<Arc<[PadLink]>> {
    let lines = online.world().zone_pads();
    let any = online
        .regions
        .zone_lines()
        .any(|line| lands(lines, line, Vec3::ZERO).is_some());
    let floors = meshes.and_then(|meshes| meshes.floors(&scope.zone));
    let (true, Some(floors)) = (any, floors) else {
        script.pads = None;
        return Some(Arc::default());
    };
    let key = Key {
        scope: scope.clone(),
        mesh: meshes.map_or(0, ZoneNavMesh::generation),
        lines: online.world().zone_line_zones_revision(),
        stand: body.feet_offset,
    };
    if script.pads.as_ref().is_none_or(|pads| pads.key != key) {
        let cancelled = Arc::new(AtomicBool::new(false));
        let cancellation = Arc::clone(&cancelled);
        let (regions, lines, world) = (online.regions.clone(), lines.clone(), world.clone());
        let stand = body.feet_offset;
        let task = AsyncComputeTaskPool::get_or_init(TaskPool::new)
            .spawn(async move { find(&regions, &lines, &floors, &world, stand, &cancellation) });
        script.pads = Some(Pads {
            key,
            found: Found::Finding { cancelled, task },
        });
    }
    let pads = script.pads.as_mut().expect("started above");
    if let Found::Finding { task, .. } = &mut pads.found {
        let found = block_on(poll_once(task))?;
        bevy::log::info!(entrances = found.len(), "Script walk found the zone's pads");
        pads.found = Found::Ready(found);
    }
    match &pads.found {
        Found::Ready(found) => Some(Arc::clone(found)),
        Found::Finding { .. } => None,
    }
}

/// Every place on `floors` where a walker enters a pad, with where it lands.
fn find(
    regions: &ZoneRegions,
    lines: &PadLines,
    floors: &[[[f32; 3]; 3]],
    world: &CollisionWorld,
    stand: f32,
    cancelled: &AtomicBool,
) -> Arc<[PadLink]> {
    regions
        .zone_line_floor_points(
            floors,
            stand,
            |line| lands(lines, line, Vec3::ZERO).is_some(),
            &|| cancelled.load(Ordering::Relaxed),
        )
        .into_iter()
        .map(Vec3::from_array)
        .filter_map(|feet| {
            let origin = feet + Vec3::Y * stand;
            let line = regions.zone_line_at(origin.to_array())?;
            world.pad_link(feet, lands(lines, line, origin)?, stand)
        })
        .collect()
}

/// Where a player whose origin enters `line` at `origin` comes out.
fn lands(lines: &PadLines, line: ZoneLine, origin: Vec3) -> Option<Vec3> {
    let entry: WorldPosition = eq_client_core::world_position(origin.to_array(), 0.0);
    lines
        .landing(&line_destination(line), entry)
        .map(|landing| Vec3::from_array(eq_client_core::render_position(landing)))
}
