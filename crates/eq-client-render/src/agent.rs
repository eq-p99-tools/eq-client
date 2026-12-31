//! Graphical host of the engine-independent agent controller.
//! The default renderer has no session, socket, recorder or visible panel.
mod hud;
mod output;
mod sample;
mod session;

use crate::{
    Stage,
    chat::{ChatState, system_line},
    keys::player::PlayerInput,
    login::FrontEnd,
    online::OnlineState,
    outbox::Outbox,
    real_clock::RealClock,
};
use bevy::prelude::*;
use eq_client_agent::{AgentController, GoalDirective, UpdateFrame};
use eq_client_core::{
    WorldUpdate,
    locks::lock,
    stamp::Stamp,
    world::{Changes, Reset},
};
use hud::{Hud, Request};
use session::Session;
use std::time::Instant;

#[derive(Default, Resource)]
pub(super) struct Runtime {
    session: Option<Session>,
    failed: Option<u64>,
    arm: bool,
    revision: u64,
}

#[derive(SystemSet, Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub(super) struct Decision;

pub(super) fn install(app: &mut App) {
    hud::install(app);
    app.init_resource::<Runtime>().add_systems(
        Update,
        (
            begin.after(Stage::Begin).before(Stage::Receive),
            decide
                .in_set(Decision)
                .after(Stage::Scene)
                .before(Stage::Typing),
            controls.after(Stage::Input).before(Stage::Present),
        ),
    );
}

// Revoke before processing any new assist answer or policy reply.
fn begin(
    mut host: ResMut<Runtime>,
    front: Option<Res<FrontEnd>>,
    online: Option<Res<OnlineState>>,
    mut outbox: Option<ResMut<Outbox>>,
    player: Res<PlayerInput>,
    mut hud: ResMut<Hud>,
    clock: RealClock,
) {
    let configured = front.as_deref().and_then(FrontEnd::local_agent_options);
    let now = clock.now();
    if host.session.as_ref().is_some_and(|s| {
        configured.is_none()
            || online
                .as_ref()
                .is_none_or(|o| o.connection_revision != s.revision)
    }) {
        host.session = None;
        host.arm = false;
        *hud = Hud::default();
        if let Some(out) = outbox.as_deref_mut() {
            out.set_observer(None);
        }
    }
    host.manual(player.activity(), now);
}

impl Runtime {
    fn start_if_needed(
        &mut self,
        online: &OnlineState,
        input_revision: u64,
        chat: &mut ChatState,
        start: impl FnOnce() -> Result<Option<Session>, String>,
    ) {
        if self.session.is_some()
            || !online.world.in_world()
            || self.failed == Some(online.connection_revision)
        {
            return;
        }
        match start() {
            Ok(session) => {
                self.session = session;
                self.revision = input_revision;
            }
            Err(reason) => {
                self.failed = Some(online.connection_revision);
                let message = format!("Cannot start agent session: {reason}");
                error!("{message}");
                chat.history.push(system_line(message));
            }
        }
    }

    fn manual(&mut self, activity: crate::keys::player::Activity, now: Instant) {
        if let Some(session) = &mut self.session
            && (activity.active || activity.revision != self.revision)
        {
            self.arm = false;
            session.outage = None;
            session.stop_attack = None;
            if let Some(options) = &mut session.launch {
                options.policy_autostart = false;
            }
            if lock(&session.controller).manual_input(session.ms(now)) {
                session.next = now;
                session.driver.clear();
            }
        }
        self.revision = activity.revision;
    }

    /// Every rendered frame samples the current lease. Reading only on policy
    /// beats could otherwise keep an old route moving after a manual override.
    pub(super) fn movement(
        &mut self,
        reads: &mut eq_client_movement::InputReads<'_>,
        state: &mut eq_client_movement::StepState<'_>,
        outbox: &Outbox,
        meshes: Option<&crate::zone_navmesh::ZoneNavMesh>,
        now: Instant,
    ) -> eq_client_movement::StepOutput {
        let Some(session) = self.session.as_mut() else {
            return eq_client_movement::step(reads, state, outbox);
        };
        let mut controller = lock(&session.controller);
        if !controller.armed() {
            session.driver.clear();
            // Native posture commands can re-enter the command observer.
            drop(controller);
            let output = eq_client_movement::step(reads, state, outbox);
            if let Some(capture) = lock(&session.controller).capture() {
                let v = &output.applied;
                let _ = capture.movement(v.span, v.forward, v.strafe, v.heading_delta);
            }
            return output;
        }
        let mesh = meshes.and_then(|maps| {
            let size = maps.walker_size(reads.spawned?.0, reads.client);
            maps.for_zone_walker(reads.online.world.zone(), size).ok()
        });
        let output = session.driver.step(
            &mut controller,
            reads,
            state,
            &outbox.without_observer(),
            mesh,
            now,
        );
        if let Some(message) = session.driver.warning(now) {
            warn!("Agent navigation: {message}");
        }
        output
    }

    /// Feed ordered evidence before the renderer consumes assisted selection.
    pub(super) fn applied(
        &mut self,
        online: &mut OnlineState,
        outbox: &Outbox,
        update: &WorldUpdate,
        changes: &Changes,
        collision: Option<&eq_client_core::movement::CollisionWorld>,
        now: Instant,
    ) {
        let Some(session) = self.session.as_mut() else {
            return;
        };
        if online.connection_revision != session.revision {
            return;
        }
        let world = &mut online.world;
        let admission = world.session_id().unwrap_or(session.admission);
        let sender = outbox.without_observer();
        let elapsed = now.saturating_duration_since(session.start);
        let shared = std::sync::Arc::clone(&session.controller);
        let mut controller = lock(&shared);
        if changes.entered && admission != session.admission {
            session.admission = admission;
            session.stop_attack = None;
            session.gap = true;
            session.pause = None;
            if session.terminal.is_none() {
                session.next = now;
            }
            session.driver.clear();
            session.recording.submit(controller.new_episode());
        }
        let commands = eq_client_agent::CommandContext {
            stamp: Stamp {
                session_id: admission,
                created: now,
            },
            ready: sender.readiness(world),
            // An update can only submit a validated assist selection.
            velocity: [0.; 3],
            in_liquid: false,
            swimming: false,
            attack_on_assist: session.attack_on_assist,
        };
        let combat_ticks = crate::generations::dialect(world.generation()).combat_ticks_read;
        controller.expire(now, session::RECEIPT_LIMIT);
        if controller
            .applied(
                UpdateFrame {
                    world,
                    sender: &sender,
                    commands,
                    elapsed,
                    combat_ticks,
                },
                update,
                changes,
            )
            .is_err()
        {
            session.interrupt(&mut controller);
        }
        match changes.reset {
            Some(Reset::Died) => {
                session.recording.submit(controller.close());
                let collision = collision.filter(|_| world.session_id() == Some(session.admission));
                match controller.terminal(world, collision, now, elapsed) {
                    Ok(terminal) => {
                        if let Some(step) = controller.terminal_input(&terminal) {
                            session.terminal = Some(step);
                        }
                        session.recording.submit(Some(terminal));
                    }
                    Err(reason) => warn!("Terminal observation unavailable: {reason:?}"),
                }
                session.driver.clear();
            }
            Some(Reset::Zoning { .. } | Reset::Camped | Reset::Lost { .. }) => {
                session.driver.clear();
                if !session.gap {
                    session.gap = true;
                    session.recording.submit(controller.gap());
                }
            }
            _ => {}
        }
    }
}

fn decide(
    mut host: ResMut<Runtime>,
    front: Option<Res<FrontEnd>>,
    online: Option<ResMut<OnlineState>>,
    (outbox, mut chat): (Option<ResMut<Outbox>>, ResMut<ChatState>),
    sample: sample::Sample,
    player: Res<PlayerInput>,
    clock: RealClock,
) {
    let Some(options) = front.as_deref().and_then(FrontEnd::local_agent_options) else {
        return;
    };
    let (Some(mut online), Some(mut outbox)) = (online, outbox) else {
        return;
    };
    let now = clock.now();
    host.start_if_needed(&online, player.activity().revision, &mut chat, || {
        Session::start(options, &online, &mut outbox, now)
    });
    let arm = host.arm && !player.busy();
    host.arm = false;
    let Some(session) = &mut host.session else {
        return;
    };
    if arm && !session.waiting {
        lock(&session.controller).arm(session.ms(now));
    }
    if player.busy() {
        if let Some(pending) = &mut session.launch {
            pending.policy_autostart = false;
        }
        session.outage = None;
        session.stop_attack = None;
        let _ = lock(&session.controller).manual_input(session.ms(now));
    }
    session.update(&mut online.world, &outbox, &sample, now);
    session.recording.announce_stop(&mut chat);
}

fn controls(
    mut host: ResMut<Runtime>,
    mut hud: ResMut<Hud>,
    player: Res<PlayerInput>,
    online: Option<Res<OnlineState>>,
    clock: RealClock,
) {
    let Some(session) = host.session.as_mut().filter(|s| {
        s.launch
            .as_ref()
            .is_some_and(|launch| launch.policy.is_some())
    }) else {
        if hud.visible {
            *hud = Hud::default();
        }
        return;
    };
    let Some(world) = online.as_deref().map(|o| &o.world).filter(|w| w.in_world()) else {
        *hud = Hud::default();
        return;
    };
    let mut controller = lock(&session.controller);
    let mut arm = false;
    match hud.request.take() {
        Some(Request::Arm) if player.keys.is_empty() && player.buttons.is_empty() => arm = true,
        Some(Request::Goal(choice)) => {
            if let Ok(goal) = session.selector.resolve(choice, world) {
                session.waiting = false;
                if let Some(options) = &mut session.launch {
                    options.select(goal.clone());
                }
                controller.select_goal(goal, session.ms(clock.now()));
                session.stop_attack = None;
                session.outage = None;
            }
        }
        _ => {}
    }
    hud.visible = true;
    hud.armed = controller.armed();
    hud.pause = session.pause;
    hud.goal = if session.waiting {
        "Waiting for group"
    } else if session.attack_on_assist
        && matches!(controller.base_goal(), GoalDirective::AssistMember { .. })
    {
        "Assist needs /assist off"
    } else {
        goal_label(&controller)
    }
    .into();
    drop(controller);
    if arm {
        host.arm = true;
    }
}

fn goal_label(controller: &AgentController) -> &'static str {
    match controller.goal() {
        GoalDirective::Idle => "Idle",
        GoalDirective::HoldCamp { .. } => "Hold camp",
        GoalDirective::FollowMember { .. } => "Follow",
        GoalDirective::AssistMember { .. } => "Assist",
        GoalDirective::EngageTarget { .. } => "Engage",
        GoalDirective::MoveTo { .. } => "Move",
        GoalDirective::Rest { .. } => "Rest",
    }
}
