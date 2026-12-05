//! Find a short, supported walk where erosion separated the two requested islands.
use super::{NavMesh, Outline, cell_of, route::GroundLink};
use crate::movement::{
    CollisionWorld, MAX_GROUNDED_STEP,
    path::{CELL, clear_leg},
};
use glam::{Vec2, Vec3};

/// Probe only a few grid cells at a boundary. Ordinary grid planning still
/// handles islands without a demonstrable grounded crossing.
const REACH: f32 = 2.0 * CELL;

pub(super) fn crossing(
    mesh: &NavMesh,
    world: &CollisionWorld,
    from: u32,
    to: u32,
    height: f32,
) -> Option<GroundLink> {
    let doors: Vec<_> = world.door_collider_ids().collect();
    for edge in mesh
        .outline
        .iter()
        .filter(|e| mesh.connected(e.polygon, from))
    {
        for t in [0.5, 0.125, 0.875] {
            let at = edge.a.lerp(edge.b, t);
            let xz = Vec2::new(at.x, at.z);
            let low = cell_of(xz - Vec2::splat(REACH));
            let high = cell_of(xz + Vec2::splat(REACH));
            for x in low.0..=high.0 {
                for z in low.1..=high.1 {
                    for &i in mesh.walls.get(&(x, z)).into_iter().flatten() {
                        let other = &mesh.outline[i as usize];
                        if mesh.connected(other.polygon, to)
                            && let Some((start, end)) =
                                grounded(mesh, world, (edge, at), other, height, &doors)
                        {
                            return Some(GroundLink {
                                door: None,
                                from: edge.polygon,
                                to: other.polygon,
                                start,
                                end,
                            });
                        }
                    }
                }
            }
        }
    }
    None
}

fn grounded(
    mesh: &NavMesh,
    world: &CollisionWorld,
    (edge, at): (&Outline, Vec3),
    other: &Outline,
    height: f32,
    doors: &[u8],
) -> Option<(Vec3, Vec3)> {
    let span = (other.b - other.a).with_y(0.);
    let t = (at - other.a).dot(span) / span.length_squared();
    let near = other.a.lerp(other.b, t.clamp(0., 1.));
    if !t.is_finite()
        || (near - at).with_y(0.).length_squared() > REACH * REACH
        || (near.y - at.y).abs() > MAX_GROUNDED_STEP
    {
        return None;
    }
    let inside = |at: Vec3, polygon| {
        let toward = (mesh.polygon_point(polygon)? - at).with_y(0.);
        let mut p = at + toward.clamp_length_max(0.2);
        p.y = world.nearest_ground(p, MAX_GROUNDED_STEP, MAX_GROUNDED_STEP)?;
        world.support(p)?;
        Some(p)
    };
    let a = inside(at, edge.polygon)?;
    let b = inside(near, other.polygon)?;
    if world
        .door_between(
            doors,
            a.min(b),
            a.max(b) + Vec3::Y * height,
            crate::movement::BODY_REACH,
        )
        .is_some()
    {
        return None;
    }
    clear_leg(world, a, b, height).then_some((a, b))
}
