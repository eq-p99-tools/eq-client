//! The SDK feeds the same admission, player and camp reducer as the graphical host.
mod assist;
mod attack;
mod magic;
mod motion;
mod target;
mod zone;
use crate::observe;
use eq_client_core::{
    CampStatus, ClientCommand, LeaveCommand, Posture, PostureCommand, WorldEvent, WorldUpdate,
    camp::{CampOutcome, CampTo, Completion},
    world::{ClientWorld, Link},
};
use eq_client_script::{
    ExpectedWorld,
    control::{
        events::Journal,
        files::Writer,
        party, play,
        protocol::{self, Combat, Envelope, Operation},
        social,
    },
};
use eq_network::client::{ClientEvent, ConnectionStage, ConnectionState, RecordEvent, Wake};
use eq_network_game::stamp::Stamp;
use serde_json::{Value, json};
use std::{
    collections::VecDeque,
    sync::mpsc::SyncSender,
    time::{Duration, Instant, SystemTime},
};

type Outcome = Result<(), &'static str>;

struct Published {
    revision: u64,
    at: Instant,
    actors: Vec<(u16, u64)>,
    movement: Option<motion::Permit>,
    social: social::Observed,
    party: party::Observed,
    spells: magic::Observed,
    target: Option<(u16, u64)>,
}

pub(crate) struct Host {
    world: ClientWorld,
    magic: magic::Magic,
    zone: zone::Zone,
    motion: Option<Box<motion::Motion>>,
    commands: SyncSender<ClientCommand>,
    wake: Wake,
    phase: &'static str,
    connection: u64,
    completion: Option<Completion>,
    admission: Option<u64>,
    until: Instant,
    duration: Duration,
    camping: Option<Instant>,
    terminal: Option<Outcome>,
    instance: String,
    revision: u64,
    seen: VecDeque<Published>,
    assist: Option<assist::Pending>,
    groups: party::Ledger,
    events: Journal,
    pending: Option<target::Pending>,
    processed: u64,
    receipt: Value,
    run: Value,
}

fn scope_json(scope: &ExpectedWorld) -> Value {
    json!({"admission_id":scope.admission_id,"zone":scope.zone})
}

impl Host {
    pub fn new(duration: Duration, commands: SyncSender<ClientCommand>, wake: Wake) -> Self {
        let start = SystemTime::now()
            .duration_since(SystemTime::UNIX_EPOCH)
            .unwrap_or_default();
        Self {
            world: ClientWorld::default(),
            magic: magic::Magic::default(),
            zone: zone::Zone::Disabled,
            motion: None,
            commands,
            wake,
            phase: "login",
            connection: 1,
            completion: None,
            admission: None,
            until: Instant::now() + Duration::from_secs(120),
            duration,
            camping: None,
            terminal: None,
            instance: format!("headless-{}-{}", std::process::id(), start.as_nanos()),
            revision: 0,
            seen: VecDeque::new(),
            assist: None,
            groups: party::Ledger::default(),
            events: Journal::default(),
            pending: None,
            processed: 0,
            receipt: Value::Null,
            run: Value::Null,
        }
    }

    fn scope(&self) -> Option<ExpectedWorld> {
        if !self.world.in_world() || self.world.player().is_none() || self.terminal.is_some() {
            return None;
        }
        Some(ExpectedWorld {
            admission_id: self.world.session_id()?,
            zone: self.world.zone().to_owned(),
        })
    }

    pub fn finished(&self) -> Outcome {
        self.terminal
            .unwrap_or(Err("session ended without confirmed camp"))
    }

    fn finish(&mut self, result: Outcome) {
        if self.terminal.is_some() {
            return;
        }
        if self.run["phase"] == "running" {
            self.run["phase"] = json!(if result.is_ok() {
                "completed"
            } else {
                "failed"
            });
            self.run["uncertain"] =
                json!(result.is_err() && result != Err("camp refused or interrupted"));
            self.run["message"] = json!(result.err());
        }
        self.seen.clear();
        self.zone = zone::Zone::Disabled;
        self.motion = None;
        self.terminal = Some(result);
        self.phase("disconnected");
    }

    fn phase(&mut self, phase: &'static str) {
        if self.phase != phase {
            self.phase = phase;
            self.connection += 1;
            self.seen.clear();
        }
    }

    fn communication(&mut self, event: RecordEvent) {
        match event {
            RecordEvent::Chat(event) => {
                if let Some(update) = observe::chat(event) {
                    self.events.record(&self.world, self.connection, &update);
                }
            }
            // A lost communication is specific. Periodic SDK gap
            // diagnostics also cover unused packets and may repeat.
            RecordEvent::DecodeError(_) => self.events.gap(),
            _ => {}
        }
    }

    pub fn receive(&mut self, event: ClientEvent, now: Instant) {
        if self.terminal.is_some() {
            return;
        }
        let update = match event {
            ClientEvent::World(event) => WorldUpdate::Game(event),
            ClientEvent::Status(status) => WorldUpdate::Connection(match status.state {
                ConnectionState::Connected => Link::Connected,
                ConnectionState::Zoning => Link::Zoning,
                ConnectionState::Disconnected | ConnectionState::Stopped => Link::Ended,
                _ => Link::LoggingIn,
            }),
            ClientEvent::Progress(stage) => {
                let (phase, link) = match stage {
                    ConnectionStage::Ready => ("world", Link::Connected),
                    ConnectionStage::SelectingServer => ("servers", Link::LoggingIn),
                    ConnectionStage::SelectingCharacter => ("characters", Link::LoggingIn),
                    ConnectionStage::ConnectingZone
                    | ConnectionStage::LoadingCharacter
                    | ConnectionStage::EnteringWorld
                    | ConnectionStage::Recording => ("entering", Link::Entering),
                    _ => ("login", Link::LoggingIn),
                };
                self.phase(phase);
                WorldUpdate::Connection(link)
            }
            ClientEvent::Reconnecting { .. } | ClientEvent::CommandDropped { .. } => {
                return self.finish(Err("session interrupted"));
            }
            ClientEvent::Record(record) => return self.communication(record.event),
            ClientEvent::MovementPacketSnapshot { .. }
            | ClientEvent::Diagnostic(_)
            | ClientEvent::Gap(_)
            | ClientEvent::FilesChecking(_)
            | ClientEvent::FilesOutdated { .. } => return,
        };

        let prior = self.scope();
        let changes = self.world.apply(&update, now, &self.magic.catalog);
        if !changes.ignored() {
            self.spell_update(&update, changes.cast);
        }
        if let Some(motion) = self.motion.as_mut() {
            motion.receive(&self.world, &changes, now);
        }
        self.target_update(&update, now);
        if !changes.ignored() {
            self.assist_update(&update, now);
        }
        if let Some(done) = self.world.camp_completion() {
            self.completion = Some(done);
            let confirmed = self.camping.is_some()
                && done.admission_id == self.admission
                && done.outcome == CampOutcome::LogoutReply;
            return self.finish(if confirmed {
                Ok(())
            } else {
                Err("camp unconfirmed")
            });
        }
        if matches!(
            update,
            WorldUpdate::Game(WorldEvent::Camp(
                CampStatus::Rejected(_) | CampStatus::Abandoned { .. }
            ))
        ) {
            return self.finish(Err("camp refused or interrupted"));
        }
        if matches!(update, WorldUpdate::Connection(Link::Ended | Link::Zoning)) {
            return self.finish(Err("session left the original connection"));
        }
        let current = self.scope();
        if prior != current {
            self.seen.clear();
            self.connection += 1;
            if self.admission.is_some() {
                return self.finish(Err("original admission lost"));
            }
        }
        if self.admission.is_none()
            && let Some(scope) = current
        {
            self.admission = Some(scope.admission_id);
            // This process owns one admission. It has no previous zone's
            // toggle to carry over or an Attack On Assist preference.
            self.world.follow_attack(false, false, now);
            self.until = now + self.duration;
            self.zone.start(scope, &self.world);
            self.phase("world");
        }
        if !changes.ignored() {
            if changes.entered {
                self.events = Journal::default();
            }
            self.events.record(&self.world, self.connection, &update);
        }
    }

    pub fn tick(&mut self, now: Instant) -> Option<Outcome> {
        if self.terminal.is_some() {
            return self.terminal;
        }
        self.world.tick(now, &self.magic.catalog);
        self.zone.poll(&self.world);
        self.expire_target(now);
        self.expire_assist(now);
        self.tick_attack(now);
        self.advance_motion(now);
        if let Some(start) = self.camping {
            if now.duration_since(start) >= Duration::from_secs(60) {
                self.finish(Err("camp response timed out"));
            }
        } else if now >= self.until {
            if self.admission.is_none() {
                self.finish(Err("world entry timed out"));
            } else if self.camp(now).is_err() {
                self.finish(Err("could not request camp"));
            }
        }
        self.terminal
    }

    fn check(&self, command: &ClientCommand) -> Outcome {
        eq_client_core::outbox::check(
            &self.world,
            command,
            eq_client_core::outbox::Ready {
                spell_data: self.magic.catalog.ready(),
                cursor_drop_pending: false,
            },
        )
        .map_err(|_| "command_unavailable")
    }

    fn enqueue(&self, command: ClientCommand) -> Outcome {
        self.check(&command)?;
        self.commands
            .try_send(command)
            .map_err(|_| "command_unavailable")?;
        self.wake.wake();
        Ok(())
    }

    fn camp_pair(&self, now: Instant) -> Result<[ClientCommand; 2], &'static str> {
        let admission = self.scope().ok_or("character_unavailable")?.admission_id;
        let spawn_id = self.world.player().ok_or("character_unavailable")?.spawn_id;
        let stamp = Stamp {
            session_id: admission,
            created: now,
        };
        // This is the only producer. As for a normal /camp, sit first and
        // request Camp, never AtOnce. A partial submission must not replay.
        let sit = PostureCommand::Set {
            spawn_id,
            posture: Posture::Sitting,
        };
        let pair = [
            ClientCommand::Posture(stamp.on(sit)),
            ClientCommand::Leave(stamp.on(LeaveCommand::Camp)),
        ];
        for command in &pair {
            self.check(command)?;
        }
        Ok(pair)
    }

    fn camp(&mut self, now: Instant) -> Outcome {
        for (index, command) in self.camp_pair(now)?.into_iter().enumerate() {
            if self.commands.try_send(command).is_err() {
                self.finish(Err("camp submission interrupted"));
                if index > 0 {
                    self.wake.wake();
                    return Err("camp_partial_submission");
                }
                return Err("command_unavailable");
            }
        }
        self.world.camp_to(CampTo::Desktop);
        self.wake.wake();
        self.camping = Some(now);
        self.phase("camping");
        Ok(())
    }

    fn say(&self, text: &str, stamp: Stamp) -> Outcome {
        use eq_network_game::chat::{ChatCommand, OutboundChat, Tongue};
        if !play::offered(&self.world, "say") {
            return Err("command_unavailable");
        }
        self.enqueue(ClientCommand::Chat(stamp.on(ChatCommand::InAdmission {
            message: OutboundChat::Say(text.to_owned()),
            tongue: Tongue::COMMON,
        })))
    }

    fn submit(&mut self, request: &Envelope, now: Instant) -> Outcome {
        let Operation::Act(action) = &request.operation else {
            return Err("unsupported_headless_operation");
        };
        if self.moving() {
            return Err("movement_pending");
        }
        if now >= self.until {
            return Err("session_expired");
        }
        if self.pending.is_some() {
            return Err("target_pending");
        }
        if self.camping.is_some() {
            return Err("camp_pending");
        }
        let scope = self.scope().ok_or("character_unavailable")?;
        if request.expected_world.as_ref() != Some(&scope) {
            return Err("world_changed");
        }
        let entry = self
            .seen
            .iter()
            .find(|item| {
                item.revision == action.observed_revision()
                    && now
                        .checked_duration_since(item.at)
                        .is_some_and(|d| d <= Duration::from_secs(2))
            })
            .ok_or("observation_expired")?;
        if request.require_empty_cursor == Some(true) || action.requires_empty_cursor() {
            observe::empty_cursor(&self.world)?;
        }
        if action.is_camp() {
            if !play::offered(&self.world, "camp") {
                return Err("command_unavailable");
            }
            return self.camp(now);
        }
        let stamp = Stamp {
            session_id: scope.admission_id,
            created: now,
        };
        if let Some(combat) = action.combat() {
            let target = action.required_target();
            if let Combat::Attack(enabled) = combat {
                return self.attack(enabled, entry.target, target, stamp);
            }
            if matches!(combat, Combat::Cast { .. }) && entry.target != target {
                return Err("target_changed");
            }
            return self.spell_command(combat, entry.spells, target, stamp, request.id);
        }
        if let Some(request) = action.social() {
            if request.kind().starts_with("group_") && self.groups.pending(&self.world) {
                return Err("group_pending");
            }
            request.check(&self.world, &entry.social)?;
            if request.kind() == "assist" {
                return self.start_assist(request, stamp);
            }
            return self.enqueue(request.command(&self.world, stamp)?);
        }
        if let Some(group) = action.group_request() {
            if self.groups.pending(&self.world) {
                return Err("group_pending");
            }
            let command = group.command(&self.world, entry.party)?;
            self.enqueue(ClientCommand::Group(stamp.on(command)))?;
            self.groups
                .prepare(&self.world, request.id, group)
                .submitted(&self.world, now);
            return Ok(());
        }
        if let Some(text) = action.speech() {
            return self.say(text, stamp);
        }
        self.input(
            action,
            entry.movement,
            entry.target,
            &entry.actors.clone(),
            stamp,
            now,
        )
    }

    fn input(
        &mut self,
        action: &protocol::Action,
        movement: Option<motion::Permit>,
        target: Option<(u16, u64)>,
        actors: &[(u16, u64)],
        stamp: Stamp,
        now: Instant,
    ) -> Outcome {
        if let Ok(steps) = action.program().into_steps()
            && let [step] = steps.as_slice()
        {
            use eq_client_script::Step;
            let permit = || movement.ok_or("movement_not_observed");
            match step {
                Step::Move(direction, duration) => {
                    return self.start_move(permit()?, *direction, *duration, now);
                }
                Step::Approach(range, duration) => {
                    return self.start_approach(
                        permit()?,
                        target,
                        action.required_target(),
                        *range,
                        *duration,
                        now,
                    );
                }
                Step::FaceHeading(goal) if self.motion.is_some() => {
                    return self.start_face(permit()?, *goal, now);
                }
                _ => {}
            }
        }
        self.select(action, actors, stamp)
    }

    fn handle(&mut self, request: &Envelope, now: Instant) {
        if request.instance != self.instance || request.id <= self.processed {
            return;
        }
        let id = request.id;
        self.processed = id;
        if let Operation::Stop(run_id) = request.operation {
            self.receipt = match self.stop_movement(run_id, now) {
                Ok(()) => {
                    json!({"id":id,"run_id":run_id,"outcome":"stop_requested","code":"stop_requested"})
                }
                Err(reason) => json!({"id":id,"outcome":"rejected","code":reason}),
            };
            return;
        }
        self.receipt = match self.submit(request, now) {
            Ok(()) => {
                self.run = json!({
                    "id": id, "origin": "agent", "phase": "running",
                    "expected_world": request.expected_world.as_ref().map(scope_json), "scope_refused": false
                });
                if let Operation::Act(action) = &request.operation
                    && (action.speech().is_some()
                        || action.social().is_some()
                        || action.group_request().is_some()
                        || action.combat().is_some())
                {
                    // Only the local queue is proven here. No server echo is implied.
                    self.run["phase"] = json!("completed");
                    self.run["evidence"] = json!("local_queue");
                }
                json!({"id":id,"run_id":id,"outcome":"accepted","code":"start_queued"})
            }
            Err("camp_partial_submission") => {
                self.run = json!({"id":id,"origin":"agent","phase":"failed","evidence":"partial_submission",
                    "expected_world":request.expected_world.as_ref().map(scope_json),"scope_refused":false,"uncertain":true});
                json!({"id":id,"run_id":id,"outcome":"accepted","code":"start_queued"})
            }
            Err(reason) => json!({"id":id,"outcome":"rejected","code":reason}),
        }
    }

    fn status(
        &mut self,
        closed: bool,
        now: Instant,
        ready: bool,
        actors: &mut Vec<(u16, u64)>,
    ) -> (Vec<u8>, magic::Observed) {
        self.revision += 1;
        let scope = self.scope();
        let mut snapshot = scope
            .as_ref()
            .map(|_| observe::snapshot(&self.world, self.connection, actors));
        if let Some(agent) = &mut snapshot
            && let Some(report) = self.groups.report(&self.world, now)
        {
            agent["group_operation"] = report;
        }
        let idle = scope.is_some()
            && !closed
            && now < self.until
            && !self.moving()
            && self.pending.is_none()
            && self.camping.is_none();
        let spells = self.spell_view(now, idle);
        let capabilities = play::WINDOWLESS
            .iter()
            .copied()
            .filter(|name| {
                idle && play::offered(&self.world, name)
                    && match *name {
                        "camp" => self.camp_pair(now).is_ok(),
                        "target" => !actors.is_empty(),
                        "cast" => spells.can_cast(),
                        "interrupt" => spells.can_interrupt(),
                        "move" | "face" => ready,
                        "approach" => ready && self.can_approach(),
                        "assist" => self.assist.is_none(),
                        "group_invite" | "group_accept" | "group_decline" | "group_leave"
                        | "group_disband" | "group_chat" => !self.groups.pending(&self.world),
                        _ => true,
                    }
            })
            .collect::<Vec<_>>();
        if let Some(agent) = &mut snapshot {
            agent["combat"] = self.combat_status(now, idle, spells);
            agent["events"] = self.events.snapshot(&self.world, self.connection);
        }
        let camp = self.completion.map(eq_client_script::control::play::camp);
        let bytes=json!({
            "version":protocol::VERSION, "instance":self.instance, "revision":self.revision,
            "client_state":if closed {"closed"} else {"open"},
            "control_health":if self.terminal.is_some() {"closed"} else {"ready"},
            "last_processed_id":self.processed,"last_request":self.receipt,"run":self.run,
            "admission_id":scope.as_ref().map(|s|s.admission_id),
            "world":scope.as_ref().map(scope_json),"agent":snapshot,
            "session":{"version":1, "host":"headless","supported":play::WINDOWLESS,"target_method":"nearest_name", "phase":self.phase,
                "connection_revision":self.connection, "selection":null, "camp":camp,
                "movement":self.movement_status(idle && ready), "zone":self.zone.status(&self.world), "capabilities":capabilities},
        })
        .to_string()
        .into_bytes();
        (bytes, spells)
    }

    pub fn exchange(&mut self, writer: &Writer, mut clock: impl FnMut() -> Instant) -> Outcome {
        let now = clock();
        let mut actors = Vec::new();
        let movement = self.movement_permit();
        let (status, spells) = self.status(false, now, movement.is_some(), &mut actors);
        let target = observe::target(&self.world);
        let social = social::Observed::capture(&self.world);
        let party = party::Observed::capture(&self.world);
        let request = writer
            .exchange(&status)
            .map_err(|_| "control exchange failed")?;
        // A request can only refer to a previously published observation.
        if let Some(bytes) = request
            && let Ok(request) = protocol::parse(&bytes)
        {
            // Check age at dispatch, including time spent on filesystem I/O.
            self.handle(&request, clock());
        }
        if self.scope().is_some() && self.camping.is_none() {
            while self.seen.len() >= 41 {
                self.seen.pop_front();
            }
            self.seen.push_back(Published {
                revision: self.revision,
                at: now,
                actors,
                movement,
                social,
                party,
                spells,
                target,
            });
        }
        Ok(())
    }

    pub fn close(&mut self, writer: &Writer) -> Outcome {
        self.finish(self.finished());
        writer
            .close(&self.status(true, Instant::now(), false, &mut Vec::new()).0)
            .map_err(|_| "cannot publish final status")
    }
}
