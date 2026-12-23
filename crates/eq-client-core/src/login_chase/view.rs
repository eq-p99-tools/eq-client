//! The chase's camera: beside the two, a little behind and above, as far off
//! as it takes to draw both in the part of the window the login form leaves
//! clear, and wherever it sees them past hills and trees.
use super::{Clear, Size, height, track};
use crate::movement::CollisionWorld;
use glam::Vec3;

/// How far behind square-on to the run the camera may stand, in radians, and
/// how high over the two, as a slope; the first of each is where it stands
/// with nothing in the way.
const BEHIND: [f32; 3] = [0.35, 0.8, -0.15];
const HIGH: [f32; 2] = [0.27, 0.6];
/// How far the camera swings round in a second at most, in radians.
const SWING: f32 = 1.0;
/// The nearest the camera comes before something in its way, the nearest it
/// stands otherwise, and the farthest.
const NEAREST: f32 = 6.0;
const CLOSE: f32 = 18.0;
const FARTHEST: f32 = 70.0;
/// How much of the window's clear part the two may fill.
const FILLED: f32 = 0.85;
/// How far off the camera tries to stand, as shares of what it wants.
const TRIED: [f32; 8] = [1.0, 0.85, 0.72, 0.6, 0.5, 0.4, 0.3, 0.2];
/// How near the camera, as a share of the way to what it follows, something
/// solid at the side of the picture is in the way: a trunk there would fill
/// much of the window.
const LOOMING: f32 = 0.4;
/// How far over the ground the camera stays, and how steeply it rises to do
/// so at most: something higher over it is no ground, but a tree or a roof.
const OVER: f32 = 2.0;
const STEEP: f32 = 0.6;
/// How far ahead along the run the camera looks for what will be in its way,
/// in seconds.
const AHEAD: f32 = 0.5;
/// With less room than this share of what it wants, for how long, before the
/// camera looks for a better place, and how much better one must be.
const CRAMPED: (f32, f32) = (0.7, 0.4);
const BETTER: f32 = 0.15;
/// How long the camera keeps to a place it changed to.
const STAYS: f32 = 3.0;
/// The most of the way to the creature the camera follows.
const TOWARD: f32 = 12.0;

/// How much of the way to its goal something goes in `seconds` that takes
/// about `slow` seconds to get there.
fn eased(seconds: f32, slow: f32) -> f32 {
    1.0 - (-seconds / slow).exp()
}

/// Where the camera stands round the two.
#[derive(Clone, Copy, Debug, PartialEq)]
struct Place {
    /// Its side of the run.
    side: f32,
    behind: f32,
    high: f32,
}

impl Place {
    const FIRST: Self = Self {
        side: 1.0,
        behind: BEHIND[0],
        high: HIGH[0],
    };

    /// Every place, those liked best first.
    fn all() -> impl Iterator<Item = Self> {
        HIGH.into_iter().flat_map(|high| {
            BEHIND
                .into_iter()
                .flat_map(move |behind| [1.0, -1.0].map(|side| Self { side, behind, high }))
        })
    }

    /// The camera's bearing beside someone running along `yaw`.
    fn bearing(self, yaw: f32) -> f32 {
        track::wrapped(yaw + self.side * (std::f32::consts::FRAC_PI_2 + self.behind))
    }
}

pub(super) struct View {
    /// What the camera follows, over the hunter's soles.
    offset: Vec3,
    /// The height of the hunter's soles as the camera follows them.
    level: f32,
    hunter: Vec3,
    /// How the hunter moves in a second.
    pace: Vec3,
    place: Place,
    /// The camera's bearing from what it follows, and how high it stands.
    bearing: f32,
    high: f32,
    /// How far off it would stand, and how far off it does.
    wanted: f32,
    off: f32,
    /// How far the ground under the camera raises it.
    raised: f32,
    cramped: f32,
    changed: f32,
    clear: Clear,
    /// The two's middles from what the camera follows.
    seen: [Vec3; 2],
}

impl View {
    pub(super) fn new(
        ground: &CollisionWorld,
        (hunter, quarry): (Vec3, Vec3),
        yaw: f32,
        size: Size,
        clear: Clear,
    ) -> Self {
        let offset = offset(hunter, quarry, size);
        let mut view = Self {
            offset,
            level: hunter.y,
            hunter,
            pace: Vec3::ZERO,
            place: Place::FIRST,
            bearing: 0.0,
            high: HIGH[0],
            wanted: CLOSE,
            off: 0.0,
            raised: 0.0,
            cramped: 0.0,
            changed: 0.0,
            clear,
            seen: middles(hunter, quarry, size).map(|middle| middle - hunter - offset),
        };
        view.place = view.best(ground, yaw, (hunter, quarry), size).0;
        (view.bearing, view.high) = (view.place.bearing(yaw), view.place.high);
        view.wanted = view.stand_off(view.way(), (hunter, quarry), size);
        view.off = view.room(ground, view.focus(), view.way(), view.wanted);
        view.raised = view.rise(ground);
        view
    }

    /// Follows the two over a moment.
    pub(super) fn follow(
        &mut self,
        ground: &CollisionWorld,
        (hunter, quarry): (Vec3, Vec3),
        yaw: f32,
        size: Size,
        seconds: f32,
    ) {
        let pace = (hunter - self.hunter) / seconds.max(0.001);
        self.pace += (pace.clamp_length_max(40.0) - self.pace) * eased(seconds, 0.2);
        self.hunter = hunter;
        self.level += (hunter.y - self.level) * eased(seconds, 0.25);
        self.offset += (offset(hunter, quarry, size) - self.offset) * eased(seconds, 0.5);
        let focus = self.focus();
        self.seen = middles(hunter, quarry, size).map(|middle| middle - focus);
        self.turn(ground, (hunter, quarry), yaw, size, seconds);
        // Backs off sooner than it comes in, so neither is lost at an edge.
        let wanted = self.stand_off(self.way(), (hunter, quarry), size);
        let slow = if wanted > self.wanted { 0.3 } else { 0.8 };
        self.wanted += (wanted - self.wanted) * eased(seconds, slow);
        // Comes in for what is in the way now or soon will be.
        let way = self.way();
        let room = [focus, focus + self.pace * AHEAD]
            .map(|focus| self.room(ground, focus, way, self.wanted));
        let room = room[0].min(room[1]);
        if room < self.wanted * CRAMPED.0 {
            self.cramped += seconds;
        } else {
            self.cramped = 0.0;
        }
        self.off += (room - self.off).clamp(-60.0 * seconds, 12.0 * seconds);
        let raised = self.rise(ground);
        self.raised = raised.max(self.raised + (raised - self.raised) * eased(seconds, 0.4));
    }

    /// Swings round to its place beside the run, and picks another where this
    /// one has had too little room for a while, or as the run turns about.
    fn turn(
        &mut self,
        ground: &CollisionWorld,
        two: (Vec3, Vec3),
        yaw: f32,
        size: Size,
        seconds: f32,
    ) {
        self.changed = (self.changed - seconds).max(0.0);
        if self.changed == 0.0 {
            let away = |place: Place| track::between(self.bearing, place.bearing(yaw)).abs();
            let other = Place {
                side: -self.place.side,
                ..self.place
            };
            if self.cramped > CRAMPED.1 {
                let (place, share) = self.best(ground, yaw, two, size);
                if share > self.off / self.wanted + BETTER {
                    self.place = place;
                }
                self.changed = STAYS;
                self.cramped = 0.0;
            } else if away(other) + 0.5 < away(self.place) {
                self.place = other;
                self.changed = STAYS;
            }
        }
        let turn = track::between(self.bearing, self.place.bearing(yaw)) * eased(seconds, 0.9);
        let most = SWING * seconds;
        self.bearing = track::wrapped(self.bearing + turn.clamp(-most, most));
        self.high += (self.place.high - self.high) * eased(seconds, 0.9);
    }

    /// The place with the most room, as a share of what it needs there, and
    /// that share; places alike in room go in order of liking.
    fn best(
        &self,
        ground: &CollisionWorld,
        yaw: f32,
        two: (Vec3, Vec3),
        size: Size,
    ) -> (Place, f32) {
        let mut best = (self.place, f32::NEG_INFINITY);
        for place in Place::all() {
            let way = way(place.bearing(yaw), place.high);
            let wanted = self.stand_off(way, two, size);
            let share = self.room(ground, self.focus(), way, wanted) / wanted;
            if share > best.1 + 0.05 {
                best = (place, share);
            }
        }
        best
    }

    /// Where the camera is and what it looks at.
    pub(super) fn placed(&self) -> (Vec3, Vec3) {
        let (focus, way) = (self.focus(), self.way());
        let eye = focus + way * self.off + Vec3::Y * self.raised;
        // What it follows is drawn in the middle of the clear part.
        let aside = self.clear.middle() * self.off;
        (eye, focus - right(way) * aside)
    }

    fn focus(&self) -> Vec3 {
        self.hunter.with_y(self.level) + self.offset
    }

    /// From what it follows to the camera.
    fn way(&self) -> Vec3 {
        way(self.bearing, self.high)
    }

    /// How far off both are drawn whole within the clear part, from this way.
    fn stand_off(&self, way: Vec3, (hunter, quarry): (Vec3, Vec3), size: Size) -> f32 {
        let focus = hunter + offset(hunter, quarry, size);
        let right = right(way);
        let up = right.cross(-way);
        let tall = [height(size.hunter), height(size.quarry)];
        let near = [hunter, followed(hunter, quarry)];
        let needed = near.into_iter().zip(tall).flat_map(|(feet, tall)| {
            [feet, feet + Vec3::Y * tall].map(|point| {
                let from = point - focus;
                // A body reaches about this far to either side of its middle.
                let across = (from.dot(right).abs() + 0.4 * tall) / self.clear.half();
                let high = from.dot(up).abs() / self.clear.up;
                from.dot(way) + across.max(high) / FILLED
            })
        });
        needed
            .fold(4.0 * tall[0].max(tall[1]), f32::max)
            .clamp(CLOSE, FARTHEST)
    }

    /// How far off, up to `wanted`, the camera sees the two from this way.
    fn room(&self, ground: &CollisionWorld, focus: Vec3, way: Vec3, wanted: f32) -> f32 {
        TRIED
            .into_iter()
            .map(|share| (wanted * share).max(NEAREST))
            .find(|off| self.sees(ground, focus, way, *off))
            .unwrap_or(NEAREST)
    }

    /// Whether nothing solid stands between a camera there and the two, nor
    /// looms at a side of its picture.
    fn sees(&self, ground: &CollisionWorld, focus: Vec3, way: Vec3, off: f32) -> bool {
        let eye = focus + way * off;
        let Some(raised) = raise(ground, eye, off) else {
            return false;
        };
        let eye = eye + Vec3::Y * raised;
        // Nothing from the camera to `share` of the way to a point.
        let open = |point: Vec3, share: f32| {
            let along = (point - eye) * share;
            let Some(toward) = along.try_normalize() else {
                return true;
            };
            ground.ray_distance(eye, toward, along.length()).is_none()
        };
        let side = right(way) * self.clear.half() * FILLED * off;
        // Before what stands right beside one of the two no camera could come.
        open(focus, 1.0)
            && self.seen.iter().all(|middle| open(focus + *middle, 0.9))
            && open(focus + side, LOOMING)
            && open(focus - side, LOOMING)
    }

    /// How much higher the camera must be to clear the ground under it.
    fn rise(&self, ground: &CollisionWorld) -> f32 {
        let eye = self.focus() + self.way() * self.off;
        raise(ground, eye, self.off).unwrap_or(0.0)
    }
}

/// How much higher a camera this far off must be to clear the ground under it;
/// None where that is too much.
fn raise(ground: &CollisionWorld, eye: Vec3, off: f32) -> Option<f32> {
    let most = STEEP * off;
    // The ground is looked for a little higher, to tell a hill the camera
    // would still be inside.
    let floor = ground.ground(eye, most + 20.0, OVER);
    let raised = floor.map_or(0.0, |floor| (floor + OVER - eye.y).max(0.0));
    (raised <= most).then_some(raised)
}

/// From what a camera follows to the camera.
fn way(bearing: f32, high: f32) -> Vec3 {
    (track::direction(bearing) + Vec3::Y * high).normalize()
}

/// The right of a picture seen from this way.
fn right(way: Vec3) -> Vec3 {
    (-way).cross(Vec3::Y).normalize_or_zero()
}

/// Between the two, at the height of a chest.
fn offset(hunter: Vec3, quarry: Vec3, size: Size) -> Vec3 {
    (followed(hunter, quarry) - hunter) * 0.5 + Vec3::Y * height(size.hunter) * 0.6
}

/// Where the creature is, or as far toward it as the camera follows.
fn followed(hunter: Vec3, quarry: Vec3) -> Vec3 {
    hunter + (quarry - hunter).clamp_length_max(2.0 * TOWARD)
}

/// The middle of each body, the creature's as far as the camera follows it.
fn middles(hunter: Vec3, quarry: Vec3, size: Size) -> [Vec3; 2] {
    [
        hunter + Vec3::Y * height(size.hunter) * 0.5,
        followed(hunter, quarry) + Vec3::Y * height(size.quarry) * 0.5,
    ]
}
