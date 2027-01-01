//! A per-character bridge from a policy lease to the ordinary movement controller.
mod routes;
use crate::{AgentController, LocomotionIntent};
use eq_client_core::{
    FULL_TURN, SpawnKind,
    movement::{
        SwimDepth,
        keys::{Act, ActSet},
        navmesh::NavMesh,
    },
    outbox::Sender,
    world::ClientWorld,
};
use eq_client_movement::{
    InputReads, StepOutput, StepState, TURN_RATE,
    driver::{Driver, Frame, Guidance, GuidanceFailure},
};
use std::{
    sync::Arc,
    time::{Duration, Instant},
};

// A swing is already remembered by the observation. Wait three more
// seconds after that evidence clears before circling back. A fresh hit
// always wins immediately, even during a turn or a pending model lease.
#[derive(Default, Debug)]
pub(crate) struct RearGuard {
    admission: Option<u64>,
    hold: std::collections::BTreeMap<(u16, u64), u64>,
}

impl RearGuard {
    pub(crate) fn observe(&mut self, obs: &crate::AgentObservation) {
        if self.admission != Some(obs.admission_id) {
            self.hold.clear();
            self.admission = Some(obs.admission_id);
        }
        self.hold.retain(|_, until| *until > obs.tick_ms);
        for actor in obs.target.iter().chain(&obs.nearby) {
            if actor.combat.is_hitting_me {
                self.hold.insert(
                    (actor.spawn_id, actor.revision),
                    obs.tick_ms.saturating_add(3000),
                );
            }
        }
    }

    pub(crate) fn allows(&self, id: u16, revision: u64) -> bool {
        !self.hold.contains_key(&(id, revision))
    }

    pub(crate) fn constrain(&self, motion: &mut LocomotionIntent) {
        if let LocomotionIntent::StickTarget {
            spawn_id,
            revision,
            behind,
            ..
        } = motion
        {
            *behind &= self.allows(*spawn_id, *revision);
        }
    }
}

/// Only one admission and one owner may continue a planned route.
pub struct AgentMovement {
    walking_at: Option<Instant>,
    slot: Option<u32>,
    searching_since: Option<(Instant, bool)>,
    last_warning: Option<Instant>,
    previous: Option<Instant>,
    driver: Driver,
    owner: Option<Arc<()>>,
    start: Option<Instant>,
}

#[derive(Default)]
struct Steering {
    forward: f32,
    strafe: f32,
    heading: Option<f32>,
    direct: bool,
    stroke: Option<f32>,
}

fn axis(value: f32) -> f32 {
    if value.is_finite() {
        value.clamp(-1., 1.)
    } else {
        0.
    }
}

// Use the ordinary turn controller only after a non-rear combat pursuit has arrived.
fn stick_guidance(
    world: &ClientWorld,
    now: Instant,
    id: u16,
    revision: u64,
    behind: bool,
    guidance: Option<Guidance>,
) -> Option<Guidance> {
    let mut guide = guidance?;
    if !behind
        && !guide.advance
        && guide.remaining == 0.
        && guide.heading.is_none()
        && world.target_intent().and_then(|target| target.spawn_id) == Some(id)
        && let Some(target) = world.spawn(id)
        && target.revision == revision
        && target.state.kind == SpawnKind::Npc
        && let Some(player) = world.player()
        && {
            let at = target.carried(world.generation(), now);
            at.x - player.position.x == 0. && at.y - player.position.y == 0.
        }
    {
        guide.heading = world
            .rules()
            .and_then(|rules| crate::generations::coincident_attack_heading(rules.server));
    }
    Some(guide)
}

impl Steering {
    fn direct(forward: f32, strafe: f32, turn: f32, at: f32, delta: Duration) -> Self {
        let turn = axis(turn);
        let span = delta.min(Duration::from_millis(100)).as_secs_f32();
        Self {
            forward: axis(forward),
            strafe: axis(strafe),
            heading: (turn != 0.).then(|| (at - turn * TURN_RATE * span).rem_euclid(FULL_TURN)),
            direct: true,
            stroke: None,
        }
    }
    fn guided(guide: Guidance, at: f32) -> Self {
        let aligned = guide
            .heading
            .is_none_or(|goal| eq_client_core::movement::frame::arc(at, goal).abs() <= 32.);
        Self {
            forward: f32::from(guide.advance && aligned),
            heading: guide.heading,
            stroke: guide.stroke,
            ..Self::default()
        }
    }
    fn acts(&self) -> ActSet {
        let mut acts = ActSet::NONE;
        for (axis, positive, negative) in [
            (self.forward, Act::Forward, Act::Back),
            (self.strafe, Act::StrafeRight, Act::StrafeLeft),
        ] {
            if axis > 0. {
                acts.insert(positive);
            } else if axis < 0. {
                acts.insert(negative);
            }
        }
        acts
    }
}

// Repeated policy requests (even with idle frames between them) must not
// print a diagnostic on every movement frame. Each admission has its own clock.
fn guidance_warning(
    failure: Option<GuidanceFailure>,
    last: &mut Option<Instant>,
    now: Instant,
) -> Option<&'static str> {
    let message = match failure? {
        GuidanceFailure::UnsupportedHeight => {
            "cannot navigate because there is no supported floor at the requested camp or waypoint height. Check Z"
        }
        GuidanceFailure::Route(eq_client_movement::drops::TOO_HIGH) => {
            "route would require a damaging drop"
        }
        GuidanceFailure::Route(reason) => reason,
    };
    if last.is_some_and(|at| now.saturating_duration_since(at) < Duration::from_secs(30)) {
        return None;
    }
    *last = Some(now);
    Some(message)
}

impl Default for AgentMovement {
    fn default() -> Self {
        Self::for_slot(0)
    }
}

impl AgentMovement {
    /// Identify this character in the shared worker queue diagnostics.
    #[must_use]
    pub fn for_slot(slot: u32) -> Self {
        let mut movement = Self::with_background(Arc::new(routes::Routes::new(slot)));
        movement.slot = Some(slot);
        movement
    }

    fn track_wait(&mut self, now: Instant) {
        if !self.searching() {
            self.searching_since = None;
        } else if let Some(slot) = self.slot {
            let (since, logged) = self.searching_since.get_or_insert((now, false));
            if !*logged && now.saturating_duration_since(*since) >= Duration::from_secs(1) {
                eprintln!("route slot={slot} searching for at least one second");
                *logged = true;
            }
        }
    }

    /// Use the host's route executor instead of the shared headless workers.
    #[must_use]
    pub fn with_background(background: Arc<dyn eq_client_core::movement::Background>) -> Self {
        Self {
            driver: Driver::with_background(background),
            walking_at: None,
            slot: None,
            searching_since: None,
            last_warning: None,
            previous: None,
            owner: None,
            start: None,
        }
    }

    /// One diagnostic per character per 30 seconds, even across idle frames.
    pub fn warning(&mut self, now: Instant) -> Option<&'static str> {
        guidance_warning(self.driver.failure(), &mut self.last_warning, now)
    }

    /// A pending search has no steering to apply and is not a failure.
    pub fn searching(&self) -> bool {
        self.driver.searching()
    }

    /// Why the last steering request was refused, if explicitly diagnosed.
    pub fn failure(&self) -> Option<GuidanceFailure> {
        self.driver.failure()
    }

    /// A failed route is distinct from a search still in progress.
    pub fn blocked(&self) -> bool {
        self.driver.blocked()
    }

    /// Distance left on the route to the given EQ point, when planned.
    pub fn point_distance(
        &self,
        at: eq_client_core::WorldPosition,
        destination: [f32; 3],
    ) -> Option<f32> {
        self.driver.point_distance(at, destination)
    }

    /// Remaining walk to a checkpoint, excluding partial and unverified paths.
    pub fn walk_distance(
        &self,
        at: eq_client_core::WorldPosition,
        ground: &eq_client_movement::pursuit::Ground<'_>,
        destination: [f32; 3],
    ) -> Option<f32> {
        self.driver.walk_distance(at, ground, destination)
    }

    /// Old samples can outlive the actual walk. Require a recent applied
    /// translation request, including strafing, before reporting a stall.
    #[must_use]
    pub fn stuck(&self, now: Instant, stalled: bool) -> bool {
        self.walking_at
            .is_some_and(|at| now.saturating_duration_since(at) <= Duration::from_millis(250))
            && (self.blocked() || stalled)
    }

    fn record_walk(&mut self, now: Instant, applied: &eq_client_movement::AppliedSteering) {
        self.walking_at = (applied.forward.abs() > 0. || applied.strafe.abs() > 0.).then_some(now);
    }

    /// Cancel all planned waypoints and the turn source for this actor.
    pub fn clear(&mut self) {
        self.walking_at = None;
        self.driver.clear();
        self.owner = None;
        self.start = None;
        self.previous = None;
        self.searching_since = None;
    }

    fn resolve(
        &mut self,
        agent: &mut AgentController,
        reads: &InputReads<'_>,
        state: &StepState<'_>,
        mesh: Option<Arc<NavMesh>>,
        now: Instant,
    ) -> Option<Steering> {
        let world = reads.online.world();
        let player = world.player()?;
        let at = state.controls.steering_heading(player.position);
        let intent = agent.motion(now).clone();
        let body = reads.spawned?.0;
        let collision = reads.collision?;
        let feet = glam::Vec3::from_array(eq_client_core::render_position(player.position))
            - glam::Vec3::Y * body.feet_offset;
        // Rise only while the head is under. Strokes at the surface would
        // throw the body out of the water again and again.
        let float = (state.controls.granted.swim.is_some()
            && world.can(eq_client_core::Capability::Swimming)
            && collision.swim_depth(feet, body.height) == Some(SwimDepth::Submerged))
        .then(Guidance::surface);
        // A character who has arrived has no motion left, but sinks without
        // a stroke and would drown there. The stop before camp has its own
        // ascent, and without an objective nobody steers.
        if intent == LocomotionIntent::Idle {
            return float
                .filter(|_| *agent.goal() != crate::GoalDirective::Idle)
                .map(|guide| Steering::guided(guide, at));
        }
        let crossing = agent.goal().permits_crossing(&intent);
        let wet = collision.in_swimmable_water(feet, body.height);
        // During a surface hop the origin can briefly be in air. Finish
        // the exit until there is ground under the swimmer.
        let recovering = self.driver.recovering() && (wet || collision.support(feet).is_none());
        let swims = reads
            .swim_distance
            .filter(|_| crossing || wet || recovering);
        // Unknown air cannot start a crossing. An already stranded swimmer
        // may still reach the first air and follow a surface route to land.
        let rescue = (wet || recovering)
            && state.controls.granted.swim.is_some()
            && world.can(eq_client_core::Capability::Swimming);
        let frame = Frame {
            world,
            client: reads.client,
            body,
            collision,
            swims: swims.or_else(|| rescue.then_some(0.)),
            mesh,
            airborne: state.controls.vertical.airborne.as_ref(),
            instant: now,
            now: now.saturating_duration_since(*self.start.get_or_insert(now)),
        };
        // Facing a nearby attacker requires no horizontal pursuit.
        if let LocomotionIntent::FaceHeading(heading) = intent {
            self.driver.clear();
            let hold = float.map_or_else(Steering::default, |guide| Steering::guided(guide, at));
            return Some(Steering {
                heading: Some(heading),
                ..hold
            });
        }
        if recovering || wet && (!crossing || self.driver.blocked() || swims.is_none()) {
            return self
                .driver
                .frame(frame)
                .recover()
                .map(|g| Steering::guided(g, at));
        }
        match intent {
            LocomotionIntent::Idle => None,
            LocomotionIntent::Steer {
                forward,
                strafe,
                turn,
            } => {
                self.driver.clear();
                let mut direct = Steering::direct(forward, strafe, turn, at, reads.delta?);
                // Raw axes never authorize a swim, even for a travel goal.
                let yaw = eq_client_core::render_heading(at) + std::f32::consts::PI;
                let reach = state.controls.granted.speed.unwrap_or(0.) * reads.delta?.as_secs_f32()
                    + body.size;
                let end = feet
                    + eq_client_movement::camera_relative_direction(strafe, forward, yaw) * reach;
                if collision.water_entry(feet, end, body.height).is_some() {
                    direct.forward = 0.;
                    direct.strafe = 0.;
                }
                Some(direct)
            }
            _ => self.routed(frame, &intent, wet, at),
        }
    }

    fn routed(
        &mut self,
        frame: Frame<'_>,
        intent: &LocomotionIntent,
        wet: bool,
        at: f32,
    ) -> Option<Steering> {
        let world = frame.world;
        let now = frame.instant;
        let recovery = wet.then(|| frame.clone());
        let goal = match *intent {
            LocomotionIntent::StickTarget {
                spawn_id,
                revision,
                desired_range,
                behind,
            } => {
                let guide =
                    self.driver
                        .frame(frame)
                        .stick(spawn_id, revision, desired_range, behind);
                stick_guidance(world, now, spawn_id, revision, behind, guide)
            }
            LocomotionIntent::NavigateTo {
                x,
                y,
                z,
                stop_radius,
            } => self.driver.frame(frame).navigate(x, y, z, stop_radius),
            _ => return None,
        };
        if let Some(frame) = recovery
            && goal.is_none_or(|g| !g.advance)
        {
            // An arrived swimmer may still have a follow lease because
            // policy distance includes height. Stay afloat at the goal.
            let guide = if self.driver.searching() || goal.is_some_and(|g| g.remaining == 0.) {
                Some(Guidance::surface())
            } else {
                self.driver.frame(frame).recover()
            };
            return guide.map(|g| Steering::guided(g, at));
        }
        Some(goal.map_or_else(Steering::default, |guide| Steering::guided(guide, at)))
    }

    /// Apply input only for an armed controller. Human frames keep all native
    /// controls and still contribute their executed motion to the interval.
    pub fn step(
        &mut self,
        agent: &mut AgentController,
        reads: &mut InputReads<'_>,
        state: &mut StepState<'_>,
        sender: &dyn Sender,
        mesh: Option<Arc<NavMesh>>,
        now: Instant,
    ) -> StepOutput {
        self.walking_at = None;
        // Idle and a missing decision both mean no policy movement. Neither
        // may inherit the player's autorun latch or a queued or active /follow.
        let armed = agent.armed();
        if armed {
            state.controls.choices.end_autorun();
            state.controls.following = None;
            *state.follow_asked = None;
        }
        if armed && !reads.keys.script_active && !reads.question && reads.online.world().in_world()
        {
            // A stall must not replay a held move or cancel a pending search.
            // The renderer can clamp its simulation delta, so check the host clock too.
            let previous = self.previous.replace(now);
            let limit = Duration::from_millis(250);
            if reads.delta.is_some_and(|delta| delta > limit)
                || previous.is_some_and(|at| now.saturating_duration_since(at) > limit)
            {
                self.owner = None;
                agent.release_steering();
                return StepOutput::default();
            }
            let steering = self.resolve(agent, reads, state, mesh, now);
            self.track_wait(now);
            if let Some(steer) = steering {
                let owner = self.owner.get_or_insert_with(|| Arc::new(()));
                if let Some(stroke) = steer.stroke
                    && let Some(view) = &mut reads.viewing
                {
                    view.look = stroke;
                }
                reads.keys.script_active = true;
                reads.keys.script_steers = true;
                reads.keys.scripted = steer.acts();
                reads.keys.scripted_facing = steer.heading;
                reads.keys.scripted_guidance = steer.heading.map(|h| (h, owner.clone()));
                reads.keys.script_stride.snaps = steer.direct && steer.heading.is_some();
                state.controls.set_steering(steer.forward, steer.strafe);
                // A blocked walk or being in apparent melee range without
                // contact still counts. An outstanding search does not.
                if let Some(span) = reads.delta {
                    agent.approach(reads.online.world(), span, &self.driver);
                }
            } else if self.owner.is_some()
                || !self.driver.searching()
                || *agent.motion(now) != LocomotionIntent::Idle
            {
                // After a stall the next decision can be a beat away. A held
                // search has no authority to move until it is requested again.
                self.clear();
            }
        } else {
            self.clear();
        }
        let output = eq_client_movement::step(reads, state, sender);
        self.record_walk(now, &output.applied);
        if let Some(capture) = agent.capture() {
            let v = &output.applied;
            let _ = capture.movement(v.span, v.forward, v.strafe, v.heading_delta);
        }
        output
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn lake() -> (eq_client_core::movement::CollisionWorld, Arc<NavMesh>) {
        use eq_client_core::movement::navmesh::Settings;
        use eq_client_movement::fixtures::{Pool, solid_box};
        let mut floor = solid_box([-50., -23., -50.].into(), [50., -20., 50.].into());
        floor.extend(solid_box([30., -20., -50.].into(), [50., 1., 50.].into()));
        let collision = eq_client_core::movement::CollisionWorld::new(floor.clone())
            .unwrap()
            .with_liquids(Pool {
                top: 0.,
                liquid: eq_client_core::movement::Liquid::Water,
            })
            .with_swim_origin(3.75);
        let mesh = Arc::new(
            NavMesh::build_in(
                &floor,
                Some(&collision),
                &Settings::walker(7.5),
                1,
                &std::sync::atomic::AtomicBool::new(false),
            )
            .unwrap()
            .0,
        );
        (collision, mesh)
    }

    #[test]
    fn in_water_pause_beside_a_floating_leader_then_follow_again() {
        use crate::actors::tests::{admitted_with, npc};
        use eq_client_core::{WorldEvent, WorldUpdate, world::NoSpells};
        use eq_client_movement::{
            PlayerBody,
            fixtures::{HeldRoutes, client},
        };
        let (collision, mesh) = lake();
        let mut world = admitted_with(vec![], |me| me.position.z = -1.);
        let mut leader = npc(8);
        leader.kind = SpawnKind::Player;
        leader.position.z = -1.5;
        let mut pos = leader.position;
        let start = Instant::now();
        world.apply(
            &WorldUpdate::Game(WorldEvent::Spawns(vec![leader])),
            start,
            &NoSpells,
        );
        let revision = world.spawn(8).unwrap().revision;
        let jobs = Arc::new(HeldRoutes::default());
        let mut movement = AgentMovement::with_background(jobs.clone());
        for tick in 0..50 {
            let now = Duration::from_millis(tick * 50);
            if tick == 40 {
                pos.x = -14.;
                world.apply(
                    &WorldUpdate::Game(WorldEvent::Position {
                        spawn_id: 8,
                        position: pos,
                        velocity: [0.; 3],
                        forward: 0.,
                        turn: 0.,
                    }),
                    start + now,
                    &NoSpells,
                );
            }
            let frame = Frame {
                world: &world,
                client: client(),
                body: PlayerBody {
                    height: 7.5,
                    feet_offset: 3.75,
                    size: 6.,
                },
                collision: &collision,
                mesh: Some(mesh.clone()),
                swims: Some(100.),
                airborne: None,
                instant: start + now,
                now,
            };
            let follow = LocomotionIntent::StickTarget {
                spawn_id: 8,
                revision,
                desired_range: 4.,
                behind: false,
            };
            if tick == 0 {
                let point = LocomotionIntent::NavigateTo {
                    x: 0.,
                    y: 0.,
                    z: -4.75,
                    stop_radius: 1.,
                };
                let hold = movement.routed(frame.clone(), &point, true, 0.).unwrap();
                assert!(!movement.driver.recovering(), "left a reached water point");
                assert_eq!(hold.stroke, Some(std::f32::consts::FRAC_PI_2));
            }
            let steer = movement.routed(frame, &follow, true, 384.).unwrap();
            assert!(!movement.driver.recovering(), "{tick}");
            if tick < 40 {
                assert_eq!(steer.stroke, Some(std::f32::consts::FRAC_PI_2));
                assert_eq!(jobs.run(), 0);
            } else {
                jobs.run();
                if steer.heading.is_some() && steer.stroke.is_some() && steer.forward > 0. {
                    return;
                }
            }
        }
        panic!("did not resume swimming");
    }

    #[test]
    fn stalled_samples_require_current_translation_even_when_sticking_to_a_target() {
        let mut movement = AgentMovement::default();
        let now = Instant::now();
        for (forward, strafe, stuck) in [(1., 0., true), (0., 0., false), (0., -1., true)] {
            movement.record_walk(
                now,
                &eq_client_movement::AppliedSteering {
                    forward,
                    strafe,
                    heading_delta: 1.,
                    ..Default::default()
                },
            );
            assert_eq!(movement.stuck(now, true), stuck);
            assert!(!movement.stuck(now, false));
        }
        assert!(!movement.stuck(now + Duration::from_secs(1), true));
        movement.clear();
        assert!(!movement.stuck(now, true));
    }

    #[test]
    fn unsupported_height_warnings_are_limited_per_slot_even_across_idle_frames() {
        let now = Instant::now();
        let failure = Some(GuidanceFailure::UnsupportedHeight);
        let mut first = None;
        let mut second = None;
        assert!(guidance_warning(None, &mut first, now).is_none());
        let warning = guidance_warning(failure, &mut first, now).unwrap();
        assert!(warning.contains("height"));
        assert_eq!(guidance_warning(failure, &mut second, now), Some(warning));
        assert!(guidance_warning(None, &mut first, now).is_none());
        assert!(guidance_warning(failure, &mut first, now + Duration::from_secs(29)).is_none());
        assert_eq!(
            guidance_warning(failure, &mut first, now + Duration::from_secs(30)),
            Some(warning)
        );
    }

    #[test]
    fn failed_routes_print_the_reason_once_per_slot() {
        let now = Instant::now();
        let reason = "no safe route to the target";
        let failure = Some(GuidanceFailure::Route(reason));
        let mut last = None;
        assert_eq!(guidance_warning(failure, &mut last, now), Some(reason));
        assert_eq!(
            guidance_warning(failure, &mut last, now + Duration::from_secs(1)),
            None
        );
        assert_eq!(guidance_warning(failure, &mut None, now), Some(reason));
    }

    #[test]
    fn coincident_combat_target_turns_in_place_only_after_arrival() {
        use crate::actors::tests::{admitted, npc};
        use eq_client_core::{
            WorldEvent, WorldUpdate,
            stamp::Admitted,
            targets::{TargetAnswer, TargetState},
            world::NoSpells,
        };

        let now = Instant::now();
        let scene = |kind, x, y, select| {
            let mut world = admitted();
            let mut target = npc(42);
            target.kind = kind;
            target.position.x = x;
            target.position.y = y;
            let update = WorldUpdate::Game(WorldEvent::Spawns(vec![target]));
            world.apply(&update, now, &NoSpells);
            let revision = world.spawn(42).unwrap().revision;
            if select {
                let answer = WorldEvent::TargetAnswer(Admitted {
                    session_id: 1,
                    event: TargetAnswer::Changed {
                        request_id: 0,
                        state: TargetState {
                            revision: 900,
                            spawn_id: Some(42),
                            available: true,
                        },
                    },
                });
                world.apply(&WorldUpdate::Game(answer), now, &NoSpells);
            }
            (world, revision)
        };
        let hold = Guidance {
            stroke: None,
            heading: None,
            advance: false,
            remaining: 0.,
        };
        let heading = |world: &ClientWorld, rev, behind, guide| {
            stick_guidance(world, now, 42, rev, behind, Some(guide))
                .unwrap()
                .heading
        };
        for (kind, x, y, select) in [
            (SpawnKind::Npc, 0., 0., false),
            (SpawnKind::Player, 0., 0., true),
            (SpawnKind::Npc, f32::EPSILON, 0., true),
            (SpawnKind::Npc, 0., -f32::EPSILON, true),
        ] {
            let (world, revision) = scene(kind, x, y, select);
            assert_eq!(heading(&world, revision, false, hold), None);
        }
        let (mut world, revision) = scene(SpawnKind::Npc, -0., 0., true);
        let guided = stick_guidance(&world, now, 42, revision, false, Some(hold)).unwrap();
        let steer = Steering::guided(guided, 0.);
        assert_eq!(steer.heading, Some(256.));
        assert!(!steer.direct && !steer.acts().contains(Act::Forward));
        assert!(stick_guidance(&world, now, 42, revision, false, None).is_none());
        assert_eq!(heading(&world, revision, true, hold), None);
        assert_eq!(heading(&world, revision + 1, false, hold), None);
        let leg = Guidance {
            advance: true,
            ..hold
        };
        assert_eq!(heading(&world, revision, false, leg), None);
        let faced = Guidance {
            heading: Some(14.),
            ..hold
        };
        assert_eq!(heading(&world, revision, false, faced), Some(14.));
        let update = WorldUpdate::Game(WorldEvent::Position {
            spawn_id: 42,
            position: world.player().unwrap().position,
            velocity: [0.; 3],
            forward: 0.5,
            turn: 0.,
        });
        world.apply(&update, now, &NoSpells);
        let later = now + Duration::from_secs(1);
        assert_eq!(
            stick_guidance(&world, later, 42, revision, false, Some(hold))
                .unwrap()
                .heading,
            None
        );
    }

    #[test]
    fn analog_signs_and_wrap_are_in_eq_units() {
        let s = Steering::direct(-2., 0.25, 0.5, 1., Duration::from_millis(50));
        assert_eq!(s.heading, Some(507.));
        assert!((s.forward + 1.).abs() < f32::EPSILON);
        assert!(s.acts().contains(Act::Back) && s.acts().contains(Act::StrafeRight));
        let s = Steering::direct(0., -0.2, -1., 510., Duration::from_millis(50));
        assert_eq!(s.heading, Some(10.));
        assert!(s.acts().contains(Act::StrafeLeft));
    }

    #[test]
    fn turn_before_advancing_and_hold_at_destination() {
        let guide = Guidance {
            stroke: None,
            heading: Some(5.),
            advance: true,
            remaining: 10.,
        };
        assert!(!Steering::guided(guide, 180.).acts().contains(Act::Forward));
        assert!(Steering::guided(guide, 510.).acts().contains(Act::Forward));
        assert!(
            !Steering::guided(
                Guidance {
                    advance: false,
                    ..guide
                },
                5.
            )
            .acts()
            .contains(Act::Forward)
        );
    }
}
