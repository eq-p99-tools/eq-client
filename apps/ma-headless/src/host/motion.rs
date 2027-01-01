//! Admission-local movement state. Both clients share the same controller,
//! permission gates, route planner and applied-input measurement.
mod frame;
use super::zone::{Ground, Zone, ZoneCache};
use eq_client_agent::{
    AgentMovement, NavHintObs, ObservationInput, PositionHistory, clearance, target_sight,
};
use eq_client_core::{
    ClientCommand, Posture, PostureState, SpeedInputState,
    movement::{CollisionWorld, MotionCommand},
    outbox::Sender,
    qol::Settings,
    world::{Changes, ClientWorld, Reply, Spawn},
};
use eq_client_movement::{Controls, Placements, breath, melee::InputTrace, speed, stance};
use glam::Vec3;
use std::time::{Duration, Instant};

// Keep raw SDK errors out of the log. The label is diagnostic only.
fn refusal_label(reason: &str) -> &'static str {
    match reason {
        "stale movement request" => "stale movement request",
        "movement samples arrive too frequently" => "movement samples arrive too frequently",
        text if text.starts_with("ground velocity ") => "ground velocity exceeds limit",
        _ => "other",
    }
}

#[test]
fn refusal_labels_never_include_arbitrary_diagnostic_text() {
    for reason in [
        "stale movement request",
        "movement samples arrive too frequently",
    ] {
        assert_eq!(refusal_label(reason), reason);
    }
    assert_eq!(
        refusal_label("ground velocity 19 exceeds the 18 its last frame and input allow"),
        "ground velocity exceeds limit"
    );
    assert_eq!(refusal_label("stale movement request: private"), "other");
}

/// The character's speed as a policy sees it: the whole way since the last
/// decision. A frame's own speed covers half of that, and reads zero when the
/// session's answer to a step falls into the other half.
#[derive(Default)]
pub(super) struct DecisionSpeed {
    places: PositionHistory,
    at: Option<Instant>,
    pub(super) speed: Option<[f32; 3]>,
}

impl DecisionSpeed {
    /// After a longer pause, the average since then says nothing about now.
    const LONGEST: Duration = Duration::from_millis(500);

    pub(super) fn decide(&mut self, world: &ClientWorld, start: Instant, now: Instant) {
        if self
            .at
            .is_some_and(|at| now.saturating_duration_since(at) > Self::LONGEST)
        {
            self.places = PositionHistory::default();
        }
        self.at = Some(now);
        self.speed = self.places.sample(world, start, now);
    }
}

#[derive(Default)]
pub(super) struct Motion {
    pub(super) spells: super::spells::Spells,
    placements: Placements,
    controls: Controls,
    settings: Settings,
    told_wait: Option<u64>,
    trace: InputTrace,
    next: u64,
    posted: Option<(u64, SpeedInputState)>,
    prior: Option<speed::Remembered>,
    zone: Zone,
    ground: Option<Ground>,
    slot: u32,
    driver: AgentMovement,
    history: PositionHistory,
    frame_velocity: Option<[f32; 3]>,
    command_velocity: Option<[f32; 3]>,
    decisions: DecisionSpeed,
    start: Option<Instant>,
    previous: Option<Instant>,
    last_step: Option<Instant>,
    /// A stationary swim sample sent while preparing to camp.
    swim_stop: Option<Instant>,
    swim_stop_attempts: u8,
    /// Only a quiet shutdown frame may ask for an upward stroke.
    surface: bool,
    surface_progress: Option<(f32, Instant)>,
}

impl Motion {
    pub(super) fn new(slot: u32) -> Self {
        Self {
            slot,
            driver: AgentMovement::for_slot(slot),
            ..Self::default()
        }
    }

    pub(super) fn at_rest(&self) -> bool {
        !self.controls.moving() && !self.controls.waiting()
    }

    pub(super) fn pause(&mut self, now: Instant) {
        self.previous = Some(now);
        self.driver.clear();
    }

    pub(super) fn settled_for_feign(&self, now: Instant) -> bool {
        // A motion answer acknowledges a local sample. The worker may hold
        // even a zero sample until the next stationary update tick.
        self.at_rest()
            && self.last_step.is_none_or(|at| {
                now.saturating_duration_since(at) > eq_network_game::movement::TITANIUM_UPDATE_TICK
            })
    }

    pub(super) fn begin_frame(&mut self) {
        self.surface = false;
    }

    /// Give a submerged swimmer a bounded opportunity to reach air. The
    /// medium is known even when we cannot determine their air capacity.
    /// A ceiling or refused strokes must still leave time for normal camp.
    pub(super) fn surface_for_camp(&mut self, world: &ClientWorld, now: Instant) -> bool {
        if self.swim_stop_attempts != 0
            || self.controls.waiting()
            || self.ground.is_none()
            || !self.zone.matches(world)
            || !world.can(eq_client_core::Capability::Swimming)
            || !self.granted(world)
            || self.controls.granted.swim.is_none()
        {
            return false;
        }
        let Some(player) = world.player() else {
            return false;
        };
        let z = player.position.z;
        let (highest, changed) = self.surface_progress.get_or_insert((z, now));
        if z >= *highest + 0.5 {
            *highest = z;
            *changed = now;
        }
        if now.saturating_duration_since(*changed) >= Duration::from_secs(2) {
            return false;
        }
        self.surface = true;
        true
    }

    /// A swimmer sinks even after all steering ends. The session counts
    /// that vertical delta as travel. Submit one ordinary, checked stop
    /// at its exact point and heading before the sit and camp pair.
    pub(super) fn stop_drift(
        &mut self,
        world: &ClientWorld,
        sender: &dyn Sender,
    ) -> crate::Outcome {
        use eq_client_core::{HeadingUpdate, MovementMode, MovementRequest, StepCommand};
        if self.controls.waiting() {
            return Ok(());
        }
        // No replay while a reply is outstanding. A refusal leaves the
        // slot free for a fresh stamp and the latest accepted position.
        if self.swim_stop_attempts >= 3 {
            return Err("three swim stops refused before camp");
        }
        let Some((ground, player)) = self.ground.as_ref().zip(world.player()) else {
            return Ok(());
        };
        let origin = Vec3::from_array(eq_client_core::render_position(player.position));
        if !self.zone.matches(world)
            || !self.granted(world)
            || !world.can(eq_client_core::Capability::Swimming)
            || !self
                .controls
                .wet_speed()
                .is_some_and(|speed| speed <= 0.001)
            || !ground.collision.in_swimmable_water(
                origin - Vec3::Y * ground.body.feet_offset,
                ground.body.height,
            )
        {
            return Ok(());
        }
        let stamp = sender.peek(world).ok_or("swim stop unavailable")?;
        let stop = StepCommand::Move(MovementRequest {
            mode: MovementMode::Swim,
            position: player.position,
            heading: HeadingUpdate::Rate,
            support: None,
            vertical_speed: None,
            history: None,
            asked: false,
            deflected: false,
        });
        sender
            .deliver(world, ClientCommand::Step(stamp.on(stop)))
            .map_err(|_| "swim stop submission failed")?;
        self.controls.wait_for(
            world.session_id(),
            stamp.created,
            eq_client_movement::PendingKind::Move,
        );
        self.swim_stop = Some(stamp.created);
        self.swim_stop_attempts += 1;
        Ok(())
    }

    pub(super) fn walk_failure(&self) -> Option<&'static str> {
        use eq_client_movement::driver::GuidanceFailure;
        match self.driver.failure() {
            Some(GuidanceFailure::UnsupportedHeight) => Some("unsupported height"),
            Some(GuidanceFailure::Route(reason)) => Some(reason),
            None => self.driver.blocked().then_some("blocked"),
        }
    }

    pub(super) fn walk_distance(&self, world: &ClientWorld, destination: [f32; 3]) -> Option<f32> {
        let ground = self.ground.as_ref().filter(|_| self.zone.matches(world))?;
        let probe = eq_client_movement::pursuit::Ground::new(
            world,
            ground.client,
            ground.body,
            &ground.collision,
            None,
            false,
        )?
        .as_capsule();
        self.driver
            .walk_distance(world.player()?.position, &probe, destination)
    }

    pub(super) fn point_distance(&self, world: &ClientWorld, destination: [f32; 3]) -> Option<f32> {
        self.driver
            .point_distance(world.player()?.position, destination)
    }

    #[cfg(test)]
    pub(super) fn test_driver(&mut self) -> &mut AgentMovement {
        let collision = &self.ground.as_ref().unwrap().collision;
        assert!(collision.body_sphere().is_some() && collision.body_probe().is_some());
        &mut self.driver
    }

    #[cfg(test)]
    pub(super) fn test_controls(&mut self) -> &mut Controls {
        &mut self.controls
    }

    #[cfg(test)]
    pub(super) fn test_clock(&mut self, now: Instant) {
        self.controls.test.now = Some(now);
    }

    pub(super) fn spawn_waypoint(
        &self,
        world: &ClientWorld,
        id: u16,
    ) -> Option<eq_client_core::WorldPosition> {
        let floor = self.ground.as_ref()?;
        self.zone.matches(world).then_some(())?;
        Some(eq_client_movement::driver::spawn_waypoint(
            world,
            floor.client,
            (&floor.collision, floor.body.height),
            &world.spawn(id)?.state,
        ))
    }

    pub(super) fn clear_shot(&self, world: &ClientWorld, key: (u16, u64), now: Instant) -> bool {
        self.zone.matches(world)
            && self.ground.as_ref().is_some_and(|floor| {
                eq_client_agent::spawn_sight(world, &floor.collision, now, key.0)
                    == Some((key, true))
            })
    }

    /// Preserve the installed collision view across the death reset only.
    pub(super) fn terminal_collision(&self, world: &ClientWorld) -> Option<CollisionWorld> {
        if !world.is_dead() || !self.zone.matches(world) {
            return None;
        }
        Some(self.ground.as_ref()?.collision.clone())
    }

    pub(super) fn receive(&mut self, world: &ClientWorld, changes: &Changes, now: Instant) {
        if changes.entered || changes.reset.is_some() {
            *self = Self {
                spells: self.spells.clone(),
                settings: Settings::default().without_dangerous(),
                ..Self::new(self.slot)
            };
        }
        self.placements.observe(world, changes);
        if changes.motion
            && let Some(grant) = world.motion()
        {
            self.controls.grant(grant, world.generation().root());
        }
        if let Some(moved) = changes.moved.as_ref() {
            if let Some(reason) = moved.refused.as_deref() {
                self.log_refusal(moved.created, now, reason);
            }
            self.last_step = Some(now);
            self.controls
                .answered(world.session_id(), moved, None, world.carriers());
            if self.swim_stop == Some(moved.created) {
                self.swim_stop = None;
                if moved.refused.is_none() {
                    self.swim_stop_attempts = 0;
                    self.controls.pause_prediction();
                }
            }
        }
        for reply in &changes.replies {
            if let Reply::MotionRefused { created, reason } = reply {
                self.log_refusal(*created, now, reason);
                self.controls.refuse_move(world, *created, reason);
                if self.swim_stop == Some(*created) {
                    self.swim_stop = None;
                }
            }
        }
        if changes.placed.is_some()
            || changes.same_zone_relocation
            || changes.underworld_return.is_some()
        {
            self.swim_stop = None;
            self.swim_stop_attempts = 0;
            self.surface_progress = None;
            self.surface = false;
            self.history = PositionHistory::default();
            self.frame_velocity = None;
            self.command_velocity = None;
            self.decisions = DecisionSpeed::default();
            self.driver.clear();
            self.previous = None;
            self.start = Some(now);
            self.ground = None;
        }
    }

    fn log_refusal(&self, created: Instant, now: Instant, reason: &str) {
        eprintln!(
            "slot {} movement refused ({}) age_ms={}",
            self.slot,
            refusal_label(reason),
            now.saturating_duration_since(created).as_millis()
        );
    }

    /// Use the latest receipt before the next frame can propose a move.
    pub(super) fn breathe(
        &self,
        air: &mut breath::AirState,
        cache: Option<&mut ZoneCache>,
        world: &ClientWorld,
        sender: &dyn Sender,
        now: Instant,
    ) {
        if let Some(amount) = air.advance(
            now,
            world,
            &self.settings,
            self.placements.revision(),
            self.controls.liquid_basis(world.session_id(), now),
            |player| {
                self.zone
                    .observe_head(cache, self.ground.as_ref(), world, player, &self.spells)
            },
        ) {
            breath::report(
                sender,
                world,
                now,
                eq_client_core::hazards::LiquidHazard::Drowning,
                amount,
            );
        }
    }

    pub(super) fn prepare(
        &mut self,
        cache: &mut ZoneCache,
        world: &ClientWorld,
        sender: &dyn Sender,
        now: Instant,
    ) {
        self.ground = self.zone.sample(cache, world, now);
        self.frame_velocity = self
            .history
            .sample(world, *self.start.get_or_insert(now), now);
        self.command_velocity = self.frame_velocity;
        let Some((stamp, revision)) = sender.peek(world).zip(world.speed_input_revision()) else {
            self.posted = None;
            return;
        };
        let terms = speed::reported(world, |id| self.spells.effects(id), self.prior);
        if self.posted == Some((revision, terms.state)) {
            return;
        }
        let report_id = self.next.wrapping_add(1);
        let command = ClientCommand::Motion(stamp.on(MotionCommand::SpeedInputs {
            revision,
            report_id,
            state: terms.state,
        }));
        if sender.deliver(world, command).is_ok() {
            self.next = report_id;
            self.posted = Some((revision, terms.state));
            self.prior = terms.remember.or(self.prior);
        }
    }

    fn granted(&self, world: &ClientWorld) -> bool {
        let Some((
            revision,
            SpeedInputState::Ready(inputs) | SpeedInputState::Bounded { inputs, .. },
        )) = self.posted
        else {
            return false;
        };
        world.speed_input_revision() == Some(revision)
            && world.accepted_speed_inputs().is_some_and(|grant| {
                grant.granted
                    && Some(grant.session_id) == world.session_id()
                    && (grant.revision, grant.report_id, grant.inputs)
                        == (revision, self.next, inputs)
            })
    }

    /// `decision` starts a new decision. A reply to the last one keeps the
    /// speed that decision saw.
    pub(super) fn tick(
        &mut self,
        world: &ClientWorld,
        now: Instant,
        elapsed: Duration,
        decision: bool,
    ) -> Option<ObservationInput> {
        let at = world.player()?.position;
        let origin = Vec3::from_array(eq_client_core::render_position(at));
        if !world.in_world() || !origin.is_finite() {
            return None;
        }
        // The worker may have accepted a step since prepare(), including
        // while polling an IPC reply.
        let floor = self.ground.as_ref()?;
        if origin != floor.drawn.translation {
            // A whole step may arrive milliseconds after prepare. Its apparent
            // speed over that interval is only a movement guard. Keep it out
            // of observations, recordings and the next frame's baseline.
            self.command_velocity = self.history.clone().sample(world, self.start?, now);
            self.command_velocity?;
            self.ground = self.zone.resample(floor, world, now);
        }
        if decision {
            self.decisions.decide(world, self.start?, now);
        }
        let floor = self.ground.as_ref()?;
        let recent = self.controls.sample.recent.last_second(now);
        let sight = target_sight(world, &floor.collision, now);
        Some(ObservationInput {
            now,
            elapsed,
            velocity: self.decisions.speed.or(self.frame_velocity)?,
            stuck: self.driver.stuck(
                now,
                recent.samples > 1 && recent.asked > 0. && recent.moved <= f32::EPSILON,
            ),
            in_combat: world.attack_off_waits(),
            assisted: None,
            nav_hint: NavHintObs {
                navmesh_ready: floor.mesh.is_some(),
                target_los: sight.map(|(_, clear)| clear),
                target_reachable: None,
                clearance_rays: clearance(&floor.collision, origin, at.heading),
            },
            water: Some(eq_client_movement::driver::SwimCheck {
                collision: floor.collision.clone(),
                client: floor.client,
                height: floor.body.height,
            }),
            nav_target: sight.map(|(key, _)| key),
        })
    }

    /// A walkable place away from `threat`, as a standing origin.
    pub(super) fn retreat(
        &self,
        world: &ClientWorld,
        threat: eq_client_core::WorldPosition,
    ) -> Option<[f32; 3]> {
        let ground = self.ground.as_ref()?;
        let stand = Vec3::Y * ground.body.feet_offset;
        let from = world.player()?.position;
        let feet = Vec3::from_array(eq_client_core::render_position(from)) - stand;
        let threat = Vec3::from_array(eq_client_core::render_position(threat));
        let end = eq_client_movement::driver::retreat(
            &ground.collision.clone().without_body_model(),
            (feet, ground.body.height),
            threat,
            24.,
        )?;
        let at = eq_client_core::world_position((end + stand).to_array(), 0.);
        Some([at.x, at.y, at.z])
    }

    pub(super) fn radius(&self, spawn: &Spawn) -> eq_client_agent::ModelRadius {
        self.ground
            .as_ref()
            .map_or(eq_client_agent::ModelRadius::Pending, |ground| {
                ground.radius(spawn)
            })
    }
    pub(super) fn velocity(&self) -> [f32; 3] {
        self.command_velocity.unwrap_or([0.; 3])
    }
    pub(super) fn swimming(&self, world: &ClientWorld) -> bool {
        self.ground
            .as_ref()
            .zip(world.player())
            .is_some_and(|(g, p)| g.body.swimming(&g.collision, p.position))
    }

    pub(super) fn in_liquid(&self, world: &ClientWorld) -> bool {
        self.ground
            .as_ref()
            .zip(world.player())
            .is_some_and(|(g, p)| {
                let origin = Vec3::from_array(eq_client_core::render_position(p.position));
                g.collision.in_liquid(origin - Vec3::Y * g.body.feet_offset)
            })
    }
    pub(super) fn posture_allowed(&self, world: &ClientWorld, posture: Posture) -> bool {
        let Some(player) = world.player() else {
            return false;
        };
        if !matches!(posture, Posture::Standing | Posture::Sitting) {
            return false;
        }
        if world.posture(player.spawn_id) != Some(PostureState::Ducking) {
            return true;
        }
        let Some(g) = self.ground.as_ref() else {
            return false;
        };
        let Some(rule) = g.client.headroom() else {
            return true;
        };
        let stand = stance::stand_height(g.client, world, &g.body);
        let origin = Vec3::from_array(eq_client_core::render_position(player.position));
        let probe = stance::headroom_probe(g.client, world, stand);
        let bounds = g.collision.probe_headroom(origin, probe);
        probe.fits(bounds, rule.needed(stand, false, false), rule.margin)
            && bounds
                .ceiling
                .is_none_or(|ceiling| ceiling - origin.y >= stand)
    }
}
