//! Chase the position the client draws, using the ordinary walker's feet,
//! drop checks and route planner. This module never moves a player.
use crate::{PlayerBody, body_model, drops, stance, walking::Walk};
use eq_client_assets::ui::InstalledClient;
use eq_client_core::{
    SpawnKind, WorldPosition,
    movement::{AirborneController, CollisionWorld, MAX_GROUNDED_STEP, Route, RouteStep},
    render_position,
    world::ClientWorld,
};
use glam::Vec3;
use std::time::Duration;

/// Result of tracking one script chase.
#[derive(Debug, PartialEq)]
pub enum Chase {
    /// The NPC died or left.
    Caught,
    /// The chase ended while the target was still alive.
    OutOfTime,
    /// The position carried from the last report.
    Aim(WorldPosition),
}

/// Track the last report using the same carry as a drawn spawn. The host
/// must bind the admission and revision before acting on this position.
///
/// # Errors
/// A chase needs the spawn ID captured when it started.
pub fn chase(
    world: &ClientWorld,
    awaited: Option<u16>,
    seen: &mut Option<(WorldPosition, Duration)>,
    elapsed: Duration,
    limit: Duration,
) -> Result<Chase, &'static str> {
    let id = awaited.ok_or("chase needs a target")?;
    let spawn = match world.spawn(id) {
        Some(spawn) if spawn.state.kind != SpawnKind::NpcCorpse => spawn,
        _ => return Ok(Chase::Caught),
    };
    if elapsed >= limit {
        return Ok(Chase::OutOfTime);
    }
    let origin = spawn.reported_position();
    let since = match *seen {
        Some((position, at)) if position == origin => at,
        _ => {
            *seen = Some((origin, elapsed));
            elapsed
        }
    };
    Ok(Chase::Aim(
        spawn
            .carried_since(world.generation(), elapsed.saturating_sub(since))
            .position,
    ))
}

/// Never pursue a replacement under the original spawn number.
///
/// # Errors
/// The spawn must still be present in the original admission and revision.
pub fn pinned(
    world: &ClientWorld,
    id: u16,
    identity: Option<(u64, u64)>,
) -> Result<&eq_client_core::world::Spawn, &'static str> {
    let spawn = world.spawn(id).ok_or("chase lost its original target")?;
    if identity.is_none() || identity != world.session_id().map(|session| (session, spawn.revision))
    {
        return Err("chase target or admission was replaced");
    }
    Ok(spawn)
}

/// The EQ heading and flat distance from a render origin to an EQ point.
/// Coincident horizontal positions have no preferred heading.
pub fn guide(from: Vec3, goal: WorldPosition) -> (Option<f32>, f32) {
    direction(from, Vec3::from_array(render_position(goal)))
}

pub(crate) fn direction(from: Vec3, to: Vec3) -> (Option<f32>, f32) {
    let delta = (to - from).with_y(0.);
    let distance = delta.length();
    let heading =
        (distance > f32::EPSILON).then(|| eq_client_core::world_heading(delta.x.atan2(delta.z)));
    (heading, distance)
}

/// Advance only outside the requested stop range.
pub fn runs(distance: Option<f32>, range: f32) -> bool {
    distance.is_some_and(|distance| distance > range)
}

/// Infer the soles of a drawn spawn from the same model dimensions as the
/// renderer, correcting to nearby support when the zone offers it.
pub fn spawn_goal(floors: Option<&CollisionWorld>, reported: Vec3, offset: f32, size: f32) -> Vec3 {
    let soles = reported - Vec3::Y * offset;
    floors.map_or(soles, |floors| {
        soles.with_y(eq_client_core::grounded_soles(floors, soles, size))
    })
}

/// Search continuous ground before accepting an ordinary harmless descent.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Edges {
    /// Prefer a continuous floor such as a ramp.
    #[default]
    Grounded,
    /// The grounded route failed and a fall controller is available.
    WithDrops,
}

/// What to do with a prepared route on this movement frame.
#[derive(Debug, PartialEq)]
pub enum Leg {
    /// Wait for the route search without holding forward.
    Searching,
    /// Rebuild the route with fall edges and keep per-leg damage checks.
    RetryWithDrops,
    /// Walk toward this verified waypoint in render coordinates.
    Toward(Vec3),
    /// The route stopped short or stalled.
    Blocked(&'static str),
}

/// Current pose and disposable collision view for a single pursuit step.
pub struct Ground<'a> {
    world: &'a ClientWorld,
    client: InstalledClient,
    body: PlayerBody,
    /// Collision view at the observed posture.
    pub collision: CollisionWorld,
    /// The body's own movement view, while `collision` is the capsule's.
    own: Option<CollisionWorld>,
    /// Player feet in render coordinates.
    pub feet: Vec3,
    height: f32,
    falling: bool,
    falls: bool,
    allow_drops: bool,
}

impl<'a> Ground<'a> {
    /// Build from a current player. Fall simulation and consent to damaging
    /// drops are separate inputs.
    pub fn new(
        world: &'a ClientWorld,
        client: InstalledClient,
        body: PlayerBody,
        collision: &CollisionWorld,
        airborne: Option<&AirborneController>,
        allow_drops: bool,
    ) -> Option<Self> {
        let player = world.player()?;
        let height = stance::movement_height(client, world, &body, world.posture(player.spawn_id));
        let feet = Vec3::from_array(render_position(player.position)) - Vec3::Y * body.feet_offset;
        Some(Self {
            world,
            client,
            body,
            collision: collision.clone().with_collision_height(height),
            own: None,
            feet,
            height,
            falling: airborne.is_some_and(|state| state.peak().is_some()),
            falls: airborne.is_some(),
            allow_drops,
        })
    }

    /// Probe and plan with the walking capsule, like a route. Keep the
    /// player's own body for the way it walks without one.
    #[must_use]
    pub fn as_capsule(mut self) -> Self {
        self.own = (self.collision.body_sphere().is_some()).then(|| self.collision.clone());
        self.collision = self.collision.without_body_model();
        self
    }

    /// Horizontal proximity alone cannot finish a chase on another floor.
    pub fn reached(&self, goal: Vec3, range: f32) -> bool {
        (goal - self.feet).with_y(0.).length() <= range
            && (goal.y - self.feet.y).abs() <= MAX_GROUNDED_STEP
    }

    /// Whether to permit fall edges on the next route search.
    pub fn falls(&self, edges: Edges) -> bool {
        self.falls && (self.allow_drops || edges == Edges::WithDrops)
    }

    fn probe(&self, collision: &CollisionWorld, to: Vec3) -> Result<Vec3, &'static str> {
        drops::leg(
            collision,
            self.world,
            self.client,
            self.body,
            self.feet,
            to,
            self.allow_drops,
        )
    }

    /// Preserve direction during a fall. Otherwise probe all the way to the
    /// target before choosing direct pursuit over route search. Nothing
    /// watches a direct walk for progress, so the body that takes the steps
    /// has to get there too. It can catch under a leaning trunk that the
    /// capsule passes.
    ///
    /// # Errors
    /// Returns the reason a direct leg needs a safe route instead.
    pub fn direct(&self, goal: Vec3, range: f32) -> Result<(), &'static str> {
        if self.falling {
            return Ok(());
        }
        let floor = self.collision.support(goal).is_some();
        for collision in std::iter::once(&self.collision).chain(&self.own) {
            let end = self.probe(collision, goal)?;
            if (end - goal).with_y(0.).length() > range
                || floor && (end.y - goal.y).abs() > MAX_GROUNDED_STEP
            {
                return Err("chase target is on a different floor");
            }
        }
        Ok(())
    }

    /// The bounded straight leg used by both navigation and checkpoint measurement.
    pub(crate) fn clear_leg(&self, goal: Vec3, within: f32) -> bool {
        self.feet.distance(goal) <= 200.
            && self
                .collision
                .water_entry(self.feet, goal, self.body.height)
                .is_none()
            && self.direct(goal, within).is_ok()
    }

    /// Step an existing route after checking immediate arrival. A chase
    /// neither operates doors nor rides lifts.
    ///
    /// # Errors
    /// Refuses an unsafe leg or an interaction that the host cannot perform.
    pub fn next(
        &self,
        route: &mut Route,
        goal: Vec3,
        edges: Edges,
        now: Duration,
    ) -> Result<Leg, &'static str> {
        let routed = body_model::route_world(self.client, &self.collision);
        let walk = Walk {
            feet: self.feet,
            height: self.height,
            falling: self.falling,
            goal,
            now,
        };
        let next = walk.next(route, &routed, false);
        if edges == Edges::Grounded
            && !self.allow_drops
            && self.falls
            && (route.partial() || matches!(next, RouteStep::Unreachable | RouteStep::Stalled))
        {
            return Ok(Leg::RetryWithDrops);
        }
        match next {
            RouteStep::Searching => Ok(Leg::Searching),
            RouteStep::Toward(toward) => {
                if !self.falling && route.stroke(&routed, self.feet, goal).is_none() {
                    self.probe(&self.collision, toward)?;
                }
                Ok(Leg::Toward(toward))
            }
            RouteStep::Arrived => Ok(Leg::Blocked("route ended short of the target")),
            RouteStep::Unreachable => Ok(Leg::Blocked("no safe route to the target")),
            RouteStep::Stalled => Ok(Leg::Blocked("route stalled after replanning")),
            RouteStep::OpenDoor(_) | RouteStep::Bridge(_) => {
                Err("safe chase route is blocked by a door")
            }
            RouteStep::Lift(_) => Err("safe chase route is blocked by a lift"),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::bench::session::{Session, pet, player};

    #[test]
    fn a_reused_number_or_wrong_admission_invalidates_chase() {
        let mut session = Session::new(true);
        session.admit(4, player(1));
        session.spawn_entry(8, pet(8, 1));
        let rev = session.world.spawn(8).unwrap().revision;
        assert!(pinned(&session.world, 8, Some((4, rev))).is_ok());
        assert!(pinned(&session.world, 8, Some((5, rev))).is_err());
        session.spawn_entry(8, pet(8, 1));
        assert!(pinned(&session.world, 8, Some((4, rev))).is_err());
    }

    #[test]
    fn pursuit_carries_from_the_first_report_and_stops_on_timeout_or_death() {
        let mut session = Session::new(true);
        session.admit(4, player(1));
        let mut actor = pet(8, 1);
        actor.position.heading = 128.;
        actor.forward = 0.5;
        session.spawn_entry(8, actor.clone());
        let mut seen = None;
        let start = Duration::from_secs(2);
        let limit = Duration::from_secs(5);
        let step = Duration::from_millis(500);
        assert_eq!(
            chase(&session.world, Some(8), &mut seen, start, limit),
            Ok(Chase::Aim(actor.position))
        );
        let walker = session.world.spawn(8).unwrap();
        let moved = walker
            .carried_since(session.world.generation(), step)
            .position;
        assert_ne!(actor.position, moved);
        assert_eq!(
            chase(&session.world, Some(8), &mut seen, start + step, limit),
            Ok(Chase::Aim(moved))
        );
        assert_eq!(
            chase(&session.world, Some(8), &mut seen, limit, limit),
            Ok(Chase::OutOfTime)
        );
        actor.kind = SpawnKind::NpcCorpse;
        session.spawn_entry(8, actor);
        assert_eq!(
            chase(&session.world, Some(8), &mut seen, limit, limit),
            Ok(Chase::Caught)
        );
    }

    #[test]
    fn the_vertical_offset_does_not_turn_the_player() {
        let point = |x, z| eq_client_core::world_position([x, 9., z], 0.);
        let (heading, distance) = guide(Vec3::ZERO, point(8., 0.));
        assert!(heading.unwrap().abs() < 1e-4);
        assert!((distance - 8.).abs() < 1e-4);
        assert_eq!(guide(Vec3::ZERO, point(0., 0.)).0, None);
    }
}
