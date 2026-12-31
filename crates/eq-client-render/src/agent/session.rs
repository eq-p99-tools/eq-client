//! The socket and the recording worker are scoped to one login worker.
#[cfg(test)]
mod tests;
use super::output::{Recording, camp};
use super::sample::Sample;
use crate::{
    online::OnlineState,
    outbox::{Issuer, Outbox, Refusal},
};
use bevy::prelude::warn;
use eq_client_agent::{
    AgentController, AgentMovement, AgentStepInput, CommandContext, GoalSelector, InferenceLink,
    IpcError, LocalAgentOptions, OBS_SCHEMA_VERSION, ObservationGap, PROTOCOL_VERSION,
    PolicyChoice, PolicyEvent, SimulationFrame, TickBatch, observed_roster,
};
use eq_client_core::{
    ClientCommand, combat::CombatCommand, locks::lock, stamp::Stamp, world::ClientWorld,
};
use std::{
    sync::{Arc, Mutex},
    time::{Duration, Instant},
};

pub(super) const RECEIPT_LIMIT: Duration = Duration::from_secs(5);
const PERIOD: Duration = Duration::from_millis(100);

fn after_beat(next: Instant, now: Instant) -> Instant {
    if now.saturating_duration_since(next) >= PERIOD {
        now + PERIOD
    } else {
        next + PERIOD
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Pause {
    Scene,
    Evidence(ObservationGap),
}

pub(super) struct Session {
    pub(super) controller: Arc<Mutex<AgentController>>,
    pub(super) selector: GoalSelector,
    pub(super) driver: AgentMovement,
    pub(super) recording: Recording,
    pub(super) start: Instant,
    pub(super) next: Instant,
    pub(super) revision: u64,
    pub(super) admission: u64,
    pub(super) launch: Option<LocalAgentOptions>,
    pub(super) waiting: bool,
    pub(super) attack_on_assist: bool,
    link: Option<Mutex<InferenceLink>>,
    pub(super) outage: Option<Instant>,
    pub(super) stop_attack: Option<u64>,
    camp_after: Option<Duration>,
    pub(super) gap: bool,
    pub(super) pause: Option<Pause>,
    pub(super) terminal: Option<AgentStepInput>,
    batch: u64,
}

impl Drop for Session {
    fn drop(&mut self) {
        self.recording.submit(lock(&self.controller).close());
        self.recording.finish();
    }
}

impl Session {
    pub(super) fn wait_for_model(&mut self, agent: &mut AgentController, now: Instant) {
        if agent.armed() {
            self.outage.get_or_insert(now);
        }
        agent.disconnect();
    }

    pub(super) fn interrupt(&mut self, agent: &mut AgentController) {
        self.driver.clear();
        if !self.gap {
            if agent.armed() {
                self.stop_attack = Some(self.admission);
            }
            self.gap = true;
            self.recording.submit(agent.gap());
        }
    }

    fn pause_for(&mut self, agent: &mut AgentController, reason: Pause) {
        if self.pause.replace(reason) != Some(reason) {
            warn!("Agent paused for missing observation evidence ({reason:?})");
        }
        self.interrupt(agent);
    }

    fn disconnected(&mut self, agent: &mut AgentController, now: Instant) {
        if agent.armed() {
            self.stop_attack = Some(self.admission);
        }
        self.wait_for_model(agent, now);
    }

    // Autoattack outlives a policy decision. Stop once under the old owner's
    // admission, retrying only if the outgoing queue was full. The ordinary
    // combat system already handles its own pending off commands.
    fn flush_stop(&mut self, world: &mut ClientWorld, outbox: &Outbox) {
        let Some(admission) = self.stop_attack.take() else {
            return;
        };
        if !world.in_world()
            || world.session_id() != Some(admission)
            || !world.attack().on()
            || world.attack_off_waits()
        {
            return;
        }
        match outbox.automatic().try_post(world, |stamp| {
            ClientCommand::Combat(stamp.on(CombatCommand::AutoAttack { enabled: false }))
        }) {
            Ok(()) => world.attack_sent(false),
            Err(Refusal::Busy) => self.stop_attack = Some(admission),
            Err(_) => {}
        }
    }

    pub(super) fn start(
        options: &LocalAgentOptions,
        online: &OnlineState,
        outbox: &mut Outbox,
        now: Instant,
    ) -> Result<Option<Self>, String> {
        let world = &online.world;
        let (Some(me), Some(admission)) = (world.player(), world.session_id()) else {
            return Ok(None);
        };
        let (goals, waiting) = match options.goal_source(me.spawn_id, &observed_roster(world)) {
            Ok(goals) => (goals, false),
            Err(_) => (options.waiting_goal(), true),
        };
        let selector = GoalSelector::new(&goals);
        let mut agent = AgentController::start(
            0,
            admission,
            options.policy,
            eq_client_movement::TURN_RATE,
            goals,
        )
        .map_err(|e| e.to_string())?
        .ok_or("invalid turn rate")?;
        if options.policy_autostart && !waiting {
            agent.arm(0);
        }
        let link = match options.policy {
            Some(PolicyChoice::Ipc(address)) => Some(Mutex::new(
                InferenceLink::new(address).map_err(|e| e.to_string())?,
            )),
            _ => None,
        };
        let recording = Recording::start(options)?;
        let controller = Arc::new(Mutex::new(agent));
        // A copied script facade can outlive this session. Do not retain the
        // controller through it. Agent commands use the unobserved facade.
        let weak = Arc::downgrade(&controller);
        outbox.set_observer(Some(Arc::new(move |world, cmd, issuer, enqueued| {
            if let Some(controller) = weak.upgrade() {
                let mut agent = lock(&controller);
                if matches!(issuer, Issuer::Player)
                    && let Some(capture) = agent.capture()
                {
                    let _ = capture.human_command(world, cmd, enqueued);
                }
                if enqueued {
                    agent.external_sent(world, cmd);
                }
            }
        })));
        Ok(Some(Self {
            controller,
            selector,
            driver: AgentMovement::with_background(Arc::new(
                eq_client_state::background::ComputePool,
            )),
            recording,
            start: now,
            next: now,
            revision: online.connection_revision,
            admission,
            launch: Some(options.clone()),
            waiting,
            attack_on_assist: false,
            outage: None,
            stop_attack: None,
            link,
            camp_after: options
                .disconnect_camp_secs
                .map(|s| Duration::from_secs(s.get())),
            gap: true,
            pause: None,
            terminal: None,
            batch: 0,
        }))
    }

    pub(super) fn ms(&self, now: Instant) -> u64 {
        u64::try_from(now.saturating_duration_since(self.start).as_millis()).unwrap_or(u64::MAX)
    }

    fn poll(
        &mut self,
        agent: &mut AgentController,
        world: &ClientWorld,
        now: Instant,
        event: Option<PolicyEvent>,
    ) -> Option<eq_client_agent::ActionBatch> {
        if world.in_world()
            && !world.is_dead()
            && let Some(options) = &mut self.launch
        {
            match options.refresh(world, agent.base_goal()) {
                Ok(Some(goals)) => {
                    let autostart = std::mem::take(&mut options.policy_autostart);
                    self.interrupt(agent);
                    self.selector = GoalSelector::new(&goals);
                    agent.admission_goal(goals);
                    if autostart {
                        agent.arm(self.ms(now));
                    }
                    self.waiting = false;
                    self.next = now;
                }
                Err(_) if !self.waiting => {
                    agent.admission_goal(options.waiting_goal());
                    self.interrupt(agent);
                    self.waiting = true;
                }
                _ => {}
            }
        }
        agent.expire(now, RECEIPT_LIMIT);

        let mut replies = None;
        match event {
            Some(PolicyEvent::Connected) => {
                agent.reconnect();
                self.outage = None;
                self.next = now;
            }
            Some(PolicyEvent::Disconnected(reason)) => {
                self.terminal = None;
                warn!("Policy disconnected: {reason}");
                self.disconnected(agent, now);
            }
            Some(PolicyEvent::Replies(batch)) => replies = Some(batch),
            None => {}
        }

        replies
    }

    fn check_outage(&mut self, world: &ClientWorld, sender: &Outbox, now: Instant) {
        if !world.in_world() {
            return;
        }
        if self
            .outage
            .zip(self.camp_after)
            .is_some_and(|(at, limit)| now.saturating_duration_since(at) >= limit)
        {
            self.outage = None;
            if !camp(world, sender) {
                warn!("Could not complete the requested camp after policy disconnect");
            }
        }
    }
    fn take_terminal(&mut self, now: Instant) -> Option<AgentStepInput> {
        if now < self.next {
            return None;
        }
        let step = self.terminal.take()?;
        self.next = after_beat(self.next, now);
        Some(step)
    }

    fn send(&mut self, agent: &mut AgentController, now: Instant, step: Option<AgentStepInput>) {
        let Some(link) = &self.link else {
            return;
        };
        let mut transport = lock(link);
        self.batch += 1;
        let request = TickBatch {
            protocol_version: PROTOCOL_VERSION,
            schema_version: OBS_SCHEMA_VERSION,
            batch_tick_id: self.batch,
            steps: step.into_iter().collect(),
        };
        let connected = transport.ready();
        if let Err(error) = agent.send_policy(now, &mut transport, &request) {
            let busy = matches!(error, IpcError::Busy);
            for step in request.steps {
                if step.is_terminal() {
                    if busy {
                        self.terminal = Some(step);
                    }
                } else {
                    agent.send_failed(&step);
                }
            }
            if connected && !busy {
                drop(transport);
                self.disconnected(agent, now);
            }
        }
    }

    pub(super) fn update(
        &mut self,
        world: &mut ClientWorld,
        outbox: &Outbox,
        sample: &Sample,
        now: Instant,
    ) {
        self.update_policy(world, outbox, sample, now);
        // The outbox observer can take the controller lock again.
        self.flush_stop(world, outbox);
    }

    fn update_policy(
        &mut self,
        world: &mut ClientWorld,
        outbox: &Outbox,
        sample: &Sample,
        now: Instant,
    ) {
        let sender = outbox.without_observer();
        let controller = Arc::clone(&self.controller);
        let mut agent = lock(&controller);

        let replies = {
            let event = self
                .link
                .as_ref()
                .and_then(|m| agent.poll_policy(now, &mut lock(m)));
            self.poll(&mut agent, world, now, event)
        };
        // Opening a socket can fail before there has ever been a connection.
        // In that case the link has no disconnect event to deliver.
        if self.link.as_ref().is_some_and(|link| !lock(link).ready()) {
            self.wait_for_model(&mut agent, now);
        }
        // Death belongs to the old episode, even if admission has already
        // changed. Send without sampling a dead world or opening a decision.
        if let Some(step) = self.take_terminal(now) {
            self.send(&mut agent, now, Some(step));
            return;
        }
        if !world.in_world() {
            self.driver.clear();
            return;
        }
        if self.stop_attack.is_some() {
            return;
        }
        self.check_outage(world, &sender, now);
        if self.waiting && agent.armed() {
            return;
        }
        if now < self.next && replies.is_none() {
            return;
        }
        self.attack_on_assist = sample.attack_on_assist();
        let elapsed = now.saturating_duration_since(self.start);
        let radius = |spawn: &eq_client_core::world::Spawn| sample.radius(spawn);
        let frame = |world: &mut ClientWorld| {
            let mut observation = sample.tick(world, now, elapsed)?;
            observation.stuck = self.driver.stuck(now, observation.stuck);
            let commands = CommandContext {
                stamp: Stamp {
                    session_id: self.admission,
                    created: now,
                },
                ready: sender.readiness(world),
                velocity: observation.velocity,
                in_liquid: sample.in_liquid(world),
                swimming: sample.swimming(world),
                attack_on_assist: self.attack_on_assist,
            };
            let combat_ticks = crate::generations::dialect(world.generation()).combat_ticks_read;
            Some((observation, commands, combat_ticks))
        };
        if let Some(batch) = replies {
            for reply in batch.actions {
                let Some((observation, commands, combat_ticks)) = frame(world) else {
                    self.pause_for(&mut agent, Pause::Scene);
                    return;
                };
                if agent.reply(
                    SimulationFrame {
                        world,
                        sender: &sender,
                        commands,
                        observation,
                        radius: &radius,
                        combat_ticks,
                    },
                    reply,
                ) == Err(eq_client_agent::RejectionReason::ControlRevoked)
                {
                    self.interrupt(&mut agent);
                    return;
                }
            }
        }
        if now >= self.next {
            self.next = after_beat(self.next, now);
            let input = frame(world).map(|(observation, commands, combat_ticks)| SimulationFrame {
                world,
                sender: &sender,
                commands,
                observation,
                radius: &radius,
                combat_ticks,
            });
            self.beat(&mut agent, now, input);
        }
    }

    fn beat<R: Into<eq_client_agent::ModelRadius>>(
        &mut self,
        agent: &mut AgentController,
        now: Instant,
        input: Option<SimulationFrame<'_, R>>,
    ) {
        let Some(input) = input else {
            return self.pause_for(agent, Pause::Scene);
        };
        let beat = match agent.beat(input) {
            Ok(beat) => beat,
            Err(reason) => return self.pause_for(agent, Pause::Evidence(reason)),
        };
        self.pause = None;
        self.gap = false;
        self.recording.submit(beat.completed);
        self.send(agent, now, beat.request);
    }
}
