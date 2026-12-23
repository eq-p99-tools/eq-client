//! The spots the chase may be set at; a start picks one at random (Adam,
//! 12-23). Each goes in by its picture: some distance and sky, no
//! steep slope before the camera and nothing close behind the runners.
use crate::clock::{Fog, ZoneSky};

/// A piece of ground and how the camera stands before it.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Spot {
    /// The zone's short name.
    pub zone: &'static str,
    /// The ground's middle, in the renderer's frame.
    pub at: [f32; 3],
    /// The way the camera looks, as a turn about the up axis; 0 faces +Z.
    pub bearing: f32,
    /// How far down it looks, in radians.
    pub pitch: f32,
    /// The zone's sky, time type and fog, as Project 1999 sends them where
    /// that is known, or else from `EQEmu`'s zone table.
    pub sky: ZoneSky,
    /// How far the zone is drawn at most.
    pub clip: f32,
}

const fn spot(
    zone: &'static str,
    at: [f32; 3],
    (bearing, pitch): (f32, f32),
    (sky, clip): (ZoneSky, f32),
) -> Spot {
    Spot {
        zone,
        at,
        bearing,
        pitch,
        sky,
        clip,
    }
}

/// A zone's looks, in the order of the zone table: sky, time type, the fog's
/// colour, start and end, and how far it is drawn.
const fn looks(
    (sky, time_type): (u8, u8),
    color: [u8; 3],
    (near, far): (f32, f32),
    clip: f32,
) -> (ZoneSky, f32) {
    let fog = Fog { color, near, far };
    let sky = ZoneSky {
        sky,
        time_type,
        fog: [fog; 4],
    };
    (sky, clip)
}

/// The spots. A number a run names one by is its place here, from 1.
pub const SPOTS: &[Spot] = &[
    // By the path under East Commons' trees, as Adam liked it. More spots, one
    // picked at random at each start, come in the next change.
    spot(
        "ecommons",
        [-8.3, -55.3, -1619.6],
        (0.6283, 0.2),
        looks((1, 2), [200, 200, 220], (10.0, 800.0), 1400.0),
    ),
];

/// Every spot once, in an order `seed` gives.
pub fn spots(seed: u64) -> impl Iterator<Item = &'static Spot> {
    let first = usize::try_from(seed % SPOTS.len() as u64).unwrap_or(0);
    SPOTS.iter().cycle().skip(first).take(SPOTS.len())
}
