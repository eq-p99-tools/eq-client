//! Engine-free steering for one admitted character. A host supplies a fresh
//! frame of collision and actor evidence and applies the result through its
//! normal turn, stride, posture and movement gates.
use crate::{
    PlayerBody,
    pursuit::{self, Edges, Ground, Leg},
    walking::{self, Finish, Moves, Plan, Ways},
};
use eq_client_assets::{scale::ZoneScale, ui::InstalledClient};
use eq_client_core::{
    SpawnKind, WorldPosition,
    movement::{AirborneController, Background, CollisionWorld, Route, navmesh::NavMesh},
    render_position,
    world::ClientWorld,
};
use glam::Vec3;
use std::{sync::Arc, time::Duration};

/// A single steering request, never an accepted position.
#[derive(Clone, Copy, Debug)]
pub struct Guidance {
    /// Desired absolute EQ heading. Coincident points need no turn.
    pub heading: Option<f32>,
    /// Whether to walk once facing the waypoint.
    pub advance: bool,
    /// Remaining horizontal distance before stopping or turning a corner.
    pub remaining: f32,
    /// Vertical aim in radians for a planned stroke.
    pub stroke: Option<f32>,
}

/// A rejected steering request, distinct from a route still being planned.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum GuidanceFailure {
    /// No support under the requested coordinate at floor or standing height.
    UnsupportedHeight,
    /// A completed search or a rejected leg could not supply a safe way on.
    Route(&'static str),
}

impl Guidance {
    /// While a route is pending, use an upward stroke instead of sinking.
    #[must_use]
    pub fn surface() -> Self {
        Self {
            heading: None,
            advance: true,
            remaining: 0.,
            stroke: Some(std::f32::consts::FRAC_PI_2),
        }
    }
}

/// Current geometry. The host must clear the driver when replacing the
/// connection or zone collision, even if an admission number repeats.
#[derive(Clone)]
pub struct Frame<'a> {
    /// World after the latest ordered updates.
    pub world: &'a ClientWorld,
    /// The client's ordinary model and movement rules.
    pub client: InstalledClient,
    /// Current player dimensions.
    pub body: PlayerBody,
    /// Collision view including current obstacles.
    pub collision: &'a CollisionWorld,
    /// Current zone and walker mesh. None explicitly selects grid search.
    pub mesh: Option<Arc<NavMesh>>,
    /// Existing fall state, when the session simulates falls.
    pub airborne: Option<&'a AirborneController>,
    /// Allowed distance submerged, absent for dry-only movement.
    pub swims: Option<f32>,
    /// Time since the start of the simulation.
    pub now: Duration,
    /// Simulation instant on the same clock as spawn reports.
    pub instant: std::time::Instant,
}

#[derive(PartialEq)]
enum Destination {
    Actor(u16, u64, f32, bool),
    Point(Vec3, f32),
    Shore,
}

#[derive(PartialEq)]
struct Scope {
    admission: u64,
    moves: Moves,
    body: [f32; 3],
    destination: Destination,
    // Air ticks change the next search budget, not the identity of this route.
    can_swim: bool,
}

// Half a movement sample, like a route's last waypoint. A mesh endpoint
// on a slope can be slightly above or below the requested floor.
const DETOUR_REACH: f32 = 1.5;

/// Whether a search for `goal` repeats one for `last`. Its wait and its
/// allowance grow by the same rule.
#[must_use]
pub fn same_place(last: Vec3, goal: Vec3) -> bool {
    last.distance(goal) <= DETOUR_REACH
}

struct Retry {
    goal: Vec3,
    /// How near the goal a way has ended so far.
    nearest: f32,
    delay: Duration,
    after: Duration,
}

struct Banks {
    exits: Arc<std::sync::OnceLock<Vec<Vec3>>>,
    index: usize,
}

/// Persistent pursuit and search state for one character.
#[derive(Default)]
pub struct Driver {
    background: Option<Arc<dyn Background>>,
    scope: Option<Scope>,
    mesh: Option<Arc<NavMesh>>,
    route: Option<Route>,
    planned_actor: Option<Vec3>,
    edges: Edges,
    retry: Option<Retry>,
    failure: Option<GuidanceFailure>,
    front_until: Option<Duration>,
    banks: Option<Banks>,
}

impl Driver {
    /// Schedule searches on the host's executor, including after a change of goal.
    #[must_use]
    pub fn with_background(background: Arc<dyn Background>) -> Self {
        Self {
            background: Some(background),
            ..Self::default()
        }
    }

    /// A failed or absent swim objective handed control to shore recovery.
    pub fn recovering(&self) -> bool {
        matches!(
            self.scope.as_ref().map(|s| &s.destination),
            Some(Destination::Shore)
        )
    }

    /// Whether the walker is still waiting for a path.
    pub fn searching(&self) -> bool {
        self.route
            .as_ref()
            .map_or(self.edges == Edges::WithDrops, Route::is_searching)
    }

    /// An explicit rejection in the latest frame, cleared on the next frame.
    pub fn failure(&self) -> Option<GuidanceFailure> {
        self.failure
    }

    /// The last search failed. A search still in progress is not blocked.
    pub fn blocked(&self) -> bool {
        self.retry.is_some() && !self.searching()
    }

    /// Remaining walk along the current pursuit route, including detours.
    /// Without waypoints the caller can measure the direct gap instead.
    pub fn pursuit_distance(&self, at: WorldPosition) -> Option<f32> {
        let route = self.route.as_ref().filter(|r| r.remaining() != 0)?;
        let feet = Vec3::from_array(render_position(at)) - Vec3::Y * self.scope.as_ref()?.body[2];
        Some(route.distance_left(feet, self.planned_actor?))
    }

    /// Remaining distance on a planned point walk. Never reuse the route
    /// from a previous directive while the next walk is starting.
    pub fn point_distance(&self, at: WorldPosition, destination: [f32; 3]) -> Option<f32> {
        let scope = self.scope.as_ref()?;
        let Destination::Point(point, _) = &scope.destination else {
            return None;
        };
        let [x, y, z] = destination;
        if *point
            != Vec3::from_array(render_position(WorldPosition {
                x,
                y,
                z,
                heading: 0.,
            }))
        {
            return None;
        }
        let route = self.route.as_ref().filter(|r| r.remaining() != 0)?;
        let feet = Vec3::from_array(render_position(at)) - Vec3::Y * scope.body[2];
        Some(route.distance_left(feet, *point))
    }

    /// Distance to a checkpoint measured along a complete point walk.
    /// A partial path ends at an obstacle, not at the requested destination.
    /// Before a route exists, only accept a verified straight walk.
    pub fn walk_distance(
        &self,
        at: WorldPosition,
        ground: &Ground<'_>,
        destination: [f32; 3],
    ) -> Option<f32> {
        if let Some(left) = self.point_distance(at, destination) {
            return (!self.route.as_ref()?.partial()).then_some(left);
        }
        let [x, y, z] = destination;
        let point = Vec3::from_array(render_position(WorldPosition {
            x,
            y,
            z,
            heading: 0.,
        }));
        let goal = point.with_y(point_floor(&ground.collision, point)?);
        ground
            .clear_leg(goal, 1.)
            .then(|| ground.feet.distance(goal))
    }

    fn track_actor(&mut self, actor: Vec3, desired_range: f32) {
        // A rear waypoint rotates as we circle. Only movement of the
        // actual opponent can make the destination stale.
        if self
            .planned_actor
            .is_some_and(|last| last.distance(actor) > desired_range.max(DETOUR_REACH))
        {
            self.route = None;
            self.retry = None;
            self.edges = Edges::Grounded;
        }
        if self.route.is_none() {
            self.planned_actor = Some(actor);
        }
    }

    /// Release all pending geometry and carry on idle or loss of authority.
    pub fn clear(&mut self) {
        *self = Self {
            background: self.background.take(),
            ..Self::default()
        };
    }

    /// Bind this step to the current admission and geometry.
    pub fn frame<'a>(&'a mut self, frame: Frame<'a>) -> Step<'a> {
        self.failure = None;
        Step {
            driver: self,
            frame,
        }
    }
}

/// The next leg to the rear would lead through the actor.
struct CutsAcross;

/// Borrow of one simulation step. A missing result means stop immediately,
/// including while searching. Never retain the preceding guidance.
pub struct Step<'a> {
    driver: &'a mut Driver,
    frame: Frame<'a>,
}

fn guide_toward(feet: Vec3, toward: Vec3, stop: f32) -> Guidance {
    let (heading, distance) = pursuit::direction(feet, toward);
    Guidance {
        stroke: None,
        heading,
        advance: heading.is_some() && pursuit::runs(Some(distance), stop),
        remaining: (distance - stop).max(0.),
    }
}

fn visible(collision: &CollisionWorld, from: Vec3, to: Vec3, height: f32) -> bool {
    let sight = to - from;
    let distance = sight.length();
    distance.is_finite()
        && (distance <= f32::EPSILON
            || collision
                .ray_distance(from + Vec3::Y * height, sight / distance, distance)
                .is_none_or(|hit| hit >= distance))
}

const FLOOR_MARGIN: f32 = 0.5;

/// A shared point may name the floor or a standing origin. Allow the tallest
/// ordinary player (an ogre, 5.625 above its soles) and the floor probe margin.
#[must_use]
pub fn point_height_allowance() -> f32 {
    const OGRE: u32 = 10;
    eq_client_core::z_offset(OGRE, 0.) + FLOOR_MARGIN
}

/// Arrival at a navigation point uses separate horizontal and vertical limits.
/// Pass zero allowance for known feet and floor, or [`point_height_allowance`]
/// when an observation only provides the standing origin.
#[must_use]
pub fn point_arrived(flat: f32, height_delta: f32, radius: f32, height_allowance: f32) -> bool {
    flat <= radius && height_delta.abs() <= radius + height_allowance
}

/// Walk away from `threat` over the real ground, straight if possible and
/// otherwise at the smallest angle that gains the distance. Returns the feet
/// at the end of the best walk, or None when none leads away.
#[must_use]
pub fn retreat(
    collision: &CollisionWorld,
    (feet, height): (Vec3, f32),
    threat: Vec3,
    distance: f32,
) -> Option<Vec3> {
    const STRIDE: f32 = 1.;
    let away = |at: Vec3| (at - threat).with_y(0.).length();
    let straight = (feet - threat)
        .with_y(0.)
        .try_normalize()
        .unwrap_or(Vec3::X);
    let mut best = None;
    let mut gained = STRIDE;
    for turn in [0., 45., -45., 90., -90., 135., -135., 180_f32] {
        let along = glam::Quat::from_rotation_y(turn.to_radians()) * straight * STRIDE;
        let (mut at, mut walked) = (feet, 0.);
        while walked < distance {
            let next = collision.step(at, along, height);
            // Sliding along a wall is not the way that was asked for.
            if (next - at).dot(along) < 0.5 * STRIDE * STRIDE {
                break;
            }
            at = next;
            walked += STRIDE;
        }
        let gain = away(at) - away(feet);
        if gain > gained {
            (best, gained) = (Some(at), gain);
        }
        if gained > distance * 0.7 {
            break;
        }
    }
    best
}

// Stop at the first support below the point, even on a bridge. The arrival
// radius must never extend the search to a lower floor.
fn point_floor(collision: &CollisionWorld, point: Vec3) -> Option<f32> {
    collision.ground(point, FLOOR_MARGIN, point_height_allowance())
}

/// The puller's destination for a stationary sighting. Prefer the actor's
/// own footing. For a suspended target try the first place below it that
/// holds a player of this `height`, floor or water, and leave route safety
/// and progress to the usual walk.
#[must_use]
pub fn spawn_waypoint(
    world: &ClientWorld,
    client: InstalledClient,
    (collision, height): (&CollisionWorld, f32),
    target: &eq_client_core::SpawnState,
) -> WorldPosition {
    let position = target.position;
    let (soles, reach) = actor_soles(world, client, collision, target, position);
    let goal = floor_below(collision, soles, reach);
    let z = if collision.ground(goal, FLOOR_MARGIN, FLOOR_MARGIN).is_some() {
        goal.y
    } else {
        // Start at the reported position so we cannot skip a bridge above
        // the inferred soles. With no surface, retain the ordinary point check.
        let reported = Vec3::from_array(render_position(position));
        let floor = collision.ground(reported, FLOOR_MARGIN, 32_767.);
        let below = reported.with_y(floor.unwrap_or(position.z));
        // Water on the way down carries the puller: never dive for the bed.
        collision
            .water_entry(reported, below, height)
            .unwrap_or(below)
            .y
    };
    WorldPosition { z, ..position }
}

/// The local swimmer and the scene used to check an opponent's footing.
pub struct SwimCheck {
    /// Current zone with the player's swim origin.
    pub collision: CollisionWorld,
    /// Model scale used to place the opponent's feet.
    pub client: InstalledClient,
    /// The local player's collision height.
    pub height: f32,
}

impl SwimCheck {
    /// Would the player need to swim to stand at this actor's feet?
    pub fn at_actor(&self, world: &ClientWorld, id: u16, now: std::time::Instant) -> bool {
        world.spawn(id).is_some_and(|spawn| {
            let (feet, _) = actor_soles(
                world,
                self.client,
                &self.collision,
                &spawn.state,
                spawn.carried(world.generation(), now),
            );
            self.collision.in_swimmable_water(feet, self.height)
        })
    }
}

// The inferred soles, and how far below them the actor's floor may lie.
fn actor_soles(
    world: &ClientWorld,
    client: InstalledClient,
    collision: &CollisionWorld,
    target: &eq_client_core::SpawnState,
    position: WorldPosition,
) -> (Vec3, f32) {
    let scale = client.model_scale();
    let zone = ZoneScale {
        classic_reduced: world.classic_model_scale_flag().is_some_and(|n| n != 0),
    };
    let size = scale.size(target.race, target.gender, target.size);
    let offset = eq_client_core::drawn_feet_offset(scale.drawn_scale(
        target.race,
        target.gender,
        target.size,
        zone,
    ));
    let soles = pursuit::spawn_goal(
        Some(collision),
        Vec3::from_array(render_position(position)),
        offset,
        size,
    );
    (soles, (size * 0.5).min(3.))
}

// Some stationary creatures hang slightly above the surface. Search only
// below the inferred soles, never a second standing height down.
fn floor_below(collision: &CollisionWorld, soles: Vec3, reach: f32) -> Vec3 {
    collision
        .ground(soles, FLOOR_MARGIN, reach)
        .map_or(soles, |height| soles.with_y(height))
}

// After a way behind led through the actor, fight from the near side for a
// while. Asking again at once would only repeat the same search.
const REAR_RETRY: Duration = Duration::from_secs(3);

// Limit each leg to an eighth turn around the actor. At the exact
// front either side is equally short, so consistently take the same one.
// A wall can shorten the rear offset to a point inside the actor's body.
// Only the last leg may use it. The legs before it keep their distance.
fn around(feet: Vec3, actor: Vec3, rear: Vec3, clearance: f32) -> Vec3 {
    let radial = (feet - actor).with_y(0.).normalize_or_zero();
    let offset = (rear - actor).with_y(0.);
    let side = Vec3::new(-radial.z, 0., radial.x);
    if radial == Vec3::ZERO
        || offset.dot(radial) >= offset.length() * std::f32::consts::FRAC_1_SQRT_2
    {
        return offset;
    }
    let tangent = if offset.dot(side) < -0.001 {
        -side
    } else {
        side
    };
    (radial + tangent) * (offset.length().max(clearance) * std::f32::consts::FRAC_1_SQRT_2)
}

// Whether a straight leg passes the actor closer than the clearance on its
// way to the other side. A long leg may end there without coming near.
fn cuts_across(feet: Vec3, toward: Vec3, actor: Vec3, clearance: f32) -> bool {
    let from = (feet - actor).with_y(0.);
    let to = (toward - actor).with_y(0.);
    let leg = to - from;
    if from.dot(to) >= 0. {
        return false;
    }
    let part = (-from.dot(leg) / leg.length_squared()).clamp(0., 1.);
    (from + leg * part).length() < clearance
}

// The usual share of the requested range for a place behind the actor.
const REAR_PART: f32 = 0.8;

// A reachable waypoint on the wrong side of a wall is not a melee position.
// Shorten the rear offset on the actor's floor before falling back to range.
fn rear_point(
    collision: &CollisionWorld,
    actor: Vec3,
    yaw: f32,
    range: f32,
    height: f32,
) -> Option<(Vec3, f32)> {
    let direction = Vec3::new(yaw.sin(), 0., yaw.cos());
    [REAR_PART, 0.6, 0.4, 0.2, 0.1]
        .into_iter()
        .find_map(|part| {
            let distance = range * part;
            let point = actor - direction * distance;
            let floor = collision.ground(point, 0.5, 0.5)?;
            let rear = point.with_y(floor);
            let tolerance = distance * 0.25;
            visible(collision, actor, rear - direction * tolerance, height)
                .then_some((rear, tolerance))
        })
}

impl<'a> Step<'a> {
    fn start(&mut self, destination: Destination) -> Option<Ground<'a>> {
        let Frame {
            world,
            client,
            body,
            collision,
            airborne,
            ..
        } = self.frame;
        let dimensions = [body.height, body.size, body.feet_offset];
        if !world.in_world()
            || world.is_unconscious()
            || !dimensions.iter().all(|v| v.is_finite() && *v > 0.)
        {
            self.driver.clear();
            return None;
        }
        let scope = Scope {
            admission: world.session_id()?,
            moves: Moves::of(world),
            body: dimensions,
            destination,
            can_swim: self.frame.swims.is_some(),
        };
        let same_mesh = match (&self.driver.mesh, &self.frame.mesh) {
            (Some(a), Some(b)) => Arc::ptr_eq(a, b),
            (None, None) => true,
            _ => false,
        };
        if !same_mesh || self.driver.scope.as_ref() != Some(&scope) {
            self.driver.clear();
            self.driver.scope = Some(scope);
            self.driver.mesh.clone_from(&self.frame.mesh);
        }
        // Both hosts lend us the current movement view. Like script chases,
        // probe and plan with the walking capsule, keeping the live doors.
        let ground = Ground::new(world, client, body, collision, airborne, false)?.as_capsule();
        ground.feet.is_finite().then_some(ground)
    }

    /// After a failed crossing, stay aimed up while
    /// waiting for the first route or trying another bank.
    pub fn recover(mut self) -> Option<Guidance> {
        let ground = self.start(Destination::Shore)?;
        let rise = Guidance::surface();
        let frame = &self.frame;
        let Some(mesh) = frame.mesh.clone().filter(|_| frame.swims.is_some()) else {
            self.driver.failure = Some(GuidanceFailure::Route(
                "cannot plan a swim to shore, trying to surface",
            ));
            return Some(rise);
        };
        let background = &self.driver.background;
        let banks = self.driver.banks.get_or_insert_with(|| {
            let exits = Arc::new(std::sync::OnceLock::new());
            let result = Arc::downgrade(&exits);
            let world = crate::body_model::route_world(frame.client, &ground.collision);
            let (height, feet) = (frame.body.height, ground.feet);
            let find = move || {
                if let Some(result) = result.upgrade() {
                    let _ = result.set(mesh.exits_from_water(&world, height, feet));
                }
            };
            if let Some(worker) = background {
                worker.spawn(Box::new(find));
            } else {
                find();
            }
            Banks { exits, index: 0 }
        });
        let Some(points) = banks.exits.get() else {
            if Arc::weak_count(&banks.exits) == 0 && Arc::strong_count(&banks.exits) == 1 {
                self.driver.banks = None;
            }
            return Some(rise);
        };
        let Some(&bank) = points.get(banks.index) else {
            self.driver.failure = Some(GuidanceFailure::Route(
                "no safe bank found, trying to surface",
            ));
            return Some(rise);
        };
        let guide = self
            .approach(&ground, bank, 0.5, None, None)
            .unwrap_or_default();
        if self.driver.failure.is_some() || guide.as_ref().is_some_and(|g| !g.advance) {
            if let Some(banks) = &mut self.driver.banks {
                banks.index = (banks.index + 1) % banks.exits.get()?.len();
            }
            return Some(rise);
        }
        guide.or(Some(rise))
    }

    /// Follow a previously authorized actor, checking its identity, life and
    /// visibility again. A rear approach uses a point within the requested
    /// range and faces the actor on arrival. It never selects or attacks.
    pub fn stick(
        &mut self,
        id: u16,
        revision: u64,
        desired_range: f32,
        behind: bool,
    ) -> Option<Guidance> {
        let world = self.frame.world;
        let target = pursuit::pinned(world, id, world.session_id().map(|s| (s, revision))).ok();
        let Some(target) = target.filter(|actor| {
            desired_range.is_finite()
                && desired_range >= 0.
                && id != 0
                && !world.is_player(id)
                && matches!(actor.state.kind, SpawnKind::Player | SpawnKind::Npc)
                && world.can_see(&actor.state)
        }) else {
            self.driver.clear();
            return None;
        };
        let ground = self.start(Destination::Actor(id, revision, desired_range, behind))?;
        // A lease can begin between reports. Start at the report's own
        // timestamp even when the destination or route was just reset.
        let carried = target.carried(world.generation(), self.frame.instant);
        let (soles, reach) = actor_soles(
            world,
            self.frame.client,
            &ground.collision,
            &target.state,
            carried,
        );
        // Beside an actor at a ledge or afloat, a lower floor is no reason
        // to leave its level.
        let actor = if ground.reached(soles, desired_range)
            || ground
                .collision
                .in_swimmable_water(soles, self.frame.body.height)
        {
            soles
        } else {
            floor_below(&ground.collision, soles, reach)
        };
        // A leader moving underwater must not restart a refused search
        // on every position update. A return to land permits an immediate try.
        if !ground.reached(actor, desired_range)
            && self
                .driver
                .retry
                .as_ref()
                .is_some_and(|retry| self.frame.now < retry.after)
            && ground
                .collision
                .in_swimmable_water(actor, self.frame.body.height)
        {
            return None;
        }
        self.driver.track_actor(actor, desired_range);
        // Close to melee range on the near side before circling. A long
        // pursuit must never aim through the target at a rear waypoint.
        if behind
            && desired_range > 0.
            && !ground.reached(actor, desired_range)
            && self.clear(&ground, actor, desired_range, true)
        {
            self.driver.route = None;
            self.driver.retry = None;
            self.driver.edges = Edges::Grounded;
            return Some(guide_toward(ground.feet, actor, desired_range));
        }
        let behind = behind
            && desired_range > 0.
            && self
                .driver
                .front_until
                .is_none_or(|until| self.frame.now >= until);
        let rear = behind.then(|| {
            let yaw = eq_client_core::render_heading(carried.heading);
            rear_point(
                &ground.collision,
                actor,
                yaw,
                desired_range,
                self.frame.body.feet_offset,
            )
            .and_then(|(rear, tolerance)| {
                let point = actor + around(ground.feet, actor, rear, desired_range * REAR_PART);
                let floor = ground.collision.ground(point, 0.5, 0.5)?;
                let point = point.with_y(floor);
                visible(&ground.collision, actor, point, self.frame.body.feet_offset)
                    .then_some((point, tolerance))
            })
        });
        if let Some((goal, tolerance)) = rear.flatten() {
            let clearance = Some(desired_range * 0.5);
            match self.approach(&ground, goal, tolerance, Some(actor), clearance) {
                Err(CutsAcross) => {
                    self.driver.front_until = Some(self.frame.now.saturating_add(REAR_RETRY));
                    self.driver.route = None;
                    self.driver.retry = None;
                    self.driver.edges = Edges::Grounded;
                }
                Ok(guidance) => return guidance,
            }
        }
        self.approach(&ground, actor, desired_range, Some(actor), None)
            .unwrap_or_default()
    }

    /// Walk to a supported EQ point or swim to a permitted water destination.
    pub fn navigate(&mut self, x: f32, y: f32, z: f32, stop_radius: f32) -> Option<Guidance> {
        let point = Vec3::from_array(render_position(WorldPosition {
            x,
            y,
            z,
            heading: 0.,
        }));
        if !point.is_finite() || !stop_radius.is_finite() || stop_radius < 0. {
            self.driver.clear();
            return None;
        }
        let ground = self.start(Destination::Point(point, stop_radius))?;
        if !ground.feet.distance_squared(point).is_finite() {
            self.driver.clear();
            return None;
        }
        let Some(floor) = point_floor(&ground.collision, point).or_else(|| {
            self.frame.swims?;
            ground
                .collision
                .in_swimmable_water(point, self.frame.body.height)
                .then_some(point.y)
        }) else {
            self.driver.failure = Some(GuidanceFailure::UnsupportedHeight);
            return None;
        };
        self.approach(&ground, point.with_y(floor), stop_radius, None, None)
            .unwrap_or_default()
    }

    /// Whether a straight walk leads to `goal`, without a search. A walk that
    /// only comes within `stop` may end at a wall. It is good enough to set
    /// out, but only a walk to the place itself replaces a way already
    /// planned, or the two would take turns. On a slope the walk misses the
    /// place by a little.
    fn clear(&self, ground: &Ground<'_>, goal: Vec3, stop: f32, chase: bool) -> bool {
        const PLACE: f32 = 1.;
        let planned = self.driver.route.is_some() || self.driver.edges != Edges::Grounded;
        let within = if planned { stop.min(PLACE) } else { stop };
        (chase || !planned) && ground.clear_leg(goal, within)
    }

    fn approach(
        &mut self,
        ground: &Ground<'_>,
        goal: Vec3,
        range: f32,
        face: Option<Vec3>,
        clearance: Option<f32>,
    ) -> Result<Option<Guidance>, CutsAcross> {
        let feet = ground.feet;
        let distance = feet.distance(goal);
        if !distance.is_finite() {
            self.driver.clear();
            return Ok(None);
        }
        let flat = (goal - feet).with_y(0.).length();
        let in_range = if face.is_some() {
            ground.reached(goal, range)
        } else {
            point_arrived(flat, goal.y - feet.y, range, 0.)
        };
        if in_range
            && face.is_none_or(|actor| {
                visible(&ground.collision, feet, actor, self.frame.body.feet_offset)
            })
        {
            self.driver.retry = None;
            self.driver.route = None;
            self.driver.edges = Edges::Grounded;
            return Ok(Some(Guidance {
                heading: face.and_then(|actor| pursuit::direction(feet, actor).0),
                advance: false,
                remaining: 0.,
                stroke: None,
            }));
        }
        // Inside the flat radius but on another floor or behind a wall,
        // keep walking. Only the arrival check above can call this close enough.
        let stop = if flat <= range { 0. } else { range };
        // Long legs belong to the bounded planner. Never run an unbounded
        // drop forecast on a policy-supplied coordinate.
        let direct = !in_range && self.clear(ground, goal, stop, face.is_some());
        let (toward, stop) = if direct {
            self.driver.route = None;
            self.driver.edges = Edges::Grounded;
            self.driver.retry = None;
            (goal, stop)
        } else {
            // The planner also uses reach as a height tolerance. A zero
            // stopping distance must not require an exact mesh height.
            // Across a thin wall even that tolerance can include the
            // start. Keep the search radius short of the current feet.
            let reach = if stop > 0. {
                stop
            } else {
                (distance * 0.5).clamp(f32::EPSILON, DETOUR_REACH)
            };
            let Some(next) = self.waypoint(ground, goal, reach) else {
                // Keep turning to fight within reach during a search and the
                // wait after a failed one. Never advance on an unverified leg.
                return Ok(face
                    .filter(|_| self.driver.background.is_some())
                    .map(|actor| Guidance {
                        stroke: None,
                        heading: pursuit::direction(feet, actor).0,
                        advance: false,
                        remaining: distance,
                    }));
            };
            (next, 0.)
        };
        // A detour waypoint can cut across the actor even when the direct
        // rear waypoint lies safely on the near side.
        if let (Some(actor), Some(clearance)) = (face, clearance)
            && cuts_across(feet, toward, actor, clearance)
        {
            return Err(CutsAcross);
        }
        let stroke = self
            .driver
            .route
            .as_ref()
            .and_then(|route| route.stroke(&ground.collision, feet, goal));
        let mut guide = guide_toward(feet, toward, stop);
        guide.stroke = stroke;
        guide.advance |= stroke.is_some();
        Ok(Some(guide))
    }

    fn waypoint(&mut self, ground: &Ground<'_>, goal: Vec3, range: f32) -> Option<Vec3> {
        let edges = self.driver.edges;
        let frame = &self.frame;
        if let Some(retry) = &self.driver.retry {
            if !same_place(retry.goal, goal) {
                self.driver.retry = None;
            } else if frame.now < retry.after {
                return None;
            }
        }
        // A route started farther away may still accept a wider radius.
        // Keep the tighter search even when the detour takes us back out.
        // A detour's own radius follows the distance. Start over only once
        // the feet are inside it, not for every step closer.
        let keep = range.max(DETOUR_REACH.min(ground.feet.distance(goal)));
        if self
            .driver
            .route
            .as_ref()
            .is_some_and(|route| route.reach() > keep)
        {
            self.driver.route = None;
        }
        let strict_breath = !self.driver.recovering();
        let background = &self.driver.background;
        let route = self.driver.route.get_or_insert_with(|| {
            let plan = Plan {
                body: frame.body,
                ledges: walking::ledges(
                    frame.client,
                    frame.world,
                    &frame.body,
                    ground.falls(edges),
                    false,
                    None,
                ),
                ducks: None,
                swims: frame.swims,
                strict_breath,
                doors: Vec::new(),
                ways: Ways::default(),
                mesh: frame.mesh.clone(),
                finish: Finish::Floor,
            };
            plan.build(
                &ground.collision,
                ground.feet,
                goal,
                range,
                background.clone(),
            )
            .0
        });
        route.update_swim_budget(frame.swims);
        let leg = ground.next(route, goal, edges, frame.now);
        let partial = route.partial();
        // A partial route may lead to the water without a way out.
        let leg = match leg {
            Ok(Leg::Toward(_)) if partial && route.includes_swim() => {
                Err("no complete route within swim budget")
            }
            Ok(Leg::Toward(to))
                if (frame.swims.is_none() || !route.includes_swim())
                    && ground
                        .collision
                        .water_entry(ground.feet, to, frame.body.height)
                        .is_some() =>
            {
                Err("water crossing requires a safe swim route")
            }
            other => other,
        };
        match leg {
            Ok(Leg::Toward(point)) => {
                // A partial way may end where the last one did. Only a way
                // to the goal ends the growing waits between searches.
                if !partial {
                    self.driver.retry = None;
                }
                Some(point)
            }
            Ok(Leg::RetryWithDrops) => {
                self.driver.edges = Edges::WithDrops;
                self.driver.route = None;
                None
            }
            Ok(Leg::Searching) => None,
            Ok(Leg::Blocked(reason)) | Err(reason) => {
                self.driver.failure = Some(GuidanceFailure::Route(reason));
                self.driver.route = None;
                self.driver.edges = Edges::Grounded;
                // Count a grounded search and its drop fallback as one
                // failure. Small corrections must not restart the search.
                // A way that ends nearer than any before starts the waits anew.
                let near = ground.feet.distance(goal);
                let last = self.driver.retry.as_ref();
                let nearest = last.map_or(near, |last| last.nearest.min(near));
                let delay = last
                    .filter(|last| near > last.nearest - DETOUR_REACH)
                    .map_or(Duration::from_millis(500), |last| {
                        (last.delay * 2).min(Duration::from_secs(16))
                    });
                self.driver.retry = Some(Retry {
                    goal,
                    nearest,
                    delay,
                    after: frame.now.saturating_add(delay),
                });
                None
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{
        bench::session::{Session, pet, player},
        fixtures::{floor, solid_box},
    };
    use eq_client_core::world_position;

    const BODY: PlayerBody = PlayerBody {
        feet_offset: 3.75,
        height: 6.5,
        size: 6.,
    };

    fn at(x: f32) -> WorldPosition {
        world_position([x, BODY.feet_offset, 0.], 0.)
    }

    fn actor() -> (Session, u64) {
        let mut session = Session::new(true);
        let mut me = player(1);
        me.position = at(0.);
        session.admit(7, me);
        let mut target = pet(2, 1);
        target.race = 1;
        target.gender = 0;
        target.size = BODY.size;
        target.position = at(20.);
        session.spawn_entry(2, target);
        let revision = session.world.spawn(2).unwrap().revision;
        (session, revision)
    }

    fn frame<'a>(session: &'a Session, collision: &'a CollisionWorld) -> Frame<'a> {
        Frame {
            world: &session.world,
            client: InstalledClient::Titanium,
            body: BODY,
            collision,
            mesh: None,
            swims: None,
            airborne: None,
            now: Duration::ZERO,
            instant: std::time::Instant::now(),
        }
    }

    #[test]
    fn in_water_a_failed_bank_stays_skipped_when_air_drops() {
        use eq_client_core::movement::navmesh::Settings;
        let (session, _) = actor();
        let triangles = crate::fixtures::solid_box([-60., -3., -60.].into(), [60., 0., 60.].into());
        let collision = CollisionWorld::new(triangles.clone()).unwrap();
        let mesh = Arc::new(
            NavMesh::build_in(
                &triangles,
                Some(&collision),
                &Settings::walker(BODY.height),
                1,
                &std::sync::atomic::AtomicBool::new(false),
            )
            .unwrap()
            .0,
        );
        let mut driver = Driver::default();
        let step = |budget| Frame {
            swims: Some(budget),
            mesh: Some(mesh.clone()),
            ..frame(&session, &collision)
        };
        driver.frame(step(20.)).start(Destination::Shore).unwrap();
        // The first exit cannot be reached. The second is on our island.
        let exits = Arc::new(std::sync::OnceLock::from(vec![
            Vec3::Y * 80.,
            Vec3::X * 20.,
        ]));
        driver.banks = Some(Banks {
            exits: exits.clone(),
            index: 0,
        });
        for _ in 0..10 {
            driver.frame(step(20.)).recover();
            if driver.failure().is_some() {
                break;
            }
        }
        assert_eq!(driver.banks.as_ref().unwrap().index, 1);
        let guide = driver.frame(step(15.)).recover().unwrap();
        assert!(guide.heading.is_some() && guide.advance);
        assert!(Arc::ptr_eq(&driver.banks.as_ref().unwrap().exits, &exits));
    }

    #[test]
    fn in_water_face_an_attacker_in_reach() {
        let (mut session, _) = actor();
        let mut state = session.world.spawn(2).unwrap().state.clone();
        state.kind = SpawnKind::Npc;
        state.pet_owner = None;
        state.position = at(4.);
        session.spawn_entry(2, state);
        let revision = session.world.spawn(2).unwrap().revision;
        let pool = floor().with_liquids(crate::tests::Pool {
            top: 4.,
            liquid: eq_client_core::movement::Liquid::Water,
        });
        let guide = Driver::default()
            .frame(frame(&session, &pool))
            .stick(2, revision, 5., false)
            .unwrap();
        assert!(guide.heading.is_some() && !guide.advance);
    }

    #[test]
    fn stick_follows_zero_percent_players_and_npcs_until_death() {
        use eq_client_core::{Death, WorldEvent};
        for kind in [SpawnKind::Player, SpawnKind::Npc] {
            let (mut session, _) = actor();
            let mut state = session.world.spawn(2).unwrap().state.clone();
            state.kind = kind;
            state.pet_owner = None;
            state.hp_percent = Some(0);
            session.spawn_entry(2, state);
            let revision = session.world.spawn(2).unwrap().revision;
            let collision = floor();
            let mut driver = Driver::default();
            assert!(
                driver
                    .frame(frame(&session, &collision))
                    .stick(2, revision, 5., false)
                    .unwrap()
                    .advance
            );
            session.news([WorldEvent::Death(Death {
                spawn_id: 2,
                killer_id: 1,
                corpse_id: 2,
                bind_zone_id: 0,
                killing_blow: None,
                corpse_name: None,
            })]);
            let corpse = session.world.spawn(2).unwrap().revision;
            assert_ne!(revision, corpse);
            for key in [revision, corpse] {
                assert!(
                    driver
                        .frame(frame(&session, &collision))
                        .stick(2, key, 5., false)
                        .is_none()
                );
            }
        }
    }

    #[test]
    fn stick_catches_up_even_when_first_requested_between_reports() {
        let (mut session, revision) = actor();
        let mut position = at(20.);
        position.heading = 0.;
        session.news([eq_client_core::WorldEvent::Position {
            spawn_id: 2,
            position,
            velocity: [0.; 3],
            forward: 0.5,
            turn: 0.,
        }]);
        let collision = floor();
        let mut input = frame(&session, &collision);
        input.instant = session.world.spawn(2).unwrap().motion_report().at + Duration::from_secs(1);
        let guide = Driver::default()
            .frame(input)
            .stick(2, revision, 5., false)
            .unwrap();
        assert!((guide.remaining - 26.4).abs() < 0.5, "{}", guide.remaining);
    }

    #[test]
    fn a_stick_turns_in_place_at_range_and_rejects_a_replaced_target() {
        let (mut session, revision) = actor();
        let collision = floor();
        let mut driver = Driver::default();
        let first = driver
            .frame(frame(&session, &collision))
            .stick(2, revision, 5., false)
            .unwrap();
        assert!(first.advance && (first.remaining - 15.).abs() < 1e-4);
        assert!(driver.route.is_none());
        session.place(at(15.));
        let hold = driver
            .frame(frame(&session, &collision))
            .stick(2, revision, 5., false)
            .unwrap();
        assert!(!hold.advance && hold.heading.unwrap().abs() < 1e-4);
        session.place(at(23.));
        let rear = driver
            .frame(frame(&session, &collision))
            .stick(2, revision, 5., true)
            .unwrap();
        // A direct half-turn would take the short path straight through the NPC.
        assert!(rear.advance && (rear.heading.unwrap() - 256.).abs() > 32.);
        session.place(at(16.));
        let hold = driver
            .frame(frame(&session, &collision))
            .stick(2, revision, 5., true)
            .unwrap();
        assert!(!hold.advance && hold.heading.unwrap().abs() < 1e-4);
        let replacement = session.world.spawn(2).unwrap().state.clone();
        session.spawn_entry(2, replacement);
        assert!(
            driver
                .frame(frame(&session, &collision))
                .stick(2, revision, 5., true)
                .is_none()
        );
        assert!(driver.scope.is_none());
    }

    #[test]
    fn a_pull_uses_the_first_floor_below_even_above_normal_standing_height() {
        let (session, _) = actor();
        let mut orc = session.world.spawn(2).unwrap().state.clone();
        orc.race = 54;
        orc.position = WorldPosition {
            x: 292.1,
            y: -392.1,
            z: 6.75,
            heading: 0.,
        };
        let center = Vec3::from_array(render_position(orc.position)).with_y(0.);
        let platform = |height: f32| {
            solid_box(
                center + Vec3::new(-40., height - 1., -40.),
                center + Vec3::new(40., height, 40.),
            )
        };
        let lower = CollisionWorld::new(platform(-12.)).unwrap();
        let mut faces = platform(-12.);
        faces.extend(platform(0.));
        let both = CollisionWorld::new(faces).unwrap();
        let point = |floor: &CollisionWorld, actor: &eq_client_core::SpawnState| {
            let ground = (floor, BODY.height);
            spawn_waypoint(&session.world, InstalledClient::Titanium, ground, actor)
        };
        let goal = point(&both, &orc);
        assert_eq!([goal.x, goal.y, goal.z], [292.1, -392.1, 0.]);
        // Only the lower storey exists here. A fixed point still refuses
        // this height, but a sighting gives the puller a floor to try.
        assert!(point_floor(&lower, Vec3::from_array(render_position(orc.position))).is_none());
        assert!((point(&lower, &orc).z + 12.).abs() < 0.001);
        orc.position.z = -2.;
        assert!((point(&both, &orc).z + 12.).abs() < 0.001);
        let mut seed = 19_u32;
        for _ in 0..256 {
            seed = seed.wrapping_mul(1_664_525).wrapping_add(1_013_904_223);
            orc.position.z = 8. + f32::from((seed >> 24) as u8) / 8.;
            // The bridge beats the floor beneath it, even for a high flyer.
            assert!(point(&both, &orc).z.abs() < 0.001);
        }
        orc.position.x += 80.;
        assert_eq!(point(&both, &orc).z, orc.position.z);
    }

    #[test]
    fn a_pull_over_deep_water_swims_at_the_surface_not_to_the_bed() {
        let (session, _) = actor();
        let mut fish = session.world.spawn(2).unwrap().state.clone();
        fish.position = at(0.);
        let bed = Vec3::from_array(render_position(fish.position)).with_y(-120.);
        let faces = solid_box(bed - Vec3::new(40., 1., 40.), bed + Vec3::new(40., 0., 40.));
        let lake = |liquid| {
            CollisionWorld::new(faces.clone())
                .unwrap()
                .with_liquids(crate::tests::Pool { top: 0., liquid })
        };
        let water = lake(eq_client_core::movement::Liquid::Water);
        let goal = |fish: &eq_client_core::SpawnState, lake: &CollisionWorld| {
            let ground = (lake, BODY.height);
            spawn_waypoint(&session.world, InstalledClient::Titanium, ground, fish).z
        };
        // A swimmer is met where it is, a flyer from the water under it.
        fish.position.z = -30.;
        assert_eq!(goal(&fish, &water), -30.);
        for height in [-1., 3., 15., 90.] {
            fish.position.z = height;
            let feet = goal(&fish, &water);
            assert!((-BODY.height..0.).contains(&feet), "{height}: {feet}");
        }
        // Only water carries a swimmer.
        let lava = lake(eq_client_core::movement::Liquid::Lava);
        assert!((goal(&fish, &lava) + 120.).abs() < 0.001);
    }

    #[test]
    fn a_target_past_the_edge_in_reach_is_no_reason_to_step_down() {
        let (mut session, _) = actor();
        let mut target = session.world.spawn(2).unwrap().state.clone();
        target.position = at(4.);
        session.spawn_entry(2, target);
        let revision = session.world.spawn(2).unwrap().revision;
        let me = Vec3::from_array(render_position(at(0.))) - Vec3::Y * BODY.feet_offset;
        let away = (Vec3::from_array(render_position(at(4.))) - me).with_y(0.);
        let away = away.normalize();
        let across = Vec3::new(away.z, 0., away.x).abs() * 20.;
        // The target hangs over a floor this far below the ledge.
        for drop in [1., 1.9, 2.1, 2.9, 3.5] {
            let (back, edge) = (me - away * 20., me + away * 3.5);
            let mut faces = solid_box(
                back.min(edge) - across - Vec3::Y * 9.,
                back.max(edge) + across,
            );
            let floor = me - Vec3::Y * drop;
            faces.extend(solid_box(
                floor - Vec3::new(60., 1., 60.),
                floor + Vec3::new(60., 0., 60.),
            ));
            let collision = CollisionWorld::new(faces).unwrap();
            let mut driver = Driver::default();
            let guidance = driver
                .frame(frame(&session, &collision))
                .stick(2, revision, 8., false)
                .unwrap();
            assert!(!guidance.advance, "{drop}");
        }
    }

    #[test]
    fn navigate_requires_support_and_stops_at_the_requested_radius() {
        let (mut session, _) = actor();
        let collision = floor();
        let mut driver = Driver::default();
        let walk = |driver: &mut Driver, session: &Session, z| {
            driver
                .frame(frame(session, &collision))
                .navigate(0., 10., z, 2.)
        };
        assert!(walk(&mut driver, &session, f32::NAN).is_none());
        assert!(walk(&mut driver, &session, 50.).is_none());
        let first = walk(&mut driver, &session, BODY.feet_offset).unwrap();
        assert!(first.advance && (first.remaining - 8.).abs() < 1e-4);
        session.place(at(8.));
        let stop = walk(&mut driver, &session, 0.).unwrap();
        assert!(!stop.advance && stop.heading.is_none());
        session.connect(false);
        assert!(walk(&mut driver, &session, 0.).is_none());
        assert!(driver.scope.is_none());
    }

    #[test]
    fn point_arrival_checks_each_limit_without_adding_the_standing_offset_twice() {
        // On the observed slope the straight-line distance was 40.09.
        assert!(point_arrived(39.21, -8.35, 40., 0.));
        assert!(point_arrived(1., 1., 1., 0.));
        assert!(!point_arrived(1.01, 0., 1., point_height_allowance()));
        assert!(!point_arrived(0., -1.01, 1., 0.));
        assert!(point_arrived(0., -5.625, 0.5, point_height_allowance()));
        assert!(!point_arrived(0., 12., 0.5, point_height_allowance()));
    }

    #[test]
    fn point_arrival_inside_flat_range_still_walks_onto_the_next_tread() {
        let mut faces = solid_box(Vec3::new(-10., -1., -10.), Vec3::new(10., 0., 10.));
        faces.extend(solid_box(Vec3::new(0., 0., -10.), Vec3::new(10., 1.5, 10.)));
        let collision = CollisionWorld::new(faces).unwrap();
        let (mut session, _) = actor();
        session.place(at(-0.35));
        let mut driver = Driver::default();
        let leg = driver
            .frame(frame(&session, &collision))
            .navigate(0., 0.35, 1.5, 0.75)
            .unwrap();
        assert!(leg.advance && leg.remaining > 0.);
        let feet = collision.step(Vec3::X * -0.35, Vec3::X * leg.remaining, BODY.height);
        assert!((feet.y - 1.5).abs() < 0.01);
        session.place(world_position(
            (feet + Vec3::Y * BODY.feet_offset).to_array(),
            0.,
        ));
        let end = driver
            .frame(frame(&session, &collision))
            .navigate(0., 0.35, 1.5, 0.75)
            .unwrap();
        assert!(!end.advance);
    }

    #[test]
    fn point_arrival_one_storey_up_takes_the_stairs_inside_the_flat_radius() {
        // Start beside the landing, a short distance across the map but a
        // full flight lower. The stairs run along +X from the far end.
        let mut faces = solid_box(Vec3::new(-30., -1., -30.), Vec3::new(60., 0., 30.));
        for step in 0..14_u8 {
            let x = f32::from(step) * 2.;
            faces.extend(solid_box(
                Vec3::new(x, 0., 0.),
                Vec3::new(x + 2., f32::from(step + 1), 12.),
            ));
        }
        faces.extend(solid_box(Vec3::new(28., 0., 0.), Vec3::new(50., 14., 12.)));
        let collision = CollisionWorld::new(faces).unwrap();
        let (mut session, _) = actor();
        let mut driver = Driver::default();
        let mut feet = Vec3::new(38., 0., -3.);
        let goal = Vec3::new(38., 14., 3.);
        let point = world_position(goal.to_array(), 0.);
        let mut climbed = false;
        for tick in 0..500_u64 {
            session.place(world_position(
                (feet + Vec3::Y * BODY.feet_offset).to_array(),
                0.,
            ));
            let mut input = frame(&session, &collision);
            input.now = Duration::from_millis(tick * 50);
            let leg = driver
                .frame(input)
                .navigate(point.x, point.y, point.z, 6.25);
            if tick == 0 {
                let reach = driver.route.as_ref().unwrap().reach();
                assert!(reach > 0. && reach < 6.25, "landing reach {reach}");
            }
            let Some(leg) = leg else {
                continue;
            };
            if !leg.advance {
                assert!(climbed && (feet.y - goal.y).abs() < 0.01, "{feet:?}");
                assert!((feet - goal).with_y(0.).length() <= 6.25);
                return;
            }
            let yaw = eq_client_core::render_heading(leg.heading.unwrap());
            let stride = Vec3::new(yaw.sin(), 0., yaw.cos()) * leg.remaining.min(0.5);
            feet = collision.step(feet, stride, BODY.height);
            climbed |= (5.0..10.0).contains(&feet.y);
        }
        panic!("never reached the landing from {feet:?}");
    }

    #[test]
    fn shared_camp_height_keeps_a_bridge_separate_from_the_floor_below() {
        let mut faces = solid_box(Vec3::new(-20., -1., -20.), Vec3::new(20., 0., 20.));
        faces.extend(solid_box(Vec3::new(-5., 3.8, -5.), Vec3::new(5., 4., 5.)));
        let collision = CollisionWorld::new(faces).unwrap();
        let support = |y| point_floor(&collision, Vec3::Y * y);
        assert!((support(6.).unwrap() - 4.).abs() < 1e-4);
        assert!(support(3.).unwrap().abs() < 1e-4);
        assert!(support(-1.).is_none());
        assert!(support(11.).is_none());
    }

    #[test]
    fn shared_camp_height_is_independent_of_the_walker() {
        use eq_client_core::movement::navmesh::Settings;
        use std::sync::atomic::AtomicBool;

        let ground = [
            [[-20., 0., -20.], [400., 0., 20.], [400., 0., -20.]],
            [[-20., 0., -20.], [-20., 0., 20.], [400., 0., 20.]],
        ];
        let (mesh, _) =
            NavMesh::build(&ground, &Settings::walker(6.), 1, &AtomicBool::new(false)).unwrap();
        let mesh = Arc::new(mesh);
        let collision = CollisionWorld::new(ground).unwrap();
        let (mut session, _) = actor();
        // Dwarf, human and ogre all receive the same EQ point.
        for (size, offset) in [(4., 2.5), (6., 3.75), (9., 5.625)] {
            let walk = |driver: &mut Driver, session: &Session, tick, z| {
                let mut input = frame(session, &collision);
                input.body = PlayerBody {
                    feet_offset: offset,
                    height: 2. * offset,
                    size,
                };
                input.mesh = Some(mesh.clone());
                input.now = Duration::from_millis(tick * 50_u64);
                driver.frame(input).navigate(0., 20., z, 40.)
            };
            for (distance, z) in [(61., 4.), (41., 4.), (61., 6.), (351., 6.)] {
                let mut driver = Driver::default();
                session.place(world_position([20. + distance, offset, 0.], 0.));
                assert!(walk(&mut driver, &session, 0, 8.).is_none());
                assert_eq!(driver.failure(), Some(GuidanceFailure::UnsupportedHeight));
                let guide = (1..20).find_map(|tick| {
                    let guide = walk(&mut driver, &session, tick, z);
                    assert_eq!(driver.failure(), None, "offset {offset}, Z {z}");
                    guide
                });
                assert!(
                    guide.is_some_and(|g| g.advance && g.heading.is_some()),
                    "{distance}: {guide:?}"
                );
                session.place(world_position([59., offset, 0.], 0.));
                assert!(walk(&mut driver, &session, 21, z).is_some_and(|g| !g.advance));
                assert_eq!(driver.failure(), None);
            }
        }
    }

    #[test]
    fn overhead_targets_need_a_route_even_within_horizontal_reach() {
        let (mut session, _) = actor();
        let mut high = session.world.spawn(2).unwrap().state.clone();
        high.position = at(1.);
        high.position.z += 20.;
        session.spawn_entry(2, high);
        let revision = session.world.spawn(2).unwrap().revision;
        let mut faces = solid_box(Vec3::new(-50., -3., -50.), Vec3::new(50., 0., 50.));
        faces.extend(solid_box(Vec3::new(-4., 18., -5.), Vec3::new(5., 20., 5.)));
        let collision = CollisionWorld::new(faces).unwrap();
        let mut driver = Driver::default();
        let _ = driver
            .frame(frame(&session, &collision))
            .stick(2, revision, 5., false);
        assert!(driver.route.is_some());
        // A new ground destination releases the abandoned search immediately.
        let walk = driver
            .frame(frame(&session, &collision))
            .navigate(0., -12., 0., 1.)
            .unwrap();
        assert!(walk.advance && driver.route.is_none());
    }

    #[test]
    fn a_stall_releases_the_route_and_a_clear_approach_resumes_at_once() {
        let (session, revision) = actor();
        let mut faces = solid_box(Vec3::new(-50., -3., -50.), Vec3::new(50., 0., 50.));
        faces.extend(solid_box(Vec3::new(8., 0., -5.), Vec3::new(10., 12., 5.)));
        let wall = CollisionWorld::new(faces).unwrap();
        let open = floor();
        for chase in [false, true] {
            let mut driver = Driver::default();
            let mut advance = |collision: &CollisionWorld, tick| {
                let mut input = frame(&session, collision);
                input.now = Duration::from_millis(tick * 50_u64);
                let guidance = if chase {
                    driver.frame(input).stick(2, revision, 1., false)
                } else {
                    driver.frame(input).navigate(0., 20., 0., 1.)
                };
                (guidance, driver.blocked())
            };
            let mut walked = false;
            let mut retried = false;
            let mut blocked = None;
            for tick in 0..400 {
                let (guidance, waiting) = advance(&wall, tick);
                if waiting {
                    assert!(guidance.is_none());
                    if retried {
                        blocked = Some(tick);
                        break;
                    }
                    blocked.get_or_insert(tick);
                }
                if guidance.is_some_and(|g| g.advance) {
                    walked = true;
                    retried |= blocked.is_some();
                }
            }
            assert!(walked && retried);
            let (guidance, blocked) = advance(&open, blocked.unwrap() + 1);
            assert!(!blocked && guidance.is_some_and(|g| g.advance && g.remaining > 18.9));
        }
    }

    #[test]
    fn a_nearby_actor_behind_a_wall_requires_a_detour_before_holding_range() {
        let (mut session, revision) = actor();
        let mut faces = solid_box(Vec3::new(-50., -3., -50.), Vec3::new(50., 0., 50.));
        faces.extend(solid_box(Vec3::new(16., 0., -4.), Vec3::new(16.2, 12., 4.)));
        let wall = CollisionWorld::new(faces).unwrap();
        let mut driver = Driver::default();
        let mut feet = Vec3::X * 12.;
        let target = Vec3::X * 20.;
        let range = 9.;
        assert!(!visible(&wall, feet, target, BODY.feet_offset));
        for tick in 0..100 {
            session.place(world_position([feet.x, BODY.feet_offset, feet.z], 0.));
            let mut input = frame(&session, &wall);
            input.now = Duration::from_millis(tick * 50);
            let Some(leg) = driver.frame(input).stick(2, revision, range, false) else {
                continue;
            };
            if !leg.advance {
                assert!(
                    visible(&wall, feet, target, BODY.feet_offset),
                    "stopped behind the wall"
                );
                assert!(feet.distance(target) <= range);
                assert!(leg.heading.is_some() && !driver.blocked());
                return;
            }
            let yaw = eq_client_core::render_heading(leg.heading.unwrap());
            let next = feet + Vec3::new(yaw.sin(), 0., yaw.cos()) * leg.remaining.min(0.5);
            assert!(
                visible(&wall, feet, next, BODY.feet_offset),
                "crossed the wall"
            );
            feet = next;
        }
        panic!("never found a visible stopping point");
    }

    #[test]
    fn entering_range_without_sight_replans_instead_of_finishing_an_old_route() {
        let (mut session, revision) = actor();
        let mut faces = solid_box(Vec3::new(-50., -3., -50.), Vec3::new(50., 0., 50.));
        faces.extend(solid_box(Vec3::new(5., 0., -4.), Vec3::new(5.2, 12., 4.)));
        faces.extend(solid_box(Vec3::new(16., 0., -4.), Vec3::new(16.2, 12., 4.)));
        let wall = CollisionWorld::new(faces).unwrap();
        let mut driver = Driver::default();
        let _ = driver
            .frame(frame(&session, &wall))
            .stick(2, revision, 9., false);
        assert!(driver.route.is_some());
        session.place(at(12.));
        for tick in 1..=20 {
            let mut input = frame(&session, &wall);
            input.now = Duration::from_millis(tick * 50);
            let guidance = driver.frame(input).stick(2, revision, 9., false);
            assert!(
                !driver.blocked(),
                "an old radius accepted the obstructed position"
            );
            if let Some(leg) = guidance {
                assert!(leg.advance && leg.heading.unwrap().abs() > 0.01);
                return;
            }
        }
        panic!("no detour after entering range");
    }

    #[test]
    fn rear_legs_stay_outside_the_target_and_converge_from_both_sides() {
        for side in [-1., 0., 1.] {
            let actor = Vec3::X * 20.;
            let rear = actor - Vec3::X * 7.2;
            let mut feet = actor + Vec3::new(5.1, 0., side);
            for _ in 0..5 {
                let next = actor + around(feet, actor, rear, 7.2);
                assert!((feet - actor).dot(next - actor) > 0.);
                assert!(feet.lerp(next, 0.5).distance(actor) > 4.);
                feet = next;
            }
            assert!(feet.distance(rear) < 0.01);
        }
    }

    #[test]
    fn a_retreat_reaches_its_place_on_a_slope_and_turns_aside_at_a_wall() {
        // A quarter up or down in the direction away from the threat.
        for rise in [-0.25, 0., 0.25] {
            let at = |x: f32, z: f32| [x, x * rise, z];
            let slope = CollisionWorld::new([
                [at(-60., -60.), at(60., 60.), at(60., -60.)],
                [at(-60., -60.), at(-60., 60.), at(60., 60.)],
            ])
            .unwrap();
            let end = retreat(&slope, (Vec3::ZERO, BODY.height), Vec3::X * -5., 24.).unwrap();
            assert!(end.x > 20. && (end.y - end.x * rise).abs() < 0.2, "{end}");
            let (mut session, _) = actor();
            session.place(world_position([0., BODY.feet_offset, 0.], 0.));
            let goal = world_position((end + Vec3::Y * BODY.feet_offset).to_array(), 0.);
            let mut driver = Driver::default();
            let leg = driver
                .frame(frame(&session, &slope))
                .navigate(goal.x, goal.y, goal.z, 2.);
            assert!(leg.is_some_and(|leg| leg.advance), "rise {rise}");
        }
        let mut faces = solid_box(Vec3::new(-50., -3., -50.), Vec3::new(50., 0., 50.));
        faces.extend(solid_box(Vec3::new(4., 0., -50.), Vec3::new(5., 12., 50.)));
        let wall = CollisionWorld::new(faces).unwrap();
        let end = retreat(&wall, (Vec3::ZERO, BODY.height), Vec3::X * -5., 24.).unwrap();
        assert!(end.x < 4. && end.z.abs() > 20., "{end}");
    }

    #[test]
    fn a_rear_approach_cannot_end_across_a_thin_wall() {
        let (mut session, revision) = actor();
        let mut faces = solid_box(Vec3::new(-50., -3., -50.), Vec3::new(50., 0., 50.));
        faces.extend(solid_box(
            Vec3::new(17.8, 0., -30.),
            Vec3::new(18., 12., 30.),
        ));
        let wall = CollisionWorld::new(faces).unwrap();
        let mut driver = Driver::default();
        session.place(at(12.));
        let behind_wall = driver
            .frame(frame(&session, &wall))
            .stick(2, revision, 10., true);
        assert!(behind_wall.is_none_or(|g| g.advance));
        session.place(at(19.));
        let close = driver
            .frame(frame(&session, &wall))
            .stick(2, revision, 10., true);
        assert!(close.is_some_and(|g| !g.advance));
    }

    #[test]
    fn a_rear_point_needs_support_on_the_targets_floor() {
        let mut faces = solid_box(Vec3::new(-30., -15., -10.), Vec3::new(30., -10., 10.));
        faces.extend(solid_box(
            Vec3::new(17., -1., -10.),
            Vec3::new(30., 0., 10.),
        ));
        let collision = CollisionWorld::new(faces).unwrap();
        let actor = Vec3::X * 20.;
        let yaw = std::f32::consts::FRAC_PI_2;
        let (point, stop) = rear_point(&collision, actor, yaw, 10., BODY.feet_offset).unwrap();
        assert!((point.x - 18.).abs() < 1e-4 && point.y.abs() < 1e-4 && stop < 1.);
        assert!(rear_point(&collision, actor, yaw, 40., BODY.feet_offset).is_none());
    }

    #[test]
    fn native_body_keeps_its_shape_for_motion_but_routes_around_the_wall() {
        use crate::{
            body_model::{Identity, NativeBody, Observation},
            fixtures::{HeldRoutes, route_scene},
        };
        use eq_client_assets::{body::DefinitionRadius, regions::RegionKind};
        use std::sync::atomic::AtomicBool;

        let (session, revision) = actor();
        let faces = route_scene(false);
        let plain = CollisionWorld::new(faces.clone()).unwrap();
        let client = InstalledClient::Titanium;
        let settings = crate::clearance::settings(
            client,
            ZoneScale {
                classic_reduced: false,
            },
        );
        let (mesh, _) =
            NavMesh::build_in(&faces, Some(&plain), &settings, 1, &AtomicBool::new(false)).unwrap();
        let sized = mesh.split(settings.sizes);
        let identity = Identity {
            session: 7,
            class: 1,
            form: (1, 0, 6.),
        };
        let native =
            NativeBody::read(DefinitionRadius::for_testing(3.), "", "HUM", identity).unwrap();
        let query = native
            .query(Observation {
                identity,
                client,
                zone_scale: Some(0),
                region: Some(RegionKind::DRY),
                posture: Some(eq_client_core::PostureState::Standing),
                zone: Some(51),
            })
            .unwrap();
        let shaped = query.world(&plain);
        for mesh in [None, Some(sized.for_height(6.).unwrap())] {
            let jobs = Arc::new(HeldRoutes::default());
            let mut driver = Driver::with_background(jobs.clone());
            let step = |driver: &mut Driver, ms| {
                let mut input = frame(&session, &shaped);
                input.body = native.dimensions(Some(0)).unwrap();
                input.now = Duration::from_millis(ms);
                input.mesh.clone_from(&mesh);
                driver.frame(input).stick(2, revision, 3., false)
            };
            for ms in [0, 350] {
                assert!(step(&mut driver, ms).is_some_and(|g| !g.advance && g.heading.is_some()));
            }
            assert!(driver.searching() && !driver.blocked());
            assert_eq!(jobs.run(), 1);
            let guide = step(&mut driver, 400).expect("route around the obstacle");
            assert!(guide.advance && guide.heading.is_some_and(|h| h.abs() > 0.01));
            assert!(!driver.blocked());
            assert!(shaped.body_sphere().is_some() && shaped.body_probe().is_some());
        }
    }

    #[test]
    fn a_pending_detour_cannot_hide_a_clear_approach_to_a_moving_actor() {
        use crate::fixtures::{HeldRoutes, route_scene};

        for behind in [false, true] {
            let (mut session, revision) = actor();
            let wall = CollisionWorld::new(route_scene(false)).unwrap();
            let jobs = Arc::new(HeldRoutes::default());
            let mut driver = Driver::with_background(jobs.clone());
            let stick = |driver: &mut Driver, session: &Session| {
                driver
                    .frame(frame(session, &wall))
                    .stick(2, revision, 3., behind)
            };
            let pending = stick(&mut driver, &session);
            assert!(driver.searching());
            session.news([eq_client_core::WorldEvent::Position {
                spawn_id: 2,
                position: at(-20.),
                velocity: [0.; 3],
                forward: 0.,
                turn: 0.,
            }]);
            let guide = stick(&mut driver, &session).expect("clear near side");
            assert!(guide.advance && (guide.remaining - 17.).abs() < 0.01);
            assert!(!driver.searching());
            assert_eq!(jobs.run(), 1);
            assert_eq!(stick(&mut driver, &session).unwrap().heading, guide.heading);
            assert!(pending.is_some_and(|g| !g.advance && g.heading.is_some()));
        }
    }

    #[test]
    fn a_clear_approach_on_uneven_ground_needs_no_search() {
        use crate::fixtures::HeldRoutes;

        // Cells of five units with a bump of up to a unit at each corner.
        let height = |x: i16, z: i16| f32::from((x * 7 + z * 13).rem_euclid(5)) * 0.25;
        let corner = |x: i16, z: i16| [f32::from(x) * 5., height(x, z), f32::from(z) * 5.];
        let mut faces = Vec::new();
        for x in -10..10 {
            for z in -10..10 {
                let [a, b, c, d] = [
                    corner(x, z),
                    corner(x + 1, z),
                    corner(x, z + 1),
                    corner(x + 1, z + 1),
                ];
                faces.extend([[a, c, d], [a, d, b]]);
            }
        }
        faces.extend(solid_box(Vec3::new(8., -1., -6.), Vec3::new(8.2, 12., 6.)));
        let ground = CollisionWorld::new(faces).unwrap();
        let stand = |x: f32, z: f32| {
            let floor = ground.ground(Vec3::new(x, 5., z), 0., 10.).unwrap();
            world_position([x, floor + BODY.feet_offset, z], 0.)
        };
        let (mut session, revision) = actor();
        session.place(stand(0.3, 0.2));
        for behind in [false, true] {
            let jobs = Arc::new(HeldRoutes::default());
            let mut driver = Driver::with_background(jobs.clone());
            for step in 0..24_u8 {
                let (sin, cos) = (f32::from(step) * 0.26).sin_cos();
                // Every other place lies behind the wall and leaves a search
                // pending. It must not hide the clear way to the next one.
                let blocked = step % 2 == 0;
                let at = if blocked {
                    stand(20., 0.)
                } else {
                    stand(-20. - 8. * cos.abs(), 20. * sin)
                };
                session.news([eq_client_core::WorldEvent::Position {
                    spawn_id: 2,
                    position: at,
                    velocity: [0.; 3],
                    forward: 0.,
                    turn: 0.,
                }]);
                let guide = driver
                    .frame(frame(&session, &ground))
                    .stick(2, revision, 5., behind)
                    .unwrap();
                assert_eq!(
                    (guide.advance, driver.searching()),
                    (!blocked, blocked),
                    "{step} {behind}"
                );
            }
        }
    }

    #[test]
    fn a_displaced_opponent_replaces_a_pending_search_even_if_still_blocked() {
        use crate::fixtures::{HeldRoutes, route_scene};
        let (mut session, revision) = actor();
        let wall = CollisionWorld::new(route_scene(true)).unwrap();
        let jobs = Arc::new(HeldRoutes::default());
        let mut driver = Driver::with_background(jobs.clone());
        for x in [20., 20.25, -20.] {
            session.news([eq_client_core::WorldEvent::Position {
                spawn_id: 2,
                position: at(x),
                velocity: [0.; 3],
                forward: 0.,
                turn: 0.,
            }]);
            let g = driver
                .frame(frame(&session, &wall))
                .stick(2, revision, 3., false)
                .unwrap();
            assert!(!g.advance && driver.searching());
        }
        assert_eq!(jobs.run(), 2);
    }

    #[test]
    fn an_unreachable_opponent_is_faced_with_ever_longer_waits_between_searches() {
        use crate::fixtures::HeldRoutes;

        let (mut session, revision) = actor();
        let mut faces = solid_box(Vec3::new(-20., -3., -20.), Vec3::new(40., 0., 20.));
        for (low, high) in [
            (Vec3::new(14., 0., -6.), Vec3::new(14.2, 12., 6.)),
            (Vec3::new(26., 0., -6.), Vec3::new(26.2, 12., 6.)),
            (Vec3::new(14., 0., 6.), Vec3::new(26.2, 12., 6.2)),
            (Vec3::new(14., 0., -6.2), Vec3::new(26.2, 12., -6.)),
        ] {
            faces.extend(solid_box(low, high));
        }
        let walls = CollisionWorld::new(faces).unwrap();
        let jobs = Arc::new(HeldRoutes::default());
        let mut driver = Driver::with_background(jobs.clone());
        let mut feet = Vec3::X * 2.;
        let mut searches = 0;
        for tick in 0..600 {
            session.place(world_position([feet.x, BODY.feet_offset, feet.z], 0.));
            let mut input = frame(&session, &walls);
            input.now = Duration::from_millis(tick * 50);
            let guide = driver.frame(input).stick(2, revision, 5., false).unwrap();
            let yaw = eq_client_core::render_heading(guide.heading.unwrap());
            if guide.advance {
                feet += Vec3::new(yaw.sin(), 0., yaw.cos()) * guide.remaining.min(1.);
            }
            searches += jobs.run();
        }
        // The partial way ends at the wall. Half a minute allows waits of
        // 0.5, 1, 2, 4, 8 and 16 seconds, not a search every half second.
        assert!((2..=9).contains(&searches), "{searches} searches");
        assert!(feet.distance(Vec3::X * 20.) > 5.);
    }

    #[test]
    fn route_view_keeps_current_door_geometry() {
        use crate::fixtures::HeldRoutes;
        use eq_client_core::movement::{BodySphere, CollisionMesh};

        let (session, revision) = actor();
        let mut scene = floor().with_body_sphere(BodySphere::new(1.4, 3., 1.9));
        let gate =
            CollisionMesh::new(solid_box(Vec3::new(8., 0., -5.), Vec3::new(10., 12., 5.))).unwrap();
        scene.set_door_obstacles(vec![(4, Arc::new(gate))]);
        let jobs = Arc::new(HeldRoutes::default());
        let mut driver = Driver::with_background(jobs.clone());
        assert!(
            driver
                .frame(frame(&session, &scene))
                .stick(2, revision, 1., false)
                .is_some_and(|g| !g.advance && g.heading.is_some())
        );
        assert!(driver.searching());
        // Opening the door supersedes the pending search automatically.
        scene.set_door_obstacles(Vec::new());
        assert!(
            driver
                .frame(frame(&session, &scene))
                .stick(2, revision, 1., false)
                .is_some_and(|g| g.advance)
        );
        assert_eq!(jobs.run(), 1);
        assert!(!driver.searching());
    }

    #[test]
    fn point_walk_measures_the_detour_only_for_its_own_destination() {
        let (session, _) = actor();
        let mut faces = solid_box(Vec3::new(-50., -3., -50.), Vec3::new(50., 0., 50.));
        faces.extend(solid_box(Vec3::new(8., 0., -5.), Vec3::new(10., 12., 5.)));
        let collision = CollisionWorld::new(faces).unwrap();
        let mut driver = Driver::default();
        let goal = at(20.);
        let destination = [goal.x, goal.y, goal.z];
        let ground = Ground::new(
            &session.world,
            InstalledClient::Titanium,
            BODY,
            &collision,
            None,
            false,
        )
        .unwrap()
        .as_capsule();
        assert!(driver.walk_distance(at(0.), &ground, destination).is_none());
        for tick in 0..20 {
            let mut input = frame(&session, &collision);
            input.now = Duration::from_millis(tick * 50);
            if driver
                .frame(input)
                .navigate(goal.x, goal.y, goal.z, 1.)
                .is_some()
            {
                break;
            }
        }
        assert!(driver.point_distance(at(0.), destination).unwrap() > 20.);
        assert!(driver.walk_distance(at(0.), &ground, destination).unwrap() > 20.);
        assert!(driver.point_distance(at(0.), [0.; 3]).is_none());
        driver.clear();
        assert!(driver.point_distance(at(0.), destination).is_none());
    }

    #[test]
    fn a_wall_needs_a_waypoint_and_cancel_drops_the_search() {
        let (session, revision) = actor();
        let mut faces = solid_box(Vec3::new(-50., -3., -50.), Vec3::new(50., 0., 50.));
        faces.extend(solid_box(Vec3::new(8., 0., -5.), Vec3::new(10., 12., 5.)));
        let collision = CollisionWorld::new(faces).unwrap();
        let mut driver = Driver::default();
        let mut found = None;
        for tick in 0..20 {
            let mut input = frame(&session, &collision);
            input.now = Duration::from_millis(tick * 50);
            if let Some(leg) = driver.frame(input).stick(2, revision, 1., false) {
                found = leg.heading;
                break;
            }
        }
        assert!(driver.route.is_some());
        assert!(found.is_some_and(|heading| heading.abs() > 0.01));
        assert!(driver.pursuit_distance(at(0.)).unwrap() > 20.);
        driver.clear();
        assert!(driver.pursuit_distance(at(0.)).is_none());
        assert!(driver.route.is_none() && driver.scope.is_none());
    }

    #[test]
    fn nearby_thin_wall_still_needs_a_search_inside_the_detour_reach() {
        let (mut session, revision) = actor();
        session.place(at(18.6));
        let mut faces = solid_box(Vec3::new(-30., -3., -30.), Vec3::new(30., 0., 30.));
        faces.extend(solid_box(
            Vec3::new(19.2, 0., -4.),
            Vec3::new(19.3, 12., 4.),
        ));
        let wall = CollisionWorld::new(faces).unwrap();
        let mut driver = Driver::default();
        let leg = (0..20).find_map(|tick| {
            let mut input = frame(&session, &wall);
            input.now = Duration::from_millis(tick * 50);
            driver.frame(input).stick(2, revision, 9., false)
        });
        assert!(leg.is_some_and(|g| g.advance), "{:?}", driver.failure());
    }

    #[test]
    fn unreachable_chases_space_out_searches_and_retry_when_the_actor_moves() {
        use crate::fixtures::{HeldRoutes, route_scene};

        let (mut session, revision) = actor();
        let collision = CollisionWorld::new(route_scene(true)).unwrap();
        let airborne = AirborneController::default();
        let jobs = Arc::new(HeldRoutes::default());
        let mut driver = Driver::with_background(jobs.clone());
        let mut step = |ms, x| {
            session.news([eq_client_core::WorldEvent::Position {
                spawn_id: 2,
                position: at(x),
                velocity: [0.; 3],
                forward: 0.,
                turn: 0.,
            }]);
            let mut input = frame(&session, &collision);
            input.airborne = Some(&airborne);
            input.now = Duration::from_millis(ms);
            let guidance = driver.frame(input).stick(2, revision, 3., false);
            assert!(guidance.is_none_or(|g| !g.advance && g.heading.is_some()));
            assert_ne!(driver.searching(), driver.blocked());
            jobs.run()
        };
        let mut now = 0;
        for delay in [500, 1_000, 2_000, 4_000, 8_000, 16_000, 16_000] {
            assert_eq!(step(now, 20.), 1, "ground search at {now}");
            assert_eq!(step(now + 50, 20.), 0);
            assert_eq!(step(now + 100, 20.), 1, "try safe drops before waiting");
            now += 150;
            assert_eq!(step(now, 20.), 0);
            assert_eq!(step(now + 50, 20.2), 0, "minor position correction");
            assert_eq!(step(now + delay - 1, 20.), 0, "wait {delay} ms");
            now += delay;
        }
        // At the cap, move the target one frame after the next failure.
        for x in [20., 24.] {
            assert_eq!(step(now, x), 1, "new search at {x}");
            assert_eq!(step(now + 50, x), 0);
            assert_eq!(step(now + 100, x), 1);
            assert_eq!(step(now + 150, x), 0);
            now += 200;
        }
        assert_eq!(step(now + 450, 24.), 1, "restart at the shortest delay");
    }

    // A slightly different mesh height must not send a short detour to the grid.
    #[test]
    fn a_target_in_range_behind_a_wall_on_a_slope_needs_no_search_of_the_whole_floor() {
        use std::sync::atomic::AtomicBool;
        const RISE: f32 = 0.035;
        let mut faces = solid_box(Vec3::new(-60., -3., -60.), Vec3::new(60., 0., 60.));
        faces.extend(solid_box(Vec3::new(4.5, 0., -8.), Vec3::new(4.8, 12., 8.)));
        for corner in faces.iter_mut().flatten() {
            corner[1] += corner[0] * RISE;
        }
        let collision = CollisionWorld::new(faces.clone()).unwrap();
        let settings = crate::clearance::settings(
            InstalledClient::Titanium,
            ZoneScale {
                classic_reduced: false,
            },
        );
        let stop = AtomicBool::new(false);
        let (mesh, _) = NavMesh::build_in(&faces, Some(&collision), &settings, 2, &stop).unwrap();
        let mesh = mesh.split(settings.sizes).for_height(BODY.height).unwrap();
        let (mut session, _) = actor();
        let mut target = session.world.spawn(2).unwrap().state.clone();
        target.position = world_position([9., 9. * RISE + BODY.feet_offset, 0.], 0.);
        session.spawn_entry(2, target);
        let revision = session.world.spawn(2).unwrap().revision;
        let mut driver = Driver::default();
        let (mut feet, mut work, mut arrived) = (Vec3::ZERO, 0, false);
        for tick in 0..200_u32 {
            feet.y = feet.x * RISE;
            session.place(world_position(
                [feet.x, feet.y + BODY.feet_offset, feet.z],
                0.,
            ));
            let now = Frame {
                mesh: Some(mesh.clone()),
                now: Duration::from_millis(50) * tick,
                ..frame(&session, &collision)
            };
            let guide = driver.frame(now).stick(2, revision, 12., false);
            if let Some((looked, _)) = driver.route.as_ref().and_then(Route::searched) {
                work = work.max(looked);
            }
            let Some(guide) = guide else { continue };
            if !guide.advance {
                arrived = true;
                break;
            }
            let yaw = eq_client_core::render_heading(guide.heading.unwrap());
            feet += Vec3::new(yaw.sin(), 0., yaw.cos()) * guide.remaining.clamp(0.1, 1.1);
        }
        assert!(arrived, "stopped at {feet:?}");
        assert!(work < 500, "looked at {work} places for a way of 20 units");
    }

    #[test]
    fn a_target_coming_closer_behind_a_wall_keeps_the_search_under_way() {
        use crate::fixtures::HeldRoutes;
        let (mut session, revision) = actor();
        session.place(at(17.));
        let mut faces = solid_box(Vec3::new(-30., -3., -30.), Vec3::new(30., 0., 30.));
        faces.extend(solid_box(
            Vec3::new(17.8, 0., -4.),
            Vec3::new(17.9, 12., 4.),
        ));
        let wall = CollisionWorld::new(faces).unwrap();
        let jobs = Arc::new(HeldRoutes::default());
        let mut driver = Driver::with_background(jobs.clone());
        for (tick, x) in [19.8, 19.7, 19.6, 19.5, 19.4].into_iter().enumerate() {
            session.news([eq_client_core::WorldEvent::Position {
                spawn_id: 2,
                position: at(x),
                velocity: [0.; 3],
                forward: 0.,
                turn: 0.,
            }]);
            let mut input = frame(&session, &wall);
            input.now = Duration::from_millis(tick as u64 * 50);
            assert!(
                driver
                    .frame(input)
                    .stick(2, revision, 9., false)
                    .is_some_and(|g| !g.advance && g.heading.is_some())
            );
            assert!(driver.searching());
        }
        assert_eq!(jobs.run(), 1, "one search for one detour");
    }

    /// Walk each rear leg in small steps until the driver has settled.
    fn walk_behind(mut feet: Vec3, walls: &[(Vec3, Vec3)]) -> (Vec3, f32) {
        const RANGE: f32 = 10.;
        let (mut session, revision) = actor();
        let mut faces = solid_box(Vec3::new(-60., -3., -60.), Vec3::new(90., 0., 60.));
        for (low, high) in walls {
            faces.extend(solid_box(*low, *high));
        }
        let world = CollisionWorld::new(faces).unwrap();
        let target = Vec3::X * 20.;
        let mut driver = Driver::default();
        let (mut nearest, mut holds) = (f32::MAX, 0);
        for tick in 0..600 {
            session.place(world_position(
                [feet.x, feet.y + BODY.feet_offset, feet.z],
                0.,
            ));
            let mut input = frame(&session, &world);
            input.now = Duration::from_millis(tick * 50);
            let leg = driver.frame(input).stick(2, revision, RANGE, true);
            holds = match leg {
                Some(leg) if !leg.advance => holds + 1,
                _ => 0,
            };
            // Longer than the pause before the next attempt to get behind.
            if holds > 80 {
                assert!(visible(&world, feet, target, BODY.feet_offset));
                assert!(feet.distance(target) <= RANGE);
                return (feet - target, nearest);
            }
            if let Some(leg) = leg.filter(|leg| leg.advance) {
                let yaw = eq_client_core::render_heading(leg.heading.unwrap());
                let next = feet + Vec3::new(yaw.sin(), 0., yaw.cos()) * leg.remaining.min(1.);
                assert!(visible(&world, feet, next, BODY.feet_offset));
                feet = next;
            }
            nearest = nearest.min(feet.distance(target));
        }
        panic!("never settled in melee range, stopped at {feet}");
    }

    #[test]
    fn a_long_wall_beside_the_target_does_not_stop_the_way_around_it() {
        // The end of the wall lies beyond the target, but the leg along the
        // other side of the wall never comes near it.
        let wall = (Vec3::new(0., 0., 3.), Vec3::new(60., 12., 3.2));
        let (place, nearest) = walk_behind(Vec3::new(50., 0., 8.), &[wall]);
        assert!(place.x < 0. && nearest > 5., "{place} {nearest}");
    }

    #[test]
    fn a_target_backed_against_a_wall_is_not_walked_through() {
        for gap in [1., 2., 4., 7.] {
            let wall = (
                Vec3::new(19.8 - gap, 0., -30.),
                Vec3::new(20. - gap, 12., 30.),
            );
            let (_, nearest) = walk_behind(Vec3::new(28., 0., 0.), &[wall]);
            assert!(nearest > 5., "{gap} behind: came within {nearest}");
        }
    }
}
