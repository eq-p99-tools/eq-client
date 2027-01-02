//! A single character and its ordered SDK stream. Session identities stay
//! distinct even when different workers assign the same admission number.
mod casting;
pub(crate) mod journal;
pub(crate) use casting::Gem;
mod defense;
mod healing;
pub(crate) use healing::TANK_LIMIT;
mod mana;
mod waits;
pub(crate) use waits::{Wait, WaitLog};
mod motion;
mod queue;
mod ranged;
pub(crate) use ranged::Shot;
mod recovery;
mod roots;
mod shutdown;
mod signals;
pub(crate) use signals::has_mana;
mod spells;
pub(crate) mod split;
#[cfg(test)]
#[path = "tests.rs"]
mod tests;
pub(crate) mod zone;
use crate::{
    Outcome, observe,
    run::{
        Output,
        camp::{Member, Phase, Progress},
    },
};
use eq_client_agent::{
    AgentActionReply, AgentController, AgentStepInput, CommandContext, LocalAgentOptions,
    ObservationGap, PolicyChoice, RejectionReason, SimulationFrame, UpdateFrame,
};
use eq_client_core::{
    CampStatus, ClientCommand, LeaveCommand, Posture, PostureCommand, WorldEvent, WorldUpdate,
    camp::{CampOutcome, CampTo},
    combat::CombatCommand,
    outbox::{Refusal, Sender},
    stamp::Stamp,
    world::{ClientWorld, Link, Reset},
};
use eq_network::client::{ClientEvent, ConnectionStage, ConnectionState, RecordEvent, Wake};
use motion::Motion;
use queue::Queue;
use shutdown::CampPhase;
use std::{
    sync::mpsc::SyncSender,
    time::{Duration, Instant},
};
use zone::ZoneCache;

// The private EQEmu launch uses the Titanium command tick. Attack on Assist
// stays disabled so the controller can verify the selection before attacking.
const COMBAT_TICKS: bool = true;
const RECEIPT_LIMIT: Duration = Duration::from_secs(2);
const ENTRY_TIMEOUT: Duration = Duration::from_secs(120);
const SHUTDOWN_LIMIT: Duration = Duration::from_secs(180);
const PURSUIT_LIMIT: Duration = Duration::from_secs(90);
const CAMP_PHASE_TIMEOUT: Duration = Duration::from_secs(60);
// A short park on Windows can take a complete timer quantum (~16 ms).
// Leave time for the scheduler to revisit every slot before steering expires.
const WAKE_MARGIN: Duration = Duration::from_millis(20);

/// Hold-camp coordinates have no zone. Report where each slot actually
/// entered, without treating any one slot as the intended destination.
#[derive(Default)]
pub(crate) struct CampZones(std::collections::BTreeMap<u32, ([u32; 3], String)>);

impl CampZones {
    fn entered(&mut self, host: &Host) -> Option<String> {
        use eq_client_agent::GoalDirective;

        let slot = host.slot;
        let world = &host.world;
        let zone = host.zone_label()?;
        let point = if let Some((point, previous)) = self.0.get(&slot) {
            if *previous == zone {
                return None;
            }
            *point
        } else {
            let launch = host
                .options
                .goal_source(world.player()?.spawn_id, &[])
                .ok()?;
            let GoalDirective::HoldCamp { x, y, z, .. } = launch.base() else {
                return None;
            };
            [*x, *y, *z].map(f32::to_bits)
        };
        self.0.insert(slot, (point, zone.clone()));
        let line = format!("slot {slot} entered {zone} (hold-camp launch)");
        if let Some((peer, (_, other))) = self
            .0
            .iter()
            .find(|(_, (at, name))| *at == point && *name != zone)
        {
            return Some(format!(
                "{line}, slot {peer} entered {other} with the same camp coordinates"
            ));
        }
        Some(line)
    }
}

pub(crate) struct Host {
    pub slot: u32,
    pub group: Option<crate::group::Group>,
    options: LocalAgentOptions,
    world: ClientWorld,
    // Keep the last known bind across admission resets until the new profile arrives.
    bind_zone: Option<&'static str>,
    queue: Queue,
    motion: Motion,
    air: eq_client_movement::breath::AirState,
    controller: Option<AgentController>,
    mana: mana::Mana,
    pub(crate) agents: Vec<String>,
    people: crate::group::People,
    signals: signals::Signals,
    recovery: recovery::Recovery,
    healer: Option<healing::Healer>,
    terminal: Option<AgentStepInput>,
    started: Instant,
    duration: Duration,
    until: Option<Instant>,
    admission: Option<u64>,
    goal_bound: bool,
    return_progress: Option<Progress>,
    pub(crate) retreat: crate::run::camp::Retreat,
    pub(crate) swings: crate::run::camp::Swings,
    pub(crate) sight: crate::run::camp::Sight,
    camp_phase: Option<Phase>,
    shot: Shot,
    melee_ready: Option<Instant>,
    cast: Option<casting::Cast>,
    journal: journal::Journal,
    split: split::Split,
    roots: roots::Roots,
    outage: Option<Instant>,
    // One clock across combat, withdrawal and retries. The last camp
    // submitted before it runs out keeps its own reply deadline.
    finish_until: Option<Instant>,
    camp_deadline: Option<Instant>,
    reply_deadline: Option<Instant>,
    camp_again: Option<Instant>,
    camps: u32,
    phase: CampPhase,
    outcome: Option<Outcome>,
    gap: Option<ObservationGap>,
    gap_since: Instant,
    crowded: bool,
    paused: std::collections::BTreeMap<String, Duration>,
}

impl Host {
    pub fn attach(&mut self, cache: Option<&ZoneCache>, link_ready: bool) {
        if let Some(cache) = cache {
            self.motion.spells = cache.spells.clone();
        }
        // Later slots can miss the shared inference link's Connected event.
        if link_ready {
            self.connected();
        }
    }

    pub fn new(
        slot: u32,
        options: LocalAgentOptions,
        duration: Duration,
        commands: SyncSender<ClientCommand>,
        wake: Wake,
        now: Instant,
    ) -> Self {
        let mut queue = Queue::new(commands, wake);
        if options.record_trajectories.is_some() {
            queue.record_skills();
        }
        let outage = matches!(options.policy, Some(PolicyChoice::Ipc(_))).then_some(now);
        Self {
            slot,
            group: None,
            options,
            world: ClientWorld::default(),
            bind_zone: None,
            queue,
            motion: Motion::new(slot),
            air: eq_client_movement::breath::AirState::default(),
            controller: None,
            mana: mana::Mana::default(),
            agents: Vec::new(),
            people: crate::group::People::default(),
            signals: signals::Signals::default(),
            recovery: recovery::Recovery::default(),
            healer: None,
            terminal: None,
            started: now,
            duration,
            until: None,
            admission: None,
            goal_bound: false,
            return_progress: None,
            retreat: crate::run::camp::Retreat::default(),
            swings: crate::run::camp::Swings::default(),
            sight: crate::run::camp::Sight::default(),
            camp_phase: None,
            shot: Shot::default(),
            melee_ready: None,
            cast: None,
            journal: journal::Journal::default(),
            split: split::Split::default(),
            roots: roots::Roots::default(),
            outage,
            finish_until: None,
            camp_deadline: None,
            reply_deadline: None,
            camp_again: None,
            camps: 0,
            phase: CampPhase::Running,
            outcome: None,
            gap: None,
            gap_since: now,
            crowded: false,
            paused: std::collections::BTreeMap::new(),
        }
    }

    pub fn done(&self) -> bool {
        self.outcome.is_some()
    }
    /// Remain released across transfers after the first complete admission.
    pub fn login_finished(&self) -> bool {
        self.until.is_some() || self.done()
    }

    pub fn outcome(&self) -> Outcome {
        self.outcome.unwrap_or(Err("unconfirmed session exit"))
    }
    pub fn fail(&mut self, why: &'static str) {
        self.outcome.get_or_insert(Err(why));
    }

    pub fn connected(&mut self) {
        self.outage = None;
        if let Some(agent) = &mut self.controller
            && !agent.setup_defending()
        {
            agent.reconnect();
        }
    }

    pub fn disconnected(&mut self, now: Instant) {
        self.terminal = None;
        self.outage.get_or_insert(now);
        if let Some(agent) = &mut self.controller
            && !agent.setup_defending()
        {
            agent.disconnect();
        }
    }

    pub fn send_failed(&mut self, step: &AgentStepInput) {
        if step.is_terminal() {
            // Busy means no bytes from this batch were accepted. Keep only
            // the observation, never an old decision, until send or disconnect.
            self.terminal = Some(step.clone());
        } else if let Some(agent) = &mut self.controller {
            agent.send_failed(step);
        }
    }

    // Events and IPC replies can arrive before the first frame at the
    // deadline. Flush the hunting interval before processing any of them.
    fn cut_off_recording(&mut self, now: Instant, output: &mut Output) {
        if self.until.is_some_and(|end| now >= end) && !output.timed_out(self.slot) {
            output.time_limit(
                self.slot,
                self.controller.as_mut().and_then(AgentController::close),
            );
            output.scores.stop(self.slot, self.until.unwrap_or(now));
            eprintln!("slot {} reached its time limit", self.slot);
        }
    }

    pub fn close(&mut self, now: Instant, output: &mut Output) {
        self.end_pause(now);
        if let Some(mut agent) = self.controller.take() {
            output.record(agent.close());
        }
        output.scores.stop(self.slot, now);
    }

    fn elapsed(&self, now: Instant) -> Duration {
        now.saturating_duration_since(self.started)
    }

    fn commands(&self, now: Instant) -> Option<CommandContext> {
        Some(CommandContext {
            stamp: Stamp {
                session_id: self.world.session_id().or(self.admission)?,
                created: now,
            },
            ready: queue::READY,
            velocity: self.motion.velocity(),
            in_liquid: self.motion.in_liquid(&self.world),
            swimming: self.motion.swimming(&self.world),
            attack_on_assist: false,
        })
    }

    fn enter(&mut self, now: Instant, output: &mut Output) -> Outcome {
        let admission = self.world.session_id().ok_or("missing world admission")?;
        if self.admission == Some(admission) || self.phase.waiting_for_reply() {
            return Err("unexpected world admission");
        }
        if let Some(line) = output.camps.entered(self) {
            eprintln!("{line}");
        }
        self.admission = Some(admission);
        self.open_actions(now, admission, &output.members)?;
        self.goal_bound = false;
        self.end_defense(now, output);
        if let Some(agent) = &mut self.controller {
            output.record(agent.new_episode());
        } else if self.options.policy.is_some() || self.options.record_trajectories.is_some() {
            let mut agent = AgentController::start(
                self.slot,
                admission,
                self.options.policy,
                eq_client_movement::TURN_RATE,
                self.options.waiting_goal(),
            )
            .map_err(|_| "cannot allocate independent session identity")?
            .ok_or("invalid movement rate")?;
            if self.outage.is_some() {
                agent.disconnect();
            }
            self.controller = Some(agent);
        }
        Ok(())
    }

    pub fn receive(&mut self, event: ClientEvent, now: Instant, output: &mut Output) {
        if self.done() {
            return;
        }
        self.cut_off_recording(now, output);
        let update = match event {
            ClientEvent::World(event) => WorldUpdate::Game(event),
            ClientEvent::Status(status) => WorldUpdate::Connection(match status.state {
                ConnectionState::Connected => Link::Connected,
                ConnectionState::Zoning => Link::Zoning,
                ConnectionState::Disconnected | ConnectionState::Stopped => Link::Ended,
                _ => Link::LoggingIn,
            }),
            ClientEvent::Progress(stage) => WorldUpdate::Connection(match stage {
                ConnectionStage::Ready => Link::Connected,
                ConnectionStage::ConnectingZone
                | ConnectionStage::LoadingCharacter
                | ConnectionStage::EnteringWorld
                | ConnectionStage::Recording => Link::Entering,
                _ => Link::LoggingIn,
            }),
            ClientEvent::Reconnecting { .. } => return self.fail("unexpected game reconnection"),
            ClientEvent::CommandDropped { .. } => {
                return self.fail("game session dropped a command");
            }
            ClientEvent::Record(record) => match record.event {
                RecordEvent::Chat(event) => {
                    let Some(update) = observe::chat(event) else {
                        return;
                    };
                    update
                }
                RecordEvent::DecodeError(_) => {
                    return self.interrupt(ObservationGap::Events(1), now, output);
                }
                _ => return,
            },
            ClientEvent::Diagnostic(line) if line.starts_with("Rest position mismatch: host=") => {
                eprintln!("slot {} {line}", self.slot);
                return;
            }
            ClientEvent::MovementPacketSnapshot { .. }
            | ClientEvent::Diagnostic(_)
            | ClientEvent::Gap(_)
            | ClientEvent::FilesChecking(_)
            | ClientEvent::FilesOutdated { .. } => return,
        };
        if let Some(log) = &mut output.decisions {
            log.drained(self.slot, Instant::now());
        }
        self.apply(&update, now, output);
    }

    fn note_strike(&mut self, update: &WorldUpdate, now: Instant) {
        if self.queue.group_managed
            && let WorldUpdate::Game(WorldEvent::Damage(hit)) = update
        {
            self.swings
                .record(&self.world, hit, self.retreat.before_return());
            self.sight.contact(&self.world, hit, now);
        }
    }

    /// What this character has seen and heard in one admission.
    fn remember(&mut self, update: &WorldUpdate, afresh: bool, now: Instant) {
        if afresh {
            if let Some(healer) = &mut self.healer {
                healer.reset();
            }
            self.mana = mana::Mana::default();
            self.split = split::Split::default();
            self.roots = roots::Roots::default();
            self.swings.clear();
            self.melee_ready = None;
            self.shot = Shot::Ready;
            self.sight = crate::run::camp::Sight::default();
            self.camp_phase = None;
            self.signals.reset_admission();
            if let Some(group) = &mut self.group {
                group.reset_admission();
            }
            return;
        }
        self.mana.observe(&self.world);
        if let Some(healer) = &mut self.healer {
            healer.observe(&self.world, &self.motion.spells, update, now);
        }
        if let Some(group) = &mut self.group {
            group.observe(self.slot, &self.world, update);
        } else if self.queue.group_managed {
            self.people.observe(&self.world, update, false);
            self.signals.receive(&self.world, update, now, &self.agents);
        }
    }

    fn start_clock(&mut self, now: Instant, output: &mut Output) {
        // Entered and Ready can arrive separately. Start the clock once both hold.
        if self.until.is_none() && self.admission.is_some() && self.world.in_world() {
            let limit = self
                .group
                .as_ref()
                .map_or(self.duration, |g| g.people.timeout(ENTRY_TIMEOUT));
            self.until = Some(now + limit);
            if self.group.is_none() {
                output.scores.start(self.slot, now);
            }
            if self.outage.is_some() {
                self.outage = Some(now);
            }
        }
    }

    fn note_death(&mut self, update: &WorldUpdate, now: Instant) {
        if self.queue.group_managed
            && let Some(name) = self.retreat.death(&self.world, update, now)
        {
            self.signals.forget_sighting(&name);
            if self
                .agents
                .iter()
                .enumerate()
                .any(|(i, n)| i + 1 != self.slot as usize && n.eq_ignore_ascii_case(&name))
            {
                self.signals.await_ready(name);
            }
        }
    }

    fn apply_world(
        &mut self,
        update: &WorldUpdate,
        now: Instant,
    ) -> eq_client_core::world::Changes {
        self.note_death(update, now);
        let gems = self.world.gems();
        let changes = self.world.apply(update, now, &self.motion.spells);
        if let WorldUpdate::Game(WorldEvent::BoundIn { zone_id }) = update {
            self.bind_zone = eq_client_core::zones::short_name(u32::from(*zone_id));
        }
        if self.queue.group_managed {
            if changes.reset == Some(Reset::Died) {
                self.recovery.died(self.slot, gems);
            }
            self.recovery
                .observe(self.slot, update, changes.entered, now);
        }
        changes
    }

    fn apply(&mut self, update: &WorldUpdate, now: Instant, output: &mut Output) {
        let kill = crate::run::score::Scores::killing_blow(&self.world, update);
        if let Err(reason) = self.camp_update(update, now) {
            return self.fail(reason);
        }
        self.skill_events(Some(update), now);
        let changes = self.apply_world(update, now);
        self.check_effects(changes.entered || changes.reset.is_some(), now);
        let _ = self.cast_update(Some(update), now);
        self.remember(update, changes.entered || changes.reset.is_some(), now);
        self.see_root(update, now);
        self.split_event(update, now);
        self.shot_answer(update, now);
        self.note_strike(update, now);
        output
            .scores
            .observe(self.slot, &self.world, update, &changes, now, kill);
        if changes.reset.is_some() {
            self.end_pause(now);
        }
        if changes.entered
            && let Err(reason) = self.enter(now, output)
        {
            return self.fail(reason);
        }
        self.sample_gems(now);
        self.start_clock(now, output);
        self.await_admission(changes.reset, now);
        let collision = if changes.reset == Some(Reset::Died) {
            self.motion.terminal_collision(&self.world)
        } else {
            None
        };
        self.motion.receive(&self.world, &changes, now);
        // A client configured to stay seated on a hit reports damage
        // without first breaking camp. Defense still needs that evidence.
        if (!self.phase.waiting_for_reply()
            || matches!(update, WorldUpdate::Game(WorldEvent::Damage(_))))
            && self.controller.is_some()
            && let Some(commands) = self.commands(now)
        {
            self.queue.sample(&self.world, &self.motion, now);
            let elapsed = self.elapsed(now);
            if let Some(agent) = &mut self.controller {
                // Updates can arrive before prepare(). Expire an old assist
                // before its answer can enqueue a follow-up target selection.
                agent.expire(now, RECEIPT_LIMIT);
                let frame = UpdateFrame {
                    world: &mut self.world,
                    sender: &self.queue,
                    commands,
                    elapsed,
                    combat_ticks: COMBAT_TICKS,
                };
                if agent.applied(frame, update, &changes).is_err() {
                    output.record(agent.gap());
                }
                if changes.reset == Some(Reset::Died) {
                    self.goal_bound = false;
                    output.record(agent.close());
                    if !output.timed_out(self.slot) {
                        match agent.terminal(&self.world, collision.as_ref(), now, elapsed) {
                            Ok(record) => {
                                self.journal.tick = Some((record.tick_id, record.obs.tick_ms));
                                if let Some(step) = agent.terminal_input(&record) {
                                    self.terminal = Some(step);
                                }
                                output.record(Some(record));
                            }
                            Err(_) if self.healer.is_none() => output.missing_terminal(),
                            Err(_) => {}
                        }
                    }
                }
            }
        }
        if let Some(done) = self.world.camp_completion() {
            self.outcome = Some(
                if self.phase.waiting_for_reply()
                    && done.admission_id == self.admission
                    && done.outcome == CampOutcome::LogoutReply
                {
                    if self.group.is_some() {
                        Err("group setup did not finish before camp")
                    } else {
                        if self.retreat.gathered() {
                            eprintln!("slot {} retreated", self.slot);
                        }
                        Ok(())
                    }
                } else {
                    Err("camp unconfirmed")
                },
            );
        } else if matches!(update, WorldUpdate::Connection(Link::Ended)) {
            self.fail("game session ended before logout reply");
        } else if !self.world.in_world()
            && (self.goal_bound || self.defending())
            && let Some(agent) = &mut self.controller
        {
            // A pending transfer may be refused. Revoke the prior decision,
            // but keep the pinned goal until a real admission replaces it.
            output.record(agent.gap());
        }
    }

    fn interrupt(&mut self, gap: ObservationGap, now: Instant, output: &mut Output) {
        if let Some(agent) = &mut self.controller {
            output.record(agent.gap());
            if self.world.in_world() && self.gap != Some(gap) {
                self.end_pause(now);
                eprintln!(
                    "slot {} paused for missing observation evidence ({gap:?})",
                    self.slot
                );
                self.gap = Some(gap);
                self.gap_since = now;
            }
        }
    }

    // Count observed intervals, including delays between beats. A change
    // of reason ends one interval and starts the next at the same instant.
    fn end_pause(&mut self, now: Instant) {
        if let Some(gap) = self.gap.take() {
            // Counts vary from beat to beat. Keep one total per cause.
            let reason = match gap {
                ObservationGap::Events(_) => "Events".to_owned(),
                ObservationGap::UnlistedThreats(_) => "UnlistedThreats".to_owned(),
                _ => format!("{gap:?}"),
            };
            *self.paused.entry(reason).or_default() +=
                now.saturating_duration_since(self.gap_since);
        }
    }

    /// Report after closing the slot, independently of trajectory recording.
    pub fn pause_summary(&self) -> String {
        let total: Duration = self.paused.values().copied().sum();
        let mut summary = format!(
            "slot {} spent {} ms paused for missing observation evidence",
            self.slot,
            total.as_millis()
        );
        for (reason, duration) in &self.paused {
            use std::fmt::Write;
            write!(summary, ", {reason} {} ms", duration.as_millis()).unwrap();
        }
        summary
    }

    fn bind(&mut self, now: Instant, output: &mut Output, phase: Option<Phase>) {
        let elapsed = self.elapsed(now).as_millis();
        let Some(agent) = &mut self.controller else {
            return;
        };
        // Fixed launch goals normally refresh only on admission. The
        // coordinator also changes them within the same admission.
        let refreshed = if let Some(phase) = phase {
            let Some(player) = self.world.player() else {
                return;
            };
            self.options
                .goal_source(player.spawn_id, &[])
                .map(|launch| Some(phase.goal(launch)))
        } else {
            self.options.refresh(&self.world, agent.base_goal())
        };
        let goals = match refreshed {
            Ok(Some(goals)) => goals,
            Ok(None) => return,
            Err(_) => {
                if self.goal_bound {
                    output.record(agent.gap());
                    agent.admission_goal(self.options.waiting_goal());
                    self.goal_bound = false;
                }
                return;
            }
        };
        if phase.is_some() {
            self.camp_phase = phase;
            self.shot = Shot::default();
            output.record(agent.change_camp_phase(goals));
            if self.goal_bound {
                return;
            }
        } else {
            if self.goal_bound {
                output.record(agent.gap());
            }
            agent.admission_goal(goals);
        }
        if self.options.policy.is_some() {
            agent.arm(u64::try_from(elapsed).unwrap_or(u64::MAX));
        }
        self.goal_bound = true;
    }

    fn attack_tick(&mut self, now: Instant, halt: bool) {
        self.world.follow_attack(COMBAT_TICKS, false, now);
        self.world.end_attack();
        if !(self.world.attack_off_waits() || halt && self.world.attack().on()) {
            return;
        }
        let Some(stamp) = self.queue.peek(&self.world) else {
            return;
        };
        let command = ClientCommand::Combat(stamp.on(CombatCommand::AutoAttack { enabled: false }));
        match self.queue.deliver(&self.world, command.clone()) {
            Ok(()) => {
                if let Some(agent) = &mut self.controller {
                    agent.external_sent(&self.world, &command);
                }
                self.world.attack_sent(false);
                if self.world.attack_off_waits() {
                    self.world.attack_off_left();
                }
            }
            Err(Refusal::Busy) => {}
            Err(_) => self.world.attack_off_void(),
        }
    }

    /// Check both requests first. Never repeat a partially submitted camp.
    fn camp(
        &mut self,
        cache: Option<&mut ZoneCache>,
        now: Instant,
        output: &mut Output,
    ) -> Outcome {
        self.end_defense(now, output);
        self.end_pause(now);
        self.goal_bound = false;
        if let Some(agent) = &mut self.controller {
            output.record(agent.gap());
        }
        self.attack_tick(now, true);
        // Voluntary movement and posture are both blocked until waking.
        if self.world.is_unconscious() {
            return self.sit_refused(Refusal::Unconscious);
        }
        let submerged = matches!(
            self.air.probe(),
            Some((Some(eq_client_assets::regions::Medium::Water), _))
        );
        if !self.motion.at_rest() || submerged {
            if let Some(cache) = cache {
                self.motion.prepare(cache, &self.world, &self.queue, now);
            }
            if submerged
                && self.controller.is_some()
                && self.motion.surface_for_camp(&self.world, now)
            {
                self.phase = CampPhase::Stopping;
                return Ok(());
            }
            // The session waits for the stop before camping.
            if !self.motion.at_rest() {
                self.phase = CampPhase::Stopping;
                return self.motion.stop_drift(&self.world, &self.queue);
            }
        }
        if self.camp_again.is_some_and(|at| now < at) {
            return Ok(());
        }
        let stamp = self
            .queue
            .peek(&self.world)
            .ok_or("camp missing current admission stamp")?;
        let spawn_id = self.world.player().ok_or("camp missing player")?.spawn_id;
        let sit = ClientCommand::Posture(stamp.on(PostureCommand::Set {
            spawn_id,
            posture: Posture::Sitting,
        }));
        let camp = ClientCommand::Leave(stamp.on(LeaveCommand::Camp));
        if let Err(reason) = self.queue.check_command(&self.world, &sit) {
            return self.sit_refused(reason);
        }
        self.queue
            .check_command(&self.world, &camp)
            .map_err(|reason| {
                eprintln!(
                    "slot {} camp command refused: {reason:?} ({reason})",
                    self.slot
                );
                "camp command refused"
            })?;
        if let Err(reason) = self.queue.deliver(&self.world, sit) {
            return self.sit_refused(reason);
        }
        self.queue.deliver(&self.world, camp).map_err(|reason| {
            eprintln!(
                "slot {} camp command refused after sit: {reason:?} ({reason})",
                self.slot
            );
            "camp submission interrupted after sit"
        })?;
        self.world.camp_to(CampTo::Desktop);
        self.camps += 1;
        self.phase = CampPhase::Preparing;
        self.reply_deadline = Some(now + CAMP_PHASE_TIMEOUT);
        eprintln!("slot {} submitted camp {}", self.slot, self.camps);
        Ok(())
    }

    fn camp_due(&self, now: Instant) -> bool {
        self.camp_deadline.is_some()
            || self.until.is_some_and(|end| {
                now >= end
                    || self
                        .outage
                        .zip(self.options.disconnect_camp_secs)
                        .is_some_and(|(lost, delay)| {
                            now.duration_since(lost) >= Duration::from_secs(delay.get())
                        })
            })
    }

    /// Sample roster evidence before the first failed slot leaves the zone.
    pub fn setup_snapshot(&self) -> Option<(&crate::group::Group, &ClientWorld, bool)> {
        self.group.as_ref().map(|group| {
            (
                group,
                &self.world,
                self.done() || self.camp_deadline.is_some(),
            )
        })
    }

    pub fn group_ready(&self) -> bool {
        !self.done()
            && self.camp_deadline.is_none()
            && self.group.as_ref().is_some_and(|g| g.ready(&self.world))
    }

    pub fn start_group_run(&mut self, now: Instant, output: &mut Output) {
        self.end_defense(now, output);
        if let Some(group) = self.group.take() {
            self.agents = group.agents;
            if self.slot == 1 {
                self.people = group.people;
                self.people.start(&self.world);
            }
        }
        self.signals = signals::Signals::default();
        self.signals.observe(&self.world);
        self.queue.group_managed = true;
        output.scores.start(self.slot, now);
        self.until = Some(now + self.duration);
    }

    /// Only print names from the SDK table, never server-provided text.
    pub fn zone_label(&self) -> Option<String> {
        use eq_client_core::zones;
        let number = self.world.zone_number()?;
        Some(
            zones::number(self.world.zone())
                .and_then(|id| zones::short_name(u32::from(id)))
                .map_or_else(|| format!("unlisted zone {number}"), str::to_owned),
        )
    }

    pub(crate) fn pull_world(&self, now: Instant) -> Option<&ClientWorld> {
        (self.in_run(now) && self.world.in_world() && !self.world.is_dead()).then_some(&self.world)
    }

    /// Still part of the group's run, dead or alive.
    pub(crate) fn in_run(&self, now: Instant) -> bool {
        self.queue.group_managed && !self.done() && !self.camp_due(now)
    }

    pub(crate) fn camp_threats(&self, now: Instant) -> impl Iterator<Item = (u16, u16)> + '_ {
        self.controller
            .iter()
            .flat_map(move |agent| agent.group_threats(&self.world, self.elapsed(now)))
    }

    /// An attacker left to another group member still keeps the camp busy.
    pub(crate) fn camp_fighting(&self, member: &Member<'_>, now: Instant) -> bool {
        member.fighting || self.camp_threats(now).next().is_some()
    }

    pub(crate) fn set_hold(&mut self, hold: eq_client_agent::PullHold) {
        if let Some(agent) = &mut self.controller {
            agent.set_pull_hold(hold);
        }
    }

    pub(crate) fn spawn_waypoint(&self, id: u16) -> Option<eq_client_core::WorldPosition> {
        self.motion.spawn_waypoint(&self.world, id)
    }

    pub(crate) fn walk_distance(&self, destination: [f32; 3]) -> Option<f32> {
        self.motion.walk_distance(&self.world, destination)
    }

    pub(crate) fn route_left(&self, destination: [f32; 3]) -> Option<f32> {
        self.motion.point_distance(&self.world, destination)
    }

    pub(crate) fn can_aim(&self, key: (u16, u64), now: Instant) -> bool {
        eq_client_agent::ranged_loadout(&self.world, key, now).is_some()
            && self.motion.clear_shot(&self.world, key, now)
    }

    pub(crate) fn walk_failure(&self) -> Option<&'static str> {
        match self.camp_phase {
            Some(Phase::WalkOut(_) | Phase::Tag(..) | Phase::Return) => self.motion.walk_failure(),
            _ => None,
        }
    }

    pub(crate) fn approach_deferred(&self, key: (u16, u64), now: Instant) -> bool {
        self.controller
            .as_ref()
            .is_some_and(|agent| agent.approach_deferred(key, self.elapsed(now)))
    }

    pub(crate) fn rest_below(&self) -> u8 {
        self.options.rest_below()
    }

    pub(crate) fn camp_rested(&self, now: Instant) -> bool {
        self.rest_wait(now).is_none()
    }

    pub(crate) fn ready_to_pull(&self, now: Instant) -> bool {
        self.personal_wait(now).is_none()
    }

    pub fn camp_member(&self, now: Instant) -> Option<Member<'_>> {
        self.pull_world(now)?;
        let agent = self.controller.as_ref()?;
        let elapsed = self.elapsed(now);
        Some(Member {
            zone: self.world.zone(),
            position: self.world.player()?.position,
            progress: self.return_progress,
            phase: self.camp_phase.filter(|_| self.goal_bound),
            fighting: agent.group_attacked(&self.world, elapsed)
                || agent.finishing_fight(&self.world, elapsed),
        })
    }

    pub(crate) fn leave_plan(&mut self, now: Instant) {
        let zone = self.zone_label().unwrap_or_else(|| "unknown zone".into());
        eprintln!(
            "slot {} in {zone} left the plan, logging out separately",
            self.slot
        );
        self.queue.group_managed = false;
        self.set_hold(eq_client_agent::PullHold::default());
        self.end_group_run(now);
    }

    pub fn end_group_run(&mut self, now: Instant) {
        if !self.camp_due(now) {
            self.until = Some(now);
        }
    }

    fn invite_people(&mut self, now: Instant) {
        if self.slot != 1 || self.camp_due(now) || !self.world.in_world() {
            return;
        }
        let Some(commands) = self.commands(now) else {
            return;
        };
        let setup = self.group.is_some();
        let people = match &mut self.group {
            Some(group) if group.admitted(&self.world) => &mut group.people,
            None if self.queue.group_managed => &mut self.people,
            _ => return,
        };
        people.step(&self.world, commands, setup, |command| {
            self.queue.invite(command)
        });
    }

    /// Only the runner may change membership before the common start.
    fn form_group(&mut self, now: Instant) {
        let Some(commands) = self.commands(now) else {
            return;
        };
        if let (Some(agent), Some(group)) = (&mut self.controller, &mut self.group) {
            group.step(&self.world, agent, &self.queue, commands, |command| {
                self.queue.invite(command)
            });
        }
    }

    #[cfg(test)]
    pub fn prepare(&mut self, cache: Option<&mut ZoneCache>, now: Instant, output: &mut Output) {
        self.prepare_frame(cache, now, output, false);
    }

    #[cfg(test)]
    pub fn prepare_frame(
        &mut self,
        cache: Option<&mut ZoneCache>,
        now: Instant,
        output: &mut Output,
        fighting: bool,
    ) {
        self.prepare_ordered(cache, now, output, fighting, None);
    }

    /// The deadline persists across transfers and respawns.
    pub fn prepare_ordered(
        &mut self,
        mut cache: Option<&mut ZoneCache>,
        now: Instant,
        output: &mut Output,
        fighting: bool,
        orders: Option<&crate::run::camp::Orders>,
    ) {
        let leaving_tag = matches!(self.camp_phase, Some(Phase::Tag(..)))
            && orders.is_some_and(|o| o.change(self.slot).is_some());
        if self.done() {
            return;
        }
        self.world.tick(now, &self.motion.spells);
        self.check_effects(false, now);
        self.queue.sample(&self.world, &self.motion, now);
        self.motion.begin_frame();
        self.motion.breathe(
            &mut self.air,
            cache.as_deref_mut(),
            &self.world,
            &self.queue,
            now,
        );
        self.skill_events(None, now);
        self.split_tick(now);
        if self.splitting()
            && let Some(agent) = &mut self.controller
        {
            output.record(agent.gap());
        }
        self.sample_gems(now);
        let _ = self.cast_update(None, now);
        self.cut_off_recording(now, output);
        // Charge waiting for a transfer to the original shutdown window,
        // even if the run clock first expires between admissions.
        if self.camp_due(now) && self.camp_deadline.is_none() {
            let end = self.until.unwrap_or(now).min(now);
            self.finish_until = Some(end + PURSUIT_LIMIT);
            self.camp_deadline = Some(end + SHUTDOWN_LIMIT);
        }
        if let Some(reason) = self.shutdown_timeout(now) {
            return self.fail(reason);
        }
        if self.phase.waiting_for_reply() {
            self.help_while_camping(now, fighting);
            return;
        }
        if self.until.is_none() && self.elapsed(now) >= ENTRY_TIMEOUT {
            return self.fail("world entry timed out");
        }
        if !self.world.in_world() {
            if self.camp_due(now) && self.phase != CampPhase::Transferring {
                self.fail("unable to camp outside a live admission");
            }
            return;
        }
        if matches!(self.phase, CampPhase::Transferring | CampPhase::Stopping) {
            self.phase = CampPhase::Running;
        }
        if let Some(agent) = &mut self.controller {
            agent.expire(now, RECEIPT_LIMIT);
        }
        self.start_cast(now);
        self.invite_people(now);
        if self.camp_due(now) {
            if self.recovering() {
                return;
            }
            let group = fighting && self.ending_together(now);
            let defending = self.defend(now, output, group);
            if !defending && !group {
                if let Err(reason) = self.camp(cache, now, output) {
                    self.fail(reason);
                }
                return;
            }
            if matches!(self.phase, CampPhase::Blocked(_)) {
                self.phase = CampPhase::Running;
            }
            if !defending {
                return;
            }
        } else if self.group.is_some() {
            self.form_group(now);
            if !self.defend(now, output, false) {
                self.end_defense(now, output);
                self.attack_tick(now, true);
                return;
            }
        } else if let Some(orders) = orders {
            self.return_progress = orders.progress(self.slot);
            if let Some(phase) = orders.change(self.slot) {
                self.bind(now, output, Some(phase));
            }
        } else {
            self.bind(now, output, None);
        }
        self.restore_gems(now);
        if self.healer.is_some() && !self.recovery.pending() {
            self.heal(now);
        }
        let halt = self.options.policy.is_some()
            && (self.gap.is_some() || !self.can_decide() || leaving_tag);
        self.attack_tick(now, halt);
        if let Some(cache) = cache {
            self.motion.prepare(cache, &self.world, &self.queue, now);
        }
    }

    pub fn apply_reply(
        &mut self,
        now: Instant,
        reply: AgentActionReply,
        output: &mut Output,
    ) -> bool {
        let mut used = false;
        self.decide(now, Some((reply, &mut used)), output);
        used
    }

    /// Both synchronous and asynchronous decisions use a new local sample.
    pub fn decide(
        &mut self,
        now: Instant,
        reply: Option<(AgentActionReply, &mut bool)>,
        output: &mut Output,
    ) -> Option<AgentStepInput> {
        self.cut_off_recording(now, output);
        if output.timed_out(self.slot) && !self.defending() {
            return None;
        }
        // The old episode closes on its next batch even if the character
        // is already back in the world. Polling a reply cannot consume it.
        if self.terminal.is_some() {
            return if reply.is_none() {
                self.terminal.take()
            } else {
                None
            };
        }
        if self.splitting()
            || self.done()
            || self.phase.waiting_for_reply()
            || !self.can_decide()
            || (self.recovery.preparing() && !self.camp_due(now) && !self.retreat.called())
            || !self.world.in_world()
            || (self.defending() && reply.is_some())
        {
            return None;
        }
        let elapsed = self.elapsed(now);
        let Some(observation) = self.motion.tick(&self.world, now, elapsed, reply.is_none()) else {
            self.interrupt(ObservationGap::Navigation, now, output);
            return None;
        };
        let commands = self.commands(now)?;
        self.queue.sample(&self.world, &self.motion, now);
        let agent = self.controller.as_mut()?;
        if reply.is_none() && !agent.setup_defending() {
            self.mana
                .sample(self.slot, &self.world, &self.motion.spells, now);
            let quiet = self.camp_phase == Some(Phase::Hold)
                && self.mana.percent.is_some_and(|p| p < 100)
                && self.cast.is_none()
                && self.motion.at_rest()
                && !self.world.attack_off_waits()
                && !agent.under_attack(&self.world, elapsed)
                && !agent.finishing_fight(&self.world, elapsed)
                && agent.group_threats(&self.world, elapsed).next().is_none();
            agent.set_camp_mana(self.mana.percent, quiet);
        }
        let frame = SimulationFrame {
            world: &mut self.world,
            sender: &self.queue,
            commands,
            observation,
            radius: &|spawn| self.motion.radius(spawn),
            combat_ticks: COMBAT_TICKS,
        };
        // Binding Aim closed just this slot's episode. Selection, consideration
        // and the shot have no v1 policy beat. Return starts a fresh episode.
        if let Some(Phase::Aim(id, _)) = self.camp_phase
            && !agent.setup_defending()
        {
            if reply.is_none()
                && matches!(self.shot, Shot::Ready)
                && agent.ranged_tag(frame, self.melee_ready.is_none_or(|until| now >= until))
            {
                self.shot = Shot::queued(&self.world, id, now);
            }
            return None;
        }
        if let Some((reply, used)) = reply {
            match agent.reply(frame, reply) {
                Ok(accepted) => *used = accepted,
                Err(RejectionReason::ControlRevoked) => output.record(agent.gap()),
                Err(_) => {}
            }
            return None;
        }
        let decision = &self.queue.decision;
        let result = agent.beat_with_decision(
            frame,
            self.sight.watching(),
            |obs, keys| {
                self.retreat.observe_enemies(obs);
                self.sight.sample(obs, keys, now);
            },
            || {
                if output.decisions.is_some() {
                    decision.set(Some(crate::run::timing::Dispatch::new(Instant::now())));
                }
            },
        );
        match result {
            Ok(beat) => {
                let overflow = agent.threat_overflow();
                self.finish_beat(beat, overflow, now, output)
            }
            Err(gap) => {
                self.interrupt(gap, now, output);
                None
            }
        }
    }

    fn finish_beat(
        &mut self,
        beat: eq_client_agent::Beat,
        overflow: usize,
        now: Instant,
        output: &mut Output,
    ) -> Option<AgentStepInput> {
        if let Some(log) = &mut output.decisions
            && let Some(dispatch) = self.queue.decision.take()
        {
            log.record(self.slot, beat.tick_id, dispatch);
        }
        if overflow > 0 && !self.crowded {
            eprintln!(
                "slot {} continuing with the nearest 24 attackers ({overflow} more)",
                self.slot
            );
        }
        self.journal.tick = Some((beat.tick_id, beat.tick_ms));
        self.skill_events(None, now);
        self.crowded = overflow > 0;
        self.end_pause(now);
        output.record(beat.completed);
        beat.request
    }

    /// Revalidate after polling replies. A wake between frames may retire
    /// steering but must never advance simulation or send an extra command.
    pub fn motion_wake(&mut self, now: Instant, next_frame: Option<Instant>) -> Option<Instant> {
        let through = next_frame.unwrap_or(now).max(now + WAKE_MARGIN);
        let deadline = self.controller.as_mut()?.guard_motion(through)?;
        deadline.checked_sub(WAKE_MARGIN)
    }

    pub fn advance(&mut self, now: Instant) {
        if self.done() || self.phase.waiting_for_reply() || !self.world.in_world() {
            return;
        }
        if self.holding_still() {
            self.motion.pause(now);
            return;
        }
        if let Some(agent) = &mut self.controller {
            self.queue.sample(&self.world, &self.motion, now);
            self.motion
                .advance(&self.world, &self.queue, now, agent, self.slot, &self.air);
        }
    }
}
