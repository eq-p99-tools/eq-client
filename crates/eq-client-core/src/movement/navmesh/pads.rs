//! The zone's teleporter pads as links between the mesh's polygons, for one
//! search.
use super::{NavMesh, route::GroundLink};
use crate::movement::{CollisionWorld, PadLink, Passage};
use glam::Vec3;
use std::collections::BTreeMap;

/// The entrances kept for each way a pad joins two islands: a pad's floor can
/// be many small triangles, and a few of its points stand for it.
const PER_WAY: usize = 4;

impl NavMesh {
    /// The islands a walk from polygon `from` reaches on foot and by `pads`,
    /// its own first. No door or drop is counted.
    #[must_use]
    pub fn islands_by_pads(&self, from: u32, pads: &[PadLink]) -> Vec<u32> {
        let ways: Vec<_> = pads
            .iter()
            .filter_map(|pad| {
                let island = |at| self.locate(at).map(|(polygon, _)| self.island_of(polygon));
                Some((island(pad.entrance)?, island(pad.landing)?))
            })
            .collect();
        let mut reached = vec![self.island_of(from)];
        let mut next = 0;
        while let Some(&at) = reached.get(next) {
            next += 1;
            for &(entrance, landing) in &ways {
                if entrance == at && !reached.contains(&landing) {
                    reached.push(landing);
                }
            }
        }
        reached
    }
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
            #[allow(clippy::cast_precision_loss)] // A pad has a few floor points.
            let middle = links.iter().map(|link| link.start).sum::<Vec3>() / links.len() as f32;
            links.sort_by(|a, b| {
                let near = |link: &GroundLink| link.start.distance_squared(middle);
                near(a).total_cmp(&near(b)).then(a.from.cmp(&b.from))
            });
            links.truncate(PER_WAY);
            links
        })
        .collect()
}
