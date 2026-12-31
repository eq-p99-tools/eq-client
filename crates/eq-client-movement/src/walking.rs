//! Follow a route using the player's own movement constraints.
//!
//! Positions are feet in render coordinates. Supply a fresh [`Walk`] for
//! every steering frame and keep the same [`Route`] until the admission,
//! placement or navigation data changes. The host owns search workers, key
//! presses and interactions with doors and lifts.

use crate::{Controls, PlayerBody, RouteStride};
use eq_client_assets::ui::InstalledClient;
use eq_client_core::{
    movement::{
        Background, CollisionWorld, DEEPEST_DROP, Ducked, Leap, Ledges, Lifts, MAX_GROUNDED_STEP,
        PadLink, Route, RouteStep,
        navmesh::{MeshNavigator, NavMesh},
    },
    world::ClientWorld,
};
use glam::{Vec2, Vec3};
use std::{
    borrow::Cow,
    sync::Arc,
    time::{Duration, Instant},
};

/// Path positions searched per frame by the incremental planner.
pub const SEARCH_BUDGET: usize = 1500;

/// Moves that invalidate a route even within the same admission.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Moves {
    /// Last local pad crossing.
    pub pad: Option<u64>,
    /// Last same-zone server placement.
    pub placed: Option<u64>,
}

impl Moves {
    /// Capture after each world application, before following the next leg.
    pub fn of(world: &ClientWorld) -> Self {
        Self {
            pad: world.last_local_pad().map(|pad| pad.revision),
            placed: world
                .last_same_zone_relocation()
                .map(|(revision, _)| revision),
        }
    }
}

/// Changes to the map that require planning again from the current feet.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Generation {
    mesh: Option<u64>,
    lines: Option<u64>,
}

impl Generation {
    /// Mesh routes can use pads. A walk to a zone exit also depends on the
    /// server's zone lines when the mesh is disabled. Chases use neither.
    pub fn for_walk(
        world: &ClientWorld,
        mesh: Option<u64>,
        takes_pads: bool,
        to_zone: bool,
    ) -> Option<Self> {
        let lines =
            (to_zone || takes_pads && mesh.is_some()).then(|| world.zone_line_zones_revision());
        (mesh.is_some() || lines.is_some()).then_some(Self { mesh, lines })
    }
}

/// Teleporter pads and lifts available to the chosen walker in this zone.
#[derive(Clone, Default)]
pub struct Ways {
    /// Pad links with verified endpoints.
    pub pads: Arc<[PadLink]>,
    /// Lift connections and the switches that serve them.
    pub lifts: Arc<Lifts>,
}

/// How to count the route's last waypoint.
#[derive(Clone, Copy, PartialEq, Eq)]
pub enum Finish {
    /// Accept the ordinary route's reach.
    Radius,
    /// Reach a particular floor, including for a pursued actor.
    Floor,
    /// Walk into a zone line.
    Exit,
}

/// Ledges a search may use. No fall controller means no drops or running jumps.
pub fn ledges(
    client: InstalledClient,
    world: &ClientWorld,
    body: &PlayerBody,
    falls: bool,
    allow_drops: bool,
    leap: Option<Leap>,
) -> Ledges {
    if !falls {
        return Ledges::default();
    }
    let down = if allow_drops {
        DEEPEST_DROP
    } else {
        crate::harmless_drop(client, world)
    };
    let leap = if allow_drops {
        leap.map(Leap::over_any_gap)
    } else {
        leap
    };
    Ledges {
        leap,
        ..crate::ledges(client, world, body, down)
    }
}

/// When a pad leaves the player's origin at a floor, look for the floor
/// from over the origin. Keep swimmers, supported feet and lift riders put.
pub fn landing(world: &CollisionWorld, ways: &Ways, feet: Vec3, body: PlayerBody) -> Vec3 {
    const FALL: f32 = 1000.0;
    if world.support(feet).is_some()
        || world.in_swimmable_water(feet, body.height)
        || ways.lifts.standing(world, feet, body.height) != feet
    {
        return feet;
    }
    let origin = feet + Vec3::Y * body.feet_offset;
    world
        .pad_arrival(origin, body.feet_offset)
        .and_then(|arrival| arrival.floor())
        .filter(|floor| feet.y - floor <= FALL)
        .map_or(feet, |floor| feet.with_y(floor))
}

/// How far a hovering walker hangs above the goal, right over its floor but
/// higher than `range`. Walking on brings them no lower, so the walk is over.
pub fn hangs_over(world: &CollisionWorld, feet: Vec3, goal: Vec3, range: f32) -> Option<f32> {
    let above = feet.y - goal.y;
    let near = (feet - goal).with_y(0.0).length() <= range;
    let floor = || world.ground(feet, 0.0, above + MAX_GROUNDED_STEP);
    (near && above > range.max(MAX_GROUNDED_STEP))
        .then(floor)
        .flatten()
        .filter(|floor| (floor - goal.y).abs() <= range.min(MAX_GROUNDED_STEP))
        .map(|_| above)
}

/// Constraints of a single route search, including any replans.
pub struct Plan {
    /// The player's measured size and feet offset.
    pub body: PlayerBody,
    /// Permitted changes of elevation.
    pub ledges: Ledges,
    /// Crouched clearance when available.
    pub ducks: Option<Ducked>,
    /// Maximum underwater travel on a breath.
    pub swims: Option<f32>,
    /// Enforce the measured air limit even when already submerged.
    pub strict_breath: bool,
    /// Openable doors in the current scene.
    pub doors: Vec<u8>,
    /// Usable lifts and pads.
    pub ways: Ways,
    /// A current-zone mesh for this walker, or grid search.
    pub mesh: Option<Arc<NavMesh>>,
    /// The goal's arrival rule.
    pub finish: Finish,
}

impl Plan {
    /// Start a search with the given executor, or step it incrementally.
    /// Returns the route and the standing point for mesh diagnostics.
    pub fn build(
        self,
        world: &CollisionWorld,
        feet: Vec3,
        goal: Vec3,
        range: f32,
        background: Option<Arc<dyn Background>>,
    ) -> (Route, Vec3) {
        // Stay on a ladder when it leads on toward the goal.
        let hangs = self
            .mesh
            .as_ref()
            .is_some_and(|mesh| mesh.climbs_from(feet, goal, self.ledges));
        let feet = if hangs {
            feet
        } else {
            landing(world, &self.ways, feet, self.body)
        };
        let standing = self.ways.lifts.standing(world, feet, self.body.height);
        let mut route = Route::new(feet, goal, range, self.body.height)
            .with_ledges(self.ledges)
            .with_doors(self.doors)
            .with_pads(self.ways.pads)
            .with_lifts(self.ways.lifts);
        if let Some(background) = background {
            route = route.with_background(background);
        }
        if self.finish != Finish::Radius {
            route = route.with_exact_height();
        }
        if self.finish == Finish::Exit {
            route = route.with_walk_to_goal();
        }
        if let Some(breath) = self.swims {
            route = route.with_swimming(breath);
        }
        route = route.with_ducking(self.ducks);
        if let Some(mesh) = self.mesh {
            let mut navigator = MeshNavigator::new(mesh);
            if self.strict_breath {
                navigator = navigator.with_strict_breath();
            }
            route = route.with_navigator(Box::new(navigator));
        }
        (route, standing)
    }
}

/// A coordinate walk must end on the right floor even with a wide range.
pub fn reached(feet: Vec3, goal: Vec3, range: f32) -> bool {
    let flat = Vec2::new(feet.x - goal.x, feet.z - goal.z).length();
    flat <= range && (feet.y - goal.y).abs() <= range.min(MAX_GROUNDED_STEP)
}

/// For arrival only, a hovering walker can be over the requested floor
/// without touching it. Both the body and that floor must be in range.
pub fn hover_footing(world: &CollisionWorld, feet: Vec3, goal: Vec3, range: f32) -> Vec3 {
    let above = feet.y - goal.y;
    if above <= MAX_GROUNDED_STEP || above > range || (feet - goal).with_y(0.0).length() > range {
        return feet;
    }
    world
        .ground(feet, 0.0, range)
        .map_or(feet, |floor| feet.with_y(floor))
}

/// A frame of route following in the host's simulation clock.
#[derive(Clone, Copy)]
pub struct Walk {
    /// Current player feet.
    pub feet: Vec3,
    /// Current destination, which can move.
    pub goal: Vec3,
    /// Collision height in the observed posture.
    pub height: f32,
    /// Whether gravity is carrying the walker down from a ledge.
    pub falling: bool,
    /// Monotonic steering time shared with [`Route::pause_steering`].
    pub now: Duration,
}

/// Facts the movement controller uses to steer one stride.
#[derive(Clone, Copy)]
pub struct Steering<'a> {
    /// Installed movement rules.
    pub client: InstalledClient,
    /// Current admission and player pose.
    pub world: &'a ClientWorld,
    /// Movement inputs and grant.
    pub controls: &'a Controls,
    /// The player's measured size and feet offset.
    pub body: PlayerBody,
    /// Whether the session permits snapping to route turns.
    pub snaps: bool,
    /// Whether the caller allows harmful drops.
    pub allow_drops: bool,
}

/// Input to apply through the ordinary movement owner, for this frame only.
pub struct Guidance {
    /// Desired EQ heading.
    pub heading: f32,
    /// Corner and jump limits on this step.
    pub stride: RouteStride,
    /// Vertical swimming angle, when swimming.
    pub stroke: Option<f32>,
    /// Press Jump for a verified running leap.
    pub jump: bool,
    /// Hold Forward only once the turn or jump permits movement.
    pub advance: bool,
}

impl Walk {
    /// Advance the bounded search or follow the next waypoint. The same
    /// [`Route`] owns steering time and the retry after a stall. A fresh
    /// arrival can supersede a search still running from an older position.
    pub fn next(self, route: &mut Route, world: &CollisionWorld, arrived: bool) -> RouteStep {
        route.movement_height(self.height, self.feet, self.goal);
        if arrived {
            RouteStep::Arrived
        } else {
            route.next_with(
                world,
                (self.feet, self.falling),
                self.goal,
                SEARCH_BUDGET,
                self.now,
            )
        }
    }

    /// Follow a [`RouteStep::Toward`] in the route's planning geometry.
    /// The final forward check uses the player's current collision view.
    pub fn steer<'a>(
        self,
        route: &Route,
        collision: &CollisionWorld,
        next: Vec3,
        input: Steering<'_>,
        player_view: impl FnOnce() -> Cow<'a, CollisionWorld>,
        now: impl Fn() -> Instant,
    ) -> Guidance {
        let Steering {
            client,
            world,
            controls,
            body,
            snaps,
            allow_drops,
        } = input;
        let feet = self.feet;
        let stroke = route.stroke(collision, feet, self.goal);
        let end = (!self.falling && stroke.is_none())
            .then(|| {
                let reach = snaps.then(|| controls.next_stride(now()));
                route.stride_end(collision, feet, next, reach)
            })
            .flatten();
        let over = route.leaps().filter(|_| !self.falling);
        // A snapped stride can turn the corner before its endpoint.
        let to = end.filter(|_| snaps).unwrap_or(next) - feet;
        let heading = eq_client_core::world_heading(to.x.atan2(to.z));
        let leaps = over.map(|over| {
            controls.leaps_to(
                client,
                world,
                body,
                collision,
                (feet, over, allow_drops),
                now(),
            )
        });
        let advance = self.falling
            || leaps == Some(true)
            || leaps.is_none() && snaps && end.is_some()
            || leaps.is_none()
                && world.player().is_some_and(|player| {
                    let turned = controls.guided_heading().filter(|_| stroke.is_none());
                    let facing = if snaps {
                        heading
                    } else {
                        turned.unwrap_or(player.position.heading)
                    };
                    route.can_advance_facing(
                        &player_view(),
                        feet,
                        next,
                        eq_client_core::render_heading(facing),
                    )
                });
        Guidance {
            heading,
            stride: RouteStride { end, snaps, over },
            stroke,
            jump: leaps == Some(true),
            advance,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{bench::Bench, fixtures::floor};
    use eq_client_core::movement::{Planned, navmesh::Settings};
    use std::sync::atomic::AtomicBool;

    fn plan(bench: &Bench, mesh: Option<Arc<NavMesh>>) -> Plan {
        Plan {
            body: bench.body,
            ledges: Ledges::default(),
            ducks: None,
            swims: None,
            strict_breath: false,
            doors: Vec::new(),
            ways: Ways::default(),
            mesh,
            finish: Finish::Floor,
        }
    }

    fn mesh() -> Arc<NavMesh> {
        let e = 48.;
        let ground = [
            [[-e, 0., -e], [e, 0., e], [e, 0., -e]],
            [[-e, 0., -e], [-e, 0., e], [e, 0., e]],
        ];
        let (mesh, _) =
            NavMesh::build(&ground, &Settings::walker(6.), 1, &AtomicBool::new(false)).unwrap();
        Arc::new(mesh)
    }

    fn walk(goal: Vec3) -> Walk {
        Walk {
            feet: Vec3::ZERO,
            goal,
            height: 6.,
            falling: false,
            now: Duration::ZERO,
        }
    }

    #[test]
    fn a_stall_replans_once_on_both_planners_and_paused_time_is_free() {
        let bench = Bench::new(floor(), Vec3::Y * 3., 0.);
        let world = &bench.collision;
        for mesh in [None, Some(mesh())] {
            let on_mesh = mesh.is_some();
            let mut frame = walk(Vec3::X * 20.);
            let (mut route, _) = plan(&bench, mesh).build(world, frame.feet, frame.goal, 2., None);
            let mut replans = 0;
            let mut steered = 0;
            for tick in 0..100 {
                if tick == 10 {
                    frame.now += Duration::from_secs(45);
                    route.pause_steering(frame.now);
                }
                let was_searching = route.is_searching();
                match frame.next(&mut route, world, false) {
                    RouteStep::Searching => replans += usize::from(!was_searching),
                    RouteStep::Toward(next) => {
                        assert!(next.x > frame.feet.x);
                        assert_eq!(
                            matches!(route.planned(), Some(Planned::Mesh { .. })),
                            on_mesh
                        );
                        steered += 1;
                    }
                    RouteStep::Stalled => break,
                    other => panic!("unexpected route step {other:?}"),
                }
                frame.now += Duration::from_millis(100);
            }
            assert_eq!(replans, 1);
            assert!((60..=62).contains(&steered), "steered for {steered} ticks");
        }
    }

    #[test]
    fn a_new_pose_replaces_search_height_and_fresh_arrival_wins() {
        let bench = Bench::new(floor(), Vec3::Y * 3., 0.);
        let world = &bench.collision;
        let mut frame = walk(Vec3::X * 20.);
        let (mut route, _) = plan(&bench, None).build(world, frame.feet, frame.goal, 1., None);
        frame.height = 4.;
        frame.feet = frame.goal;
        assert_eq!(frame.next(&mut route, world, true), RouteStep::Arrived);
        assert!((route.height() - frame.height).abs() < f32::EPSILON);
        assert!(route.is_searching());
        assert!(reached(Vec3::ZERO, Vec3::X * 3., 3.));
        assert!(!reached(Vec3::ZERO, Vec3::X * 3.1, 3.));
        assert!(reached(Vec3::ZERO, Vec3::Y * MAX_GROUNDED_STEP, 12.));
        assert!(!reached(
            Vec3::ZERO,
            Vec3::Y * (MAX_GROUNDED_STEP + 0.1),
            12.
        ));
    }

    #[test]
    fn hovering_near_a_goal_requires_both_range_and_the_right_floor() {
        let world = floor();
        let feet = Vec3::Y * 2.25;
        let arrived = |goal, range| reached(hover_footing(&world, feet, goal, range), goal, range);
        assert!(arrived(Vec3::X * 2.9, 3.0));
        assert!(!arrived(Vec3::ZERO, 2.1));
        assert!(!arrived(Vec3::X * 3.1, 3.0));
        assert!(!arrived(Vec3::NEG_Y * 6.0, 20.0));
        assert!(!arrived(Vec3::Y * 6.0, 20.0));
    }

    #[test]
    fn hanging_too_high_right_over_the_goal_is_told_apart() {
        let world = floor();
        let feet = Vec3::Y * 10.0;
        let above = |goal, range| hangs_over(&world, feet, goal, range);
        assert_eq!(above(Vec3::X * 2.9, 3.0), Some(10.0));
        // Near enough, not yet there, or over another floor than the goal's.
        assert_eq!(above(Vec3::ZERO, 12.0), None);
        assert_eq!(above(Vec3::X * 3.1, 3.0), None);
        assert_eq!(above(Vec3::Y * 5.0, 3.0), None);
        assert_eq!(above(Vec3::NEG_Y * 30.0, 3.0), None);
    }

    #[test]
    fn forward_waits_for_a_turn_unless_snapping_or_falling() {
        let bench = Bench::new(floor(), Vec3::Y * 3., 0.);
        let world = &bench.collision;
        let mut frame = walk(Vec3::Z * 20.);
        let (mut route, _) = plan(&bench, None).build(world, frame.feet, frame.goal, 1., None);
        let RouteStep::Toward(next) = frame.next(&mut route, world, false) else {
            panic!("expected a waypoint on open ground");
        };
        for (snaps, falling, advance) in [
            (false, false, false),
            (true, false, true),
            (false, true, true),
        ] {
            frame.falling = falling;
            let input = Steering {
                client: bench.client,
                world: bench.online.world(),
                controls: &bench.controls,
                body: bench.body,
                snaps,
                allow_drops: false,
            };
            let guide = frame.steer(
                &route,
                world,
                next,
                input,
                || Cow::Borrowed(world),
                || bench.now,
            );
            assert_eq!(guide.advance, advance);
            assert_eq!(guide.stride.snaps, snaps);
            assert!(!guide.jump && guide.stroke.is_none());
            assert!((guide.heading - 384.).abs() < 0.01);
        }
    }
}
