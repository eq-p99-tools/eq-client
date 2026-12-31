//! Inputs shared by physics tests and renderer tests that draw the same movement.
use crate::{fall_step_observed, fall_step_with_water, physics, pose::Path};
use eq_client_assets::ui::InstalledClient;
use eq_client_core::movement::{
    AirborneController, CollisionWorld, Liquid, Liquids, SurfaceRegion,
};
use glam::Vec3;

/// The twelve triangles of an axis-aligned box from `low` to `high`.
#[must_use]
pub fn solid_box(low: Vec3, high: Vec3) -> Vec<[[f32; 3]; 3]> {
    let corner = |x: bool, y: bool, z: bool| {
        [
            if x { high.x } else { low.x },
            if y { high.y } else { low.y },
            if z { high.z } else { low.z },
        ]
    };
    let face = |a: [f32; 3], b: [f32; 3], c: [f32; 3], d: [f32; 3]| [[a, b, c], [a, c, d]];
    let mut triangles = Vec::new();
    for (a, b, c, d) in [
        // Top and bottom.
        (
            (false, true, false),
            (false, true, true),
            (true, true, true),
            (true, true, false),
        ),
        (
            (false, false, false),
            (true, false, false),
            (true, false, true),
            (false, false, true),
        ),
        // The four sides.
        (
            (false, false, false),
            (false, true, false),
            (true, true, false),
            (true, false, false),
        ),
        (
            (false, false, true),
            (true, false, true),
            (true, true, true),
            (false, true, true),
        ),
        (
            (false, false, false),
            (false, false, true),
            (false, true, true),
            (false, true, false),
        ),
        (
            (true, false, false),
            (true, true, false),
            (true, true, true),
            (true, false, true),
        ),
    ] {
        let pick = |(x, y, z): (bool, bool, bool)| corner(x, y, z);
        triangles.extend(face(pick(a), pick(b), pick(c), pick(d)));
    }
    triangles
}

/// A level chase to render X=20. The short wall requires a detour.
/// The installed rules for tests in crates without the asset library.
#[must_use]
pub fn client() -> InstalledClient {
    InstalledClient::default()
}

/// The optional enclosure leaves no reachable neighbor at the start.
#[must_use]
pub fn route_scene(enclosed: bool) -> Vec<[[f32; 3]; 3]> {
    let mut faces = solid_box(Vec3::new(-50., -3., -50.), Vec3::new(50., 0., 50.));
    faces.extend(solid_box(Vec3::new(16., 0., -4.), Vec3::new(16.2, 12., 4.)));
    if enclosed {
        for x in [-2., 2.] {
            faces.extend(solid_box(
                Vec3::new(x - 0.1, 0., -3.),
                Vec3::new(x + 0.1, 12., 3.),
            ));
            faces.extend(solid_box(
                Vec3::new(-3., 0., x - 0.1),
                Vec3::new(3., 12., x + 0.1),
            ));
        }
    }
    faces
}

/// A controllable executor. Frames must return while the work is held.
#[derive(Default)]
pub struct HeldRoutes(std::sync::Mutex<Vec<Box<dyn FnOnce() + Send>>>);

impl eq_client_core::movement::Background for HeldRoutes {
    fn spawn(&self, job: Box<dyn FnOnce() + Send>) {
        eq_client_core::locks::lock(&self.0).push(job);
    }
}

impl HeldRoutes {
    /// Finish only the work that has already been handed off.
    pub fn run(&self) -> usize {
        let jobs = std::mem::take(&mut *eq_client_core::locks::lock(&self.0));
        let count = jobs.len();
        for job in jobs {
            job();
        }
        count
    }
}

/// A broad, upward-facing floor at height zero.
///
/// # Panics
/// Panics if the floor triangles cannot form a collision world.
#[must_use]
pub fn floor() -> CollisionWorld {
    CollisionWorld::new([
        [
            [-100.0, 0.0, -100.0],
            [100.0, 0.0, 100.0],
            [100.0, 0.0, -100.0],
        ],
        [
            [-100.0, 0.0, -100.0],
            [-100.0, 0.0, 100.0],
            [100.0, 0.0, 100.0],
        ],
    ])
    .unwrap()
}

/// A jump taken while running, in samples `span` long: each sample's path,
/// endpoint and span, and the highest the feet came. The physics' step
/// clock stands `off_step` seconds into a step when the jump starts, as it
/// runs on the ground too.
///
/// # Panics
/// Panics if the test floor cannot be built.
#[must_use]
pub fn running_jump(
    client: InstalledClient,
    span: f32,
    off_step: f32,
) -> (Vec<(Path, Vec3, f32)>, f32) {
    let world = floor();
    let physics = physics(client, None);
    let mut controller = AirborneController::default();
    if off_step > 0.0 {
        // Only the clock is wanted: the jump starts where the model stands.
        let _ = fall_step_with_water(
            &mut controller,
            &world,
            physics,
            None,
            Vec3::ZERO,
            Vec3::ZERO,
            off_step,
            6.0,
            false,
            false,
        );
    }
    let mut feet = Vec3::ZERO;
    let mut peak = 0.0_f32;
    let mut samples = Vec::new();
    for sample in 0..10 {
        let mut path = Path::default();
        let next = fall_step_observed(
            &mut controller,
            &world,
            physics,
            None,
            feet,
            Vec3::X * 30.0 * span,
            span,
            6.0,
            sample == 0,
            false,
            Some(&mut path),
        );
        peak = path.positions.iter().map(|(_, p)| p.y).fold(peak, f32::max);
        path.origins(0.0, feet, next, span);
        let _ = controller.take_jump();
        let _ = controller.take_landing();
        samples.push((path, next, span));
        feet = next;
    }
    (samples, peak)
}

/// A horizontal square at height `y`, wound to face up or down.
#[must_use]
pub fn plane(y: f32, up: bool) -> Vec<[[f32; 3]; 3]> {
    let mut faces = vec![
        [[-20.0, y, -20.0], [-20.0, y, 20.0], [20.0, y, 20.0]],
        [[-20.0, y, -20.0], [20.0, y, 20.0], [20.0, y, -20.0]],
    ];
    if !up {
        for face in &mut faces {
            face.swap(1, 2);
        }
    }
    faces
}

/// A floor at zero with a downward-facing ceiling.
///
/// # Panics
/// Panics if the triangles cannot form a collision world.
#[must_use]
pub fn room(ceiling: f32) -> CollisionWorld {
    CollisionWorld::new(plane(0.0, true).into_iter().chain(plane(ceiling, false))).unwrap()
}

/// A level pool for both movement and agent tests.
#[derive(Clone)]
pub struct Pool {
    /// Height of the surface.
    pub top: f32,
    /// Liquid below the surface.
    pub liquid: Liquid,
}

impl Liquids for Pool {
    fn body_region(&self, origin: Vec3) -> Option<u8> {
        Some(if self.liquid_at(origin).is_some() {
            5
        } else {
            0
        })
    }
    fn liquid_at(&self, point: Vec3) -> Option<Liquid> {
        (point.y <= self.top).then_some(self.liquid)
    }
    fn passes_through(&self, from: Vec3, to: Vec3, liquid: Liquid) -> bool {
        liquid == self.liquid && from.y.min(to.y) <= self.top
    }
    fn first_outside(&self, from: Vec3, to: Vec3, liquid: Liquid) -> Option<std::ops::Range<f64>> {
        if liquid != self.liquid || from.y > self.top {
            return Some(0.0..1.0);
        }
        let (from, to, top) = (f64::from(from.y), f64::from(to.y), f64::from(self.top));
        (to > top).then_some(((from - top) / (from - to))..1.0)
    }
    fn water_surface_exit(&self, from: Vec3, to: Vec3) -> bool {
        self.liquid == Liquid::Water && from.y <= self.top && to.y > self.top
    }
    fn liquid_surface(&self, top: Vec3, bottom: f32) -> Option<(f32, Liquid)> {
        (top.y > self.top && bottom < self.top).then_some((self.top, self.liquid))
    }
    fn within(&self, low: Vec3, _: Vec3) -> Option<Box<dyn Liquids>> {
        (low.y <= self.top).then(|| Box::new(self.clone()) as _)
    }
}

/// Water below height zero with a surface at the air boundary.
pub struct Water;

impl Liquids for Water {
    fn surface_water_identity(&self, point: Vec3) -> Option<usize> {
        (self.liquid_at(point) == Some(Liquid::Water)).then_some(0)
    }
    fn surface_water_below(
        &self,
        origin: Vec3,
        bottom: f32,
        water: SurfaceRegion,
        region: usize,
    ) -> Option<f32> {
        (origin.is_finite()
            && bottom.is_finite()
            && origin.y > 0.
            && bottom < 0.
            && water == SurfaceRegion::Water
            && region == 0)
            .then_some(0.)
    }
    fn surface_region(&self, p: Vec3) -> Option<SurfaceRegion> {
        if !p.is_finite() || p.y == 0. {
            None
        } else {
            Some(if p.y < 0. {
                SurfaceRegion::Water
            } else {
                SurfaceRegion::Air
            })
        }
    }
    fn surface_segment(&self, a: Vec3, b: Vec3, k: SurfaceRegion) -> bool {
        a.is_finite()
            && b.is_finite()
            && k == SurfaceRegion::Water
            && self.surface_region(a).is_some()
            && self.surface_region(b).is_some()
    }
    fn liquid_at(&self, p: Vec3) -> Option<Liquid> {
        (p.y < 0.).then_some(Liquid::Water)
    }
    fn passes_through(&self, a: Vec3, b: Vec3, k: Liquid) -> bool {
        k == Liquid::Water && (a.y < 0. || b.y < 0.)
    }
    fn region_known(&self, p: Vec3) -> bool {
        self.surface_region(p).is_some()
    }
    fn segment_known(&self, a: Vec3, b: Vec3) -> bool {
        a.is_finite() && b.is_finite()
    }
    fn first_outside(&self, a: Vec3, b: Vec3, _: Liquid) -> Option<std::ops::Range<f64>> {
        if a.y < 0. && b.y < 0. {
            None
        } else if a.y < 0. && b.y > 0. {
            Some(f64::from(-a.y / (b.y - a.y))..1.)
        } else {
            Some(0.0..1.0)
        }
    }
    fn water_surface_exit(&self, a: Vec3, b: Vec3) -> bool {
        a.y < 0. && b.y > 0.
    }
    fn within(&self, _: Vec3, _: Vec3) -> Option<Box<dyn Liquids>> {
        None
    }
}
