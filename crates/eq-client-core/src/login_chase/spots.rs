//! The spots the chase may be set at, one picked at random at each start
//! (Adam, 12-23). Each was picked by its picture: some distance and sky, no
//! steep slope before the camera and nothing close behind the runners.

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
}

const fn spot(zone: &'static str, at: [f32; 3], bearing: f32, pitch: f32) -> Spot {
    Spot {
        zone,
        at,
        bearing,
        pitch,
    }
}

/// The spots. A number a run names one by is its place here, from 1.
pub const SPOTS: &[Spot] = &[
    // Beside the road in East Commons, the first Adam liked.
    spot("ecommons", [0.0, 0.0, 0.0], 0.0, 0.2),
];

/// Every spot once, in an order `seed` gives.
pub fn spots(seed: u64) -> impl Iterator<Item = &'static Spot> {
    let first = usize::try_from(seed % SPOTS.len() as u64).unwrap_or(0);
    SPOTS.iter().cycle().skip(first).take(SPOTS.len())
}
