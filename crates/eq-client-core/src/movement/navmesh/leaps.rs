//! Running jumps over the gaps of a mesh, as links between its polygons for
//! one search: looked for only once no other way leads to the goal, since who
//! misses falls.
use super::ledges::{outward, samples};
use super::{NavMesh, height_in, route::GroundLink};
use crate::movement::{CollisionWorld, Leap, Ledges, MAX_GROUNDED_STEP, Passage, path::walk};
use glam::{Vec3, Vec3Swizzles};

/// How finely the brinks of a gap are looked for.
const FINE: f32 = 0.1;
/// How far the mesh may end before the floor under it does.
const INSET: f32 = 4.0;
/// How far onto the far floor a jump ends at the least.
const ONTO: f32 = 1.5;
/// How near one another two jumps between the same islands may set out.
const THINNING: f32 = 4.0;

/// The jumps from the polygons `reached` to the others, for a body `height`
/// tall.
pub(super) fn links(
    mesh: &NavMesh,
    world: &CollisionWorld,
    ledges: Ledges,
    height: f32,
    reached: &[bool],
) -> Vec<GroundLink> {
    let Some(leap) = ledges.leap else {
        return Vec::new();
    };
    // A step down is no ledge.
    let down = ledges.down.max(MAX_GROUNDED_STEP);
    let mut found: Vec<GroundLink> = Vec::new();
    for stretch in &mesh.outline {
        if !reached[stretch.polygon as usize] {
            continue;
        }
        let Some(out) = outward(mesh, stretch) else {
            continue;
        };
        let out = Vec3::new(out.x, 0.0, out.y);
        for at in samples(stretch) {
            let Some((to, across, end)) = far_side(mesh, (at, out), &leap, down, reached) else {
                continue;
            };
            let near = |link: &GroundLink| {
                mesh.island_of(link.to) == mesh.island_of(to)
                    && link.start.distance(at) < THINNING + leap.run()
            };
            if found.iter().any(near) {
                continue;
            }
            let end = (to, across, end);
            found.extend(jump(mesh, world, (at, out), end, &leap, height));
        }
    }
    found
}

/// The first floor straight `out` from `at` that isn't `reached`: its
/// polygon, how far across it begins and where. None where the floor goes on,
/// or where the jump is too short for any.
fn far_side(
    mesh: &NavMesh,
    (at, out): (Vec3, Vec3),
    leap: &Leap,
    down: f32,
    reached: &[bool],
) -> Option<(u32, f32, Vec3)> {
    let mut across = 1.0;
    while across <= leap.farthest(down) + 2.0 * INSET {
        let over = at + out * across;
        let floors = mesh
            .index
            .get(&super::cell_of(over.xz()))
            .into_iter()
            .flatten()
            .filter_map(|&i| Some((i, height_in(&mesh.polygons[i as usize].vertices, over)?)));
        for (polygon, y) in floors {
            let rise = y - at.y;
            if reached[polygon as usize] {
                if rise.abs() <= MAX_GROUNDED_STEP {
                    return None;
                }
            } else if rise >= -down
                && leap.reach(rise) > 0.0
                && across <= leap.reach(rise) + 2.0 * INSET
            {
                return Some((polygon, across, over.with_y(y)));
            }
        }
        across += 1.0;
    }
    None
}

/// The jump out from `at`, near a brink, to the floor `far` side, whose first
/// place on the mesh lies `across`: from where the floor itself ends to where it
/// begins again, both short of the mesh, with the run before it. None where the
/// walker's own arc doesn't carry them over.
fn jump(
    mesh: &NavMesh,
    world: &CollisionWorld,
    (at, out): (Vec3, Vec3),
    (to, across, far): (u32, f32, Vec3),
    leap: &Leap,
    height: f32,
) -> Option<GroundLink> {
    let floor = |at: Vec3| {
        let y = world.nearest_ground(at, MAX_GROUNDED_STEP, MAX_GROUNDED_STEP)?;
        Some(at.with_y(y))
    };
    // As far as the floor goes from a place, a little at a time.
    let brink = |from: Vec3, along: Vec3, most: f32| {
        let (mut last, mut gone) = (floor(from)?, 0.0);
        while gone < most {
            let Some(next) = floor(last + along * FINE) else {
                break;
            };
            last = next;
            gone += FINE;
        }
        (gone < most).then_some(last)
    };
    let near = brink(at - out * FINE, out, INSET)?;
    let begins = brink(far, -out, INSET.min(across))?;
    let (gap, rise) = ((begins - near).dot(out), begins.y - near.y);
    if gap <= 0.0 {
        return None;
    }
    let lands = leap.lands(world, (near, out), (gap, rise), height)?;
    let start = floor(near - out * leap.run())?;
    let (from, _) = mesh.locate(start)?;
    let runs = walk(world, start, near.xz(), height)?;
    if (runs.y - near.y).abs() > MAX_GROUNDED_STEP {
        return None;
    }
    // Where they come down, which has to be on that floor still.
    let end = floor((near + out * lands.max(gap + ONTO)).with_y(begins.y))?;
    let (to, end) = mesh.locate(end).map_or((to, far), |(on, _)| (on, end));
    Some(GroundLink {
        passage: Some(Passage::Leap),
        from,
        to,
        start,
        end,
    })
}
