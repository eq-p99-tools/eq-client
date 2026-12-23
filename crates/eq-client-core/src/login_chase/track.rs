//! The track the creature lays and both run on: a point a unit, each on a
//! floor that can be walked to from the one before.
use super::cast::Dice;
use crate::movement::CollisionWorld;
use glam::Vec3;
use std::collections::VecDeque;
use std::f32::consts::{PI, TAU};

/// The most the floor may rise or fall over one unit: a stair.
const STAIR: f32 = 2.5;
/// How far a look along a way goes, and in what strides.
const LOOK: f32 = 36.0;
const STRIDE: f32 = 4.0;
/// How far the track runs between looks.
const LOOK_EVERY: u32 = 5;
/// The tightest the track bends where nothing forces it, in radians a unit.
const BEND: f32 = 1.0 / 14.0;
/// How far from where it started a track turns back.
const HOME: f32 = 160.0;
/// Half as wide as the way must be clear.
const SHOULDER: f32 = 1.5;
/// The heights over the ground the way must be clear at.
const KNEE: f32 = 2.2;
const CHEST: f32 = 3.2;
/// How much of the track stays behind the hunter, for smoothing.
const BEHIND: usize = 8;

/// The way `yaw` faces.
pub(super) fn direction(yaw: f32) -> Vec3 {
    Vec3::new(yaw.sin(), 0.0, yaw.cos())
}

/// The yaw that faces `to` from `from`; None where they stand together.
pub(super) fn toward(from: Vec3, to: Vec3) -> Option<f32> {
    let way = (to - from).with_y(0.0);
    (way.length_squared() > 0.01).then(|| way.x.atan2(way.z))
}

/// An angle as its equal within half a turn of zero.
pub(super) fn wrapped(angle: f32) -> f32 {
    (angle + PI).rem_euclid(TAU) - PI
}

/// The shorter turn from one yaw to another.
pub(super) fn between(from: f32, to: f32) -> f32 {
    wrapped(to - from)
}

/// The floor one stride or stair on from `from`, if it can be walked to: no
/// wall, no water, nothing too steep.
fn walk(ground: &CollisionWorld, from: Vec3, to: Vec3, steep: f32) -> Option<Vec3> {
    let to = to.with_y(ground.ground(to.with_y(from.y), steep, steep)?);
    if ground.liquid_at(to + Vec3::Y * 0.5).is_some() || ground.liquid_at(to).is_some() {
        return None;
    }
    let way = to - from;
    let length = way.length();
    let along = way.try_normalize()?;
    let side = along.cross(Vec3::Y).normalize_or_zero() * SHOULDER;
    let clear = |offset: Vec3| ground.ray_distance(from + offset, along, length).is_none();
    (clear(Vec3::Y * KNEE) && clear(Vec3::Y * CHEST + side) && clear(Vec3::Y * CHEST - side))
        .then_some(to)
}

/// How far the way is clear from `from`, up to [`LOOK`].
fn look(ground: &CollisionWorld, from: Vec3, yaw: f32) -> f32 {
    let stride = direction(yaw) * STRIDE;
    let mut at = from;
    let mut clear = 0.0;
    while clear < LOOK {
        let Some(next) = walk(ground, at, at + stride, STRIDE) else {
            break;
        };
        at = next;
        clear += STRIDE;
    }
    clear
}

pub(super) struct Track {
    points: VecDeque<Vec3>,
    /// Where the last point heads, and the way picked from there.
    yaw: f32,
    wanted: f32,
    /// Points since the last look.
    since_look: u32,
    home: Vec3,
    dice: Dice,
}

impl Track {
    /// A track `room` long from the floor at `start`; None where nothing that
    /// long can be laid, or most ways are shut.
    pub(super) fn new(ground: &CollisionWorld, start: Vec3, seed: u64, room: f32) -> Option<Self> {
        if !start.is_finite() {
            return None;
        }
        let start = start.with_y(ground.ground(start, STAIR, STAIR)?);
        if ground.liquid_at(start + Vec3::Y * 0.5).is_some() {
            return None;
        }
        let mut dice = Dice::new(seed);
        let first = dice.swing() * PI;
        #[allow(clippy::cast_precision_loss, reason = "sixteen ways")]
        let ways = (0..16).map(|way| wrapped(first + way as f32 * TAU / 16.0));
        let open: Vec<f32> = ways
            .filter(|yaw| look(ground, start, *yaw) >= LOOK)
            .collect();
        if open.len() < 6 {
            return None;
        }
        open.into_iter().take(3).find_map(|yaw| {
            let mut track = Self {
                points: VecDeque::from([start]),
                yaw,
                wanted: yaw,
                since_look: 0,
                home: start,
                dice,
            };
            (track.extend(ground, room) >= room).then_some(track)
        })
    }

    /// How far the track goes, from its first point.
    pub(super) fn end(&self) -> f32 {
        #[allow(clippy::cast_precision_loss, reason = "a short track")]
        let end = (self.points.len() - 1) as f32;
        end
    }

    /// Lays the track on to `wanted` along it, or as far as it can go, and
    /// says how far that is.
    pub(super) fn extend(&mut self, ground: &CollisionWorld, wanted: f32) -> f32 {
        while self.end() < wanted {
            if !self.lay(ground) {
                break;
            }
        }
        self.end()
    }

    /// Lays one more point; false where no way leads on.
    fn lay(&mut self, ground: &CollisionWorld) -> bool {
        let last = *self.points.back().expect("a track has a first point");
        if self.since_look == 0 {
            self.pick(ground, last);
        }
        self.since_look = (self.since_look + 1) % LOOK_EVERY;
        self.yaw = wrapped(self.yaw + between(self.yaw, self.wanted).clamp(-BEND, BEND));
        let next = walk(ground, last, last + direction(self.yaw), STAIR).or_else(|| {
            // Shut in: turn on the spot to the clearest way.
            self.yaw = self.clearest(ground, last)?;
            self.wanted = self.yaw;
            self.since_look = 1;
            walk(ground, last, last + direction(self.yaw), STAIR)
        });
        if let Some(next) = next {
            self.points.push_back(next);
        } else {
            self.since_look = 0;
        }
        next.is_some()
    }

    /// Picks the way on: a slow wander, or back toward home from far away, and
    /// round whatever is ahead.
    fn pick(&mut self, ground: &CollisionWorld, from: Vec3) {
        let away = from.with_y(0.0).distance(self.home.with_y(0.0));
        let wander = self.dice.swing() * 0.3;
        let turn = match toward(from, self.home) {
            Some(home) if away > HOME => between(self.yaw, home).clamp(-0.6, 0.6),
            _ => wander,
        };
        let mut best = (f32::NEG_INFINITY, self.yaw);
        for aside in [0.0, 0.35, 0.7, 1.1, 1.6, 2.2] {
            for sign in [1.0_f32, -1.0] {
                // The side the turn already leans to comes first.
                let turned = turn + aside * sign * if turn < 0.0 { -1.0 } else { 1.0 };
                let yaw = wrapped(self.yaw + turned);
                let clear = look(ground, from, yaw);
                if clear >= LOOK {
                    self.wanted = yaw;
                    return;
                }
                let worth = clear - 6.0 * turned.abs();
                if worth > best.0 {
                    best = (worth, yaw);
                }
                if aside == 0.0 {
                    break;
                }
            }
        }
        self.wanted = best.1;
    }

    /// The way that is clear the farthest, if one leads anywhere.
    fn clearest(&self, ground: &CollisionWorld, from: Vec3) -> Option<f32> {
        (0..16_u8)
            .map(|way| wrapped(self.yaw + f32::from(way) * TAU / 16.0))
            .map(|yaw| (look(ground, from, yaw), yaw))
            .filter(|(clear, _)| *clear >= STRIDE)
            .max_by(|a, b| a.0.total_cmp(&b.0))
            .map(|(_, yaw)| yaw)
    }

    /// Drops the track beyond `at`, to lay it on some other way.
    pub(super) fn cut(&mut self, at: f32) {
        let kept = index(at) + 2;
        self.points.truncate(kept.max(1));
        self.since_look = 0;
    }

    /// Drops what lies well behind `at`, and says how much that was.
    pub(super) fn forget(&mut self, at: f32) -> f32 {
        let passed = index(at).saturating_sub(BEHIND);
        self.points.drain(..passed);
        #[allow(clippy::cast_precision_loss, reason = "a short track")]
        let passed = passed as f32;
        passed
    }

    fn point(&self, at: f32) -> Vec3 {
        let at = at.clamp(0.0, self.end());
        let before = index(at);
        let from = self.points[before];
        let to = self.points.get(before + 1).copied().unwrap_or(from);
        from.lerp(to, at.fract())
    }

    /// Where soles are at `at`: the track with its corners and stairs worn
    /// smooth.
    pub(super) fn feet(&self, at: f32) -> Vec3 {
        let mean = |offsets: &[f32]| {
            #[allow(clippy::cast_precision_loss, reason = "a few points")]
            let count = offsets.len() as f32;
            offsets
                .iter()
                .map(|offset| self.point(at + offset))
                .sum::<Vec3>()
                / count
        };
        let across = mean(&[-1.0, 0.0, 1.0]);
        across.with_y(mean(&[-3.0, -2.0, -1.0, 0.0, 1.0, 2.0, 3.0]).y)
    }

    /// The way the track runs at `at`.
    pub(super) fn yaw(&self, at: f32) -> Option<f32> {
        toward(self.point(at - 2.0), self.point(at + 2.0))
    }
}

/// The point at or before `at`.
fn index(at: f32) -> usize {
    #[allow(
        clippy::cast_possible_truncation,
        clippy::cast_sign_loss,
        reason = "a short track, measured from its first point"
    )]
    let index = at.max(0.0) as usize;
    index
}
