//! The chase's camera: beside the two, a little behind and above, with them
//! left of the middle, since the login form covers the window's right.
use super::{Size, height, track};
use crate::movement::CollisionWorld;
use glam::Vec3;

/// How far behind square-on to the run the camera stands, in radians.
const BEHIND: f32 = 0.35;
/// How far the camera swings round in a second at most, in radians.
const SWING: f32 = 1.0;
/// How far right of the two the camera looks, for each unit it stands off:
/// they are drawn about a fifth of a half window left of the middle in a 16:9
/// window seen 45 degrees high.
const ASIDE: f32 = 0.16;
/// The nearest and the farthest the camera stands off.
const NEAREST: f32 = 4.0;
const FARTHEST: f32 = 60.0;
/// How long something stands in the way before the camera comes in: a tree
/// it passes does not count.
const IN_THE_WAY: f32 = 0.25;
/// How long before the camera tries the other side.
const OTHER_SIDE: f32 = 1.0;
/// How long the camera stays on a side it changed to.
const STAYS: f32 = 4.0;
/// The most of the way to the creature the camera follows.
const TOWARD: f32 = 12.0;

/// How much of the way to its goal something goes in `seconds` that takes
/// about `slow` seconds to get there.
fn eased(seconds: f32, slow: f32) -> f32 {
    1.0 - (-seconds / slow).exp()
}

pub(super) struct View {
    /// What the camera follows, over the hunter's soles.
    offset: Vec3,
    /// The height of the hunter's soles as the camera follows them.
    level: f32,
    hunter: Vec3,
    /// The camera's bearing from what it follows, and its side of the run.
    bearing: f32,
    side: f32,
    /// How far off it would stand, and how far off it does.
    wanted: f32,
    off: f32,
    /// How far the ground under the camera raises it.
    raised: f32,
    blocked: f32,
    changed: f32,
}

impl View {
    pub(super) fn new(
        ground: &CollisionWorld,
        (hunter, quarry): (Vec3, Vec3),
        yaw: f32,
        size: Size,
    ) -> Self {
        let mut view = Self {
            offset: offset(hunter, quarry, size),
            level: hunter.y,
            hunter,
            bearing: 0.0,
            side: 1.0,
            wanted: stand_off(hunter, quarry, size),
            off: 0.0,
            raised: 0.0,
            blocked: 0.0,
            changed: 0.0,
        };
        // The side with the longer clear view.
        let clear = [1.0, -1.0].map(|side| {
            view.bearing = beside(yaw, side);
            view.clear(ground).unwrap_or(f32::INFINITY)
        });
        view.side = if clear[1] > clear[0] { -1.0 } else { 1.0 };
        view.bearing = beside(yaw, view.side);
        view.off = view.room(ground);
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
        self.hunter = hunter;
        self.level += (hunter.y - self.level) * eased(seconds, 0.25);
        self.offset += (offset(hunter, quarry, size) - self.offset) * eased(seconds, 0.5);
        self.wanted += (stand_off(hunter, quarry, size) - self.wanted) * eased(seconds, 0.8);
        // As the run turns about, the other side comes nearer.
        self.changed = (self.changed - seconds).max(0.0);
        let away = |side| track::between(self.bearing, beside(yaw, side)).abs();
        if self.changed == 0.0 && away(-self.side) + 0.5 < away(self.side) {
            self.side = -self.side;
            self.changed = STAYS;
        }
        let turn = track::between(self.bearing, beside(yaw, self.side)) * eased(seconds, 0.9);
        let most = SWING * seconds;
        self.bearing = track::wrapped(self.bearing + turn.clamp(-most, most));
        self.make_way(ground, yaw, seconds);
        self.raised += (self.rise(ground) - self.raised) * eased(seconds, 0.2);
    }

    /// Comes in before what stands in the way, or goes round to the other side.
    fn make_way(&mut self, ground: &CollisionWorld, yaw: f32, seconds: f32) {
        let room = self.room(ground);
        if room < self.wanted {
            self.blocked += seconds;
        } else {
            self.blocked = 0.0;
        }
        if self.blocked > OTHER_SIDE && self.changed == 0.0 {
            self.changed = STAYS;
            let bearing = self.bearing;
            self.bearing = beside(yaw, -self.side);
            if self.clear(ground).is_none() {
                self.side = -self.side;
            }
            self.bearing = bearing;
        }
        let goal = if self.blocked > IN_THE_WAY {
            room
        } else {
            self.wanted
        };
        self.off += (goal - self.off).clamp(-60.0 * seconds, 12.0 * seconds);
    }

    /// Where the camera is and what it looks at.
    pub(super) fn placed(&self) -> (Vec3, Vec3) {
        let focus = self.focus();
        let eye = focus + self.way() * self.off + Vec3::Y * self.raised;
        let right = (-self.way()).cross(Vec3::Y).normalize_or_zero();
        (eye, focus + right * ASIDE * self.off)
    }

    fn focus(&self) -> Vec3 {
        self.hunter.with_y(self.level) + self.offset
    }

    /// From what it follows to the camera.
    fn way(&self) -> Vec3 {
        (track::direction(self.bearing) + Vec3::Y * 0.27).normalize()
    }

    /// How far toward the camera something solid stands, if anything does.
    fn clear(&self, ground: &CollisionWorld) -> Option<f32> {
        ground.ray_distance(self.focus(), self.way(), self.wanted + 1.0)
    }

    /// How far off the camera can stand.
    fn room(&self, ground: &CollisionWorld) -> f32 {
        self.clear(ground)
            .map_or(self.wanted, |hit| (hit - 1.0).clamp(NEAREST, self.wanted))
    }

    /// How much higher the camera must be to clear the ground under it.
    fn rise(&self, ground: &CollisionWorld) -> f32 {
        let eye = self.focus() + self.way() * self.off;
        ground
            .ground(eye, 8.0, 2.0)
            .map_or(0.0, |floor| (floor + 2.0 - eye.y).max(0.0))
    }
}

/// The camera's bearing beside someone running along `yaw`.
fn beside(yaw: f32, side: f32) -> f32 {
    track::wrapped(yaw + side * (std::f32::consts::FRAC_PI_2 + BEHIND))
}

/// Between the two, at the height of a chest.
fn offset(hunter: Vec3, quarry: Vec3, size: Size) -> Vec3 {
    let between = (quarry - hunter) * 0.5;
    between.clamp_length_max(TOWARD) + Vec3::Y * height(size.hunter) * 0.6
}

/// How far off both fit in the window beside the form.
fn stand_off(hunter: Vec3, quarry: Vec3, size: Size) -> f32 {
    let tall = height(size.hunter).max(height(size.quarry));
    let apart = hunter.distance(quarry).min(2.0 * TOWARD);
    (4.0 * tall)
        .max((apart * 0.5 + 0.5 * tall) / 0.5)
        .clamp(18.0, FARTHEST)
}
