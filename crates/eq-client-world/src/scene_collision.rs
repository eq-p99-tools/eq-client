//! Static zone geometry and region adapters shared by movement and navigation.
use bevy::prelude::*;
use eq_client_assets::{ZoneAsset, ZonePrimitive};
use eq_client_core::movement::navmesh::{MainIsland, NavMesh};
/// The zone's collision, which every walker and fall is tested against; None
/// with no zone shown.
#[derive(Resource)]
pub struct Collision(pub Option<eq_client_core::movement::CollisionWorld>);

/// The upward faces of the zone's drawn terrain, for standing a model on.
#[derive(Resource)]
pub struct TerrainSurface(pub Vec<[Vec3; 3]>);

/// Prepared on the zone loader thread when the solid mesh has object faces.
#[derive(Resource)]
pub struct BareTerrain(pub eq_client_core::movement::ZoneTerrain);

/// Selects the player's movement world each frame, so changing profiles or
/// toggling the option also restores the original collision immediately.
#[derive(bevy::ecs::system::SystemParam)]
pub struct PlayerCollision<'w> {
    collision: Res<'w, Collision>,
    bare: Option<Res<'w, BareTerrain>>,
    options: Option<Res<'w, eq_client_state::options::OptionsState>>,
}

impl PlayerCollision<'_> {
    /// The collision the player's stride meets now; None with no zone shown.
    #[must_use]
    pub fn view(
        &self,
        online: &crate::online::OnlineState,
    ) -> Option<std::borrow::Cow<'_, eq_client_core::movement::CollisionWorld>> {
        Some(player_view(
            self.collision.0.as_ref()?,
            self.bare.as_deref(),
            self.options.as_deref(),
            online,
        ))
    }
}

/// The same profile- and capability-selected collision used for a player's stride.
pub fn player_view<'a>(
    world: &'a eq_client_core::movement::CollisionWorld,
    bare: Option<&BareTerrain>,
    options: Option<&eq_client_state::options::OptionsState>,
    online: &crate::online::OnlineState,
) -> std::borrow::Cow<'a, eq_client_core::movement::CollisionWorld> {
    use eq_client_core::{Capability, qol::Fix};
    if options.is_some_and(|options| options.options.qol.on(Fix::WalkThroughObjects))
        && (!online.enabled || online.world().can(Capability::GameplayDepartures))
    {
        let doors = online.world().doors();
        return std::borrow::Cow::Owned(
            world.for_object_passthrough(bare.map(|bare| &bare.0), |id| doors.is_rideable_lift(id)),
        );
    }
    std::borrow::Cow::Borrowed(world)
}

/// Where a zone object sits; the assets crate already placed it in the
/// renderer's frame.
pub fn object_transform(object: &eq_client_assets::ZoneObject) -> Transform {
    Transform {
        translation: Vec3::from_array(object.translation),
        rotation: Quat::from_array(object.rotation),
        scale: Vec3::from_array(object.scale),
    }
}

pub(crate) use eq_client_movement::zone::attach_zone;
pub use eq_client_movement::zone::{
    ZoneLiquids, build_collision, collision_triangles, collision_world,
};

/// A zone's solid geometry as movement and the camera meet it: its own
/// collision with its placed objects', and its water and lava; None where
/// it has none that can be built. For tools that weigh a zone's shape, such
/// as the character select spot proposer.
#[must_use]
pub fn zone_collision(zone: &ZoneAsset) -> Option<eq_client_core::movement::CollisionWorld> {
    build_collision(zone)
}

/// The zone's navigation mesh as zone entry builds it (the same triangles,
/// world and settings, so one cache serves both), read from or kept in the
/// cache under `settings_directory` when one is given, for `client`'s
/// headroom test. For the select spot tools; nothing opens a window.
///
/// # Errors
/// Says why no mesh could be built.
pub fn select_spot_mesh(
    settings_directory: Option<&std::path::Path>,
    zone_name: &str,
    zone: &ZoneAsset,
    client: eq_client_assets::ui::InstalledClient,
) -> Result<NavMesh, String> {
    let triangles = collision_triangles(zone);
    let world = collision_world(zone, triangles.clone(), None);
    eq_client_core::movement::navmesh::cache::load_or_build(
        settings_directory,
        zone_name,
        &triangles,
        world.as_ref(),
        &crate::zone_navmesh::settings(client, eq_client_assets::scale::ZoneScale::default()),
        eq_client_core::movement::navmesh::build_threads(),
        &std::sync::atomic::AtomicBool::new(false),
    )
    .map(|loaded| loaded.mesh)
    .ok_or_else(|| "the navigation mesh build stopped".to_owned())
}

/// The zone's main walkable area on `mesh`, its dry floor weighed as the
/// zone's regions mark water and lava ([`NavMesh::main_island`]). Our rule
/// for "where players walk".
#[must_use]
pub fn select_spot_main_island(zone: &ZoneAsset, mesh: &NavMesh) -> Option<MainIsland> {
    mesh.main_island(|at| zone.regions.liquid_at(at.to_array()).is_none())
}

/// How large an island must be, as a share of the main island's dry floor,
/// to count as walked: the mesh splits floors a player walks as one at
/// doors, lifts and pads, and can split one floor into islands of like
/// size. Ours.
const WALKED_SHARE: f32 = 0.5;

/// The islands a player walks on `mesh`: the main island and those near
/// its size ([`NavMesh::walked_islands`]).
fn walked_islands(zone: &ZoneAsset, mesh: &NavMesh) -> Vec<u32> {
    mesh.walked_islands(
        |at| zone.regions.liquid_at(at.to_array()).is_none(),
        WALKED_SHARE,
    )
}

/// Whether a player can walk to the floor under `feet` (the renderer's
/// frame): it lies on a walked island, or a walked island's drops lead
/// down to it. A floor the mesh doesn't cover (no collision under it) can't
/// be walked to.
fn walked_to(mesh: &NavMesh, walked: &[u32], feet: Vec3) -> bool {
    // Up none: how high one's stride takes them is the player's own.
    let down = eq_client_core::movement::Ledges::off(eq_client_core::movement::HARMLESS_DROP);
    mesh.locate(feet).is_some_and(|(polygon, _)| {
        let island = mesh.island_of(polygon);
        walked
            .iter()
            .any(|&from| mesh.island_reaches(from, island, down))
    })
}

/// What [`check_select_spot`] finds for one spot.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum SpotVerdict {
    /// The preview stands on a floor a player can walk to.
    Reachable,
    /// The preview stands on a floor no walk from a walked island reaches.
    Unreachable {
        /// The floor's height, as the server's z.
        z: f32,
        /// Its island's floor area across, or None off the mesh.
        island_area: Option<f32>,
    },
    /// No floor under the spot: the preview uses the fallback.
    NoFloor,
    /// The mesh has no floor at all to weigh.
    NoMainIsland,
}

impl SpotVerdict {
    /// Whether the check flags the spot: an unreachable floor unless its
    /// row is kept, and no floor whatever the row says, since the preview
    /// then falls back to the zone's centre. A mesh with no floor is
    /// unknown, not flagged.
    #[must_use]
    pub const fn flagged(self, kept: bool) -> bool {
        match self {
            Self::Reachable | Self::NoMainIsland => false,
            Self::Unreachable { .. } => !kept,
            Self::NoFloor => true,
        }
    }

    /// Whether the check's line says "main island unclear": only on a
    /// flagged spot whose main island isn't clearly the main one. Most
    /// zones' meshes are split that way, so the words help only where a
    /// spot is in question.
    #[must_use]
    pub fn says_unclear(self, kept: bool, main: Option<MainIsland>) -> bool {
        self.flagged(kept) && main.is_some_and(|main| !main.clear())
    }
}

/// Whether the floor the preview stands a spot on can be walked to, and the
/// main island it was weighed against.
#[must_use]
pub fn check_select_spot(
    zone: &ZoneAsset,
    spot: &eq_client_core::select_spots::Spot,
    mesh: &NavMesh,
) -> (SpotVerdict, Option<MainIsland>) {
    let main = select_spot_main_island(zone, mesh);
    let walked = walked_islands(zone, mesh);
    let terrain = TerrainSurface::from_primitives(&zone.primitives);
    let verdict = match (terrain.spot_feet(spot), main) {
        (None, _) => SpotVerdict::NoFloor,
        (Some(_), None) => SpotVerdict::NoMainIsland,
        (Some(feet), Some(_)) if walked_to(mesh, &walked, feet) => SpotVerdict::Reachable,
        (Some(feet), Some(_)) => SpotVerdict::Unreachable {
            z: eq_client_core::axes::to_world(feet).z,
            island_area: mesh
                .locate(feet)
                .map(|(polygon, _)| mesh.island_area(mesh.island_of(polygon))),
        },
    };
    (verdict, main)
}

/// Proposes a selection spot using the same drawn terrain that stands the
/// preview, while retaining solid boundaries and objects for clearance.
/// Collision-only shells cannot stand a preview; passable liquid surfaces
/// can, and must therefore participate in the floor and liquid tests. Only
/// floors a player can walk to on `mesh` (the zone's, as
/// [`select_spot_mesh`] builds it) are weighed: on the main island or one
/// near its size, or reached from one by drops. None where the mesh has no
/// floor.
#[must_use]
pub fn propose_select_spot(
    zone: &ZoneAsset,
    mesh: &NavMesh,
) -> Option<eq_client_core::select_spots::Spot> {
    let walked = walked_islands(zone, mesh);
    if walked.is_empty() {
        return None;
    }
    let world = zone_collision(zone)?;
    let surfaces = eq_client_core::movement::CollisionWorld::new(
        TerrainSurface::from_primitives(&zone.primitives)
            .0
            .into_iter()
            .map(|triangle| triangle.map(|point| point.to_array())),
    )
    .ok()?;
    let floors =
        eq_client_core::movement::CollisionWorld::new(upward_triangles(&zone.primitives)).ok()?;
    let (min, max) = zone.bounds()?;
    eq_client_core::select_spots::propose(
        &world,
        &surfaces,
        &floors,
        (Vec3::from_array(min), Vec3::from_array(max)),
        |point| zone.regions.liquid_at(point.to_array()).is_some(),
        |feet| walked_to(mesh, &walked, feet),
    )
}

/// Faces whose transformed triangle winding points upward can stand a selection
/// character; a room's downward ceiling cannot, even though ordinary collision
/// rays hit both. Retain every face in `TerrainSurface` for placement and
/// enclosure tests.
fn upward_triangles(primitives: &[ZonePrimitive]) -> Vec<[[f32; 3]; 3]> {
    primitives
        .iter()
        .flat_map(|primitive| {
            primitive
                .indices
                .as_chunks::<3>()
                .0
                .iter()
                .filter_map(|indices| {
                    let [a, b, c] =
                        indices.map(|index| primitive.positions.get(index as usize).copied());
                    let triangle = [
                        Vec3::from_array(a?),
                        Vec3::from_array(b?),
                        Vec3::from_array(c?),
                    ];
                    // The asset loader has already transformed WLD positions
                    // and winding through eq-client-axes. Shading normals are
                    // not an authority for which side of a floor is visible.
                    let normal = (triangle[1] - triangle[0]).cross(triangle[2] - triangle[0]);
                    (normal.y > 0.0).then(|| triangle.map(|point| point.to_array()))
                })
        })
        .collect()
}

#[cfg(test)]
#[path = "selection_geometry_tests.rs"]
mod selection_geometry_tests;

impl TerrainSurface {
    /// The faces of the zone's drawn primitives.
    #[must_use]
    pub fn from_primitives(primitives: &[ZonePrimitive]) -> Self {
        let triangles = primitives
            .iter()
            .flat_map(|primitive| {
                primitive
                    .indices
                    .as_chunks::<3>()
                    .0
                    .iter()
                    .filter_map(|indices| {
                        Some([
                            Vec3::from_array(*primitive.positions.get(indices[0] as usize)?),
                            Vec3::from_array(*primitive.positions.get(indices[1] as usize)?),
                            Vec3::from_array(*primitive.positions.get(indices[2] as usize)?),
                        ])
                    })
            })
            .collect();
        Self(triangles)
    }

    /// Where the character select preview stands a spot's character, in
    /// the renderer's frame: on the first drawn floor at or below the
    /// spot's height and a little above it, or at the spot's own height for
    /// a spot [`afloat`](eq_client_core::select_spots::Spot::afloat). None
    /// with no floor there.
    #[must_use]
    pub fn spot_feet(&self, spot: &eq_client_core::select_spots::Spot) -> Option<Vec3> {
        let point = Vec3::from_array(eq_client_core::render_position(spot.position()));
        if spot.afloat {
            return Some(point);
        }
        let floor = self.height_below(
            point.x,
            point.z,
            point.y + eq_client_core::select_spots::ABOVE_FLOOR,
        )?;
        Some(Vec3::new(point.x, floor, point.z))
    }

    /// The highest drawn face under (`x`, `z`) at or below `ceiling`.
    #[must_use]
    pub fn height_below(&self, x: f32, z: f32, ceiling: f32) -> Option<f32> {
        self.0
            .iter()
            .filter_map(|triangle| triangle_height_at(*triangle, x, z))
            .filter(|height| *height <= ceiling)
            .max_by(f32::total_cmp)
    }

    /// The highest drawn face under (`x`, `z`).
    #[must_use]
    pub fn height_at(&self, x: f32, z: f32) -> Option<f32> {
        self.0
            .iter()
            .filter_map(|triangle| triangle_height_at(*triangle, x, z))
            .max_by(f32::total_cmp)
    }
}

/// The height of `triangle` above (`position_x`, `position_z`); None
/// outside it or for a vertical face.
#[must_use]
pub fn triangle_height_at(triangle: [Vec3; 3], position_x: f32, position_z: f32) -> Option<f32> {
    let [vertex_a, vertex_b, vertex_c] = triangle;
    let denominator = (vertex_b.z - vertex_c.z) * (vertex_a.x - vertex_c.x)
        + (vertex_c.x - vertex_b.x) * (vertex_a.z - vertex_c.z);
    if denominator.abs() < 0.001 {
        return None;
    }
    let first = ((vertex_b.z - vertex_c.z) * (position_x - vertex_c.x)
        + (vertex_c.x - vertex_b.x) * (position_z - vertex_c.z))
        / denominator;
    let second = ((vertex_c.z - vertex_a.z) * (position_x - vertex_c.x)
        + (vertex_a.x - vertex_c.x) * (position_z - vertex_c.z))
        / denominator;
    let third = 1.0 - first - second;
    if first < -0.001 || second < -0.001 || third < -0.001 {
        return None;
    }
    Some(first * vertex_a.y + second * vertex_b.y + third * vertex_c.y)
}

#[cfg(test)]
#[path = "scene_floor_support_tests.rs"]
mod floor_support_tests;

#[cfg(test)]
mod tests;
