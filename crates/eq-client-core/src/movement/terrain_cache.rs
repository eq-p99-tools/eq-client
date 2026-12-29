//! Reuse immutable triangle indices between entries while keeping each
//! collision world's movement context independent.
use super::{CollisionMesh, CollisionWorld, TriMesh, ZoneTerrain};
use crate::locks::lock;
use std::collections::VecDeque;
use std::sync::{Arc, Mutex};

type Triangle = [[f32; 3]; 3];
// Amortize starting one worker. Keep unusually large BVH scratch buffers
// sequential: at the upper limit each triangle slice alone spans 18 MiB.
const MIN_FACES: usize = 16 * 1024;
const MAX_FACES: usize = 512 * 1024;
const MAX_MESHES: usize = 24;
// The Bazaar's three indices alone span about 157 MiB. Keep room for
// neighbouring zones too, or returning would evict the next needed index.
const MAX_BYTES: usize = 256 * 1024 * 1024;

/// The most recently used zone meshes. No textures, zone handles, doors,
/// ladders, regions or failed loads are retained. Match the transformed
/// triangles directly against the index, with no second copy of its input.
#[derive(Default)]
pub struct TerrainCache {
    recent: Mutex<VecDeque<Arc<TriMesh>>>,
}

impl TerrainCache {
    /// Largest solid input worth retaining alongside the cover faces.
    pub const MAX_PAIRED_FACES: usize = MAX_FACES;

    /// Retained mesh count and bytes in this cache for memory measurements.
    #[must_use]
    pub fn retained(&self) -> (usize, usize) {
        let recent = lock(&self.recent);
        (
            recent.len(),
            recent.iter().map(|mesh| mesh.total_memory_size()).sum(),
        )
    }

    /// Builds a fresh world for this entry, sharing only the immutable index.
    ///
    /// # Errors
    /// Rejects the same invalid geometry as [`CollisionWorld::new`].
    pub fn world(&self, triangles: &[Triangle]) -> Result<CollisionWorld, String> {
        self.index(triangles).map(CollisionWorld::indexed)
    }

    /// Builds the solid and weather worlds in that cache order. Missing
    /// weather geometry never prevents the player from walking.
    pub fn worlds(
        &self,
        solid: &[Triangle],
        cover: &[Triangle],
    ) -> (Result<CollisionWorld, String>, Option<CollisionWorld>) {
        // A hint can already have built either index. Keep hits serial,
        // including the case where the solids are also the drawn faces.
        let hit = find(&mut lock(&self.recent), solid);
        if let Some(hit) = hit {
            return (Ok(CollisionWorld::indexed(hit)), self.world(cover).ok());
        }
        if solid == cover || lock(&self.recent).iter().any(|mesh| matches(mesh, cover)) {
            return (self.world(solid), self.world(cover).ok());
        }
        // Only build the second mesh on the worker. Publish it here after
        // the first, retaining cache order regardless of which finished first.
        let (walk, rain) = together(
            super::navmesh::build_threads(),
            [solid.len(), cover.len()],
            || self.world(solid),
            || CollisionMesh::new(cover.iter().copied()).ok(),
        );
        let rain = rain.map(|mesh| CollisionWorld::indexed(self.publish(cover, mesh)));
        (walk, rain)
    }

    /// Prepares the terrain without the zone's placed objects.
    ///
    /// # Errors
    /// Rejects the same invalid geometry as [`ZoneTerrain::new`].
    pub fn bare(&self, triangles: &[Triangle]) -> Result<ZoneTerrain, String> {
        if triangles.is_empty() {
            return Ok(ZoneTerrain(None));
        }
        self.index(triangles).map(ZoneTerrain::indexed)
    }

    fn index(&self, triangles: &[Triangle]) -> Result<Arc<TriMesh>, String> {
        if let Some(hit) = find(&mut lock(&self.recent), triangles) {
            return Ok(hit);
        }
        // Never hold the lock during a build. Concurrent loads may both miss.
        let mesh = CollisionMesh::new(triangles.iter().copied())?;
        Ok(self.publish(triangles, mesh))
    }

    fn publish(&self, triangles: &[Triangle], mesh: CollisionMesh) -> Arc<TriMesh> {
        let mesh = Arc::new(mesh.mesh);
        let mut recent = lock(&self.recent);
        if let Some(hit) = find(&mut recent, triangles) {
            return hit;
        }
        remember(&mut recent, &mesh, MAX_BYTES);
        mesh
    }
}

fn together<A, B: Send>(
    workers: usize,
    faces: [usize; 2],
    first: impl FnOnce() -> A,
    second: impl Fn() -> B + Sync,
) -> (A, B) {
    if workers < 2
        || !faces
            .into_iter()
            .all(|n| (MIN_FACES..=MAX_FACES).contains(&n))
    {
        return (first(), second());
    }
    std::thread::scope(|scope| {
        let Ok(worker) = std::thread::Builder::new().spawn_scoped(scope, &second) else {
            return (first(), second());
        };
        (
            first(),
            worker.join().expect("a terrain index worker panicked"),
        )
    })
}

// CollisionMesh::new appends three vertices per face in order. Comparing all
// their bits includes winding and face order (ladder ranges use face numbers).
fn matches(mesh: &TriMesh, triangles: &[Triangle]) -> bool {
    let points = triangles.as_flattened();
    mesh.vertices().len() == points.len()
        && mesh
            .vertices()
            .iter()
            .zip(points)
            .all(|(a, b)| a.to_array().map(f32::to_bits) == b.map(f32::to_bits))
}

fn find(recent: &mut VecDeque<Arc<TriMesh>>, triangles: &[Triangle]) -> Option<Arc<TriMesh>> {
    let index = recent.iter().position(|mesh| matches(mesh, triangles))?;
    let hit = recent.remove(index)?;
    recent.push_front(Arc::clone(&hit));
    Some(hit)
}

/// Bound both the number of meshes and Parry's accounting of their memory,
/// including allocated vertex, index and BVH buffers. Eviction only drops
/// the cache's reference, never the one the active world is using.
fn remember(recent: &mut VecDeque<Arc<TriMesh>>, mesh: &Arc<TriMesh>, budget: usize) {
    if mesh.total_memory_size() > budget {
        return;
    }
    recent.push_front(Arc::clone(mesh));
    let mut remaining = budget;
    for (n, entry) in recent.iter().enumerate() {
        if n == MAX_MESHES || entry.total_memory_size() > remaining {
            recent.truncate(n);
            break;
        }
        remaining -= entry.total_memory_size();
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use glam::Vec3;

    fn floor(y: f32) -> [Triangle; 2] {
        [
            [[-5.0, y, -5.0], [5.0, y, 5.0], [5.0, y, -5.0]],
            [[-5.0, y, -5.0], [-5.0, y, 5.0], [5.0, y, 5.0]],
        ]
    }

    fn mesh(world: &CollisionWorld) -> &Arc<TriMesh> {
        &world.terrain.as_ref().unwrap().mesh
    }

    #[test]
    fn only_two_substantial_bounded_builds_use_an_available_worker() {
        let current = || std::thread::current().id();
        for (workers, counts, separate) in [
            (1, [MIN_FACES, MAX_FACES], false),
            (2, [MIN_FACES - 1, MAX_FACES], false),
            (2, [MAX_FACES + 1, MIN_FACES], false),
            (2, [MIN_FACES, MAX_FACES], true),
        ] {
            let (first, second) = together(workers, counts, current, current);
            assert_eq!(first != second, separate);
        }
    }

    #[test]
    fn entry_keeps_solid_and_weather_faces_separate_and_in_cache_order() {
        let cache = TerrainCache::default();
        let floors = |base: f32| {
            (0..8192u16)
                .flat_map(|i| floor(base + 4.0 * f32::from(i)))
                .collect::<Vec<_>>()
        };
        let solid = floors(0.0);
        let cover = floors(3.0);
        let (walk, rain) = cache.worlds(&solid, &cover);
        let (walk, rain) = (walk.unwrap(), rain.unwrap());
        assert_eq!(walk.terrain_triangles(), solid);
        assert_eq!(rain.terrain_triangles(), cover);
        {
            let recent = lock(&cache.recent);
            assert!(Arc::ptr_eq(&recent[0], mesh(&rain)));
            assert!(Arc::ptr_eq(&recent[1], mesh(&walk)));
        }
        let (again, drops) = cache.worlds(&solid, &cover);
        assert!(Arc::ptr_eq(mesh(&again.unwrap()), mesh(&walk)));
        assert!(Arc::ptr_eq(mesh(&drops.unwrap()), mesh(&rain)));
        let (same, also) = cache.worlds(&solid, &solid);
        assert!(Arc::ptr_eq(mesh(&same.unwrap()), mesh(&also.unwrap())));
        let (walk, rain) = cache.worlds(&solid, &floor(f32::NAN));
        assert!(walk.is_ok() && rain.is_none());
        let (walk, rain) = cache.worlds(&[], &cover);
        assert!(walk.is_err() && rain.is_some());
    }

    #[test]
    fn revisiting_a_floor_reuses_its_index_without_reusing_any_motion_context() {
        let cache = TerrainCache::default();
        let mut first = cache
            .world(&floor(0.0))
            .unwrap()
            .with_ladders(std::iter::once(0..2))
            .with_swim_origin(2.5);
        let door = Arc::new(CollisionMesh::new(floor(1.0)).unwrap());
        first.set_door_obstacles(vec![(7, door)]);
        let other = cache.world(&floor(3.0)).unwrap();
        let again = cache.world(&floor(0.0)).unwrap();
        assert!(Arc::ptr_eq(mesh(&first), mesh(&again)));
        assert!(!Arc::ptr_eq(mesh(&other), mesh(&again)));
        assert!(first.same_terrain(&first.clone()));
        assert!(!first.same_terrain(&again));
        assert!(again.obstacles.is_empty());
        assert!(again.ladders.is_empty());
        assert!(again.swim_origin.is_none());
        assert_eq!(again.ground(Vec3::ZERO, 1.0, 1.0), Some(0.0));
        assert_eq!(other.ground(Vec3::Y * 3., 1.0, 1.0), Some(3.0));
        let bare = cache.bare(&floor(0.0)).unwrap();
        let view = first.for_object_passthrough(Some(&bare), |_| false);
        assert!(Arc::ptr_eq(mesh(&view), mesh(&again)));
        assert!(!view.same_terrain(&again));
        assert!(!view.same_terrain(&first));
        assert_eq!(view.ground(Vec3::ZERO, 1.0, 1.0), Some(0.0));
        let uncached = CollisionWorld::new(floor(0.0)).unwrap();
        assert!(!Arc::ptr_eq(mesh(&again), mesh(&uncached)));
    }

    #[test]
    fn index_match_requires_every_vertex_in_order_and_never_keeps_failures() {
        let cache = TerrainCache::default();
        let first = cache.world(&floor(0.0)).unwrap();
        let mut reordered = floor(0.0);
        reordered.swap(0, 1);
        let next = cache.world(&reordered).unwrap();
        assert_eq!(next.terrain_triangles(), reordered);
        assert!(!Arc::ptr_eq(mesh(&first), mesh(&next)));
        let mut last = floor(0.0);
        last[1][2][2] += 0.001;
        assert_eq!(cache.world(&last).unwrap().terrain_triangles(), last);
        assert!(cache.bare(&[]).unwrap().0.is_none());
        assert!(cache.world(&[]).is_err());
        assert!(cache.world(&floor(f32::NAN)).is_err());
        assert!(cache.bare(&floor(f32::INFINITY)).is_err());
        assert_eq!(lock(&cache.recent).len(), 3);
    }

    #[test]
    fn count_and_memory_eviction_leave_active_floors_intact() {
        let cache = TerrainCache::default();
        let first = cache.world(&floor(0.)).unwrap();
        let second = cache.world(&floor(1.)).unwrap();
        let height = second.ground(Vec3::Y, 1., 1.).unwrap();
        assert!((height - 1.).abs() < 1e-6);
        for i in 2_u8..24 {
            cache.world(&floor(f32::from(i))).unwrap();
        }
        let again = cache.world(&floor(0.)).unwrap();
        let latest = cache.world(&floor(24.)).unwrap();
        let mut recent = lock(&cache.recent);
        assert_eq!(recent.len(), MAX_MESHES);
        assert!(Arc::ptr_eq(mesh(&again), mesh(&first)));
        assert!(find(&mut recent, &floor(1.)).is_none());
        assert_eq!(second.ground(Vec3::Y, 1., 1.), Some(height));
        let bytes = mesh(&second).total_memory_size();
        remember(&mut recent, mesh(&second), bytes);
        assert_eq!(recent.len(), 1);
        remember(&mut recent, mesh(&latest), bytes - 1);
        assert!(Arc::ptr_eq(&recent[0], mesh(&second)));
        assert_eq!(first.ground(Vec3::ZERO, 1., 1.), Some(0.));
    }
}
