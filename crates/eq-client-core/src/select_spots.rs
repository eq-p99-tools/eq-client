//! Where a character stands at character select: a spot picked ahead of time
//! for each zone (Adam's choice, 10-19), kept in `data/select-spots.txt`,
//! and the rule that proposes one from a zone's shape. The spots are this
//! client's own data, never a server's or a database's; the file's header
//! says the frame its numbers are in.
use crate::WorldPosition;
use crate::movement::CollisionWorld;
use glam::Vec3;
use std::collections::HashMap;
use std::sync::LazyLock;

mod document;
pub use document::rewrite_proposals;

/// The spots file, as built into the client.
pub const BUILT_IN: &str = include_str!("../data/select-spots.txt");

/// The camera's distance from the character where a spot names none it can
/// use, in world units.
pub const DISTANCE: f32 = 25.0;

/// The nearest distance the selection preview permits its camera.
pub const MIN_DISTANCE: f32 = 20.0;

/// How far the camera looks down at the character where a spot names
/// nothing else, in degrees.
pub const PITCH: f32 = 10.0;

/// One zone's spot.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Spot {
    /// Where the character stands, as `/loc` prints it: the server's y, x
    /// and z. The character stands on the first floor at or below z + 5,
    /// unless the spot is [`Spot::afloat`].
    pub loc: [f32; 3],
    /// The way the character faces, in the server's 0-512 units.
    pub heading: f32,
    /// The camera's distance from the character, in world units.
    pub distance: f32,
    /// How far the camera looks down at the character, in degrees.
    pub pitch: f32,
    /// Whether a render of the spot has been looked at; false while it is
    /// the spot tool's untouched proposal.
    pub reviewed: bool,
    /// Whether the character stays at the spot's own height, feet at z,
    /// rather than standing on a floor: a spot picked by hand in open water,
    /// the row's word `afloat` (Adam, 2026-11-23, Kedge Keep). The character
    /// stands there for now; swimming there is still to do.
    pub afloat: bool,
}

impl Spot {
    /// The spot as a server position: the character's feet at the spot's
    /// height, facing its heading.
    #[must_use]
    pub const fn position(&self) -> WorldPosition {
        let [y, x, z] = self.loc;
        WorldPosition {
            x,
            y,
            z,
            heading: self.heading,
        }
    }

    /// The spot as a line of the spots file.
    #[must_use]
    pub fn line(&self, zone: &str) -> String {
        let [y, x, z] = self.loc;
        format!(
            "{zone:<12} {y:>9.2} {x:>9.2} {z:>9.2} {:>8.1} {:>9.1} {:>6.1}  {}{}",
            self.heading,
            self.distance,
            self.pitch,
            if self.reviewed {
                "reviewed"
            } else {
                "unreviewed"
            },
            if self.afloat { " afloat" } else { "" }
        )
    }
}

/// The spots, by zone short name.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Spots {
    spots: HashMap<String, Spot>,
    /// Why a row the reachability check flags is kept as it is, by zone:
    /// a row's comment that starts `kept:`.
    kept: HashMap<String, String>,
}

impl Spots {
    /// The spots built into the client.
    ///
    /// # Panics
    /// Never in a build whose tests pass: they read the built-in file.
    #[must_use]
    pub fn built_in() -> &'static Self {
        static SPOTS: LazyLock<Spots> =
            LazyLock::new(|| Spots::parse(BUILT_IN).expect("the built-in spots file reads"));
        &SPOTS
    }

    /// Reads a spots file: one zone a line, `#` starting a comment. A row's
    /// comment that starts `kept:` gives the reason the row stays although
    /// the reachability check flags it.
    ///
    /// # Errors
    /// Names the first line that isn't a short name, six numbers, a state
    /// and an optional `afloat`, that lists a zone a second time, or that is
    /// kept without a reason.
    pub fn parse(text: &str) -> Result<Self, String> {
        let mut spots = HashMap::new();
        let mut kept = HashMap::new();
        for (index, line) in text.lines().enumerate() {
            let number = index + 1;
            let (data, comment) = line.split_once('#').unwrap_or((line, ""));
            let mut words: Vec<&str> = data.split_whitespace().collect();
            let afloat = words.len() > 1 && words.last() == Some(&"afloat");
            if afloat {
                words.pop();
            }
            let [zone, numbers @ .., state] = &words[..] else {
                continue;
            };
            let numbers: Vec<f32> = numbers
                .iter()
                .map(|word| word.parse::<f32>().ok().filter(|value| value.is_finite()))
                .collect::<Option<_>>()
                .ok_or_else(|| format!("line {number}: a value isn't a number"))?;
            let [y, x, z, heading, distance, pitch] = numbers[..] else {
                return Err(format!("line {number}: six numbers are needed"));
            };
            let reviewed = match *state {
                "reviewed" => true,
                "unreviewed" => false,
                _ => {
                    return Err(format!(
                        "line {number}: the state is reviewed or unreviewed"
                    ));
                }
            };
            let spot = Spot {
                loc: [y, x, z],
                heading,
                distance,
                pitch,
                reviewed,
                afloat,
            };
            let zone = zone.to_ascii_lowercase();
            if let Some(reason) = comment.trim().strip_prefix("kept:") {
                let reason = reason.trim();
                if reason.is_empty() {
                    return Err(format!("line {number}: kept needs a reason"));
                }
                kept.insert(zone.clone(), reason.to_owned());
            }
            if spots.insert(zone.clone(), spot).is_some() {
                return Err(format!("line {number}: {zone} is listed twice"));
            }
        }
        Ok(Self { spots, kept })
    }

    /// The spot for a zone, by its short name.
    #[must_use]
    pub fn get(&self, zone: &str) -> Option<&Spot> {
        self.spots.get(&zone.to_ascii_lowercase())
    }

    /// Why a zone's row is kept although the reachability check flags it,
    /// when its row says so.
    #[must_use]
    pub fn kept(&self, zone: &str) -> Option<&str> {
        self.kept
            .get(&zone.to_ascii_lowercase())
            .map(String::as_str)
    }

    /// Every zone listed, with its spot.
    pub fn iter(&self) -> impl Iterator<Item = (&str, &Spot)> {
        self.spots.iter().map(|(zone, spot)| (zone.as_str(), spot))
    }
}

/// How far below a spot's height its floor may be found, so a spot picked
/// by hand at a character's `/loc` stands on the floor under it.
pub const ABOVE_FLOOR: f32 = 5.0;

/// Directions the proposal looks along, around the compass.
const DIRECTIONS: usize = 16;

/// How far the proposal looks, in world units.
const VIEW: f32 = 300.0;

/// The headroom a floor needs, in world units: the tallest classic models
/// stand about this high.
const HEADROOM: f32 = 12.0;

/// The eye height the proposal looks from, above the floor.
const EYE: f32 = 5.0;

/// A floor the proposal weighs, in the renderer's frame.
#[derive(Clone, Copy, Debug)]
struct Floor {
    feet: Vec3,
    /// Whether something stands over it within the view.
    covered: bool,
}

/// Proposes a spot in a zone from its shape alone: the most open flat floor
/// near the middle of the zone's floors, with room for the camera in front
/// of the character and the longest view behind them; between views equally
/// long, the character faces away from the middle, so the camera in front
/// looks back across the zone. In a zone where at least
/// half the floors are covered (a dungeon) only covered floors count, so the outside
/// of its shell is never chosen; elsewhere only open ones. `bounds` is the
/// zone's in the renderer's frame. `surfaces` contains the drawn terrain
/// used to stand the preview, independently of `world`'s solid boundaries
/// and objects. A collision-only shell must never nominate a floor that
/// the preview then drops through onto a different, possibly wet, surface.
/// `floor_surfaces` contains only upward-authored drawn faces: a downward
/// ceiling cannot nominate a spot even though the collision ray hits it.
/// `wet` says whether a point is in water or lava. The standing floor,
/// camera orbit and some visible background must be dry. `reachable` says
/// whether a player can walk to a floor (feet in the renderer's frame), so
/// a cliff top or a wall top with the longest views is never chosen; only
/// floors it takes are weighed. None when no floor qualifies. A proposal
/// remains unreviewed until visually inspected.
#[must_use]
pub fn propose(
    world: &CollisionWorld,
    surfaces: &CollisionWorld,
    floor_surfaces: &CollisionWorld,
    (min, max): (Vec3, Vec3),
    wet: impl Fn(Vec3) -> bool,
    reachable: impl Fn(Vec3) -> bool,
) -> Option<Spot> {
    let floors: Vec<Floor> = floors(world, surfaces, floor_surfaces, (min, max), &wet)
        .into_iter()
        .filter(|floor| reachable(floor.feet))
        .collect();
    let covered = floors.iter().filter(|floor| floor.covered).count();
    // A dungeon's shell gives each column one open floor on top of at least
    // one covered floor inside, so covered floors at least match open ones.
    let indoor = covered * 2 >= floors.len();
    let floors: Vec<Floor> = floors
        .into_iter()
        .filter(|floor| floor.covered == indoor)
        .collect();
    if floors.is_empty() {
        return None;
    }
    #[allow(clippy::cast_precision_loss)] // A grid's count of floors is small.
    let middle = floors.iter().map(|floor| floor.feet).sum::<Vec3>() / floors.len() as f32;
    let reach = (max - min).length().max(1.0);
    floors
        .iter()
        .filter(|floor| flat(world, surfaces, floor_surfaces, floor.feet, &wet))
        .filter_map(|floor| {
            let views = views(world, floor.feet);
            #[allow(clippy::cast_precision_loss)] // Sixteen directions.
            let open = views.iter().sum::<f32>() / DIRECTIONS as f32;
            let outward = (floor.feet - middle).with_y(0.0).normalize_or_zero();
            let (front, room) = facing(&views, outward, |front, distance| {
                dry_orbit(surfaces, floor.feet, distance, &wet)
                    && dry_background(surfaces, floor.feet, front, &views, &wet)
            })?;
            let away = floor.feet.distance(middle) / reach;
            Some((open * (1.0 - away), floor.feet, front, room))
        })
        .max_by(|a, b| a.0.total_cmp(&b.0))
        .map(|(_, feet, front, room)| {
            let direction = direction(front);
            let world_feet = eq_client_axes::to_world(feet);
            Spot {
                loc: [world_feet.y, world_feet.x, world_feet.z],
                heading: eq_client_axes::world_heading(direction.x.atan2(direction.z)),
                distance: camera_distance(room),
                pitch: PITCH,
                reviewed: false,
                afloat: false,
            }
        })
}

/// The floors under a grid over the zone: every upward surface in each
/// column with headroom over it, out of the water.
fn floors(
    world: &CollisionWorld,
    surfaces: &CollisionWorld,
    floor_surfaces: &CollisionWorld,
    (min, max): (Vec3, Vec3),
    wet: &impl Fn(Vec3) -> bool,
) -> Vec<Floor> {
    const CELLS: f32 = 48.0;
    const LAYERS: usize = 8;
    let step = ((max.x - min.x).max(max.z - min.z) / CELLS).max(8.0);
    let mut floors = Vec::new();
    let mut x = min.x + step * 0.5;
    while x < max.x {
        let mut z = min.z + step * 0.5;
        while z < max.z {
            let mut top = max.y + 1.0;
            for _ in 0..LAYERS {
                let origin = Vec3::new(x, top, z);
                let Some(hit) = floor_surfaces.ray_distance(origin, Vec3::NEG_Y, top - min.y + 1.0)
                else {
                    break;
                };
                let point = origin - Vec3::Y * hit;
                top = point.y - 0.05;
                // Resolve exactly the first drawn surface the preview picks
                // below authored z+5, including a nearby upper layer.
                let Some(floor) = surfaces.ground(point, ABOVE_FLOOR, ABOVE_FLOOR) else {
                    continue;
                };
                if (floor - point.y).abs() > 0.1 {
                    continue;
                }
                let feet = Vec3::new(x, floor, z);
                let lifted = feet + Vec3::Y * 0.5;
                let over = world.ray_distance(lifted, Vec3::Y, VIEW);
                if over.is_some_and(|over| over < HEADROOM) || !dry_floor(feet, wet) {
                    continue;
                }
                floors.push(Floor {
                    feet,
                    // Hidden collision ceilings constrain headroom, but do
                    // not make the outside of a dungeon's drawn roof inside.
                    covered: surfaces.ray_distance(lifted, Vec3::Y, VIEW).is_some(),
                });
            }
            z += step;
        }
        x += step;
    }
    floors
}

/// Whether the floor around the feet is level enough to stand a character
/// and nothing stands in its body.
fn flat(
    world: &CollisionWorld,
    surfaces: &CollisionWorld,
    floor_surfaces: &CollisionWorld,
    feet: Vec3,
    wet: &impl Fn(Vec3) -> bool,
) -> bool {
    const AROUND: f32 = 4.0;
    const STEP: f32 = 1.5;
    (0..8).all(|index| {
        #[allow(clippy::cast_precision_loss)] // Eight directions.
        let angle = index as f32 * std::f32::consts::TAU / 8.0;
        let point = feet + Vec3::new(angle.sin(), 0.0, angle.cos()) * AROUND;
        surfaces.ground(point, STEP, STEP).is_some_and(|height| {
            dry_floor(point.with_y(height), wet)
                && floor_surfaces
                    .ground(point.with_y(height), 0.1, 0.1)
                    .is_some()
                && world.ground(point.with_y(height), 0.1, 0.1).is_some()
        })
    }) && world
        .clearance(feet, HEADROOM, 1.0)
        .is_none_or(|gap| gap > 0.5)
}

/// How far the view runs clear from eye height in each direction.
fn views(world: &CollisionWorld, feet: Vec3) -> [f32; DIRECTIONS] {
    let eye = feet + Vec3::Y * EYE;
    std::array::from_fn(|index| {
        world
            .ray_distance(eye, direction(index), VIEW)
            .unwrap_or(VIEW)
    })
}

/// The way the character faces and the room in front for the camera: the
/// direction whose opposite view is longest, among those with room for the
/// camera in front, and between views equally long (in the open every view
/// reaches its limit) the one nearest `outward`, away from the zone's middle.
fn facing(
    views: &[f32; DIRECTIONS],
    outward: Vec3,
    suitable: impl Fn(usize, f32) -> bool,
) -> Option<(usize, f32)> {
    let behind = |front: usize| views[(front + DIRECTIONS / 2) % DIRECTIONS];
    (0..DIRECTIONS)
        .filter(|front| views[*front] >= MIN_DISTANCE + 2.0)
        .filter(|front| suitable(*front, camera_distance(views[*front])))
        .max_by(|a, b| {
            behind(*a).total_cmp(&behind(*b)).then_with(|| {
                direction(*a)
                    .dot(outward)
                    .total_cmp(&direction(*b).dot(outward))
            })
        })
        .map(|front| (front, views[front]))
}

fn camera_distance(room: f32) -> f32 {
    DISTANCE.min(room - 2.0)
}

/// A liquid's top can be a dry BSP boundary, or lie just below the floor
/// point. Testing only feet+1 misses that surface. A small margin on both
/// sides also avoids relying on an exact split-plane classification.
fn dry_floor(feet: Vec3, wet: &impl Fn(Vec3) -> bool) -> bool {
    [-1.0, -0.1, 0.0, 0.1, 1.0]
        .into_iter()
        .all(|rise| !wet(feet + Vec3::Y * rise))
}

/// The camera starts in front and then orbits: every sampled camera point
/// and the first visible floor below it must be dry. Looking down from dry
/// air above a harbour is not a dry camera placement.
fn dry_orbit(
    surfaces: &CollisionWorld,
    feet: Vec3,
    distance: f32,
    wet: &impl Fn(Vec3) -> bool,
) -> bool {
    let pitch = PITCH.to_radians();
    (0..DIRECTIONS).all(|index| {
        let camera = feet
            + direction(index) * (distance * pitch.cos())
            + Vec3::Y * (EYE + distance * pitch.sin());
        !wet(camera)
            && surfaces
                .ground(camera, 0.0, VIEW)
                .is_some_and(|floor| dry_floor(camera.with_y(floor), wet))
    })
}

/// At least one of three background rays must have visible dry ground
/// beyond the character. An unobstructed horizontal ray over nothing but
/// water is not a useful long view for character selection.
fn dry_background(
    surfaces: &CollisionWorld,
    feet: Vec3,
    front: usize,
    views: &[f32; DIRECTIONS],
    wet: &impl Fn(Vec3) -> bool,
) -> bool {
    let behind = (front + DIRECTIONS / 2) % DIRECTIONS;
    [
        (behind + DIRECTIONS - 1) % DIRECTIONS,
        behind,
        (behind + 1) % DIRECTIONS,
    ]
    .into_iter()
    .any(|index| {
        [0.25, 0.5, 0.75].into_iter().any(|share| {
            let sample = feet + direction(index) * (views[index] * share);
            surfaces
                .ground(sample, EYE, VIEW)
                .is_some_and(|floor| dry_floor(sample.with_y(floor), wet))
        })
    })
}

/// One of the compass directions, in the renderer's frame.
fn direction(index: usize) -> Vec3 {
    #[allow(clippy::cast_precision_loss)] // Sixteen directions.
    let angle = index as f32 * std::f32::consts::TAU / DIRECTIONS as f32;
    Vec3::new(angle.sin(), 0.0, angle.cos())
}

#[cfg(test)]
mod tests;
