//! The zone's water for one search: columns of it a swimmer can move up and
//! down in, joined where the body gets across, and the shores where the mesh
//! meets them. Nothing of it is baked. A search looks at the water it comes
//! to, with the sweeps a swimmer's own strokes make.

use super::{NavMesh, Outline, route::Crossing};
use crate::movement::{CollisionWorld, Liquid, Passage, liquids::SOLES};
use glam::{IVec2, Vec2, Vec3};
use std::collections::{HashMap, HashSet};
use std::sync::Arc;

/// How far apart the columns stand.
const COLUMN: f32 = 4.0;
/// How far under the surface a swimmer's origin is kept, so that the next
/// step is a stroke and not a fall.
const FLOAT: f32 = 0.25;
/// How far up and down a column is followed.
const DEEPEST: f32 = 512.0;
/// The steps down a column at which an opening beside it is looked for.
const OPENING: f32 = 2.0;
/// How many columns one search looks at: a lake or a zone's sewers many times
/// over, and a few seconds' work.
const MOST_COLUMNS: usize = 60_000;
/// How far apart shores are looked for along the mesh's outline.
const SHORE: f32 = 2.0;
/// How far past a ledge's edge the water beside it is looked for: the mesh
/// keeps its own room from the edge.
const PAST: [f32; 3] = [1.5, 3.0, 4.5];
/// The highest edge over the water a swimmer gets out onto: what the first
/// surface hop clears, wherever in its stroke it is made.
const HOP: f32 = 4.0;
/// The most a swimmer steps down into water from a ledge, or comes up for air.
const HIGHEST: f32 = 100.0;
/// What a unit swum costs against one walked, and how much more one with the
/// head under does.
pub(super) const STROKE_TOLL: f32 = 2.0;
const UNDER_TOLL: f32 = 1.0;
/// The same for one who starts with the head under and has yet to come up:
/// nobody knows how much breath they have left.
const GASP_TOLL: f32 = 4.0;
/// The room a straightened way keeps on either side where it can.
const ROOM: f32 = 1.2;
/// The longest leg given to a swimmer, who drifts off a longer one's height.
const LONGEST: f32 = 12.0;

type Cell = IVec2;

/// Where the mesh meets water.
#[derive(Clone, Copy, Debug, PartialEq)]
pub(super) struct Shore {
    pub polygon: u32,
    /// Where the walker stands.
    pub stand: Vec3,
    /// What they pass over on the way to `afloat`.
    over: Vec3,
    /// Where they float then.
    afloat: Vec3,
    /// Whether a swimmer gets out there too.
    back: bool,
}

/// The shores of a mesh in the world as it stands, by the cells they lie in.
#[derive(Debug, Default)]
pub(super) struct Shores(Vec<Shore>);

impl Shores {
    /// The places along the outline of `mesh` where a body `height` tall
    /// would swim if it stood there, or steps down into water.
    pub fn of(mesh: &NavMesh, world: &CollisionWorld, height: f32) -> Self {
        let mut seen = HashSet::new();
        let mut shores = Vec::new();
        for outline in &mesh.outline {
            let across = outline.b - outline.a;
            for share in super::shares(Vec2::new(across.x, across.z).length(), SHORE) {
                let at = outline.a.lerp(outline.b, share);
                let key = (cell_of(at), outline.polygon);
                if !seen.contains(&key)
                    && let Some(shore) = shore(mesh, world, height, outline, at)
                {
                    seen.insert(key);
                    shores.push(shore);
                }
            }
        }
        Self(shores)
    }
}

/// The shore at `at` on the mesh's outline, if water lies there.
fn shore(
    mesh: &NavMesh,
    world: &CollisionWorld,
    height: f32,
    outline: &Outline,
    at: Vec3,
) -> Option<Shore> {
    let polygon = outline.polygon;
    let stand = |at: Vec3| {
        let floor = world.nearest_ground(at, height / 2.0, height / 2.0)?;
        Some(Vec3::new(at.x, floor, at.z))
    };
    if let Some(level) = afloat(world, height, at)
        && level >= at.y - 1.0
    {
        let stand = stand(at)?;
        let afloat = stand.with_y(level.max(stand.y));
        if world.in_swimmable_water(afloat, height) {
            return clear(world, height, stand, afloat).then_some(Shore {
                polygon,
                stand,
                over: stand,
                afloat,
                back: true,
            });
        }
    }
    let middle = mesh.polygon_point(polygon)?;
    let along = outline.b - outline.a;
    let side = Vec3::new(-along.z, 0.0, along.x).normalize_or_zero();
    let out = if side.dot(at - middle) < 0.0 {
        -side
    } else {
        side
    };
    let (past, level) = PAST.into_iter().find_map(|past| {
        let past = at + out * past;
        let level = afloat(world, height, past)?;
        (0.0..=HIGHEST)
            .contains(&(at.y - level))
            .then_some((past, level))
    })?;
    let stand = stand(at)?;
    // Over the ledge's own lip, then down.
    let over = past.with_y(stand.y);
    let lifted = |at: Vec3| at + Vec3::Y * 0.5;
    let afloat = past.with_y(level);
    let origin = world.swim_probe(height).y;
    let rim = stand.y - (level + FLOAT + origin);
    // The hop is made at the bank, where the program looks for dry ground.
    let hops = rim <= HOP && world.hop_ground((at + out * PAST[0]).with_y(level), origin, -out);
    (world.in_swimmable_water(afloat, height)
        && clear(world, height, lifted(stand), lifted(over))
        && clear(world, height, lifted(over), afloat))
    .then_some(Shore {
        polygon,
        stand,
        over,
        afloat,
        back: hops,
    })
}

/// How high the feet of a body `height` tall float in the first water under
/// one that stands at `at`.
fn afloat(world: &CollisionWorld, height: f32, at: Vec3) -> Option<f32> {
    let top = at + Vec3::Y * (height + 0.5);
    match world
        .liquids
        .as_ref()?
        .liquid_surface(top, at.y - HIGHEST)?
    {
        (surface, Liquid::Water) => Some(surface - world.swim_probe(height).y - FLOAT),
        (_, Liquid::Lava) => None,
    }
}

impl CollisionWorld {
    /// Where a swimmer `height` tall would have the feet at `at`: there, if
    /// that is in water, or else afloat in the first water under it.
    #[must_use]
    pub fn swimmer_at(&self, at: Vec3, height: f32) -> Option<Vec3> {
        let place = if self.in_swimmable_water(at, height) {
            at
        } else {
            at.with_y(afloat(self, height, at)?)
        };
        (self.in_swimmable_water(place, height)
            && self
                .clearance(place, height, 0.0)
                .is_none_or(|room| room >= 0.0))
        .then_some(place)
    }
}

impl CollisionWorld {
    /// Whether nothing but water breaks the fall of a body `height` tall from
    /// `at`.
    pub(in crate::movement) fn falls_afloat(&self, at: Vec3, height: f32) -> bool {
        afloat(self, height, at).is_some_and(|level| {
            let fall = (at.y - level).max(0.0);
            self.ray_distance(at + Vec3::Y * 0.5, -Vec3::Y, fall + 0.5)
                .is_none()
        })
    }
}

/// Whether a body `height` tall gets straight from `from` to `to`.
fn clear(world: &CollisionWorld, height: f32, from: Vec3, to: Vec3) -> bool {
    from == to
        || world
            .swim_sweep(from, to - from, height)
            .is_some_and(|(_, hit)| hit.is_none())
}

/// A column of water: where the swimmer's feet can go up and down at one
/// place.
#[derive(Clone, Debug)]
struct Column {
    cell: Cell,
    low: f32,
    high: f32,
    /// Its place, at the height a way through it is kept at: afloat, or under
    /// what covers the water.
    at: Vec3,
    /// The shores that lead here.
    shores: Vec<u32>,
}

impl Column {
    const fn level(&self, y: f32) -> Vec3 {
        Vec3::new(self.at.x, y, self.at.z)
    }
}

/// A stroke from one place of the search to the next.
#[derive(Clone, Copy, Debug)]
pub(super) struct Stroke {
    pub to: u32,
    /// Where it comes to.
    pub entry: Vec3,
    /// What it costs.
    pub cost: f32,
    /// What it passes on the way.
    pub over: [Vec3; 2],
}

/// The water as one search comes to know it. Its columns are numbered on from
/// the mesh's polygons.
pub(super) struct Water {
    world: CollisionWorld,
    height: f32,
    /// How far the swimmer may go with the head under in one go.
    breath: f32,
    first: u32,
    columns: Vec<Column>,
    cells: HashMap<Cell, Vec<u32>>,
    shores: Arc<Shores>,
    /// The shores by the cell they float in, until a search comes there.
    unseen: HashMap<Cell, Vec<u32>>,
    /// Every polygon's shores.
    beside: HashMap<u32, Vec<u32>>,
    /// The column each shore leads to.
    leads: HashMap<u32, u32>,
    /// How far the best way to a column has gone with the head under when it
    /// gets there; endlessly negative on the way up from a start under water.
    under: HashMap<u32, f32>,
}

/// Places of a search are numbered in u32, far more than any mesh has.
fn number(count: usize) -> u32 {
    u32::try_from(count).unwrap_or(u32::MAX)
}

fn cell_of(at: Vec3) -> Cell {
    (Vec2::new(at.x, at.z) / COLUMN).floor().as_ivec2()
}

/// The middle of `cell` at the height `y`.
fn middle(cell: Cell, y: f32) -> Vec3 {
    let at = (cell.as_vec2() + 0.5) * COLUMN;
    Vec3::new(at.x, y, at.y)
}

impl Water {
    /// The water of `world` beside `mesh` for a body `height` tall that may go
    /// `breath` with its head under.
    pub fn new(
        mesh: &NavMesh,
        shores: Arc<Shores>,
        world: CollisionWorld,
        height: f32,
        breath: f32,
    ) -> Self {
        let mut unseen: HashMap<Cell, Vec<u32>> = HashMap::new();
        let mut beside: HashMap<u32, Vec<u32>> = HashMap::new();
        for (index, shore) in (0..).zip(&shores.0) {
            unseen.entry(cell_of(shore.afloat)).or_default().push(index);
            beside.entry(shore.polygon).or_default().push(index);
        }
        let first = number(mesh.polygon_count());
        Self {
            world,
            height,
            breath,
            first,
            columns: Vec::new(),
            cells: HashMap::new(),
            shores,
            unseen,
            beside,
            leads: HashMap::new(),
            under: HashMap::new(),
        }
    }

    pub const fn holds(&self, at: u32) -> bool {
        at >= self.first
    }

    fn column(&self, at: u32) -> &Column {
        &self.columns[(at - self.first) as usize]
    }

    fn head(&self, at: Vec3) -> Vec3 {
        at + Vec3::Y * self.height
    }

    /// The column at `at`, where a swimmer's feet are.
    pub fn enter(&mut self, at: Vec3) -> Option<u32> {
        if !self.world.in_swimmable_water(at, self.height) {
            return None;
        }
        let up = Vec3::Y * DEEPEST;
        let (roof, covered) = self.world.swim_sweep(at, up, self.height)?;
        let (bed, _) = self.world.swim_sweep(at, -up, self.height)?;
        let liquids = self.world.liquids.as_ref()?;
        let probe = self.world.swim_probe(self.height);
        // How far the origin can go up, then down, in the same water.
        let wet = |to: Vec3| match liquids.first_outside(at + probe, to + probe, Liquid::Water) {
            Some(gap) if !gap.is_empty() => {
                let end = at.as_dvec3().lerp(to.as_dvec3(), gap.start);
                Some(end.as_vec3().y - at.y)
            }
            Some(_) => None,
            None => Some(to.y - at.y),
        };
        let (rise, fall) = (wet(at + up)?, wet(at - up)?);
        let high = (at.y + rise - FLOAT).min(roof.y).max(at.y);
        let low = (at.y + fall + FLOAT).max(bed.y).min(at.y);
        let kept = if high - at.y > self.breath.min(HIGHEST) {
            // Some shafts have no lid, and their water goes on up outside the
            // zone: with no surface in reach the way stays where it is.
            at.y
        } else if covered.is_some() && roof.y <= at.y + rise - FLOAT {
            // Under a roof the way keeps off it where there is room to.
            high - ((high - low) / 2.0).min(0.5)
        } else {
            high
        };
        let cell = cell_of(at);
        let id = self.first + number(self.columns.len());
        self.columns.push(Column {
            cell,
            low,
            high,
            at: at.with_y(kept),
            shores: Vec::new(),
        });
        self.cells.entry(cell).or_default().push(id);
        Some(id)
    }

    /// The way starts in column `at`. One whose head is under there gains
    /// nothing by staying, however far the way up for air is.
    pub fn start(&mut self, at: u32) {
        if self.holds(at) && self.submerged(self.column(at).at) {
            self.under.insert(at, f32::NEG_INFINITY);
        }
    }

    /// Whether the head of one with the feet at `at` is under.
    fn submerged(&self, at: Vec3) -> bool {
        self.world.liquid_at(self.head(at)) == Some(Liquid::Water)
    }

    /// The column shore `index` leads to.
    fn lead(&mut self, index: u32) -> Option<u32> {
        if let Some(&to) = self.leads.get(&index) {
            return Some(to);
        }
        let to = self.enter(self.shores.0[index as usize].afloat)?;
        self.columns[(to - self.first) as usize].shores.push(index);
        self.leads.insert(index, to);
        Some(to)
    }

    /// The strokes off place `at` of the search.
    pub fn strokes(&mut self, at: u32) -> Vec<Stroke> {
        if self.columns.len() >= MOST_COLUMNS {
            return Vec::new();
        }
        if self.holds(at) {
            self.swim(at)
        } else {
            self.wade(at)
        }
    }

    /// Into the water from polygon `at`.
    fn wade(&mut self, at: u32) -> Vec<Stroke> {
        let shores = self.beside.get(&at).cloned().unwrap_or_default();
        shores
            .into_iter()
            .filter_map(|index| {
                let to = self.lead(index)?;
                let Shore { stand, over, .. } = self.shores.0[index as usize];
                let entry = self.column(to).at;
                Some(Stroke {
                    to,
                    entry,
                    cost: (stand.distance(over) + over.distance(entry)) * STROKE_TOLL,
                    over: [stand, over],
                })
            })
            .collect()
    }

    /// From column `at` to those beside it, and to the shore.
    fn swim(&mut self, at: u32) -> Vec<Stroke> {
        let from = self.column(at).clone();
        let mut strokes: Vec<Stroke> = from
            .shores
            .iter()
            .map(|&index| self.shores.0[index as usize])
            .filter(|shore| shore.back)
            .map(|shore| Stroke {
                to: shore.polygon,
                entry: shore.stand,
                cost: from.at.distance(shore.stand) * STROKE_TOLL,
                over: [from.at, shore.stand],
            })
            .collect();
        for (x, z) in (-1..=1).flat_map(|x| (-1..=1).map(move |z| (x, z))) {
            let cell = from.cell + IVec2::new(x, z);
            for index in self.unseen.remove(&cell).unwrap_or_default() {
                self.lead(index);
            }
            let known = self.cells.get(&cell).cloned().unwrap_or_default();
            let mut levels = Vec::new();
            for to in known.into_iter().filter(|&to| to != at) {
                let beside = self.column(to);
                levels.push((beside.low, beside.high));
                let (low, high) = (from.low.max(beside.low), from.high.min(beside.high));
                let place = beside.at;
                strokes.extend(self.across(&from, place, (low, high), &[]).and_then(|y| {
                    let entry = self.column(to).at;
                    self.stroke(at, &from, y, to, entry)
                }));
            }
            // What is not known of that cell yet: an opening of its own at any
            // height, though straight across alone at a corner.
            if (x, z) == (0, 0) {
                continue;
            }
            let window = if x == 0 || z == 0 {
                (from.low, from.high)
            } else {
                (from.at.y, from.at.y)
            };
            while let Some(y) = self.across(&from, middle(cell, from.at.y), window, &levels) {
                let Some(to) = self.enter(middle(cell, y)) else {
                    break;
                };
                let beside = self.column(to);
                levels.push((beside.low, beside.high));
                let entry = beside.at;
                strokes.extend(self.stroke(at, &from, y, to, entry));
            }
        }
        strokes
    }

    /// A height within `window` at which the body gets across from column
    /// `from` to `place` in water, none of those in `known`: the one the way is
    /// kept at, or the highest.
    fn across(
        &self,
        from: &Column,
        place: Vec3,
        (low, high): (f32, f32),
        known: &[(f32, f32)],
    ) -> Option<f32> {
        if low > high {
            return None;
        }
        let probe = self.world.swim_probe(self.height);
        let liquids = self.world.liquids.as_ref()?;
        let gets = |y: f32| {
            let (a, b) = (from.level(y), place.with_y(y));
            liquids.liquid_at(b + probe) == Some(Liquid::Water)
                && liquids
                    .first_outside(a + probe, b + probe, Liquid::Water)
                    .is_none()
                && !self.burns(a, b)
                && clear(&self.world, self.height, a, b)
        };
        let new = |y: f32| {
            !known
                .iter()
                .any(|&(low, high)| (low - 0.1..=high + 0.1).contains(&y))
        };
        let kept = from.at.y.clamp(low, high);
        std::iter::once(kept)
            .chain(super::shares(high - low, OPENING).into_iter().map(|share| {
                // From the top down.
                high + (low - high) * share
            }))
            .find(|&y| new(y) && gets(y))
    }

    fn burns(&self, from: Vec3, to: Vec3) -> bool {
        let soles = Vec3::Y * SOLES;
        self.world
            .liquids
            .as_ref()
            .is_some_and(|liquids| liquids.passes_through(from + soles, to + soles, Liquid::Lava))
    }

    /// Whether the head is under anywhere on the way.
    fn ducks(&self, from: Vec3, to: Vec3) -> bool {
        let (from, to) = (self.head(from), self.head(to));
        self.world
            .liquids
            .as_ref()
            .is_some_and(|liquids| liquids.passes_through(from, to, Liquid::Water))
    }

    /// How far a way through `points` goes on legs that put the head under.
    fn ducked(&self, points: &[Vec3]) -> f32 {
        points
            .windows(2)
            .filter(|leg| leg[0] != leg[1] && self.ducks(leg[0], leg[1]))
            .map(|leg| leg[0].distance(leg[1]))
            .sum()
    }

    /// The stroke from column `at` over at height `y` to `entry` in column
    /// `to`, where the breath lasts for it.
    fn stroke(&mut self, at: u32, from: &Column, y: f32, to: u32, entry: Vec3) -> Option<Stroke> {
        let over = [from.level(y), entry.with_y(y)];
        let way = [from.at, over[0], over[1], entry];
        let length: f32 = way.windows(2).map(|leg| leg[0].distance(leg[1])).sum();
        let ducked = self.ducked(&way);
        let held = self.under.get(&at).copied().unwrap_or(0.0) + ducked;
        let toll = if held < 0.0 { GASP_TOLL } else { UNDER_TOLL };
        (ducked == 0.0 || held <= self.breath).then_some(Stroke {
            to,
            entry,
            cost: length * STROKE_TOLL + ducked * toll,
            over,
        })
    }

    /// Notes that the best way to column `to` comes from `at` by `over`, to
    /// `entry`.
    pub fn came(&mut self, at: u32, to: u32, over: [Vec3; 2], entry: Vec3) {
        if !self.holds(to) {
            return;
        }
        let under = if self.submerged(entry) {
            let before = self.under.get(&at).copied().unwrap_or(0.0);
            let from = if self.holds(at) {
                self.column(at).at
            } else {
                over[0]
            };
            before + self.ducked(&[from, over[0], over[1], entry])
        } else {
            0.0
        };
        self.under.insert(to, under);
    }

    /// The steps of a way from `start` to `goal`, with every run of strokes
    /// among them straightened and cut into the legs a swimmer keeps to.
    pub fn straightened(&self, start: Vec3, goal: Vec3, steps: Vec<Crossing>) -> Vec<Crossing> {
        let wet = |at| self.world.in_swimmable_water(at, self.height);
        let mut way = Vec::new();
        let mut run = if matches!(steps.first(), None | Some(Crossing::Swim { .. })) && wet(start) {
            vec![start]
        } else {
            Vec::new()
        };
        let ends_wet = matches!(steps.last(), None | Some(Crossing::Swim { .. })) && wet(goal);
        for step in steps {
            if let Crossing::Swim { from, over, to } = step {
                run.extend([from, over[0], over[1], to]);
            } else {
                way.extend(self.legs(std::mem::take(&mut run)));
                way.push(step);
            }
        }
        if ends_wet {
            run.push(goal);
        }
        way.extend(self.legs(run));
        way
    }

    /// The legs of one run of strokes through `points`.
    fn legs(&self, mut points: Vec<Vec3>) -> Vec<Crossing> {
        points.dedup_by(|a, b| a.distance_squared(*b) < 1e-4);
        let probe = self.world.swim_probe(self.height);
        let Some(liquids) = &self.world.liquids else {
            return Vec::new();
        };
        let straight = |a: Vec3, b: Vec3, under: f32| {
            let side = Vec3::new(b.z - a.z, 0.0, a.x - b.x).normalize_or_zero() * ROOM;
            liquids
                .first_outside(a + probe, b + probe, Liquid::Water)
                .is_none()
                && !self.burns(a, b)
                && self.ducked(&[a, b]) <= under + 0.01
                && [Vec3::ZERO, side, -side]
                    .into_iter()
                    .all(|by| clear(&self.world, self.height, a + by, b + by))
        };
        let mut legs = Vec::new();
        let mut at = 0;
        while at + 1 < points.len() {
            // Farther and farther on, while the straight way holds and has the
            // head under no longer than the way it takes the place of.
            let (mut next, mut ahead) = (at + 1, 1);
            let mut under = self.ducked(&points[at..=next]);
            while next + ahead < points.len() {
                let farther = next + ahead;
                let longest = under + self.ducked(&points[next..=farther]);
                if straight(points[at], points[farther], longest) {
                    (next, ahead, under) = (farther, ahead * 2, longest);
                } else if ahead > 1 {
                    ahead = 1;
                } else {
                    break;
                }
            }
            let (from, to) = (points[at], points[next]);
            let shares = super::shares(from.distance(to), LONGEST);
            legs.extend(shares.windows(2).map(|share| Crossing::Ground {
                passage: Some(Passage::Swim),
                start: from.lerp(to, share[0]),
                end: from.lerp(to, share[1]),
            }));
            at = next;
        }
        legs
    }
}
