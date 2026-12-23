//! The zone's teleporter pads and lifts as links between the mesh's polygons,
//! for one search.
use super::{NavMesh, route::GroundLink};
use crate::movement::{CollisionWorld, Lifts, PadLink, Passage};
use glam::Vec3;
use std::collections::BTreeMap;

/// The entrances kept for each way a pad joins two islands: a pad's floor can
/// be many small triangles, and a few of its points stand for it.
const PER_WAY: usize = 4;

impl NavMesh {
    /// The islands a walk from polygon `from` reaches on foot, by `pads` and
    /// by `lifts`, its own first. No door or drop is counted.
    #[must_use]
    pub fn islands_carried(&self, from: u32, pads: &[PadLink], lifts: &Lifts) -> Vec<u32> {
        let ways: Vec<_> = pads
            .iter()
            .map(|pad| (pad.entrance, pad.landing))
            .chain(lifts.rides().map(|lift| (lift.wait, lift.leave)))
            .filter_map(|(start, end)| {
                let island = |at| self.locate(at).map(|(polygon, _)| self.island_of(polygon));
                Some((island(start)?, island(end)?))
            })
            .collect();
        let mut reached = vec![self.island_of(from)];
        let mut next = 0;
        while let Some(&at) = reached.get(next) {
            next += 1;
            for &(start, end) in &ways {
                if start == at && !reached.contains(&end) {
                    reached.push(end);
                }
            }
        }
        reached
    }

    /// Whether anybody can come onto polygon `on` from the `reached` islands or
    /// out of the water of `world`: over ledges, through its doors, or where a
    /// swimmer `height` tall gets out. The floor in a hollow trunk is closed to
    /// all. One too large to look all round counts as open.
    #[must_use]
    pub fn opens_to(&self, on: u32, reached: &[u32], world: &CollisionWorld, height: f32) -> bool {
        const LARGE: usize = 400;
        let doors: Vec<u8> = world.door_bounds().iter().map(|door| door.0).collect();
        let doors: Vec<_> = super::doors::links(self, world, &doors, height)
            .iter()
            .map(|link| (self.island_of(link.from), self.island_of(link.to)))
            .collect();
        // Every island that leads there.
        let mut from = vec![self.island_of(on)];
        let mut next = 0;
        while let Some(&at) = from.get(next) {
            next += 1;
            let over = (0..).zip(&self.ledges_to);
            let ways = over
                .filter(|(_, ways)| ways.iter().any(|way| way.0 == at))
                .map(|(start, _)| start)
                .chain(doors.iter().filter(|door| door.1 == at).map(|door| door.0));
            for start in ways {
                if !from.contains(&start) {
                    from.push(start);
                }
            }
        }
        if from.iter().any(|island| reached.contains(island)) {
            return true;
        }
        let round = || {
            let all = self.outline.iter();
            all.filter(|edge| from.contains(&self.island_of(edge.polygon)))
        };
        world.liquids.is_some()
            && (round().nth(LARGE).is_some()
                || round().any(|edge| super::water::comes_out(self, world, height, edge)))
    }
}

/// A link for each ride on a lift. Every point of one was walked where it was
/// made, with the lift standing at each end.
pub(super) fn rides(mesh: &NavMesh, lifts: &Lifts) -> impl Iterator<Item = GroundLink> {
    lifts.rides().filter_map(|lift| {
        Some(GroundLink {
            passage: Some(Passage::Ride(lift.to())),
            from: mesh.locate(lift.wait)?.0,
            to: mesh.locate(lift.leave)?.0,
            start: lift.wait,
            end: lift.leave,
        })
    })
}

/// A link for each pad entrance the walker can stand at, from its polygon to
/// the one the pad lands on. Both ends lie on the mesh, so neither is a floor
/// the bake refused: lava, deep water or a slope too steep to stand on.
pub(super) fn links(
    mesh: &NavMesh,
    world: &CollisionWorld,
    pads: &[PadLink],
    height: f32,
) -> Vec<GroundLink> {
    let mut ways: BTreeMap<(u32, u32), Vec<GroundLink>> = BTreeMap::new();
    for pad in pads {
        let stands = world.support(pad.entrance).is_some()
            && world
                .clearance(pad.entrance, height, 0.0)
                .is_none_or(|distance| distance >= 0.0);
        let (Some((from, _)), Some((to, _))) =
            (mesh.locate(pad.entrance), mesh.locate(pad.landing))
        else {
            continue;
        };
        if stands {
            ways.entry((mesh.island_of(from), to))
                .or_default()
                .push(GroundLink {
                    passage: Some(Passage::Pad),
                    from,
                    to,
                    start: pad.entrance,
                    end: pad.landing,
                });
        }
    }
    ways.into_values()
        .flat_map(|mut links| {
            // The pad's middle first: its edges are where a wall stands.
            let (sum, count) = links.iter().fold((Vec3::ZERO, 0.0), |(sum, count), link| {
                (sum + link.start, count + 1.0)
            });
            let middle = sum / count;
            links.sort_by(|a, b| {
                let near = |link: &GroundLink| link.start.distance_squared(middle);
                near(a).total_cmp(&near(b)).then(a.from.cmp(&b.from))
            });
            links.truncate(PER_WAY);
            links
        })
        .collect()
}
