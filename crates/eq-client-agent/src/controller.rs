//! Shared per-character gameplay loop. Rendering, transport and wall-clock
//! scheduling stay with the hosts. No request is queued here for a later beat.
use crate::{
    ActionDispatch, AgentActionReply, AgentDispatch, AgentStepInput, Beat, CaptureInterval,
    CombatRequest, CommandContext, ControlTimeline, GoalDirective, GoalSource,
    HeuristicMeleePolicy, LocomotionIntent, NavHintObs, ObservationGap, ObservationInput,
    ObservationOwner, PolicyChoice, ReceiptEvent, RejectionReason, SocialAction, TrajectoryFrame,
    TrajectorySource,
};
use eq_client_core::{
    ClientCommand, WorldUpdate,
    movement::CollisionWorld,
    outbox::Sender,
    world::{Changes, ClientWorld, Reset, Spawn},
};
use std::time::{Duration, Instant};

mod ranged;
mod trace;

/// All facts for a single host update. Never reuse across world applications.
pub struct SimulationFrame<'a, R = Option<f32>> {
    /// The ordinary client state after applying the update.
    pub world: &'a mut ClientWorld,
    /// Same bounded delivery route used by the player's commands.
    pub sender: &'a dyn Sender,
    /// Current prerequisites and admission.
    pub commands: CommandContext,
    /// Time, navigation and velocity in the world sample's coordinate system.
    pub observation: ObservationInput,
    /// Horizontal collision radius resolved by the active zone's asset owner.
    pub radius: &'a dyn Fn(&Spawn) -> R,
    /// Whether the host sends combat ticks.
    pub combat_ticks: bool,
}

/// Receipt processing has no dependency on navigation or loaded models.
pub struct UpdateFrame<'a> {
    /// Applied world, before any subsequent projection.
    pub world: &'a mut ClientWorld,
    /// Ordinary command publisher without the external observation hook.
    pub sender: &'a dyn Sender,
    /// Use the instant and admission at which the update was applied.
    pub commands: CommandContext,
    /// Session clock in the same time domain as observations.
    pub elapsed: Duration,
    /// Whether this host sends combat ticks.
    pub combat_ticks: bool,
}

impl<'a, R> From<SimulationFrame<'a, R>> for UpdateFrame<'a> {
    fn from(frame: SimulationFrame<'a, R>) -> Self {
        Self {
            world: frame.world,
            sender: frame.sender,
            commands: frame.commands,
            elapsed: frame.observation.elapsed,
            combat_ticks: frame.combat_ticks,
        }
    }
}

struct Defense {
    goals: GoalSource,
    policy: TrajectorySource,
    group: bool,
    withdrawal: Option<Withdrawal>,
}

// Keep one fixed waypoint. Recomputing it each beat would move the
// destination as fast as the player and prevent a quiet camp.
struct Withdrawal {
    admission: u64,
    opponent: (u16, u64),
    goal: [f32; 3],
}

impl Withdrawal {
    fn pending(&self, world: &ClientWorld) -> bool {
        let [x, y, _] = self.goal;
        world.session_id() == Some(self.admission)
            && !world.is_dead()
            && world
                .spawn(self.opponent.0)
                .is_some_and(|s| s.revision == self.opponent.1 && !s.is_corpse())
            && world
                .player()
                .is_some_and(|p| (p.position.x - x).hypot(p.position.y - y) > 3.)
    }
}

/// One session, one producer identity, potentially several zone admissions.
pub struct AgentController {
    timeline: ControlTimeline,
    trace: trace::ReplyTrace,
    evidence: ObservationOwner,
    dispatch: AgentDispatch,
    heuristic: HeuristicMeleePolicy,
    after_defense: Option<Defense>,
    goals: GoalSource,
    rear: crate::steering::RearGuard,
    motion: LocomotionIntent,
    // The host turns to its shot between two episodes, for a moment only.
    facing: Option<(f32, Instant)>,
    navigation: Option<NavigationScope>,
    death_pending: bool,
}

struct NavigationScope {
    admission: u64,
    player: u16,
    navmesh_ready: bool,
}

impl NavigationScope {
    fn from_observation(obs: &crate::AgentObservation) -> Self {
        Self {
            admission: obs.admission_id,
            player: obs.self_state.spawn_id,
            navmesh_ready: obs.nav_hint.navmesh_ready,
        }
    }

    fn terminal_hint(&self, world: &ClientWorld, collision: &CollisionWorld) -> Option<NavHintObs> {
        let player = world.player()?;
        let at = player.position;
        let origin = glam::Vec3::from_array(eq_client_core::render_position(at));
        if world.session_id()? != self.admission
            || player.spawn_id != self.player
            || !origin.is_finite()
            || !(0.0..eq_client_core::FULL_TURN).contains(&at.heading)
        {
            return None;
        }
        // Last confirmed mesh readiness belongs to this admission. Movement
        // can change all eight distances between a decision and the death.
        Some(NavHintObs {
            navmesh_ready: self.navmesh_ready,
            clearance_rays: crate::clearance(collision, origin, at.heading),
            target_los: None,
            target_reachable: None,
        })
    }
}

// Authority changes may only release inputs. There is no outbox available here.
struct Release<'a>(&'a mut LocomotionIntent);
impl ActionDispatch for Release<'_> {
    fn submit(&mut self, _: CombatRequest) -> Result<u64, RejectionReason> {
        Err(RejectionReason::ControlRevoked)
    }
    fn drive(&mut self, _: LocomotionIntent) {
        *self.0 = LocomotionIntent::Idle;
    }
}

impl AgentController {
    /// Construct paused on the first admission. A missing policy is recording only.
    /// Returns None for an invalid heading rate.
    ///
    /// # Errors
    /// Refuses to reuse an identity if system randomness is unavailable.
    pub fn start(
        id: u32,
        admission: u64,
        policy: Option<PolicyChoice>,
        turn_rate: f32,
        goals: GoalSource,
    ) -> Result<Option<Self>, getrandom::Error> {
        let source = match policy {
            Some(PolicyChoice::Heuristic) => TrajectorySource::Heuristic,
            Some(PolicyChoice::Ipc(_)) => TrajectorySource::Model("ipc".into()),
            None => TrajectorySource::Human,
        };
        Ok(
            ControlTimeline::start(id, source, turn_rate)?.map(|timeline| Self {
                timeline,
                trace: trace::ReplyTrace::default(),
                dispatch: AgentDispatch::default(),
                evidence: ObservationOwner::new(admission),
                heuristic: HeuristicMeleePolicy::default(),
                after_defense: None,
                goals,
                rear: crate::steering::RearGuard::default(),
                motion: LocomotionIntent::Idle,
                facing: None,
                navigation: None,
                death_pending: false,
            }),
        )
    }

    /// Complete attackers beyond the nearby capacity on the last observation.
    pub fn threat_overflow(&self) -> usize {
        self.goals.overflow
    }

    /// Currently active objective, including any automatic recovery.
    pub fn goal(&self) -> &GoalDirective {
        self.goals.active()
    }

    /// Whether health alone is keeping this character at rest. Other slots
    /// must never learn the private mana band from the combined directive.
    pub fn resting_for_health(&self) -> bool {
        self.goals.health_rest
    }

    /// Underlying directive, unaffected by temporary recovery.
    pub fn base_goal(&self) -> &GoalDirective {
        self.goals.base()
    }

    /// Whether the current admission's pursuit rule is still deferring this
    /// spawn. Check before issuing a point walk to it.
    pub fn approach_deferred(&self, key: (u16, u64), elapsed: Duration) -> bool {
        self.goals.chases.deferred(key, elapsed)
    }

    /// Resolve a roster-dependent launch directive before the first beat of
    /// a new admission, without changing the current input owner.
    pub fn admission_goal(&mut self, goals: GoalSource) {
        self.goals = goals;
    }

    /// Switch between holding camp and walking home within one admission.
    /// Retire stale steering and replies, keeping pursuits and retry deadlines.
    #[must_use]
    pub fn change_camp_phase(&mut self, mut goals: GoalSource) -> Option<TrajectoryFrame> {
        let completed = self.gap();
        goals.chases = std::mem::take(&mut self.goals.chases);
        goals.hold = std::mem::take(&mut self.goals.hold);
        self.goals = goals;
        completed
    }

    /// Support characters never open melee. A pending heal also preempts
    /// sitting or walking until it completes.
    pub fn set_healer(&mut self, casting: bool) {
        self.heuristic.healer = Some(casting);
    }

    /// Local posture constraints for the host's low-mana diagnostics.
    pub fn rest_hold(&self) -> Option<&'static str> {
        if self.heuristic.healer == Some(true) {
            Some("healer_busy")
        } else if self.goals.hold.watching() {
            Some("incoming_pull")
        } else {
            None
        }
    }

    /// Supply this character's own mana to the built-in rules only.
    pub fn set_mana_percent(&mut self, percent: Option<u8>) {
        self.goals.mana = percent.filter(|_| self.timeline.uses_heuristic());
        self.heuristic.top_up = false;
    }

    /// At a quiet camp the built-in policy can sit without changing its
    /// objective. A puller still needs its camp observation to find a pull.
    pub fn set_camp_mana(&mut self, percent: Option<u8>, quiet: bool) {
        self.set_mana_percent(percent);
        self.heuristic.top_up = quiet
            && !self.goals.hold.watching()
            && self.goals.mana.is_some_and(|value| value < 100);
    }

    /// Changing the goal invalidates motion and any preceding policy decision.
    /// The operator must explicitly hand back before the new goal can run.
    pub fn select_goal(&mut self, goal: GoalDirective, frame_ms: u64) {
        let _ = self.manual_input(frame_ms);
        self.goals.set_goal(goal);
    }

    /// Explicit startup authorization or handback from the HUD.
    pub fn arm(&mut self, frame_ms: u64) {
        self.timeline.arm(frame_ms);
    }

    /// True only when a connected policy has authority for the current generation.
    pub fn armed(&self) -> bool {
        self.timeline.policy_epoch().is_some()
    }

    /// Received attacks on this character within the ordinary victim window.
    /// Unidentified incoming damage can defer camp but never authorize a target.
    #[must_use]
    pub fn under_attack(&self, world: &ClientWorld, elapsed: Duration) -> bool {
        self.evidence.under_attack(world, elapsed)
    }

    /// A recent swing by an identified NPC against this character or a groupmate.
    #[must_use]
    pub fn group_attacked(&self, world: &ClientWorld, elapsed: Duration) -> bool {
        self.evidence
            .group_attacked(world, elapsed, &self.goals.hold)
    }

    /// One (NPC, current victim) spawn ID pair per live attacker this client
    /// sees fighting its group. Includes held NPCs, just like the personal attack check.
    pub fn group_threats<'a>(
        &'a self,
        world: &'a ClientWorld,
        elapsed: Duration,
    ) -> impl Iterator<Item = (u16, u16)> + 'a {
        self.evidence.group_threats(world, elapsed)
    }

    /// Update before choosing a camp phase. Only walking to a held creature
    /// stops. The walk home and the recorded sequence carry on, and a pending
    /// reply is checked against the new hold when it arrives.
    pub fn set_pull_hold(&mut self, hold: crate::PullHold) {
        if self.goals.hold == hold {
            return;
        }
        self.goals.chases.stop_held(&hold);
        self.goals.hold = hold;
        if let LocomotionIntent::StickTarget {
            spawn_id, revision, ..
        } = self.motion
            && self.goals.hold.lists((spawn_id, revision))
        {
            self.release_steering();
        }
    }

    /// Only the built-in policy uses these local sightings.
    pub fn set_quiet_roots(&mut self, roots: impl Iterator<Item = (u16, u64)>) {
        self.heuristic.roots.clear();
        self.heuristic.roots.extend(roots);
    }

    /// A fleeing enemy admitted by the current pursuit and contact checks.
    #[must_use]
    pub fn runner(&self, world: &ClientWorld, now: Duration) -> Option<(u16, u64)> {
        self.goals.chases.running_enemy(world, now)
    }

    /// A current fight that also interrupts automatic rest, including
    /// pursuit in the gap after the last swing.
    #[must_use]
    pub fn finishing_fight(&self, world: &ClientWorld, elapsed: Duration) -> bool {
        if let Some(exit) = self
            .after_defense
            .as_ref()
            .and_then(|d| d.withdrawal.as_ref())
        {
            return exit.pending(world);
        }
        self.goals.chases.opponent(world, elapsed).is_some()
    }

    /// After the final combat allowance, end pursuits and disengage by the
    /// ordinary safe walking path. An attack still permits defense. `retreat`
    /// finds a walkable place away from the opponent. A blocked walk cannot
    /// by itself authorize sitting.
    pub fn withdraw(
        &mut self,
        world: &ClientWorld,
        elapsed: Duration,
        retreat: impl FnOnce(eq_client_core::WorldPosition) -> Option<[f32; 3]>,
    ) {
        let Some(defense) = &mut self.after_defense else {
            return;
        };
        if !defense.group || defense.withdrawal.is_some() {
            return;
        }
        let (Some(enemy), Some(player), Some(admission)) = (
            self.goals.chases.opponent(world, elapsed),
            world.player(),
            world.session_id(),
        ) else {
            return;
        };
        let from = player.position;
        let at = enemy.state.position;
        let away = glam::Vec2::new(from.x - at.x, from.y - at.y)
            .try_normalize()
            .unwrap_or(glam::Vec2::Y)
            * 24.;
        defense.withdrawal = Some(Withdrawal {
            admission,
            opponent: (enemy.state.spawn_id, enemy.revision),
            goal: retreat(at).unwrap_or([from.x + away.x, from.y + away.y, from.z]),
        });
        self.release_steering();
    }

    /// Use only the local Idle heuristic while waiting for group formation.
    /// Start between intervals and arm separately. A recording-only session
    /// cannot enter this mode.
    pub fn begin_setup_defense(&mut self) {
        self.begin_defense(false);
    }

    /// Keep helping the confirmed group during shutdown. Retain a pinned
    /// assist, but never start a fresh pull for a hold-camp goal.
    pub fn begin_group_defense(&mut self) {
        self.begin_defense(true);
    }

    fn begin_defense(&mut self, group: bool) {
        if !self.setup_defending()
            && let Some(policy) = self.timeline.begin_setup_defense()
        {
            let goal = match self.base_goal() {
                goal @ (GoalDirective::AssistMember { .. } | GoalDirective::HoldCamp { .. })
                    if group =>
                {
                    goal.clone()
                }
                _ => GoalDirective::Idle,
            };
            let mut defense = GoalSource::new(goal);
            if group {
                defense.chases = std::mem::take(&mut self.goals.chases);
            }
            let goals = std::mem::replace(&mut self.goals, defense);
            self.after_defense = Some(Defense {
                goals,
                policy,
                group,
                withdrawal: None,
            });
        }
    }

    /// Whether the runner has reserved decisions for local defense.
    #[must_use]
    pub fn setup_defending(&self) -> bool {
        self.after_defense.is_some()
    }

    /// Release steering and reset the decision epoch before restoring the
    /// configured policy. Pending gameplay receipts survive the transition.
    #[must_use]
    pub fn end_setup_defense(&mut self) -> Option<TrajectoryFrame> {
        let defense = self.after_defense.take()?;
        let completed = self.gap();
        self.goals = defense.goals;
        self.timeline.restore_policy(defense.policy);
        completed
    }

    /// Revoke before any other actions. If true, immediately open a new
    /// interval with [`Self::beat`] before applying the first manual action.
    #[must_use]
    pub fn manual_input(&mut self, frame_ms: u64) -> bool {
        let epoch = self.timeline.control_epoch();
        let changed = self
            .timeline
            .manual_input(frame_ms, &mut Release(&mut self.motion));
        if changed {
            self.trace.takeover(epoch);
        }
        changed
    }

    /// The open interval receives physical movement and observed manual input.
    pub fn capture(&mut self) -> Option<&mut CaptureInterval> {
        self.timeline.capture()
    }

    /// Report every non-policy command at enqueue time before local projection.
    pub fn external_sent(&mut self, world: &ClientWorld, command: &ClientCommand) {
        self.dispatch
            .external_sent(world, &mut self.evidence, command);
    }

    /// Submit a runner-authorized invitation or answer during group setup.
    /// The runner checks the launch roster in this same world and declines
    /// unrelated invitations. Only a roster update establishes membership.
    ///
    /// # Errors
    /// Refuses other actions, stale or ambiguous identities, duplicate
    /// submissions and ordinary outbox failures.
    pub fn setup_group(
        &mut self,
        world: &ClientWorld,
        sender: &dyn Sender,
        commands: CommandContext,
        action: SocialAction,
    ) -> Result<(), RejectionReason> {
        match &action {
            SocialAction::GroupInvite { spawn_id, .. } => {
                let peer = world
                    .spawn(*spawn_id)
                    .ok_or(RejectionReason::StaleRevision)?;
                if peer.is_corpse()
                    || world.group().is_some_and(|group| {
                        !world.leads_group()
                            || group.members.len() >= crate::resources::GROUP_LIMIT
                            || group
                                .members
                                .iter()
                                .any(|name| name.eq_ignore_ascii_case(&peer.state.name))
                    })
                {
                    return Err(RejectionReason::ControlRevoked);
                }
            }
            SocialAction::GroupAccept { .. } | SocialAction::GroupDecline { .. }
                if world.group().is_none() => {}
            _ => return Err(RejectionReason::ControlRevoked),
        }
        let command = commands.command(world, CombatRequest::Social(action))?;
        let ClientCommand::Group(group) = &command else {
            return Err(RejectionReason::ControlRevoked);
        };
        if !self.evidence.group_available(group) {
            return Err(RejectionReason::ControlRevoked);
        }
        sender
            .deliver(world, command.clone())
            .map_err(crate::commands::refusal)?;
        self.external_sent(world, &command);
        Ok(())
    }

    /// Run even while a human plays, independently of socket and policy ticks.
    pub fn expire(&mut self, now: Instant, timeout: Duration) {
        self.evidence.expire(now, timeout);
        for outcome in self.timeline.arbiter().expire(now, timeout) {
            self.timeline.outcome(outcome);
        }
    }

    /// Process exactly once after each world application, before native assist handling.
    /// The host opens a new episode on a replacement admission.
    ///
    /// # Errors
    /// A refused assist follow-up is never retried. A selection with incomplete
    /// live evidence cannot settle and is left to expire.
    pub fn applied(
        &mut self,
        frame: UpdateFrame<'_>,
        update: &WorldUpdate,
        changes: &Changes,
    ) -> Result<(), RejectionReason> {
        // A terminal delta belongs only to its death update. Even a host
        // that skipped terminal capture cannot publish it after respawn.
        if self.death_pending {
            self.evidence.discard_interval();
        }
        self.death_pending = changes.reset == Some(Reset::Died);
        if self.death_pending {
            self.timeline.interrupt(&mut Release(&mut self.motion));
        } else if changes.entered || changes.reset.is_some() {
            self.navigation = None;
        }
        let UpdateFrame {
            world,
            sender,
            commands,
            elapsed,
            combat_ticks,
        } = frame;
        let mut sink = self.dispatch.frame(
            world,
            &mut self.evidence,
            sender,
            commands,
            self.timeline.policy_epoch(),
            &mut self.motion,
        );
        let Some(receipt) = sink.applied(
            update,
            changes,
            commands.stamp.created,
            elapsed,
            self.timeline.arbiter(),
            combat_ticks,
        )?
        else {
            return Ok(());
        };
        // An independent skill or posture receipt remains valid even if
        // e.g. navigation is unavailable while the zone is rebuilding.
        let outcome = match receipt.event {
            ReceiptEvent::Evidence(e) => {
                self.timeline
                    .arbiter()
                    .settle(receipt.admission, receipt.seq, e)
            }
            ReceiptEvent::Selected(key, _) => {
                // The book matched the authoritative request and answer. Check
                // the same incarnation again before releasing the barrier.
                if world.session_id() != Some(receipt.admission)
                    || world.target_intent().and_then(|state| state.spawn_id) != key.map(|k| k.0)
                    || key.is_some_and(|(id, revision)| {
                        world.spawn(id).is_none_or(|s| s.revision != revision)
                    })
                {
                    return Err(RejectionReason::StaleRevision);
                }
                self.timeline.arbiter().settle_bound(
                    receipt.seq,
                    receipt.admission,
                    crate::TargetSettlement::Selected(key),
                )
            }
            ReceiptEvent::AssistCandidate(_) => None,
        };
        if let Some(outcome) = outcome {
            self.timeline.outcome(outcome);
        }
        Ok(())
    }

    /// Sample an interval at 10 Hz or immediately upon manual takeover.
    /// Built-in decisions use the same live validation as model replies.
    /// Send only a returned request to IPC. Enqueue the completed frame once.
    ///
    /// # Errors
    /// Missing evidence stops input immediately. Close the interval before
    /// retrying and record the discontinuity as a new episode.
    pub fn beat<R: Into<crate::ModelRadius>>(
        &mut self,
        frame: SimulationFrame<'_, R>,
    ) -> Result<Beat, ObservationGap> {
        self.beat_observing(frame, |_| {})
    }

    /// Share exactly the policy's observation with a group coordinator.
    /// This also works when the built-in policy consumes the request here.
    ///
    /// # Errors
    /// Returns the same observation gaps as [`Self::beat`].
    pub fn beat_observing<R: Into<crate::ModelRadius>>(
        &mut self,
        frame: SimulationFrame<'_, R>,
        observe: impl FnOnce(&crate::AgentObservation),
    ) -> Result<Beat, ObservationGap> {
        self.beat_watching_pulls(frame, false, |obs, _| observe(obs))
    }

    /// When watching camp, also share eligible spawn identities from the
    /// complete projection. These never enter the policy or recording.
    ///
    /// # Errors
    /// Returns the same observation gaps as [`Self::beat`].
    pub fn beat_watching_pulls<R: Into<crate::ModelRadius>>(
        &mut self,
        frame: SimulationFrame<'_, R>,
        watching: bool,
        observe: impl FnOnce(&crate::AgentObservation, &[(u16, u64)]),
    ) -> Result<Beat, ObservationGap> {
        self.beat_with_decision(frame, watching, observe, || {})
    }

    /// Like [`Self::beat_watching_pulls`], with a notice immediately after
    /// the built-in policy chooses its reply and before dispatch can queue it.
    ///
    /// # Errors
    /// Returns the same observation gaps as [`Self::beat`].
    pub fn beat_with_decision<R: Into<crate::ModelRadius>>(
        &mut self,
        frame: SimulationFrame<'_, R>,
        watching: bool,
        observe: impl FnOnce(&crate::AgentObservation, &[(u16, u64)]),
        decided: impl FnOnce(),
    ) -> Result<Beat, ObservationGap> {
        self.goals.pull_candidates = watching.then(Vec::new);
        let now = frame.observation.now;
        let world = frame.world;
        let projected = self.evidence.beat(
            world,
            &mut self.goals,
            frame.observation,
            frame.radius,
            &mut Vec::new(),
        );
        let pulls = self.goals.pull_candidates.take();
        let mut obs =
            projected.inspect_err(|_| self.timeline.interrupt(&mut Release(&mut self.motion)))?;
        if let Some(defense) = &self.after_defense {
            // The base directive supplies the original leash, never a
            // fresh pull. Setup without a roster permits only self defense.
            obs.goal_has_live_target = false;
            for actor in obs.target.iter_mut().chain(&mut obs.nearby) {
                // Withdrawing ends a pursuit, never the defense against an
                // opponent that follows and keeps hitting.
                actor.combat.goal_authorized &= actor.combat.is_hitting_me
                    || defense.group
                        && (actor.combat.hitting_group_member.is_some()
                            || defense.withdrawal.is_none() && self.goals.chases.permits(actor));
                obs.goal_has_live_target |= actor.combat.goal_authorized;
            }
            if let Some(exit) = defense
                .withdrawal
                .as_ref()
                .filter(|exit| !obs.goal_has_live_target && exit.pending(world))
            {
                let [x, y, z] = exit.goal;
                obs.goal = GoalDirective::MoveTo {
                    x,
                    y,
                    z,
                    stop_radius: 2.,
                };
            } else if !obs.goal_has_live_target {
                obs.goal = GoalDirective::Idle;
            }
        }
        observe(&obs, pulls.as_deref().unwrap_or_default());
        self.rear.observe(&obs);
        self.navigation = Some(NavigationScope::from_observation(&obs));
        let mut beat = self.timeline.beat(now, obs);
        if world.is_dead() || !world.in_world() {
            self.timeline.interrupt(&mut Release(&mut self.motion));
            beat.request = None;
        } else if self.timeline.uses_heuristic()
            && let Some(step) = beat.request.take()
        {
            self.heuristic.mana_rest =
                self.goals.mana.is_some() && self.goals.active() != self.goals.base();
            let reply = self.heuristic.reply(&step);
            decided();
            let mut sink = self.dispatch.frame(
                world,
                &mut self.evidence,
                frame.sender,
                frame.commands,
                self.timeline.policy_epoch(),
                &mut self.motion,
            );
            // No updates can run between this observation and synchronous dispatch.
            let _ = self.timeline.reply(now, reply, &step.obs, &mut sink);
        }
        Ok(beat)
    }

    /// Mark a skipped socket write. Never resend that observation.
    pub fn send_failed(&mut self, step: &AgentStepInput) {
        self.timeline.send_failed(step);
    }

    /// Revalidate against this frame, without consuming pending event deltas.
    ///
    /// # Errors
    /// Refuses a revoked or incomplete live view. Late replies have no effect.
    pub fn reply<R: Into<crate::ModelRadius>>(
        &mut self,
        frame: SimulationFrame<'_, R>,
        reply: AgentActionReply,
    ) -> Result<bool, RejectionReason> {
        let now = frame.observation.now;
        if self.setup_defending() || !self.timeline.awaiting(now, &reply) {
            return Ok(false);
        }
        let live = self
            .evidence
            .live(
                frame.world,
                &mut self.goals,
                frame.observation,
                frame.radius,
            )
            .map_err(|_| {
                self.timeline.interrupt(&mut Release(&mut self.motion));
                RejectionReason::ControlRevoked
            })?;
        self.rear.observe(&live);
        self.navigation = Some(NavigationScope::from_observation(&live));
        let mut sink = self.dispatch.frame(
            frame.world,
            &mut self.evidence,
            frame.sender,
            frame.commands,
            self.timeline.policy_epoch(),
            &mut self.motion,
        );
        self.timeline.reply(now, reply, &live, &mut sink)
    }

    /// Release policy steering if the host cannot sample again before expiry.
    /// Returns the deadline of any remaining movement. This checks only the
    /// active policy's movement and never advances or dispatches a decision.
    #[must_use]
    pub fn guard_motion(&mut self, through: Instant) -> Option<Instant> {
        if !self.armed() {
            return None;
        }
        let deadline = self.timeline.guard_motion(through);
        if deadline.is_none() {
            self.motion = LocomotionIntent::Idle;
        }
        deadline
    }

    /// Sample on every simulation frame. This enforces movement expiry while IPC is stalled.
    pub fn motion(&mut self, now: Instant) -> &LocomotionIntent {
        if self.timeline.motion(now) == &LocomotionIntent::Idle {
            self.motion = self
                .facing
                .filter(|&(_, until)| now < until)
                .map_or(LocomotionIntent::Idle, |(heading, _)| {
                    LocomotionIntent::FaceHeading(heading)
                });
        }
        self.rear.constrain(&mut self.motion);
        self.goals.chases.constrain(&mut self.motion);
        &self.motion
    }

    pub(crate) fn approach(
        &mut self,
        world: &ClientWorld,
        span: Duration,
        driver: &eq_client_movement::driver::Driver,
    ) {
        if let LocomotionIntent::StickTarget {
            spawn_id, revision, ..
        } = self.motion
            && !driver.searching()
            && world.target_intent().and_then(|t| t.spawn_id) == Some(spawn_id)
            && world.spawn(spawn_id).is_some_and(|s| {
                s.revision == revision && s.state.kind == eq_client_core::SpawnKind::Npc
            })
            && let Some(player) = world.player()
        {
            let route = driver.pursuit_distance(player.position);
            self.goals.chases.walk((spawn_id, revision), span, route);
        }
    }

    /// Discard held steering until another decision passes arbitration.
    pub(crate) fn release_steering(&mut self) {
        self.timeline.release_steering();
        self.motion = LocomotionIntent::Idle;
        self.facing = None;
    }

    /// Immediately halt on a connection loss or revoked game admission.
    pub fn disconnect(&mut self) {
        self.timeline.disconnect(&mut Release(&mut self.motion));
    }

    /// Resume IPC on a new episode. Does not take control away from a human.
    pub fn reconnect(&mut self) {
        self.timeline.reconnect();
    }

    /// Stop movement, reject replies and close an incomplete interval once.
    /// Repeated gaps before the next beat share a single reset. Commands
    /// already sent still await evidence from the same admission.
    #[must_use]
    pub fn gap(&mut self) -> Option<TrajectoryFrame> {
        self.navigation = None;
        self.facing = None;
        self.timeline.gap(&mut Release(&mut self.motion))
    }

    /// Capture death immediately after applying the update and closing the
    /// prior interval, before applying another update. Supply only the
    /// current admission's collision view. No input is requested.
    ///
    /// # Errors
    /// A missing death boundary, unavailable geometry or incomplete evidence
    /// prevents capture. The failed delta never carries into a respawn.
    pub fn terminal(
        &mut self,
        world: &ClientWorld,
        collision: Option<&CollisionWorld>,
        now: Instant,
        elapsed: Duration,
    ) -> Result<TrajectoryFrame, ObservationGap> {
        if !std::mem::take(&mut self.death_pending) {
            return Err(ObservationGap::Admission);
        }
        let observation = self.death_observation(world, collision, now, elapsed);
        match observation {
            Ok(obs) => Ok(self.timeline.terminal(obs)),
            Err(gap) => {
                self.evidence.discard_interval();
                Err(gap)
            }
        }
    }

    /// Immediately after [`Self::terminal`], queue this observation once on
    /// the same IPC connection, ahead of any respawn. It closes an existing
    /// model interval only and never grants authority to submit an action.
    #[must_use]
    pub fn terminal_input(&self, frame: &TrajectoryFrame) -> Option<AgentStepInput> {
        if self.setup_defending() {
            return None;
        }
        self.timeline.terminal_input(frame)
    }

    fn death_observation(
        &mut self,
        world: &ClientWorld,
        collision: Option<&CollisionWorld>,
        now: Instant,
        elapsed: Duration,
    ) -> Result<crate::AgentObservation, ObservationGap> {
        if !world.is_dead() || self.timeline.capture().is_some() {
            return Err(ObservationGap::Admission);
        }
        let nav_hint = self
            .navigation
            .take()
            .and_then(|scope| scope.terminal_hint(world, collision?))
            .ok_or(ObservationGap::Navigation)?;
        let tick = ObservationInput {
            now,
            elapsed,
            velocity: [0.; 3],
            stuck: false,
            in_combat: false,
            assisted: None,
            nav_hint,
            water: None,
            nav_target: None,
        };
        self.evidence
            .beat(world, &mut self.goals, tick, |_| None, &mut Vec::new())
    }

    /// Finalize the previous admission before the first beat of the next.
    #[must_use]
    pub fn new_episode(&mut self) -> Option<TrajectoryFrame> {
        self.navigation = None;
        self.goals.hold = crate::PullHold::default();
        self.goals.chases = crate::goal::Chases::default();
        self.timeline.new_episode(&mut Release(&mut self.motion))
    }

    /// Close the final interval on shutdown, terminal death or loss.
    #[must_use]
    pub fn close(&mut self) -> Option<TrajectoryFrame> {
        self.timeline.close()
    }
}

#[cfg(test)]
mod tests;
