//! Engine-free steering for one admitted character. A host supplies a fresh
//! frame of collision and actor evidence and applies the result through its
//! normal turn, stride, posture and movement gates.
use crate::{
    PlayerBody,
    pursuit::{self, Chase, Edges, Ground, Leg},
    walking::{self, Finish, Moves, Plan, Ways},
};
use eq_client_assets::{scale::ZoneScale, ui::InstalledClient};
use eq_client_core::{
    SpawnKind, WorldPosition,
    movement::{AirborneController, CollisionWorld, Route, navmesh::NavMesh},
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
}

/// Current geometry. The host must clear the driver when replacing the
/// connection or zone collision, even if an admission number repeats.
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
    /// Time since the start of the simulation.
    pub now: Duration,
}

#[derive(PartialEq)]
enum Destination {
    Actor(u16, u64, f32, bool),
    Point(Vec3, f32),
}

#[derive(PartialEq)]
struct Scope {
    admission: u64,
    moves: Moves,
    body: [f32; 3],
    destination: Destination,
}

/// Persistent pursuit and search state for one character.
#[derive(Default)]
pub struct Driver {
    scope: Option<Scope>,
    mesh: Option<Arc<NavMesh>>,
    seen: Option<(WorldPosition, Duration)>,
    route: Option<Route>,
    edges: Edges,
}

impl Driver {
    /// Release all pending geometry and carry on idle or loss of authority.
    pub fn clear(&mut self) {
        *self = Self::default();
    }

    /// Bind this step to the current admission and geometry.
    pub fn frame<'a>(&'a mut self, frame: Frame<'a>) -> Step<'a> {
        Step {
            driver: self,
            frame,
        }
    }
}

/// Borrow of one simulation step. A missing result means stop immediately,
/// including while searching. Never retain the preceding guidance.
pub struct Step<'a> {
    driver: &'a mut Driver,
    frame: Frame<'a>,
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
        let ground = Ground::new(world, client, body, collision, airborne, false)?;
        ground.feet.is_finite().then_some(ground)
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
                && matches!(actor.kind, SpawnKind::Player | SpawnKind::Npc)
                && actor.hp_percent != Some(0)
                && world.can_see(actor)
        }) else {
            self.driver.clear();
            return None;
        };
        let ground = self.start(Destination::Actor(id, revision, desired_range, behind))?;
        let Chase::Aim(carried) = pursuit::chase(
            world,
            Some(id),
            &mut self.driver.seen,
            self.frame.now,
            Duration::MAX,
        )
        .ok()?
        else {
            return None;
        };
        let scale = self.frame.client.model_scale();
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
        let actor = pursuit::spawn_goal(
            Some(&ground.collision),
            Vec3::from_array(render_position(carried)),
            offset,
            size,
        );
        let (goal, range) = if behind && desired_range > 0. {
            // Keep a fifth of the separation as arrival tolerance. Within
            // that circle the player is behind and within desired_range.
            let yaw = eq_client_core::render_heading(carried.heading);
            let rear = actor - Vec3::new(yaw.sin(), 0., yaw.cos()) * (desired_range * 0.8);
            (rear, desired_range * 0.2)
        } else {
            (actor, desired_range)
        };
        self.approach(&ground, goal, range, Some(actor))
    }

    /// Walk to an EQ point on a verified floor. A reported origin may sit
    /// above its support by the player's feet offset.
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
        let floor = ground
            .collision
            .ground(point, 0.5, self.frame.body.feet_offset + 0.5)?;
        self.approach(&ground, point.with_y(floor), stop_radius, None)
    }

    fn approach(
        &mut self,
        ground: &Ground<'_>,
        goal: Vec3,
        range: f32,
        face: Option<Vec3>,
    ) -> Option<Guidance> {
        let feet = ground.feet;
        if !goal.is_finite() || !feet.distance_squared(goal).is_finite() {
            self.driver.clear();
            return None;
        }
        let arrived = if face.is_some() {
            ground.reached(goal, range)
        } else {
            walking::reached(feet, goal, range)
        };
        if arrived {
            self.driver.route = None;
            self.driver.edges = Edges::Grounded;
            return Some(Guidance {
                heading: face.and_then(|actor| pursuit::direction(feet, actor).0),
                advance: false,
                remaining: 0.,
            });
        }
        // Long legs belong to the bounded planner. Never run an unbounded
        // drop forecast on a policy-supplied coordinate.
        let direct = self.driver.route.is_none()
            && self.driver.edges == Edges::Grounded
            && feet.distance(goal) <= 200.
            && ground.direct(goal, range).is_ok();
        let (toward, stop) = if direct {
            (goal, range)
        } else {
            (self.waypoint(ground, goal, range)?, 0.)
        };
        let (heading, distance) = pursuit::direction(feet, toward);
        Some(Guidance {
            heading,
            advance: heading.is_some() && pursuit::runs(Some(distance), stop),
            remaining: (distance - stop).max(0.),
        })
    }

    fn waypoint(&mut self, ground: &Ground<'_>, goal: Vec3, range: f32) -> Option<Vec3> {
        let edges = self.driver.edges;
        let frame = &self.frame;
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
                swims: None,
                doors: Vec::new(),
                ways: Ways::default(),
                mesh: frame.mesh.clone(),
                finish: Finish::Floor,
            };
            plan.build(&ground.collision, ground.feet, goal, range, None)
                .0
        });
        match ground.next(route, goal, edges, frame.now) {
            Ok(Leg::Toward(point)) => Some(point),
            Ok(Leg::RetryWithDrops) => {
                self.driver.edges = Edges::WithDrops;
                self.driver.route = None;
                None
            }
            Ok(Leg::Searching | Leg::Blocked) | Err(_) => None,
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
            airborne: None,
            now: Duration::ZERO,
        }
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
        assert!(rear.advance && (rear.heading.unwrap() - 256.).abs() < 1e-4);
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
        assert!(driver.seen.is_none());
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
        driver.clear();
        assert!(driver.route.is_none() && driver.seen.is_none());
    }
}
