//! Bounded scenarios shared by the in-game workbench and command-line runner.
//!
//! Public-server runs require focus unless background input is explicitly enabled.
//! Offline and network-constrained local test runs can proceed without focus;
//! all runs have bounded time and use the ordinary input and action paths.
//! Attended clicks wait for the real pointer to leave the window. Explicit
//! background ownership isolates native UI focus without moving that pointer;
//! each click
//! and hover first glides the script's own pointer to its control (the
//! `pointer` module), scrolling a list the control has scrolled out of view as
//! the wheel does, and lands only on the control under it. A followed
//! script keeps reading complete lines appended to its file, under the same limits.
//! `gm` lines, `chat`, emote, roll and `social` steps run on any server, as
//! the player's own would; the server decides what a `#` line does (6.584).
//! Only the `gm("depop")` helper for a selected NPC is local-test only.
pub(crate) mod control;
mod input;
pub(crate) use eq_client_script::language;
pub use eq_client_script::parse;
pub use eq_client_script::{MAX_MINUTES, RunLength};
use eq_client_script::{execution, program, source};
pub(crate) use input::AuthoredInput;
pub use input::InputMode;
pub(crate) use input::world::WorldInput;
pub(super) use input::world::apply as world_input;
pub(super) use input::{install as install_input, interrupt_walk};
mod chase_route;
pub(super) mod drops;
pub(crate) mod pointer;
mod report;
mod scope;
mod screenshot;
mod sight;
mod walking;
pub(crate) use scope::{ExpectedWorld, refusal as world_refusal};

use eq_client_core::alternate_advancement::AdvancementCommand;
use eq_client_core::{stamp::Stamp, targets::TargetCommand};
use execution::RunMode;
pub use execution::{Phase, RunEvent, RunStatus};
pub(crate) use execution::{Request, RunControl};
use program::{AppendError, QueuedStep};
pub use program::{Instruction, MAX_SOURCE_BYTES, ParseError, Program};
pub use source::read_source;

pub use parse::{
    AbilityPage, BookEdit, CharacterClick, ClickTarget, MapButton, MapControl, PickButton,
    PlaceDestination, RaidClick, ReportWindow, SliderClick, Step, TradeClick, TrainingClick,
    WINDOW_KEYS, names_window,
};
pub(crate) use pointer::ScriptPointer;

use std::collections::VecDeque;
use std::path::{Path, PathBuf};
use std::time::Duration;

use bevy::prelude::*;
use bevy::render::view::screenshot::Screenshot;
use bevy::window::PrimaryWindow;

use crate::keys::Act;
use parse::{MAX_STEPS, MAX_WAIT, MoveCommand};

/// The command the steps that move toward something hold: forward the way
/// the character faces, as normal Forward-plus-Turn guidance does.
#[cfg(test)]
const FORWARD: Act = Act::Forward;

const HEADROOM_REFUSED: &str =
    "walk refused: too little headroom over the floor ahead to stand there";
/// Longest a `face` step waits for admitted movement to have its heading: a half
/// turn at the turn keys' rate takes about a second.
const FACE_LIMIT: Duration = Duration::from_secs(5);
/// How near the admitted heading must come to a `face` step's, in
/// heading units.
const FACED: f32 = 0.5;
const MAX_ONLINE_WAIT: Duration = Duration::from_mins(3);
const FOLLOW_POLL: Duration = Duration::from_millis(250);
/// Path positions searched per frame, keeping each frame short.
const SEARCH_BUDGET: usize = 1500;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum DropResponse {
    FindRoute,
    Stop(&'static str),
}
/// A frame at least this long is logged while a script runs: past it, a
/// frame shows as a hitch.
const SLOW_FRAME: Duration = Duration::from_millis(50);
/// A walk's call into its route at least this long is logged, with what the
/// route was doing.
const SLOW_ROUTE_CALL: Duration = Duration::from_millis(5);

/// Remaining steps and the one in progress.
#[derive(Resource)]
#[allow(
    clippy::struct_excessive_bools,
    reason = "pause, local/offline policies and current input ownership are independent facts"
)]
pub struct Script {
    steps: VecDeque<QueuedStep>,
    language: Option<language::Run>,
    current: Option<(Step, Duration)>,
    progress: RunStatus,
    mode: RunMode,
    /// This frame successfully queued a social using the single-step control.
    stepped_social: bool,
    /// When this run last sent chat (a chat or social step), and that
    /// step's line: a chat pace refusal after it fails the run there (6.523).
    chatted: Option<(std::time::Instant, Option<usize>)>,
    held: Vec<KeyCode>,
    /// Explicit holds which survive ordinary step completion.
    latched: Vec<KeyCode>,
    /// The movement commands a moving step holds itself, as the key map
    /// resolves a held key to them, so the step moves under any key table.
    acts: Vec<Act>,
    /// The heading a `face` step turns the player to, until it is reached.
    facing: Option<f32>,
    /// A route's desired bearing, consumed by the normal turn owner.
    guidance: Option<f32>,
    /// The mouse button a scripted click holds down until the next frame.
    clicked: Option<MouseButton>,
    /// A bounded semantic gesture captured over visible world space.
    world_gesture: Option<input::world::WorldGesture>,
    /// The control a scripted click pressed, which the pointer is over as
    /// the button is let go.
    pressed: Option<Entity>,
    /// A click on a thing in the scene under way (checklist 6.587).
    scene: Option<SceneClick>,
    started: Option<Duration>,
    /// Whether this run has entered a live session that must remain connected.
    session: RunSession,
    paused: bool,
    /// Newest chat line already included in a report.
    chat_seen: u64,
    /// Most recent same-zone movement receipt before the run or already consumed.
    relocation_seen: Option<(u64, u64)>,
    /// Script file still being appended to, with the bytes already read.
    follow: Option<Follow>,
    accepted: usize,
    /// The session only reaches servers on this machine's network (a local
    /// `EQEmu` test server): `gm` steps may send `#` commands there, and steps run
    /// without anyone watching the window.
    local: bool,
    /// The preview runs offline: no step can reach a server, so steps run
    /// without anyone watching the window, but `gm` steps stay refused.
    offline: bool,
    input_mode: InputMode,
    /// How long the player lets this run go.
    length: RunLength,
    /// True only after this frame's background ownership check succeeds.
    owns_input: bool,
    /// Explicit consent for known damaging descents, for this run only.
    allow_drops: bool,
    /// A live chase retains the actor selected at its start, across replans.
    chase_actor: Option<(u64, u64)>,
    chase_needs_route: bool,
    chase_edges: chase_route::Edges,
    chase_route_reason: Option<&'static str>,
    drop_refusal_seen: Option<std::time::Instant>,
    /// The route a `walk` step is searching for or following.
    route: Option<eq_client_core::movement::Route>,
    walk_scope: Option<walking::Scope>,
    walk_generation: Option<walking::Generation>,
    walk_waiting: Option<&'static str>,
    /// Detached camera time does not spend a destination's steering timeout.
    walk_camera_pause: Option<Duration>,
    place: Option<walking::PlaceGoal>,
    place_lookup: Option<walking::FindingExit>,
    /// The closed door the walk is opening, if any.
    door_wait: Option<DoorWait>,
    /// Where the walk last headed, for the stall line and the follower trace.
    following: Option<Following>,
    /// Since when a following walk has seen no movement sample sent, and
    /// whether it has said so.
    quiet: Option<Quiet>,
    /// While a walk's route searches: when the search began, the last frame,
    /// and the longest frame so far, so the log shows how long the walk
    /// waited and whether the search held frames up.
    search_frames: Option<SearchFrames>,
    /// When the last frame ran, so a slow one is logged with what the script
    /// was doing.
    last_frame: Option<Duration>,
    /// The control a `hover` step rests the pointer on, until the next click
    /// or hover.
    hovering: Option<Entity>,
    /// The script pointer's glide to the control a click or hover names.
    glide: Option<pointer::Glide>,
    /// The wheel turning over a list until the control a click or hover
    /// names shows whole in it, before the glide to the control.
    scrolling: Option<pointer::Scrolling>,
    /// The notch the wheel turns this frame over a list, in pixels with
    /// upward positive, which [`pointer::turn`] gives the list.
    notch: Option<(Entity, f32)>,
    /// The control the script pointer last hovered on its way, whose hover
    /// it clears as it leaves.
    pointed: Option<Entity>,
    /// The spawn a `wait_dead` or `chase` step waits on: the target as it
    /// started.
    awaited: Option<u16>,
    /// The world container an `approach object` or `walk object` step walks
    /// toward, chosen as it started.
    approached: Option<u32>,
    /// A `chase` step's view of its target: the last report it saw and when,
    /// so the aim carries that report forward as the target is drawn.
    chase_seen: Option<(eq_client_core::WorldPosition, Duration)>,
    /// The count of the world's creation answers when a `create` step sent
    /// its request, so the step waits for the next.
    created_before: Option<u64>,
    /// Full intent captured by the ordinary character-deletion owner.
    deleting: Option<eq_client_core::deletion::Request>,
    /// The queued menu entry's opener, first waiting for its guarded click
    /// to finish, then for the menu's state after the local release. A
    /// release does not establish that the menu's handler opened it.
    menu_opening: Option<MenuOpening>,
    /// Breakpoint state beyond the lines themselves, which the run status holds.
    debug: Debugging,
}

/// What the run pauses for besides an ordinary Pause.
#[derive(Default)]
struct Debugging {
    /// The line a breakpoint just paused before: the next check lets it run.
    skip: Option<usize>,
    /// A one-time stop, from Run to cursor.
    run_to: Option<usize>,
    /// Step out: where the run pauses next.
    out: Option<Out>,
    /// Step over a call: pause at the next statement at its depth or
    /// shallower, once it has started.
    over: Option<Over>,
}

/// A Step over under way.
#[derive(Clone, Copy)]
struct Over {
    /// The call depth the call was made at.
    depth: usize,
    /// Whether the call has started, so a return to `depth` ends it.
    entered: bool,
}

/// Where Step out pauses.
enum Out {
    /// The first statement outside these ops, at this call depth.
    Block(std::ops::Range<usize>, usize),
    /// The first statement after the call at this depth returns.
    Call(usize),
}

/// Login and offline scripts need no admission; admitted runs end with the session.
#[derive(Clone, Copy, PartialEq, Eq)]
enum RunSession {
    BeforeAdmission,
    Admitted,
}

/// A walk's frames while its route searches.
#[derive(Clone, Copy)]
struct SearchFrames {
    began: Duration,
    last: Duration,
    slowest: Duration,
    /// Frames so far, counting the one that began the search as 1.
    count: u32,
}

struct Follow {
    path: PathBuf,
    offset: usize,
    next_poll: Duration,
    idle: bool,
}

impl Script {
    /// Queues validated steps.
    #[must_use]
    pub fn new(steps: Vec<Step>) -> Self {
        Self {
            accepted: steps.len(),
            progress: RunStatus::queued(steps.len(), std::sync::Arc::from("")),
            mode: RunMode::Continuous,
            stepped_social: false,
            chatted: None,
            steps: steps
                .into_iter()
                .map(|step| QueuedStep { step, line: None })
                .collect(),
            language: None,
            current: None,
            held: Vec::new(),
            latched: Vec::new(),
            acts: Vec::new(),
            facing: None,
            guidance: None,
            clicked: None,
            world_gesture: None,
            pressed: None,
            scene: None,
            started: None,
            session: RunSession::BeforeAdmission,
            paused: false,
            chat_seen: 0,
            relocation_seen: None,
            follow: None,
            local: false,
            offline: false,
            input_mode: InputMode::Attended,
            length: RunLength::Default,
            owns_input: false,
            allow_drops: false,
            chase_actor: None,
            chase_needs_route: false,
            chase_edges: chase_route::Edges::Grounded,
            chase_route_reason: None,
            drop_refusal_seen: None,
            route: None,
            walk_scope: None,
            walk_generation: None,
            walk_waiting: None,
            walk_camera_pause: None,
            place: None,
            place_lookup: None,
            door_wait: None,
            following: None,
            quiet: None,
            search_frames: None,
            last_frame: None,
            hovering: None,
            glide: None,
            scrolling: None,
            notch: None,
            pointed: None,
            awaited: None,
            approached: None,
            chase_seen: None,
            created_before: None,
            deleting: None,
            menu_opening: None,
            debug: Debugging::default(),
        }
    }

    /// Pauses before each of these source lines runs, every time, and once at
    /// `run_to`. Lines without a statement are never reached.
    #[must_use]
    pub fn with_breakpoints(
        mut self,
        lines: std::collections::BTreeSet<usize>,
        run_to: Option<usize>,
    ) -> Self {
        self.progress.breakpoints = std::sync::Arc::new(lines);
        self.debug.run_to = run_to;
        self
    }

    /// Queues a source snapshot, retaining line numbers for progress and errors.
    #[must_use]
    pub fn from_program(program: Program) -> Self {
        let accepted = program.statement_count();
        let (source, instructions, code) = program.into_parts();
        let mut script = Self {
            accepted,
            progress: RunStatus::queued(instructions.len(), source),
            ..Self::new(Vec::new())
        };
        if let Some(code) = code {
            script.language = Some(language::Run::new(code, instructions));
            script.progress.flow = Some(execution::FlowStatus::default());
        } else {
            script.steps = instructions
                .into_iter()
                .map(|instruction| QueuedStep {
                    step: instruction.step,
                    line: Some(instruction.line),
                })
                .collect();
        }
        script
    }

    /// Builds a viewer run with the process's explicit input policy and the
    /// existing local/offline permissions. Replacement runs use this same path.
    #[must_use]
    pub fn for_viewer(program: Program, config: &crate::ViewerConfig, online: bool) -> Self {
        Self::from_program(program)
            .local_session(config.local_session)
            .offline_preview(!online)
            .input_mode(config.script_input_mode)
            .run_length(config.script_run_length)
    }

    /// The current run's typed progress, including its immutable source snapshot.
    #[must_use]
    pub const fn status(&self) -> &RunStatus {
        &self.progress
    }

    /// The same script shown paused at its first line, for the editor's tests.
    #[cfg(test)]
    pub(crate) fn paused(mut self) -> Self {
        self.progress = RunStatus::paused_at(self.progress.source(), 1);
        self
    }

    /// Queues validated steps, then keeps reading complete lines appended to `path`
    /// after the first `offset` bytes.
    #[must_use]
    pub fn following(steps: Vec<Step>, path: PathBuf, offset: usize) -> Self {
        Self::new(steps).with_follow(path, offset)
    }

    /// Continues this snapshot with complete lines appended after `offset` bytes.
    #[must_use]
    pub fn with_follow(mut self, path: PathBuf, offset: usize) -> Self {
        self.follow = Some(Follow {
            path,
            offset,
            next_poll: Duration::ZERO,
            idle: false,
        });
        self
    }

    /// Marks the session local-only (the `Script::local` field); set only when the
    /// network session refuses servers outside this machine's network.
    #[must_use]
    pub fn local_session(mut self, local: bool) -> Self {
        self.local = local;
        self
    }

    /// Selects input ownership without changing session or command permissions.
    #[must_use]
    pub fn input_mode(mut self, mode: InputMode) -> Self {
        self.input_mode = mode;
        self
    }

    /// The player's chosen run length. It lifts only the run's overall
    /// counts; paces, waits, input rules and Stop stay as they are.
    #[must_use]
    pub fn run_length(mut self, length: RunLength) -> Self {
        self.length = length;
        self.progress.length = length;
        if let Some(run) = &mut self.language {
            run.counted(length.counted());
        }
        self
    }

    /// Whether this frame accepts scripted input without native window focus.
    #[must_use]
    pub(crate) const fn unattended(&self) -> bool {
        match self.input_mode {
            InputMode::Attended => self.local || self.offline,
            InputMode::Background => self.owns_input,
        }
    }

    /// Background runs yield their drawn pointer and carried overlay together
    /// with their input; existing attended/local pointer behavior is retained.
    pub(crate) fn pointer_owned(&self) -> bool {
        match self.input_mode {
            InputMode::Attended => true,
            InputMode::Background => self.owns_input && !self.walking(),
        }
    }

    /// Check this script's executor and its authority for this frame.
    pub(crate) fn social_dispatch(
        &self,
        owner: &std::sync::Arc<()>,
        online: &crate::online::OnlineState,
    ) -> Option<crate::socials::ScriptDispatch> {
        use crate::socials::ScriptDispatch;

        if self
            .progress
            .expected_world
            .as_ref()
            .is_some_and(|expected| scope::refusal(expected, online).is_some())
            || !std::sync::Arc::ptr_eq(&self.progress.identity, owner)
            || !matches!(self.progress.phase, Phase::Running | Phase::Following)
        {
            return None;
        }
        match self.mode {
            RunMode::Continuous => Some(ScriptDispatch::Continue),
            RunMode::PauseRequested if self.stepped_social => Some(ScriptDispatch::OneLine),
            _ => None,
        }
    }

    pub(crate) fn chat_admission(&self) -> Option<u64> {
        self.progress
            .expected_world
            .as_ref()
            .map(|expected| expected.admission_id)
    }

    /// Whether native pointer hit testing yields to the explicit script owner.
    pub(crate) fn background_owns_input(&self) -> bool {
        matches!(self.input_mode, InputMode::Background) && self.owns_input && !self.walking()
    }

    /// A destination walk shares native chat, UI and camera input.
    pub(crate) fn walking(&self) -> bool {
        self.current
            .as_ref()
            .is_some_and(|(step, _)| walking::is_step(step))
            || (self.current.is_none()
                && self
                    .steps
                    .front()
                    .is_some_and(|step| walking::is_step(&step.step)))
    }

    /// The movement commands the script holds itself.
    pub(crate) fn acts(&self) -> &[Act] {
        &self.acts
    }

    /// Whether a `walk` step steers by a route this client chose. Its moves
    /// keep the routes' liquid guard, lava refused, where held keys and
    /// strokes move as the player's own (review K1).
    pub(crate) const fn routing(&self) -> bool {
        self.route.is_some()
    }

    /// Only explicit held-key actions may share the opt-in orbit controller.
    pub(crate) fn orbit_keys(&self, map: &crate::keys::KeyMap) -> bool {
        let mut keys = ButtonInput::default();
        for key in self.held.iter().chain(&self.latched) {
            keys.press(*key);
        }
        let held = map.holding(&keys, &self.acts);
        matches!(self.progress.phase, Phase::Running | Phase::Following)
            && self.route.is_none()
            && self.facing.is_none()
            && self.following.is_none()
            && self.follow.is_none()
            && self.guidance.is_none()
            && self.world_gesture.is_none()
            && self.current.as_ref().is_none_or(|(step, _)| {
                matches!(
                    step,
                    Step::Hold(..)
                        | Step::KeyDown(..)
                        | Step::KeyUp(..)
                        | Step::Wait(..)
                        | Step::Move(..)
                )
            })
            && [
                Act::StrafeLeft,
                Act::StrafeRight,
                Act::CameraLeft,
                Act::CameraRight,
                Act::TurnLeft,
                Act::TurnRight,
            ]
            .into_iter()
            .any(|act| held.held(act))
    }

    /// Only authored walk/chase Forward receives the run's drop policy.
    pub(crate) fn drop_policy(&self) -> Option<(&std::sync::Arc<()>, bool)> {
        (self.progress.phase == Phase::Running
            && self.acts.contains(&Act::Forward)
            && matches!(
                self.current,
                Some((
                    Step::Chase(..)
                        | Step::Walk(..)
                        | Step::WalkObject { .. }
                        | Step::WalkPlace { .. },
                    _
                ))
            ))
        .then_some((&self.progress.identity, self.allow_drops))
    }

    /// Consume a proposal's refusal once. Direct chase gets a route attempt;
    /// an unsafe routed proposal or walk stops with its actual reason.
    pub(crate) fn drop_response(
        &mut self,
        report: Option<&(std::sync::Arc<()>, std::time::Instant, &'static str)>,
    ) -> Option<DropResponse> {
        let (identity, created, reason) = report?;
        if !self.progress.phase.active()
            || !std::sync::Arc::ptr_eq(identity, &self.progress.identity)
            || self.drop_refusal_seen == Some(*created)
        {
            return None;
        }
        self.drop_refusal_seen = Some(*created);
        if matches!(self.current, Some((Step::Chase(..), _))) && !self.chase_needs_route {
            self.chase_needs_route = true;
            self.chase_route_reason = Some(reason);
            self.route = None;
            Some(DropResponse::FindRoute)
        } else {
            Some(DropResponse::Stop(reason))
        }
    }

    /// The heading a `face` step turns the player to.
    pub(crate) const fn facing(&self) -> Option<f32> {
        self.facing
    }

    pub(crate) fn guidance(&self) -> Option<f32> {
        self.guidance.or(self.facing)
    }

    /// A script holding these movement acts and this `face` heading, as its
    /// steps would, for tests of the systems that read them.
    #[cfg(test)]
    pub(crate) fn holding_for_test(mut self, acts: Vec<Act>, facing: Option<f32>) -> Self {
        self.acts = acts;
        self.facing = facing;
        self
    }

    /// Declared key-down ownership for matched authored/native orbit fixtures.
    #[cfg(test)]
    pub(crate) fn latched_for_test(mut self, keys: Vec<KeyCode>) -> Self {
        self.progress.phase = Phase::Running;
        self.latched = keys;
        self
    }

    /// Press through the same authored keyboard path as a `hold` step.
    #[cfg(test)]
    pub(crate) fn press_keys_for_test(app: &mut App, keys: &[KeyCode]) {
        app.add_message::<bevy::input::keyboard::KeyboardInput>()
            .init_resource::<AuthoredInput>();
        let mut state = bevy::ecs::system::SystemState::<Keyboard>::new(app.world_mut());
        let mut keyboard = state.get_mut(app.world_mut()).expect("script keyboard");
        for &key in keys {
            keyboard.press(key);
        }
        state.apply(app.world_mut());
    }

    /// The same script steering by `route`, as a `walk` step's, for tests
    /// of the systems that read it.
    #[cfg(test)]
    pub(crate) fn routing_for_test(mut self, route: eq_client_core::movement::Route) -> Self {
        self.route = Some(route);
        self
    }

    #[cfg(test)]
    pub(crate) fn guidance_for_test(mut self, heading: f32) -> Self {
        self.guidance = Some(heading);
        self
    }

    #[cfg(test)]
    pub(crate) fn guide_for_test(&mut self, heading: f32) {
        self.guidance = Some(heading);
    }

    #[cfg(test)]
    pub(crate) fn drop_guard_for_test(mut self, allowed: bool, walk: bool) -> Self {
        self.allow_drops = allowed;
        self.progress.phase = Phase::Running;
        let step = if walk {
            Step::Walk(1.0, Duration::from_secs(30))
        } else {
            Step::Chase(1.0, Duration::from_secs(30))
        };
        self.current = Some((step, Duration::ZERO));
        self.acts = vec![FORWARD];
        self
    }

    /// Whether cancellation must release input before yielding the window.
    fn holding(&self) -> bool {
        !self.held.is_empty()
            || !self.latched.is_empty()
            || !self.acts.is_empty()
            || self.facing.is_some()
            || self.guidance.is_some()
            || self.clicked.is_some()
            || self.world_gesture.is_some()
    }

    /// Marks the run offline (the `Script::offline` field).
    #[must_use]
    pub fn offline_preview(mut self, offline: bool) -> Self {
        self.offline = offline;
        self
    }

    /// Queues complete appended lines; an invalid batch is skipped and logged.
    fn poll(&mut self, now: Duration) {
        let Some(follow) = &mut self.follow else {
            return;
        };
        if now < follow.next_poll {
            return;
        }
        follow.next_poll = now + FOLLOW_POLL;
        let bytes = match source::read_bytes(&follow.path) {
            Ok(bytes) => bytes,
            Err(error) if error.kind() == std::io::ErrorKind::InvalidData => {
                self.progress.finish(Phase::Failed, error.to_string());
                self.follow = None;
                return;
            }
            Err(_) => return,
        };
        #[allow(clippy::naive_bytecount)]
        // Bounded 128 KiB source; no SIMD dependency for line labels.
        let first_line = bytes[..follow.offset.min(bytes.len())]
            .iter()
            .filter(|byte| **byte == b'\n')
            .count();
        let Some(fresh) = bytes.get(follow.offset..) else {
            return;
        };
        let Some(end) = fresh.iter().rposition(|byte| *byte == b'\n') else {
            if !std::mem::replace(&mut follow.idle, true) {
                info!("Script waiting for appended steps");
            }
            return;
        };
        follow.offset += end + 1;
        follow.idle = false;
        let text = String::from_utf8_lossy(&fresh[..=end]);
        let base = follow.path.parent().unwrap_or_else(|| Path::new("."));
        let parsed = if self.language.is_some() {
            // Appended actions would jump ahead of the running program's next
            // statement, so a control-flow run takes no appended lines.
            Err(AppendError::Structured(Some(1)))
        } else {
            Program::parse_append(&text, base)
        };
        match parsed {
            Ok(instructions) if self.accepted + instructions.len() <= MAX_STEPS => {
                self.accepted += instructions.len();
                self.progress.total += instructions.len();
                self.steps
                    .extend(instructions.into_iter().map(|instruction| QueuedStep {
                        step: instruction.step,
                        line: Some(first_line + instruction.line),
                    }));
                let source = String::from_utf8_lossy(&bytes[..follow.offset]);
                self.progress.source = std::sync::Arc::from(source::without_bom(&source));
            }
            Ok(_) => warn!("Ignored appended steps beyond the {MAX_STEPS}-step limit"),
            Err(AppendError::Invalid(mut error)) => {
                error.line = error.line.map(|line| first_line + line);
                warn!("Ignored appended script lines: {error}");
            }
            Err(AppendError::Structured(line)) => {
                self.progress.line = line.map(|line| first_line + line);
                let snapshot = String::from_utf8_lossy(&bytes[..follow.offset]);
                self.progress.source = std::sync::Arc::from(source::without_bom(&snapshot));
                let reason = "Follow appends accept ordinary action lines; run a complete control-flow file as a new snapshot";
                self.progress.finish(Phase::Failed, reason);
                warn!("Ignored appended script lines: {reason}");
                self.follow = None;
            }
        }
    }

    fn exhausted(&self) -> bool {
        self.steps.is_empty() && self.language.as_ref().is_none_or(language::Run::done)
    }

    /// Keep the ordinary action queue authoritative, including menu-entry retries.
    fn queue_statement(&mut self, sight: &sight::Sight, now: Duration) -> Result<(), String> {
        if self.steps.is_empty()
            && let Some(run) = &mut self.language
            && let language::Tick::Action(step) = run.tick(sight, &mut self.progress, now)?
        {
            self.steps.push_back(step);
        }
        Ok(())
    }

    fn release(&mut self, keys: &mut Keyboard, mouse: &mut ButtonInput<MouseButton>) {
        for key in self.latched.drain(..) {
            keys.release(key);
        }
        self.release_step(keys, mouse);
    }

    fn release_step(&mut self, keys: &mut Keyboard, mouse: &mut ButtonInput<MouseButton>) {
        self.world_gesture = None;
        for key in self.held.drain(..) {
            if !self.latched.contains(&key) {
                keys.release(key);
            }
        }
        self.acts.clear();
        self.facing = None;
        self.guidance = None;
        // The scene reads the real pointer again from the next frame
        // (`lease_scene`).
        self.scene = None;
        self.release_button(keys, mouse);
    }

    /// Lets go of the mouse button a click pressed, if it still holds it.
    fn release_button(&mut self, keys: &mut Keyboard, mouse: &mut ButtonInput<MouseButton>) {
        if let Some(button) = self.clicked.take() {
            // A genuine press of the same button belongs to the user now.
            if !keys.native_button(button) {
                keys.mark_pointer(button, self.pressed);
                mouse.release(button);
            }
        }
        self.pressed = None;
    }

    fn scope_refusal(&self, online: &crate::online::OnlineState) -> Option<String> {
        self.progress
            .expected_world
            .as_ref()
            .and_then(|expected| scope::refusal(expected, online))
            .or_else(|| {
                self.world_gesture
                    .as_ref()
                    .and_then(|gesture| gesture.refusal(online))
            })
    }

    /// Cancels a synthetic press before releasing it, so cancellation cannot click.
    fn cancel_press(&self, buttons: &mut Buttons, commands: &mut Commands) {
        cancel_pointer_presses(
            self.clicked.zip(self.pressed).into_iter().collect(),
            buttons,
            commands,
        );
    }

    fn stop(&mut self, keys: &mut Keyboard, mouse: &mut ButtonInput<MouseButton>, reason: &str) {
        self.release(keys, mouse);
        self.owns_input = false;
        self.allow_drops = false;
        self.steps.clear();
        self.language = None;
        self.current = None;
        self.follow = None;
        self.route = None;
        self.walk_scope = None;
        self.walk_generation = None;
        self.walk_waiting = None;
        self.walk_camera_pause = None;
        self.place = None;
        self.place_lookup = None;
        self.glide = None;
        self.scrolling = None;
        self.notch = None;
        self.awaited = None;
        self.chase_actor = None;
        self.chase_needs_route = false;
        self.chase_edges = chase_route::Edges::Grounded;
        self.chase_route_reason = None;
        self.drop_refusal_seen = None;
        self.approached = None;
        self.progress.finish(Phase::Failed, reason);
        info!("Script stopped: {reason}");
    }

    /// Retains the outcome after releasing the active executor resource.
    fn retire(&self, commands: &mut Commands) {
        commands.insert_resource(self.progress.clone());
        commands.remove_resource::<Self>();
    }

    /// Resumes without charging an explicit boundary pause against the run limit.
    fn resume(&mut self, now: Duration, mode: RunMode) {
        if let RunMode::Paused(since) = self.mode {
            if let Some(started) = &mut self.started {
                *started += now.saturating_sub(since);
            }
            self.progress.event("Resumed");
            info!("Script resumed");
        }
        self.mode = mode;
        self.progress.phase = Phase::Running;
    }

    /// Pause before the next statement when a breakpoint, Run to cursor,
    /// Step out or Step over asks for it. Linear and structured runs share
    /// this check: the next statement is the queued action's line, or the
    /// program's. Every caller has released input.
    fn breakpoint(&mut self, now: Duration) -> bool {
        // A menu entry that waits for its menu has already passed the check.
        if self.menu_opening.is_some() {
            return false;
        }
        let edge = self.language.as_mut().and_then(language::Run::take_edge);
        let next = match self.steps.front() {
            Some(step) => step.line,
            None => self.language.as_ref().and_then(language::Run::next_line),
        };
        let skip = self.debug.skip.take();
        let depth = self.language.as_ref().map_or(0, language::Run::depth);
        let left = self.debug.out.as_ref().is_some_and(|out| match out {
            Out::Block(range, at) => {
                depth < *at
                    || (depth == *at
                        && self
                            .language
                            .as_ref()
                            .is_some_and(|run| !range.contains(&run.position())))
            }
            Out::Call(at) => depth < *at,
        });
        // Step over waits for its call to start, then for it to return.
        if let Some(over) = &mut self.debug.over
            && depth > over.depth
        {
            over.entered = true;
        }
        let over = self
            .debug
            .over
            .is_some_and(|over| over.entered && depth <= over.depth);
        let left_reason = match self.debug.out {
            Some(Out::Call(_)) => "Stepped out of call",
            _ => "Stepped out of block",
        };
        let (line, reason) =
            if let Some(line) = edge.filter(|line| self.progress.breakpoints.contains(line)) {
                (line, "Paused at breakpoint")
            } else if let Some(line) = next.filter(|_| left) {
                (line, left_reason)
            } else if let Some(line) = next.filter(|_| over) {
                (line, "Stepped over call")
            } else if let Some(line) = [edge, next]
                .into_iter()
                .flatten()
                .find(|line| skip != Some(*line) && self.debug.run_to == Some(*line))
            {
                // An else or def line is reached by its edge; any other line
                // as the next statement. The line paused at is left first.
                self.debug.run_to = None;
                (line, "Paused at cursor")
            } else if let Some(line) =
                next.filter(|line| skip != Some(*line) && self.progress.breakpoints.contains(line))
            {
                (line, "Paused at breakpoint")
            } else {
                return false;
            };
        // Any pause ends a Step out or over that was under way.
        self.debug.out = None;
        self.debug.over = None;
        self.debug.skip = Some(line);
        self.mode = RunMode::Paused(now);
        self.progress.phase = Phase::Paused;
        self.paused_line(line);
        self.progress.event(format!("{reason}, line {line}"));
        true
    }

    /// Mark the paused line. The innermost call shows it too, so the call
    /// stack and the source marker agree, also on a def line.
    fn paused_line(&mut self, line: usize) {
        self.progress.line = Some(line);
        if let Some((_, at)) = self
            .progress
            .flow
            .as_mut()
            .and_then(|flow| flow.calls.last_mut())
        {
            *at = line;
        }
    }

    /// Inside a call, run until it returns to its caller. Otherwise run until
    /// the innermost block around the next statement is left; with no block
    /// around it, run on to the end or the next breakpoint.
    fn step_out(&mut self, now: Duration) {
        self.debug.out = self.language.as_ref().and_then(|run| match run.depth() {
            0 => run.innermost_block().map(|range| Out::Block(range, 0)),
            depth => Some(Out::Call(depth)),
        });
        self.resume(now, RunMode::Continuous);
    }

    /// Run one statement; a call runs to its return, pausing at the next
    /// statement after it unless a breakpoint inside comes first.
    fn step_over(&mut self, now: Duration) {
        let depth = self
            .language
            .as_ref()
            .filter(|run| self.steps.is_empty() && run.calls_next())
            .map(language::Run::depth);
        match depth {
            Some(depth) => {
                self.debug.over = Some(Over {
                    depth,
                    entered: false,
                });
                self.resume(now, RunMode::Continuous);
            }
            None => self.resume(now, RunMode::OneStep),
        }
    }

    /// Returns whether another action may start, after transient step cleanup.
    fn advance(&mut self, now: Duration) -> bool {
        match self.mode {
            RunMode::Continuous => true,
            RunMode::OneStep => {
                self.mode = RunMode::PauseRequested;
                true
            }
            // With nothing left to run, the run finishes instead of pausing.
            RunMode::PauseRequested
                if self.steps.is_empty()
                    && self.language.as_ref().is_none_or(language::Run::done) =>
            {
                self.mode = RunMode::Continuous;
                true
            }
            // A call's implicit return is no statement: pause after it, at
            // the caller's next one.
            RunMode::PauseRequested
                if self.steps.is_empty()
                    && self
                        .language
                        .as_ref()
                        .is_some_and(|run| run.next_line().is_none()) =>
            {
                true
            }
            RunMode::PauseRequested => {
                self.mode = RunMode::Paused(now);
                self.progress.phase = Phase::Paused;
                // The paused view marks the statement that runs next. An
                // else or def entered on the way is passed already.
                let next = match self.steps.front() {
                    Some(step) => step.line,
                    None => self.language.as_mut().and_then(|run| {
                        run.take_edge();
                        run.next_line()
                    }),
                };
                if let Some(line) = next {
                    self.paused_line(line);
                }
                // As after a breakpoint, the line paused at runs on resume.
                self.debug.skip = next;
                self.progress.event("Paused between actions");
                false
            }
            RunMode::Paused(_) => false,
        }
    }
}

/// Copies observable progress without requiring the editor to inspect executor internals.
#[allow(clippy::needless_pass_by_value)]
pub(super) fn observe(script: Option<Res<Script>>, mut status: ResMut<RunStatus>) {
    if let Some(script) = script {
        // Follow mode can extend the source without replacing this execution.
        if !std::sync::Arc::ptr_eq(&status.identity, &script.progress.identity)
            || !std::sync::Arc::ptr_eq(&status.source, &script.progress.source)
            || status.revision != script.progress.revision
        {
            *status = script.progress.clone();
        } else {
            status.phase = script.progress.phase;
            status.elapsed = script.progress.elapsed;
            status.total = script.progress.total;
            // Dots changed from the editor while paused show at once.
            if !std::sync::Arc::ptr_eq(&status.breakpoints, &script.progress.breakpoints) {
                status.breakpoints = script.progress.breakpoints.clone();
            }
        }
    }
}

type Buttons<'w, 's> = Query<
    'w,
    's,
    (
        Entity,
        &'static mut Interaction,
        &'static InheritedVisibility,
        Option<&'static super::inventory::SlotButton>,
        Has<super::spellbook::ScribeCursor>,
        (
            Has<super::inventory::StoreCursor>,
            Option<&'static super::inventory::destruction::Action>,
            Has<super::inventory::ground_drop::DropButton>,
        ),
        (
            Option<&'static super::spellbook::BookEntry>,
            Option<&'static super::spellbook::BookPlace>,
            (
                Option<&'static super::spellbook::TurnsPages>,
                Option<&'static super::book_delete::Action>,
            ),
            Option<&'static super::hud::SpellGem>,
            Option<&'static super::hud::hotbar::Slot>,
        ),
        Option<&'static super::spellbook::GemChoice>,
        Option<&'static super::trade::Action>,
        Option<&'static super::inventory::colors::Action>,
        (
            Has<super::give::GiveButton>,
            Option<&'static super::character_select::Action>,
            Option<&'static super::chat::TabButton>,
        ),
        (
            Option<&'static super::coins::CoinBox>,
            Option<&'static super::inventory::SplitAction>,
            Option<&'static super::skinned::scrollbar::ScrollArrow>,
            Has<super::skinned::AmountBox>,
        ),
        (
            Option<&'static super::windows::SelectorButton>,
            Option<&'static super::skinned::SkinTab>,
            Option<&'static super::abilities::AbilityButton>,
            Has<super::skinned::AttackButton>,
            Option<&'static super::skinned::SlashButton>,
            Option<&'static super::options::OptionCheckbox>,
            Has<super::group::JoinButton>,
            Option<&'static super::options::FilterButton>,
        ),
        (
            Option<&'static super::skinned::SkinSlider>,
            Option<&'static super::skinned::DropDown>,
            Option<&'static super::skinned::DropDownChoice>,
            (
                (
                    Option<&'static super::training::SkillRow>,
                    Has<super::training::TrainButton>,
                    Option<&'static super::skinned::Closes>,
                    Option<&'static super::confirm::AnswerButton>,
                    Option<&'static super::skinned::TitleBox>,
                ),
                Option<&'static super::reading::PageButton>,
                Option<&'static super::tradeskills::CombineButton>,
                (Option<&'static super::map::MapButton>, super::map::MapParts),
                (
                    Option<&'static super::raid::RaidRow>,
                    Option<&'static super::raid::RaidAction>,
                    Option<&'static super::skinned::Shows>,
                    Option<&'static super::skinned::SkinId>,
                    (
                        Option<&'static super::tracking::TrackRow>,
                        Has<super::tracking::TrackButton>,
                        Option<&'static super::abilities::picker::PickRow>,
                    ),
                    Option<&'static super::report_windows::ReportBox>,
                ),
            ),
        ),
    ),
>;

/// Where the pointer is over each slider, which a scripted press sets.
type Pointers<'w, 's> = Query<'w, 's, &'static mut bevy::ui::RelativeCursorPosition>;

/// Every UI node's display and parent: a closed window is only left out of
/// the layout, so its buttons keep their visibility.
type Layout<'w, 's> = Query<
    'w,
    's,
    (
        &'static Node,
        Option<&'static ChildOf>,
        Option<&'static bevy::ui::ComputedStackIndex>,
    ),
>;

/// What a step drives besides the world: chat, window moves, the front end,
/// sounds and the EQ menu's state.
type Services<'w> = (
    ResMut<'w, super::chat::ChatState>,
    ResMut<'w, super::windows::Moves>,
    ResMut<'w, super::login::FrontEnd>,
    ResMut<'w, super::sounds::Sounds>,
    Res<'w, super::windows::menu::Menu>,
    ResMut<'w, super::windows::Shown>,
    ResMut<'w, super::items::ItemState>,
);

type Observed<'w> = (
    Res<'w, super::hud::HudState>,
    Res<'w, crate::outbox::Outbox>,
    ResMut<'w, super::trade::TradeState>,
    Res<'w, super::combat::CombatState>,
    Res<'w, super::motion::Controls>,
    Option<Res<'w, crate::loading::Loading>>,
    Option<Res<'w, super::doors::Hinges>>,
    Option<Res<'w, super::zone_navmesh::ZoneNavMesh>>,
    Option<Res<'w, crate::spellbook::SpellNames>>,
    Option<Res<'w, crate::options::OptionsState>>,
    Option<Res<'w, crate::confirm::Asked>>,
    Option<Res<'w, crate::breath::State>>,
    Option<Res<'w, crate::projectiles::Flights>>,
    Option<Res<'w, crate::socials::State>>,
    Option<Res<'w, crate::options::MovementSync>>,
    (
        Option<Res<'w, crate::abilities::Choices>>,
        Option<Res<'w, crate::abilities::picker::Picker>>,
        Option<Res<'w, crate::keys::Typing>>,
        Option<Res<'w, crate::report_windows::ReportWindows>>,
    ),
);

type Input<'w, 's> = (Keyboard<'w, 's>, ResMut<'w, ButtonInput<MouseButton>>);

type DriverContext<'w, 's> = (
    Query<'w, 's, &'static Window, With<PrimaryWindow>>,
    Option<Res<'w, super::ViewerSettings>>,
    Option<ResMut<'w, RunControl>>,
    Query<'w, 's, Has<super::camera::FreeCamera>, With<super::OrbitCamera>>,
);

/// The keyboard as a script presses it: each press and release sets the
/// key's state and sends the typed key the window would, so what reads
/// typed keys (the chat line, the login boxes) takes a scripted key as it
/// takes a real one.
#[derive(bevy::ecs::system::SystemParam)]
pub(super) struct Keyboard<'w, 's> {
    state: ResMut<'w, ButtonInput<KeyCode>>,
    typed: MessageWriter<'w, bevy::input::keyboard::KeyboardInput>,
    window: Query<'w, 's, Entity, With<PrimaryWindow>>,
    background: Option<ResMut<'w, input::BackgroundInput>>,
    authored: Option<ResMut<'w, AuthoredInput>>,
}

impl Keyboard<'_, '_> {
    fn press(&mut self, key: KeyCode) {
        if !self.state.pressed(key) {
            self.send(key, bevy::input::ButtonState::Pressed);
        }
        self.state.press(key);
    }

    fn release(&mut self, key: KeyCode) {
        if self
            .background
            .as_ref()
            .is_some_and(|state| state.keys.contains(&key))
        {
            return;
        }
        if self.state.pressed(key) {
            self.send(key, bevy::input::ButtonState::Released);
        }
        self.state.release(key);
    }

    fn send(&mut self, key_code: KeyCode, state: bevy::input::ButtonState) {
        let shift = self
            .state
            .any_pressed([KeyCode::ShiftLeft, KeyCode::ShiftRight]);
        let chorded = self.state.any_pressed([
            KeyCode::ControlLeft,
            KeyCode::ControlRight,
            KeyCode::AltLeft,
            KeyCode::AltRight,
        ]);
        let (logical_key, text) = parse::typed(key_code, shift, chorded);
        let id = self.typed.write(bevy::input::keyboard::KeyboardInput {
            key_code,
            logical_key,
            state,
            // A release types nothing.
            text: text.filter(|_| state.is_pressed()).map(Into::into),
            repeat: false,
            window: self.window.single().unwrap_or(Entity::PLACEHOLDER),
        });
        if let Some(background) = &mut self.background {
            background.authored(id);
        }
        if let Some(authored) = &mut self.authored {
            authored.typed.insert(id);
            authored.sent.insert(key_code);
            if state.is_pressed() {
                authored.keys.insert(key_code);
            }
        }
    }

    fn mark_pointer(&mut self, button: MouseButton, target: Option<Entity>) {
        if let Some(authored) = &mut self.authored {
            authored.buttons.insert(button);
            authored.left_button |= button == MouseButton::Left;
            authored
                .pointer_targets
                .extend(target.map(|target| (button, target)));
        }
    }

    fn native_button(&self, button: MouseButton) -> bool {
        self.background
            .as_ref()
            .is_some_and(|state| state.buttons.contains(&button))
    }

    /// A backend focus-loss reset must not retrigger held actions or type text.
    fn restore(&mut self, held: &[KeyCode]) {
        for &key in held {
            if !self.state.pressed(key) {
                self.state.press(key);
                self.state.clear_just_pressed(key);
                self.state.clear_just_released(key);
            }
        }
    }
}

/// A new world observation can arrive between `PreUpdate` injection and `Update`'s
/// input handlers. Withdraw synthetic edges and typed presses before those
/// handlers can reinterpret them in a different admission/zone.
#[allow(clippy::needless_pass_by_value)]
pub(super) fn guard_scope(
    mut commands: Commands,
    script: Option<ResMut<Script>>,
    online: Res<crate::online::OnlineState>,
    (mut keys, mut mouse): Input,
    mut buttons: Buttons,
) {
    let Some(mut script) = script else { return };
    let Some(reason) = script.scope_refusal(&online) else {
        return;
    };
    let pointer_presses = script
        .clicked
        .zip(script.pressed)
        .into_iter()
        .chain(
            keys.authored
                .as_ref()
                .into_iter()
                .flat_map(|authored| authored.pointer_targets.iter().copied()),
        )
        .collect();
    cancel_pointer_presses(pointer_presses, &mut buttons, &mut commands);
    script.progress.scope_refused = true;
    script.stop(&mut keys, &mut mouse, &reason);
    if let Some(authored) = &keys.authored {
        for key in &authored.keys {
            keys.state.clear_just_pressed(*key);
            keys.state.clear_just_released(*key);
        }
        for button in &authored.buttons {
            if !keys.native_button(*button) {
                mouse.reset(*button);
            }
        }
        let typed = authored.typed.clone();
        commands.queue(move |world: &mut World| {
            let mut messages =
                world.resource_mut::<Messages<bevy::input::keyboard::KeyboardInput>>();
            let mut cursor = messages.get_cursor();
            for (message, id) in cursor.read_mut_with_id(&mut messages) {
                if typed.contains(&id) {
                    message.state = bevy::input::ButtonState::Released;
                    message.text = None;
                }
            }
        });
    }
    script.retire(&mut commands);
}

/// The click rules can also contain unrelated native input from `PreUpdate`.
/// Withdraw only each authored button/target, including a release this frame
/// whose active `Script::pressed` slot has already been cleared.
fn cancel_pointer_presses(
    presses: Vec<(MouseButton, Entity)>,
    buttons: &mut Buttons,
    commands: &mut Commands,
) {
    if presses.is_empty() {
        return;
    }
    for (_, target) in &presses {
        if let Ok((_, mut interaction, ..)) = buttons.get_mut(*target) {
            *interaction = Interaction::None;
        }
    }
    commands.queue(move |world: &mut World| {
        for (button, target) in presses {
            if let Ok(mut entity) = world.get_entity_mut(target) {
                entity.remove::<crate::tooltip::ScriptPressed>();
            }
            if button == MouseButton::Left {
                if let Some(mut button) = world.get_resource_mut::<crate::clicks::LeftButton>() {
                    button.claim(target);
                }
                if let Some(mut presses) =
                    world.get_resource_mut::<crate::hud::hotbar::carry::Presses>()
                {
                    presses.cancel_target(target);
                }
            } else if button == MouseButton::Right {
                if let Some(mut trade) = world.get_resource_mut::<crate::trade::TradeState>() {
                    trade.cancel_loot_press(target);
                }
                if let Some(mut press) = world.get_resource_mut::<crate::hud::GemPress>() {
                    press.cancel_target(target);
                }
                if let Some(mut press) = world.get_resource_mut::<crate::buffs::BuffPress>() {
                    press.cancel_target(target);
                }
            }
        }
    });
}

/// Runs after Bevy's keyboard and UI focus updates so injected input is seen this frame.
#[allow(
    clippy::needless_pass_by_value,
    clippy::too_many_arguments,
    clippy::too_many_lines
)]
pub(super) fn drive(
    mut commands: Commands,
    time: Res<Time<Real>>,
    script: Option<ResMut<Script>>,
    input: Input,
    mut online: ResMut<super::online::OnlineState>,
    (mut chat, mut moves, mut front, mut sounds, menu, mut shown, mut item): Services,
    mut observed: Observed,
    players: Query<&Transform, With<super::Player>>,
    bodies: Query<&super::PlayerBody, With<super::Player>>,
    collision: Option<Res<super::Collision>>,
    mut cameras: Query<&mut super::OrbitCamera>,
    (mut buttons, layout, mut pointers, needs, mut aim, mut scene): (
        Buttons,
        Layout,
        Pointers,
        Query<&crate::outbox::Needs>,
        pointer::Aim,
        Option<ResMut<crate::target::ScenePointer>>,
    ),
    (windows, settings, mut control, detached_camera): DriverContext,
    mut focus: MessageReader<bevy::window::WindowFocused>,
    mut reported_focus: Local<Option<(Entity, bool)>>,
    mut exit: MessageWriter<AppExit>,
) {
    // Observe focus even between runs. A script started from the workbench
    // must not wait for another focus event from an already focused window.
    for event in focus.read().filter(|event| windows.contains(event.window)) {
        *reported_focus = Some((event.window, event.focused));
    }
    let (mut keys, mut mouse) = input;
    if let Some(authored) = &mut keys.authored {
        **authored = AuthoredInput::default();
    }
    let Some(mut script) = script else {
        return;
    };
    let client = settings.map_or_else(Default::default, |settings| settings.0.installed_client);
    // Plain borrows of the fields, so a walk can hold its route and note
    // where it heads at once.
    let script = &mut *script;
    if let Some(gesture) = &mut script.world_gesture {
        gesture.clear_frame();
    }
    script.stepped_social = false;
    let now = time.elapsed();
    match script.drop_response(observed.4.script_drop_refused.as_ref()) {
        Some(DropResponse::FindRoute) => script.release_step(&mut keys, &mut mouse),
        Some(DropResponse::Stop(reason)) => {
            script.stop(&mut keys, &mut mouse, reason);
            return;
        }
        None => (),
    }
    if !script.progress.phase.active() {
        script.release(&mut keys, &mut mouse);
        script.retire(&mut commands);
        return;
    }
    if online.enabled && online.world().connected() {
        script.session = RunSession::Admitted;
    }
    if script.session == RunSession::Admitted && online.world().ended() {
        script.cancel_press(&mut buttons, &mut commands);
        script.stop(&mut keys, &mut mouse, "Session ended");
        script.retire(&mut commands);
        return;
    }
    // Dots set or cleared in the editor while paused apply from the next check.
    if let Some(lines) = control
        .as_mut()
        .and_then(|control| control.take_breakpoints())
    {
        script.progress.breakpoints = std::sync::Arc::new(lines);
    }
    if let Some(request) = control
        .as_mut()
        .and_then(|control| control.take_for(script.status().run()))
    {
        match request {
            Request::Stop => {
                script.cancel_press(&mut buttons, &mut commands);
                script.stop(&mut keys, &mut mouse, "Stopped by user");
                script.progress.phase = Phase::Stopped;
                script.retire(&mut commands);
                return;
            }
            Request::Pause => {
                if !matches!(script.mode, RunMode::Paused(_) | RunMode::PauseRequested) {
                    script.mode = RunMode::PauseRequested;
                    script.progress.phase = Phase::Pausing;
                    info!("Script pause requested");
                }
            }
            Request::Resume => script.resume(now, RunMode::Continuous),
            Request::Step if matches!(script.mode, RunMode::Paused(_)) => {
                script.step_over(now);
            }
            Request::StepInto if matches!(script.mode, RunMode::Paused(_)) => {
                script.resume(now, RunMode::OneStep);
            }
            Request::StepOut if matches!(script.mode, RunMode::Paused(_)) => {
                script.step_out(now);
            }
            Request::RunTo(line) if matches!(script.mode, RunMode::Paused(_)) => {
                script.debug.run_to = Some(line);
                script.resume(now, RunMode::Continuous);
            }
            Request::Step | Request::StepInto | Request::StepOut | Request::RunTo(_) => (),
        }
    }
    // Check the same world used by this dispatch, before restoring any held
    // input, releasing a click to its handler, or advancing a wait/loop. A
    // condition in script source cannot bind the action in a later frame.
    if let Some(reason) = script.scope_refusal(&online) {
        script.cancel_press(&mut buttons, &mut commands);
        script.progress.scope_refused = true;
        script.stop(&mut keys, &mut mouse, &reason);
        script.retire(&mut commands);
        return;
    }
    // The session's chat pace held a line sent since this run last chatted:
    // that step failed, as a refused send does (6.523). The pace is the
    // character's, so the line may be one typed meanwhile; the run's next
    // chat would meet the same wait.
    if let Some((_, reason)) = chat
        .paced
        .take_if(|(at, _)| script.chatted.is_some_and(|(chatted, _)| *at >= chatted))
    {
        script
            .progress
            .at_line(script.chatted.and_then(|(_, line)| line));
        script.stop(&mut keys, &mut mouse, &reason);
        script.retire(&mut commands);
        return;
    }
    if matches!(script.mode, RunMode::Paused(_)) {
        script.owns_input = false;
        script.last_frame = Some(now);
        return;
    }
    if let Some(last) = script.last_frame.replace(now)
        && now.saturating_sub(last) >= SLOW_FRAME
    {
        let ms = now.saturating_sub(last).as_secs_f32() * 1000.0;
        let walking = script.route.is_some();
        let searching = script
            .route
            .as_ref()
            .is_some_and(eq_client_core::movement::Route::is_searching);
        // The frame just ended was this one since the walk's search began;
        // with `searching` false, it was the frame that took the result.
        let search_frame = script.search_frames.map(|frames| frames.count);
        info!(ms, walking, searching, ?search_frame, "Script slow frame");
    }
    if script.started.is_none() {
        script.relocation_seen = online
            .world()
            .last_same_zone_relocation()
            .map(|(revision, relocation)| (relocation.session_id, revision));
    }
    let started = *script.started.get_or_insert(now);
    script.progress.elapsed = now.saturating_sub(started);
    if script
        .length
        .runtime()
        .is_some_and(|runtime| now.saturating_sub(started) > runtime)
    {
        script.cancel_press(&mut buttons, &mut commands);
        script.stop(&mut keys, &mut mouse, "maximum runtime reached");
        script.retire(&mut commands);
        return;
    }
    // A finished run only releases its own input. A native button may remain held.
    if script.current.is_none() && script.follow.is_none() && script.exhausted() {
        script.progress.complete_step();
        script.release(&mut keys, &mut mouse);
        script.progress.finish(Phase::Completed, "Script finished");
        script.retire(&mut commands);
        info!("Script finished");
        return;
    }
    let window = windows.single().ok();
    if script.input_mode == InputMode::Background {
        // Watching the window does not take input ownership. Only genuine
        // keyboard, button or wheel activity yields the background runner.
        // Destination walks share native input and use the post-text movement
        // override instead; unrelated script steps keep exclusive ownership.
        let native = !script.walking() && keys.background.as_ref().is_none_or(|state| state.busy());
        script.owns_input = !native;
        if !script.owns_input {
            if script.holding() {
                script.cancel_press(&mut buttons, &mut commands);
                script.stop(
                    &mut keys,
                    &mut mouse,
                    "native input reclaimed the background window",
                );
                script.retire(&mut commands);
            } else {
                script.paused = true;
                script.progress.phase = Phase::WaitingForInput;
            }
            return;
        }
        keys.restore(&script.held);
        keys.restore(&script.latched);
    }
    if script.current.is_none() {
        script.progress.complete_step();
        if script.follow.is_some() && script.mode == RunMode::PauseRequested {
            script.advance(now);
            script.release(&mut keys, &mut mouse);
            return;
        }
    }
    script.progress.phase = if script.mode == RunMode::PauseRequested {
        Phase::Pausing
    } else {
        Phase::Running
    };
    if script.current.is_none() && script.exhausted() {
        script.poll(now);
        if !script.progress.phase.active() {
            script.release(&mut keys, &mut mouse);
            script.retire(&mut commands);
            return;
        }
        if script.steps.is_empty() {
            script.progress.phase = Phase::Following;
            return;
        }
    }
    if !may_run(
        script.unattended(),
        reported_focus
            .filter(|(window, _)| windows.contains(*window))
            .map(|(_, focused)| focused),
        window.is_some_and(|window| window.focused),
    ) {
        if script.holding() {
            script.cancel_press(&mut buttons, &mut commands);
            script.stop(
                &mut keys,
                &mut mouse,
                "window lost focus while holding input",
            );
        } else {
            if !script.paused {
                info!("Script paused until the client window is focused");
            }
            script.paused = true;
            script.progress.phase = Phase::WaitingForFocus;
        }
        return;
    }
    if std::mem::take(&mut script.paused) {
        // Regaining focus or input does not cancel a requested boundary pause.
        info!("Script input available again");
    }
    // The focus system clears a hover no pointer is over; a hovered control
    // stays hovered.
    if let Some(entity) = script.hovering
        && let Ok((_, mut interaction, ..)) = buttons.get_mut(entity)
    {
        interaction.set_if_neq(Interaction::Hovered);
    }
    // A click on a thing in the scene runs frame by frame through the
    // scene's own pick, until it is done.
    if script.scene.is_some()
        && let Some((step, began)) = script.current.clone()
    {
        let Some(scene) = scene.as_deref_mut() else {
            script.stop(&mut keys, &mut mouse, "the scene is not drawn");
            return;
        };
        // The thing must still be the one reported, every frame up to the
        // last release: an id reused mid-click is refused, not clicked.
        let named = match &step {
            Step::Click(target) | Step::RightClick(target) | Step::ClickWith { target, .. } => {
                scene_thing(*target, online.world())
            }
            _ => None,
        };
        if let Some(Err(reason)) = named {
            script.stop(&mut keys, &mut mouse, reason);
            return;
        }
        match scene_frame(
            script,
            (&step, began, now),
            (&mut keys, &mut mouse),
            (&mut aim, &mut commands),
            scene,
        ) {
            Ok(true) => script.current = None,
            Ok(false) => {}
            Err(reason) => script.stop(&mut keys, &mut mouse, &reason),
        }
        return;
    }
    // One-frame presses and clicks are released on the frame after they were pressed.
    if matches!(
        script.current,
        Some((
            Step::Press(_)
                | Step::Select(_)
                | Step::Click(_)
                | Step::RightClick(_)
                | Step::ClickWith { .. },
            _
        ))
    ) && (!script.held.is_empty() || script.clicked.is_some())
    {
        // Bevy marks the control under the pointer hovered as the button is
        // let go, and the hold rule clicks a control only then.
        if let Some(entity) = script.pressed
            && let Ok((_, mut interaction, ..)) = buttons.get_mut(entity)
        {
            interaction.set_if_neq(Interaction::Hovered);
        }
        if matches!(
            script.current,
            Some((Step::Click(ClickTarget::Button("selector", "EQButton")), _))
        ) && let Some(MenuOpening::Clicking(target)) = script.menu_opening
        {
            // The click's pointer wait and glide have their own bounds.
            // The response budget starts only now, before this frame's
            // ordinary click/menu handlers observe the release.
            script.menu_opening = Some(MenuOpening::Released { target, since: now });
        }
        let menu_entry = script
            .current
            .as_ref()
            .is_some_and(|(step, _)| entry_target(step).is_some());
        if matches!(script.current, Some((Step::ClickWith { .. }, _))) && !menu_entry {
            // A person lets go of the button before the modifiers: the
            // control a release clicks reads them still held, and they go
            // up the frame after, as a one-frame press does.
            script.release_button(&mut keys, &mut mouse);
            script.current = Some((Step::Press(script.held.clone()), now));
            return;
        }
        script.release_step(&mut keys, &mut mouse);
        script.current = None;
        if menu_entry {
            // The entry's release reaches its handler later this frame.
            // Dispatching another entry now would see the old open menu.
            return;
        }
    }
    if let Some((step, since)) = script.current.clone() {
        let elapsed = now.saturating_sub(since);
        // Scribing and combining start server operations that may consume items.
        // The worker's preceding local moves must be submitted first;
        // successive slot/store/split clicks use the world's local projection.
        if matches!(
            step,
            Step::Click(ClickTarget::Scribe | ClickTarget::Combine(_))
        ) && online.world().inventory_moves_pending()
            && script.clicked.is_none()
        {
            if elapsed > MAX_WAIT {
                script.stop(&mut keys, &mut mouse, "queued item move did not finish");
            }
            return;
        }
        let done = match &step {
            Step::Wait(duration) => elapsed >= *duration,
            Step::WithDrops(allowed) => {
                script.allow_drops = *allowed;
                true
            }
            Step::WorldLook { delta, duration } => {
                let Some(gesture) = &mut script.world_gesture else {
                    script.stop(&mut keys, &mut mouse, "world look lost its input ownership");
                    return;
                };
                if let Ok(camera) = cameras.single() {
                    debug!(
                        elapsed_ms = elapsed.as_millis(),
                        attached_camera_mode = camera.view_name(),
                        camera_pitch = camera.view_pitch(),
                        camera_yaw = camera.yaw,
                        "Script held world look trace"
                    );
                }
                gesture.sample(*delta, *duration, elapsed)
            }
            Step::DeleteCharacter { .. } => {
                let result = script
                    .deleting
                    .as_ref()
                    .ok_or_else(|| "Character deletion lost its request identity".to_owned())
                    .and_then(|request| online.deletion.observed(request));
                let result = result.and_then(|done| {
                    if !done && elapsed > MAX_ONLINE_WAIT { Err("Character deletion observation timed out; outcome is unconfirmed. Reconnect to inspect the list.".into()) }
                    else { Ok(done) }
                });
                match result {
                    Ok(false) => false,
                    Ok(true) => {
                        info!(character_deletion = %online.deletion.report(), "Character deletion observation");
                        true
                    }
                    Err(reason) => {
                        info!(character_deletion = %online.deletion.report(), "Character deletion observation");
                        script.stop(&mut keys, &mut mouse, &reason);
                        return;
                    }
                }
            }
            Step::Create(character) | Step::CreateRefused(character) => {
                let refusal_expected = matches!(step, Step::CreateRefused(_));
                match answered(
                    online.world(),
                    script.created_before,
                    &character.name,
                    refusal_expected,
                ) {
                    Ok(done) => done,
                    Err(reason) => {
                        script.stop(&mut keys, &mut mouse, &reason);
                        return;
                    }
                }
            }
            Step::WaitRelocation(limit) => {
                let world = online.world();
                let fresh = world
                    .last_same_zone_relocation()
                    .filter(|(revision, relocation)| {
                        world.in_world()
                            && Some((relocation.session_id, *revision)) != script.relocation_seen
                    });
                if let Some((revision, relocation)) = fresh {
                    script.relocation_seen = Some((relocation.session_id, revision));
                    info!(revision, position = ?relocation.position, "Script received same-zone relocation");
                    true
                } else if elapsed >= *limit {
                    script.stop(&mut keys, &mut mouse, "No same-zone relocation received");
                    return;
                } else {
                    false
                }
            }
            Step::WaitDead(limit) => {
                match fallen(online.world(), script.awaited, elapsed, *limit) {
                    Ok(done) => done,
                    Err(reason) => {
                        script.stop(&mut keys, &mut mouse, reason);
                        return;
                    }
                }
            }
            Step::Approach(range, duration) => {
                let distance = guide_target(script, &online, &players);
                distance.is_none_or(|distance| distance <= *range) || elapsed >= *duration
            }
            Step::Chase(range, limit) => match chase(
                online.world(),
                script.awaited,
                &mut script.chase_seen,
                elapsed,
                *limit,
            ) {
                Ok(Chase::Caught) => true,
                Ok(Chase::OutOfTime) => {
                    info!("Script chase ended without a kill");
                    true
                }
                Ok(Chase::Aim(aim)) => {
                    let body = bodies.single().ok().copied();
                    let ground = collision
                        .as_ref()
                        .and_then(|collision| collision.0.as_ref());
                    let (Some(body), Some(ground)) = (body, ground) else {
                        script.stop(
                            &mut keys,
                            &mut mouse,
                            "chase needs current collision and body",
                        );
                        return;
                    };
                    let toward = match chase_route::aim(
                        script,
                        &online,
                        client,
                        body,
                        ground,
                        observed.7.as_deref(),
                        observed.4.airborne.as_ref(),
                        aim,
                        *range,
                        now,
                    ) {
                        Ok(toward) => toward,
                        Err(reason) => {
                            script.stop(&mut keys, &mut mouse, &reason);
                            return;
                        }
                    };
                    let running = toward
                        .is_some_and(|toward| runs(guide_toward(script, toward, &players), 0.0));
                    if running && script.acts.is_empty() {
                        script.acts = vec![Act::Forward];
                    } else if !running && script.holding() {
                        let guidance = script.guidance;
                        script.release_step(&mut keys, &mut mouse);
                        script.guidance = guidance;
                    }
                    false
                }
                Err(reason) => {
                    script.stop(&mut keys, &mut mouse, reason);
                    return;
                }
            },
            Step::ApproachObject {
                range, duration, ..
            } => {
                let Some(distance) = guide_object(script, &online, &players) else {
                    script.stop(&mut keys, &mut mouse, "approach object lost its object");
                    return;
                };
                if distance > *range && elapsed >= *duration {
                    // A later step such as `press f` would act on nothing.
                    script.stop(&mut keys, &mut mouse, "approach object ran out of time");
                    return;
                }
                distance <= *range
            }
            Step::Walk(_, duration)
            | Step::WalkObject { duration, .. }
            | Step::WalkPlace { duration, .. } => {
                use eq_client_core::movement::RouteStep;
                // An object walk ends only within its range; a plain walk also
                // ends at the end of a partial route or out of time.
                let object_range = match &step {
                    Step::WalkObject { range, .. } => Some(*range),
                    _ => None,
                };
                let place_range = match &step {
                    Step::WalkPlace { range, .. } => Some(*range),
                    _ => None,
                };
                // Validate admission even while detached. Geometry may wait,
                // but the detached interval is not route steering time.
                let ready = match walking::scene_ready(script, &online) {
                    Ok(ready) => ready,
                    Err(reason) => {
                        script.stop(&mut keys, &mut mouse, &reason);
                        return;
                    }
                };
                if detached_camera.iter().any(|free| free) {
                    script.walk_camera_pause.get_or_insert(now);
                    script.release_step(&mut keys, &mut mouse);
                    if let Some(route) = &mut script.route {
                        route.pause_steering(now);
                    }
                    return;
                }
                let paused = script
                    .walk_camera_pause
                    .take()
                    .map(|since| now.saturating_sub(since));
                if let Some(paused) = paused {
                    if let Some((_, since)) = &mut script.current {
                        *since += paused;
                    }
                    // Rebuild even when the render clock did not advance: the
                    // server may have moved the player during the detachment.
                    script.route = None;
                    script.following = None;
                    script.search_frames = None;
                    script.door_wait = None;
                }
                let elapsed = elapsed.saturating_sub(paused.unwrap_or(Duration::ZERO));
                if !ready {
                    script.release_step(&mut keys, &mut mouse);
                    if elapsed >= *duration {
                        script.stop(
                            &mut keys,
                            &mut mouse,
                            "walk ran out of time waiting for current-zone geometry",
                        );
                    }
                    return;
                }
                let body = bodies.single().ok().copied();
                let world = collision
                    .as_ref()
                    .and_then(|collision| collision.0.as_ref());
                let (Some(world), Some(body)) = (world, body) else {
                    script.stop(&mut keys, &mut mouse, "walk lost its goal or collision");
                    return;
                };
                let range = match &step {
                    Step::Walk(range, _)
                    | Step::WalkObject { range, .. }
                    | Step::WalkPlace { range, .. } => *range,
                    _ => unreachable!(),
                };
                match walking::prepare(
                    script,
                    &step,
                    &online,
                    client,
                    body,
                    world,
                    observed.7.as_deref(),
                    observed.4.airborne.is_some(),
                    range,
                ) {
                    Ok(true) => (),
                    Ok(false) => {
                        script.release_step(&mut keys, &mut mouse);
                        if elapsed >= *duration {
                            script.stop(&mut keys,&mut mouse,"walk ran out of time waiting for its destination or current-zone mesh");
                        }
                        return;
                    }
                    Err(reason) => {
                        script.stop(&mut keys, &mut mouse, &reason);
                        return;
                    }
                }
                let Some((feet, goal)) = walk_ends(
                    &online,
                    client,
                    body,
                    script.approached,
                    script.place.as_ref(),
                    Some(world),
                    None,
                ) else {
                    script.stop(
                        &mut keys,
                        &mut mouse,
                        "walk lost its current-zone destination",
                    );
                    return;
                };
                let posture = online
                    .world()
                    .player()
                    .and_then(|player| online.world().posture(player.spawn_id));
                let height =
                    crate::posture::movement_height(client, online.world(), &body, posture);
                let headroom_refused = observed.4.headroom_refused
                    && observed.4.last_sent.is_some_and(|sent| {
                        std::time::Instant::now().saturating_duration_since(sent) <= elapsed
                    });
                if headroom_refused && !observed.4.headroom_retry {
                    script.stop(&mut keys, &mut mouse, HEADROOM_REFUSED);
                    return;
                }
                if headroom_refused && posture != Some(eq_client_core::PostureState::Ducking) {
                    if let Some(route) = script.route.as_mut() {
                        route.pause_steering(now);
                    }
                    // Keep the ordinary timeout while waiting for the same
                    // admission's automatic Duck. Input owns that request.
                    if elapsed >= *duration {
                        script.stop(
                            &mut keys,
                            &mut mouse,
                            "walk ran out of time waiting for automatic duck",
                        );
                    }
                    return;
                }
                let (waited, slowest_frame) = if script
                    .route
                    .as_ref()
                    .is_some_and(eq_client_core::movement::Route::is_searching)
                {
                    let frames = script.search_frames.get_or_insert(SearchFrames {
                        began: now,
                        last: now,
                        slowest: Duration::ZERO,
                        count: 0,
                    });
                    frames.slowest = frames.slowest.max(now.saturating_sub(frames.last));
                    frames.last = now;
                    frames.count += 1;
                    (
                        now.saturating_sub(frames.began).as_secs_f32(),
                        frames.slowest.as_secs_f32() * 1000.0,
                    )
                } else {
                    script.search_frames = None;
                    (0.0, 0.0)
                };
                let Some(route) = script.route.as_mut() else {
                    script.stop(&mut keys, &mut mouse, "walk lost its route");
                    return;
                };
                let searching = route.is_searching();
                route.movement_height(height, feet, goal);
                let call = std::time::Instant::now();
                // Off the ground, the fall brings the walker to its waypoint.
                let falling = observed
                    .4
                    .airborne
                    .as_ref()
                    .is_some_and(|airborne| airborne.peak().is_some());
                // A fresh player position can reach the destination while an older path is still in flight.
                let step = if !falling
                    && place_range.is_some_and(|range| {
                        walking::end(feet, goal, range, false, false) == Ok(true)
                    }) {
                    RouteStep::Arrived
                } else {
                    route.next_with(world, (feet, falling), goal, SEARCH_BUDGET, now)
                };
                let call = call.elapsed();
                if let RouteStep::Toward(toward) = step {
                    if !falling
                        && script.following.is_none_or(|last| last.toward != toward)
                        && let Err(reason) = drops::leg(
                            &world.clone().with_collision_height(height),
                            online.world(),
                            client,
                            body,
                            feet,
                            toward,
                            script.allow_drops,
                        )
                    {
                        script.stop(&mut keys, &mut mouse, reason);
                        return;
                    }
                    let traced = script.following.and_then(|following| following.traced);
                    let mut following = Following {
                        toward,
                        index: route.waypoints_reached(),
                        ahead: route.remaining(),
                        left: route.distance_left(feet, goal),
                        traced,
                    };
                    if traced.is_none_or(|traced| now.saturating_sub(traced) >= TRACE_EVERY) {
                        following.traced = Some(now);
                        debug!(
                            feet = ?eq_point(feet),
                            toward = ?eq_point(toward),
                            goal = ?eq_point(goal),
                            mesh_generation = ?observed.7.as_deref().map(crate::zone_navmesh::ZoneNavMesh::generation),
                            profile = ?observed.7.as_deref().map(|meshes| meshes.walker_size(body, client)),
                            polygons = ?observed.7.as_deref().and_then(|meshes| {
                                meshes.for_zone_walker(online.world().zone(), meshes.walker_size(body, client)).ok()
                            }).map(|mesh| (mesh.locate(feet), mesh.locate(toward), mesh.locate(goal))),
                            index = following.index,
                            ahead = following.ahead,
                            left = following.left,
                            "Script walk following"
                        );
                    }
                    script.following = Some(following);
                    log_quiet(&mut script.quiet, &observed.4, std::time::Instant::now());
                } else {
                    script.quiet = None;
                }
                if call >= SLOW_ROUTE_CALL {
                    let phase = match (searching, route.is_searching()) {
                        (true, false) => "result",
                        (true, true) => "searching",
                        (false, true) => "search again",
                        (false, false) => "following",
                    };
                    let ms = call.as_secs_f32() * 1000.0;
                    info!(ms, phase, "Script route call slow");
                }
                if searching
                    && !route.is_searching()
                    && let Some(found) = route.detoured()
                {
                    let (expanded, _) = route.searched().unwrap_or_default();
                    let waypoints = route.remaining();
                    let timing = route.search_timing().unwrap_or_default();
                    info!(
                        queued = timing.queued.as_secs_f32(),
                        ran = timing.ran.as_secs_f32(),
                        found,
                        expanded,
                        waypoints,
                        waited,
                        slowest_frame,
                        "Script walk detour ready"
                    );
                } else if searching && !route.is_searching() {
                    let (waypoints, partial) = (route.remaining(), route.partial());
                    let (expanded, open) = route.searched().unwrap_or_default();
                    let (height, drops) = (route.height(), observed.4.airborne.is_some());
                    let reach = route.reach();
                    let timing = route.search_timing().unwrap_or_default();
                    let planned = Planned::of(route.planned());
                    info!(
                        allow_damaging_drops = script.allow_drops,
                        waypoints,
                        waited,
                        queued = timing.queued.as_secs_f32(),
                        ran = timing.ran.as_secs_f32(),
                        obstacles = timing.obstacles,
                        snapshot_ms = timing.snapshot.as_secs_f32() * 1000.0,
                        handoff_ms = timing.handoff.as_secs_f32() * 1000.0,
                        slowest_frame,
                        partial,
                        reach,
                        expanded,
                        open,
                        ?feet,
                        ?goal,
                        height,
                        drops,
                        planner = planned.planner,
                        legs = planned.legs,
                        clear = planned.clear,
                        drops = planned.drops,
                        repaired = planned.repaired,
                        fallback = planned.fallback,
                        "Script route ready"
                    );
                    if let Some(eq_client_core::movement::Planned::Mesh {
                        fallback: Some(why),
                        ..
                    }) = route.planned()
                    {
                        warn!(?why, ?feet, ?goal, "Script route fell back to the grid");
                        script
                            .progress
                            .event(format!("Walk fell back to grid search: {why:?}"));
                    }
                    if partial && let Some(end) = route.end() {
                        log_partial_route(&online, end);
                    }
                } else if !searching && route.is_searching() {
                    log_stall(true, (feet, height), script.following, &observed.4, world);
                }
                let distance = Vec2::new(goal.x - feet.x, goal.z - feet.z).length();
                // Where an object walk ends, so a partial route shows in the log.
                let log_end = |online: &super::online::OnlineState| {
                    if object_range.is_some()
                        && let Some(player) = online.world().player()
                    {
                        let at = player.position;
                        info!(
                            x = at.x,
                            y = at.y,
                            z = at.z,
                            distance,
                            "Script walk object ended"
                        );
                    }
                };
                let (arrived, out_of_time) = match step {
                    RouteStep::Unreachable => {
                        log_end(&online);
                        script.stop(&mut keys, &mut mouse, "no walkable path from here");
                        return;
                    }
                    RouteStep::Stalled => {
                        let refused = observed.4.refused.as_deref();
                        log_stall(false, (feet, height), script.following, &observed.4, world);
                        let reason = refused.map_or_else(
                            || "walk made no progress, even after searching again".to_owned(),
                            |refused| {
                                format!("walk made no progress; last step refused: {refused}")
                            },
                        );
                        log_end(&online);
                        script.stop(&mut keys, &mut mouse, &reason);
                        return;
                    }
                    RouteStep::Arrived => (true, false),
                    RouteStep::OpenDoor(id) => {
                        // Stand at the door: click it as the use key would, then wait.
                        script.release_step(&mut keys, &mut mouse);
                        let door = online.world().doors().entries().get(&id);
                        let within_use =
                            door.zip(online.world().player())
                                .is_some_and(|(door, player)| {
                                    let at =
                                        |p| Vec3::from_array(eq_client_core::render_position(p));
                                    at(door.position).distance(at(player.position))
                                        <= eq_client_core::doors::Doors::USE_DISTANCE
                                });
                        let mut wait = script
                            .door_wait
                            .filter(|wait| wait.id == id)
                            .unwrap_or(DoorWait::new(id));
                        let open = door.and_then(eq_client_core::doors::Door::active_endpoint);
                        let hinge = observed
                            .6
                            .as_ref()
                            .and_then(|hinges| hinges.0.get(&id).copied());
                        match wait.act(open, hinge, within_use, now) {
                            DoorAction::Click => {
                                if let Some(door) = door {
                                    info!(
                                        id,
                                        model = %door.model,
                                        open_type = door.open_type,
                                        x = door.position.x,
                                        y = door.position.y,
                                        z = door.position.z,
                                        "Script walk opening door"
                                    );
                                }
                                super::doors::open(id, &online, &observed.1);
                                script.door_wait = Some(wait);
                            }
                            DoorAction::Wait => script.door_wait = Some(wait),
                            DoorAction::Reroute => {
                                info!(id, ?hinge, "Script walk door open; searching around it");
                                script.door_wait = Some(wait);
                                if let Some(route) = script.route.as_mut() {
                                    route.reroute(feet, goal);
                                }
                            }
                            DoorAction::Refuse(reason) => {
                                info!(id, reason, "Script walk door did not open");
                                script.door_wait = None;
                                if let Some(route) = script.route.as_mut() {
                                    route.refused(id, feet, goal);
                                }
                            }
                        }
                        (false, elapsed >= *duration)
                    }
                    RouteStep::Searching => {
                        // Stand still while a stalled route searches again.
                        script.release_step(&mut keys, &mut mouse);
                        (false, elapsed >= *duration)
                    }
                    RouteStep::Toward(next) => {
                        if let Some(DoorWait {
                            id,
                            asked: Some(asked),
                            ..
                        }) = script.door_wait.take()
                        {
                            let waited = now.saturating_sub(asked).as_secs_f32();
                            info!(id, waited, "Script walk door opened");
                        }
                        let to = next - feet;
                        script.guidance = Some(eq_client_core::world_heading(to.x.atan2(to.z)));
                        if script.acts.is_empty() {
                            script.acts = vec![Act::Forward];
                        }
                        (false, elapsed >= *duration)
                    }
                };
                let ended = if let Some(range) = place_range {
                    Some(walking::end(feet, goal, range, arrived, out_of_time))
                } else {
                    object_range.map(|range| object_walk_end(distance, range, arrived, out_of_time))
                };
                match ended {
                    None => arrived || out_of_time,
                    Some(Ok(done)) => {
                        if done {
                            log_end(&online);
                        }
                        done
                    }
                    Some(Err(reason)) => {
                        log_end(&online);
                        script.stop(&mut keys, &mut mouse, &reason);
                        return;
                    }
                }
            }
            Step::FaceHeading(heading) => {
                let at = online
                    .world()
                    .player()
                    .map(|player| player.position.heading);
                // The shortest turn between the two, in heading units.
                if at.is_some_and(|at| {
                    ((at - heading + 256.0).rem_euclid(512.0) - 256.0).abs() <= FACED
                }) {
                    true
                } else if elapsed >= FACE_LIMIT {
                    script.stop(&mut keys, &mut mouse, "face did not reach its heading");
                    return;
                } else {
                    false
                }
            }
            // Held movement keys are traced too, to measure motion cadence.
            Step::Hold(_, duration) | Step::Move(_, duration) | Step::Trace(duration) => {
                if let Ok(transform) = players.single() {
                    let (x, y, z, heading) = report::placement(transform);
                    debug!(
                        dt_ms = time.delta_secs() * 1000.0,
                        x, y, z, heading, "Script trace"
                    );
                }
                elapsed >= *duration
            }
            Step::WaitServers | Step::WaitSelect | Step::WaitOnline | Step::WaitZone(_) => {
                if elapsed > MAX_ONLINE_WAIT {
                    script.stop(&mut keys, &mut mouse, "server state did not arrive");
                    return;
                }
                if matches!(step, Step::WaitServers) {
                    front.screen(&online) == super::login::Screen::Servers
                        && online
                            .world()
                            .servers()
                            .is_some_and(|list| list.asked.is_none())
                } else {
                    let covered = observed.5.as_ref().is_some_and(|loading| loading.covered());
                    arrived(&step, &online, covered)
                }
            }
            Step::Click(target) | Step::RightClick(target) | Step::ClickWith { target, .. } => {
                if elapsed > MAX_WAIT {
                    script.stop(&mut keys, &mut mouse, "the pointer stayed over the window");
                    return;
                }
                if !script.background_owns_input()
                    && window.is_some_and(|window| window.cursor_position().is_some())
                {
                    script.progress.phase = Phase::WaitingForPointer;
                    return;
                }
                if let Some(thing) = scene_thing(*target, online.world()) {
                    // A thing in the scene, clicked where it shows
                    // (checklist 6.587); the next frames go through
                    // `scene_frame`.
                    match thing {
                        Ok(thing) => {
                            if let Some(scene) = scene.as_deref_mut() {
                                *scene = crate::target::ScenePointer::default();
                            }
                            script.scene = Some(SceneClick::new(thing));
                            script.current = Some((step.clone(), now));
                        }
                        Err(reason) => script.stop(&mut keys, &mut mouse, reason),
                    }
                    return;
                }
                let entity = match aim_click(
                    script,
                    (*target, now),
                    (&mut aim, &mut commands),
                    (&mut buttons, &layout, &needs),
                    online.world(),
                ) {
                    Ok(Some(entity)) => entity,
                    Ok(None) => return,
                    Err(reason) => {
                        script.stop(&mut keys, &mut mouse, &reason);
                        return;
                    }
                };
                press(&mut commands, entity, *target, &mut buttons, &mut pointers);
                let button = if matches!(
                    step,
                    Step::RightClick(_) | Step::ClickWith { right: true, .. }
                ) {
                    MouseButton::Right
                } else {
                    MouseButton::Left
                };
                if let Step::ClickWith {
                    keys: modifiers, ..
                } = &step
                {
                    // Down with the button, so the press reads them.
                    for key in modifiers {
                        keys.press(*key);
                    }
                    script.held.clone_from(modifiers);
                }
                keys.mark_pointer(button, Some(entity));
                mouse.press(button);
                script.clicked = Some(button);
                script.pressed = Some(entity);
                return;
            }
            Step::HoldClick(target, duration) => {
                if script.clicked.is_none() {
                    // Pressed as a click presses, the hold is timed from the
                    // press.
                    if elapsed > MAX_WAIT {
                        script.stop(&mut keys, &mut mouse, "the pointer stayed over the window");
                        return;
                    }
                    if !script.background_owns_input()
                        && window.is_some_and(|window| window.cursor_position().is_some())
                    {
                        script.progress.phase = Phase::WaitingForPointer;
                        return;
                    }
                    let entity = match aim_click(
                        script,
                        (*target, now),
                        (&mut aim, &mut commands),
                        (&mut buttons, &layout, &needs),
                        online.world(),
                    ) {
                        Ok(Some(entity)) => entity,
                        Ok(None) => return,
                        Err(reason) => {
                            script.stop(&mut keys, &mut mouse, &reason);
                            return;
                        }
                    };
                    press(&mut commands, entity, *target, &mut buttons, &mut pointers);
                    keys.mark_pointer(MouseButton::Left, Some(entity));
                    mouse.press(MouseButton::Left);
                    script.clicked = Some(MouseButton::Left);
                    script.pressed = Some(entity);
                    script.current = Some((step.clone(), now));
                    return;
                }
                if elapsed < *duration {
                    return;
                }
                // Let go over the control it pressed, as a click lets go.
                if let Some(entity) = script.pressed
                    && let Ok((_, mut interaction, ..)) = buttons.get_mut(entity)
                {
                    interaction.set_if_neq(Interaction::Hovered);
                }
                true
            }
            Step::Hover(target) => {
                // The real pointer coming back over the window ends the glide
                // where it is, and the hover rests on the control as it would
                // without one; a glide that ends over another control stops
                // the script, as a click's does.
                let target_entity = script
                    .glide
                    .filter(|_| script.scrolling.is_none())
                    .map(|glide| glide.target)
                    .or_else(|| find(*target, &buttons, &layout));
                let inside = !script.background_owns_input()
                    && window.is_some_and(|window| window.cursor_position().is_some());
                if let Some(entity) = target_entity.filter(|_| !inside) {
                    match scroll_to(
                        script,
                        (entity, now),
                        (&mut aim, &mut commands),
                        &mut buttons,
                    ) {
                        Ok(true) => (),
                        Ok(false) => return,
                        Err(reason) => {
                            script.stop(&mut keys, &mut mouse, &reason);
                            return;
                        }
                    }
                }
                let ended_over = match target_entity {
                    Some(entity) if !inside => match glide(
                        script,
                        (entity, now),
                        (&mut aim, &mut commands),
                        &mut buttons,
                    ) {
                        Glided::Moving => return,
                        Glided::Over(over) => Some(over),
                    },
                    _ => None,
                };
                script.glide = None;
                script.scrolling = None;
                let Some(entity) = find(*target, &buttons, &layout) else {
                    script.stop(&mut keys, &mut mouse, "hover target is not visible");
                    return;
                };
                if ended_over.is_some_and(|over| over != Some(entity)) {
                    script.stop(&mut keys, &mut mouse, "the hover target is covered");
                    return;
                }
                point(script, Some(entity), &mut commands, &mut buttons);
                script.hovering = Some(entity);
                true
            }
            _ => true,
        };
        if !done {
            return;
        }
        script.release_step(&mut keys, &mut mouse);
        script.current = None;
        script.route = None;
        script.walk_scope = None;
        script.walk_generation = None;
        script.walk_waiting = None;
        script.walk_camera_pause = None;
        script.place = None;
        script.place_lookup = None;
        script.glide = None;
        script.scrolling = None;
        script.following = None;
        script.quiet = None;
        script.awaited = None;
        script.approached = None;
        script.deleting = None;
        if entry_target(&step).is_some() {
            // A held menu entry also closes the menu after this release.
            return;
        }
    }
    script.progress.complete_step();
    let single_step = matches!(script.mode, RunMode::OneStep);
    if script.mode != RunMode::PauseRequested
        && script.steps.is_empty()
        && script.language.as_ref().is_some_and(|run| run.paced(now))
    {
        return;
    }
    if !script.advance(now) || script.breakpoint(now) {
        if matches!(script.mode, RunMode::Paused(_)) {
            script.release(&mut keys, &mut mouse);
        }
        return;
    }
    let sight = sight::Sight {
        motion: Some(&observed.4),
        world: online.world(),
        spells: observed.8.as_deref(),
        clock: client.clock(),
        now: std::time::Instant::now(),
        chat: Some(&chat),
        filters: observed
            .9
            .as_deref()
            .map(|options| &options.options.chat_filters),
    };
    if let Err(reason) = script.queue_statement(&sight, now) {
        script.stop(&mut keys, &mut mouse, &reason);
        script.retire(&mut commands);
        return;
    }
    let Some(QueuedStep { step, line }) = script.steps.pop_front() else {
        return;
    };
    // A walk may have just completed while native UI input was active. Do not
    // hand that movement exemption to a subsequent click or authored key step.
    if script.input_mode == InputMode::Background
        && !walking::is_step(&step)
        && keys.background.as_ref().is_none_or(|state| state.busy())
    {
        script.steps.push_front(QueuedStep { step, line });
        script.owns_input = false;
        script.progress.phase = Phase::WaitingForInput;
        return;
    }
    // An entry of the closed EQ menu: the script opens the menu with its own
    // button first, as a player would, then comes back to the entry.
    let (step, authored) = match opens_menu_first(&step, menu.open, script.menu_opening, now) {
        Ok(MenuWait::OpenFirst) => {
            script.menu_opening = entry_target(&step).map(MenuOpening::Clicking);
            script.steps.push_front(QueuedStep { step, line });
            (
                Step::Click(ClickTarget::Button("selector", "EQButton")),
                false,
            )
        }
        Ok(MenuWait::Opening) => {
            // The menu opens a frame or more after the button's release.
            script.steps.push_front(QueuedStep { step, line });
            return;
        }
        Ok(MenuWait::Go) => {
            script.menu_opening = None;
            (step, true)
        }
        Err(reason) => {
            script.stop(&mut keys, &mut mouse, &reason);
            return;
        }
    };
    if authored || script.progress.flow.is_none() {
        script.progress.begin(line);
    } else {
        script.progress.line = line;
    }
    screenshot::log_step(&step);
    match &step {
        Step::DeleteCharacter { name, confirmation } => {
            match online.script_character_deletion(name, confirmation, &observed.1) {
                Ok(request) => {
                    script.deleting = Some(request);
                    info!(character_deletion = %online.deletion.report(), "Character deletion observation");
                }
                Err(reason) => {
                    script.stop(&mut keys, &mut mouse, &reason);
                    return;
                }
            }
        }
        Step::Create(character) | Step::CreateRefused(character) => {
            if online.deletion.blocked() {
                script.stop(
                    &mut keys,
                    &mut mouse,
                    "Character deletion is awaiting attention; Back / Disconnect is available",
                );
                return;
            }
            let sent = online.selection.as_ref().is_some_and(|selection| {
                let mut character = character.clone();
                if let Some(rules) = selection.can_create() {
                    character.start_zone =
                        start_zone_for(rules, &character, online.world().pvp_rule());
                }
                observed
                    .1
                    .send(
                        online.world(),
                        eq_client_core::ClientCommand::CreateCharacter {
                            selection_id: selection.id(),
                            character,
                        },
                    )
                    .is_ok()
            });
            if !sent {
                script.stop(
                    &mut keys,
                    &mut mouse,
                    "character creation could not be sent",
                );
                return;
            }
            // The step waits for the world's answer to this request.
            script.created_before = online.world().creation().map(|last| last.count);
        }
        Step::Slash(_) | Step::Gm(_) | Step::Chat(_) | Step::AlternateAdvancement(_)
            if !online.in_world() =>
        {
            // The worker discards commands while zoning, dead or disconnected.
            script.stop(
                &mut keys,
                &mut mouse,
                concat!(
                    "slash, gm, chat and AA steps need a character in the world; ",
                    "wait_online or wait_zone first"
                ),
            );
            return;
        }
        Step::Drag(window, to) => {
            if let Some(id) = super::windows::WindowId::named(window) {
                moves.0.push((id, *to));
            }
            return;
        }
        Step::Slash(command) => {
            // A social, however it is spelled, keeps the named step's ownership.
            let spelled = crate::commands::spelled(command);
            if spelled
                .as_deref()
                .is_some_and(|line| super::socials::Request::parse(line).is_some())
            {
                script.stop(
                    &mut keys,
                    &mut mouse,
                    "Use a named social step in a script.",
                );
                return;
            }
            let qol = observed
                .9
                .as_ref()
                .map_or_else(Default::default, |options| options.options.qol);
            // The line runs exactly as a typed one, stamped with the script's
            // admission: the same rules, paces, camp and departures.
            let outbox = observed.1.for_script(script.chat_admission());
            if let Err(error) =
                super::chat::submit_typed_line(command, &mut chat, &mut online, &outbox, &qol)
            {
                script.stop(&mut keys, &mut mouse, &error);
            } else if outbox.sent_chat() {
                // A typed chat word (`say`, `ooc` and the rest) meets the
                // session's pace, so a refusal after it fails this step.
                script.chatted = Some((std::time::Instant::now(), script.progress.line()));
            }
            return;
        }
        Step::Social(command) => {
            if !online.in_world() {
                script.stop(
                    &mut keys,
                    &mut mouse,
                    "social script steps need a character in the world",
                );
                return;
            }
            let request = super::socials::Request::parse(command)
                .unwrap_or_else(|| Err("expected a social control request".into()))
                .and_then(|request| {
                    chat.queue_social(request, Some(script.progress.identity.clone()))
                });
            match request {
                Ok(()) => {
                    script.stepped_social = single_step;
                    script.chatted = Some((std::time::Instant::now(), script.progress.line()));
                }
                Err(error) => script.stop(&mut keys, &mut mouse, &error),
            }
            return;
        }
        Step::Give => {
            let world = online.world();
            let Some(target) = world.target().selected else {
                script.stop(&mut keys, &mut mouse, "give needs a target");
                return;
            };
            if world.target_stale() {
                script.stop(&mut keys, &mut mouse, "give target is no longer available");
            } else if let Err(failure) = super::give::offer(target, &mut online, &observed.1) {
                script.stop(&mut keys, &mut mouse, failure.text());
            }
            return;
        }
        Step::Interact {
            admission,
            spawn,
            revision,
        } => {
            // A boat goes to the piloting request, as a right-click does,
            // under this script's world (read R35).
            let world = online.world();
            if world.in_world()
                && world.session_id() == Some(*admission)
                && world.target().selected == Some(*spawn)
                && !world.target_stale()
                && world
                    .spawn(*spawn)
                    .is_some_and(|known| known.revision == *revision)
                && super::trade::spawn_use::boat(world, *spawn)
            {
                let scope = observed.1.script_world(world);
                chat.interact_with_boat(*spawn, scope);
                return;
            }
            if let Err(reason) = observed.2.script_interact(
                &mut online,
                &observed.1,
                &mut shown,
                client,
                (*admission, *spawn, *revision),
            ) {
                script.stop(&mut keys, &mut mouse, reason);
            }
            return;
        }
        Step::RespondToPopup {
            admission,
            serial,
            action,
        } => {
            if let Err(reason) =
                super::dialogs::respond(online.world(), &observed.1, *admission, *serial, *action)
            {
                script.stop(&mut keys, &mut mouse, reason);
            }
            return;
        }
        Step::InspectPlayer {
            admission,
            spawn,
            revision,
        } => {
            if let Err(reason) =
                super::dialogs::inspect(online.world(), &observed.1, *admission, *spawn, *revision)
            {
                script.stop(&mut keys, &mut mouse, reason);
            }
            return;
        }
        Step::InspectLink {
            admission,
            message,
            ordinal,
        } => {
            let result = (|| {
                if !online.in_world() || online.world().session_id() != Some(*admission) {
                    return Err("Item inspection needs the current admission");
                }
                let (_, _, link) = chat
                    .script_links(*admission)
                    .find(|(id, index, _)| id == message && index == ordinal)
                    .ok_or("Item link is unknown or no longer available")?;
                item.inspect_link(link, &online, &observed.1)
            })();
            if let Err(reason) = result {
                script.stop(&mut keys, &mut mouse, reason);
            }
            return;
        }
        Step::ComposeLink {
            admission,
            message,
            ordinal,
        } => {
            if let Err(reason) = chat.compose_link((*admission, *message, *ordinal), &online) {
                script.stop(&mut keys, &mut mouse, reason);
            }
            return;
        }
        Step::ComposeOwnedLink { admission, slot } => {
            let world = online.world();
            if !online.in_world() || world.session_id() != Some(*admission) {
                script.stop(
                    &mut keys,
                    &mut mouse,
                    "Item link composition needs the current admission",
                );
            } else if let Err(reason) = chat.compose_owned_link(*slot, &online) {
                script.stop(&mut keys, &mut mouse, &reason);
            }
            return;
        }
        Step::AlternateAdvancement(request) => {
            // One command and done: the session decides, and its refusal is
            // said in chat; the step never waits on the server or retries.
            if let Err(error) = aa_request(*request, script.chat_admission(), &observed.1, &online)
            {
                script.stop(&mut keys, &mut mouse, &error);
            }
            return;
        }
        Step::Gm(_) | Step::Chat(_) => {
            let command = match &step {
                Step::Gm(command) => gm_request(command, script.local, online.world()),
                Step::Chat(chat) => Ok(eq_client_core::ClientCommand::SendChat(chat.clone())),
                _ => return,
            };
            // Whatever goes as chat meets the session's pace, a `#` command
            // among it, so a refusal after it fails this step (6.523).
            let chats = command.as_ref().is_ok_and(super::outbox::is_chat);
            let sent = command.and_then(|command| {
                observed
                    .1
                    .for_script(script.chat_admission())
                    .send(online.world(), command)
                    .map_err(|refusal| refusal.text().to_owned())
            });
            match sent {
                Err(error) => script.stop(&mut keys, &mut mouse, &error),
                Ok(()) if chats => {
                    script.chatted = Some((std::time::Instant::now(), script.progress.line()));
                }
                Ok(()) => (),
            }
            return;
        }
        Step::Press(chord) | Step::Hold(chord, _) => {
            for key in chord {
                keys.press(*key);
            }
            script.held.clone_from(chord);
        }
        Step::KeyDown(chord) => {
            for key in chord {
                if !script.latched.contains(key) {
                    keys.press(*key);
                    script.latched.push(*key);
                }
            }
        }
        Step::KeyUp(chord) => {
            for key in chord {
                if let Some(index) = script.latched.iter().position(|held| held == key) {
                    script.latched.remove(index);
                    if !script.held.contains(key) {
                        keys.release(*key);
                    }
                }
            }
        }
        Step::Login => {
            if front.screen(&online) != super::login::Screen::Login || front.running() {
                script.stop(&mut keys, &mut mouse, "login needs the login screen");
            } else if let Err(reason) = front.type_scripted() {
                script.stop(&mut keys, &mut mouse, reason);
            } else {
                front.request = Some(super::login::Request::Connect);
            }
            return;
        }
        Step::Server(name) => {
            let listed = online.world().servers().and_then(|list| {
                list.servers
                    .iter()
                    .position(|server| server.name.eq_ignore_ascii_case(name))
                    .map(|index| (index, list.servers[index].status.open()))
            });
            match listed {
                Some((index, true)) => {
                    front.highlighted = Some(index);
                    front.request = Some(super::login::Request::Play);
                }
                Some((_, false)) => {
                    script.stop(&mut keys, &mut mouse, "world takes no players now");
                }
                None => script.stop(&mut keys, &mut mouse, "world is not listed"),
            }
            return;
        }
        Step::Select(name) => {
            if online.deletion.blocked() {
                script.stop(
                    &mut keys,
                    &mut mouse,
                    "Character deletion is awaiting attention; Back / Disconnect is available",
                );
                return;
            }
            if !online
                .selection
                .as_mut()
                .is_some_and(|selection| selection.choose_named(name))
            {
                script.stop(&mut keys, &mut mouse, "character is not listed");
                return;
            }
            keys.press(KeyCode::Enter);
            script.held = vec![KeyCode::Enter];
        }
        Step::Camera {
            heading,
            relative,
            pitch,
            radius,
        } => {
            let base = if *relative {
                players
                    .single()
                    .map_or(0.0, |transform| report::placement(transform).3)
            } else {
                0.0
            };
            for mut camera in &mut cameras {
                // The view holds the pitch and distance within its own
                // ranges from the next frame, as it holds the mouse's.
                camera.reset_view();
                camera.yaw = super::behind(eq_client_core::render_heading(base + *heading));
                camera.pitch = pitch.to_radians();
                if let Some(radius) = radius {
                    camera.radius = *radius;
                }
            }
            return;
        }
        Step::WorldWheel(_) | Step::WorldLook { .. } => {
            if !script.background_owns_input() {
                script.stop(
                    &mut keys,
                    &mut mouse,
                    "world gestures require background input ownership",
                );
                return;
            }
            if (online.enabled && scope::current(&online).is_none())
                || online.selection.is_some()
                || online.world().is_dead()
                || online.world().is_unconscious()
                || players.single().is_err()
                || cameras.single().is_err()
                || detached_camera.iter().any(|free| free)
            {
                script.stop(
                    &mut keys,
                    &mut mouse,
                    "world gestures need an admitted player and attached camera",
                );
                return;
            }
            let Some(at) = aim.world_at() else {
                script.stop(
                    &mut keys,
                    &mut mouse,
                    "world gesture needs visible uncovered world space",
                );
                return;
            };
            script.pointed = script.hovering.take().or(script.pointed);
            point(script, None, &mut commands, &mut buttons);
            aim.place(&mut commands, at);
            let (held, scroll) = match &step {
                Step::WorldWheel(lines) => (false, *lines),
                _ => (true, 0.0),
            };
            script.world_gesture = Some(input::world::WorldGesture::new(&online, held, scroll));
        }
        Step::FaceHeading(heading) => script.facing = Some(*heading),
        Step::Move(command, _) => {
            script.acts = vec![match command {
                MoveCommand::Forward => Act::Forward,
                MoveCommand::Back => Act::Back,
                MoveCommand::CameraForward => Act::CameraForward,
                MoveCommand::CameraBack => Act::CameraBack,
                MoveCommand::StrafeLeft => Act::StrafeLeft,
                MoveCommand::StrafeRight => Act::StrafeRight,
                MoveCommand::TurnLeft => Act::TurnLeft,
                MoveCommand::TurnRight => Act::TurnRight,
            }];
        }
        Step::Click(_) | Step::RightClick(_) | Step::ClickWith { .. } | Step::HoldClick(..) => {
            // The script pointer leaves the control a hover rested on.
            script.pointed = script.hovering.take().or(script.pointed);
            if !script.background_owns_input()
                && window.is_some_and(|window| window.cursor_position().is_some())
            {
                info!("Scripted click waits until the pointer leaves the client window");
            }
        }
        Step::Hover(target) => {
            let Some(entity) = find(*target, &buttons, &layout) else {
                script.stop(&mut keys, &mut mouse, "hover target is not visible");
                return;
            };
            if !script.background_owns_input()
                && window.is_some_and(|window| window.cursor_position().is_some())
            {
                // With the real pointer over the window there is no script
                // pointer to glide: the hover rests on the control at once,
                // even one just clicked.
                commands
                    .entity(entity)
                    .remove::<super::tooltip::ScriptPressed>();
                script.hovering = Some(entity);
                return;
            }
            // The script pointer glides there first, leaving the control
            // the last hover rested on.
            script.pointed = script.hovering.take().or(script.pointed);
        }
        Step::Report(label) => {
            report::state(
                label,
                &online,
                &observed,
                &chat,
                players.single().ok(),
                cameras.single().ok(),
            );
            report::movement_state(
                label,
                &mut online,
                client,
                players.single().ok(),
                bodies.single().ok(),
                collision.as_deref().and_then(|world| world.0.as_ref()),
                &observed,
                detached_camera.single().ok(),
            );
            report::surroundings(&online, &observed);
            if let Some(windows) = observed.15.3.as_deref() {
                info!(
                    label,
                    report_windows = ?windows.observe(&shown, online.world()),
                    "Script report windows"
                );
            }
            report::game_messages(&mut script.chat_seen, &chat);
            report::item_links(label, &online, &chat, &item);
            report::dialogs(label, online.world());
            if let Some(flights) = observed.12.as_ref() {
                flights.report(label, online.world().session_id());
            }
            if let Some(socials) = observed.13.as_ref() {
                socials.report(label);
            }
            return;
        }
        Step::Sound(name) => {
            info!(name, "Script plays a sound");
            sounds.play(name, None);
            return;
        }
        Step::Screenshot(path) => {
            commands
                .spawn(Screenshot::primary_window())
                .observe(screenshot::save(path.clone()));
            return;
        }
        Step::Quit => {
            script.stop(&mut keys, &mut mouse, "quit requested");
            script.progress.phase = Phase::Stopped;
            script.retire(&mut commands);
            exit.write(AppExit::Success);
            return;
        }
        Step::Face => {
            if face(&online, &players, &mut cameras).is_none() {
                script.stop(&mut keys, &mut mouse, "face needs a visible target");
            }
            return;
        }
        Step::Approach(..) => {
            if guide_target(script, &online, &players).is_none() {
                script.stop(&mut keys, &mut mouse, "approach needs a visible target");
                return;
            }
            script.acts = vec![Act::Forward];
        }
        Step::Chase(..) => {
            script.chase_needs_route = false;
            script.chase_edges = chase_route::Edges::Grounded;
            script.chase_route_reason = None;
            script.awaited = online.world().target().selected;
            script.chase_actor = script.awaited.and_then(|id| {
                Some((
                    online.world().session_id()?,
                    online.world().spawn(id)?.revision,
                ))
            });
            script.chase_seen = None;
            if guide_target(script, &online, &players).is_none() {
                script.stop(&mut keys, &mut mouse, "chase needs a visible target");
                return;
            }
        }
        Step::ApproachObject { kind, .. } => {
            script.approached = nearest_station(&online, *kind);
            if guide_object(script, &online, &players).is_none() {
                script.stop(
                    &mut keys,
                    &mut mouse,
                    "approach object found no container of that kind",
                );
                return;
            }
            script.acts = vec![Act::Forward];
        }
        Step::Walk(range, _) | Step::WalkObject { range, .. } | Step::WalkPlace { range, .. } => {
            if let Step::WalkObject { kind, .. } = &step {
                script.approached = nearest_station(&online, *kind);
                if script.approached.is_none() {
                    script.stop(
                        &mut keys,
                        &mut mouse,
                        "walk object found no container of that kind",
                    );
                    return;
                }
            }
            let scene = match walking::scene_ready(script, &online) {
                Ok(ready) => ready,
                Err(reason) => {
                    script.stop(&mut keys, &mut mouse, &reason);
                    return;
                }
            };
            if scene {
                let body = bodies.single().ok().copied();
                let world = collision
                    .as_ref()
                    .and_then(|collision| collision.0.as_ref());
                let (Some(body), Some(world)) = (body, world) else {
                    script.stop(
                        &mut keys,
                        &mut mouse,
                        "walk needs current player geometry and collision",
                    );
                    return;
                };
                if let Err(reason) = walking::prepare(
                    script,
                    &step,
                    &online,
                    client,
                    body,
                    world,
                    observed.7.as_deref(),
                    observed.4.airborne.is_some(),
                    *range,
                ) {
                    script.stop(&mut keys, &mut mouse, &reason);
                    return;
                }
            }
        }
        Step::WaitDead(_) => script.awaited = online.world().target().selected,
        Step::WaitServers
        | Step::WaitSelect
        | Step::WaitOnline
        | Step::WaitZone(_)
        | Step::WaitRelocation(_)
        | Step::Wait(_)
        | Step::WithDrops(_)
        | Step::Trace(_) => (),
    }
    script.current = Some((step, now));
}

/// A semantic menu entry's local opener lifecycle. The release is a local
/// input fact; only a later observation of `Menu::open` establishes opening.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum MenuOpening {
    /// The guarded opener click is waiting, gliding or pressed.
    Clicking(ClickTarget),
    /// The opener's local button was released; its handler still runs later.
    Released {
        target: ClickTarget,
        since: Duration,
    },
}

/// What a step does about the EQ menu before it runs.
#[derive(Debug, PartialEq, Eq)]
enum MenuWait {
    /// The step runs as it is.
    Go,
    /// The step names an entry of the closed menu: the menu's button is
    /// clicked first.
    OpenFirst,
    /// The opener is in progress, or released but the menu has not opened yet.
    Opening,
}

/// How long an entry waits for the EQ menu to open after its button was
/// released before the script ends.
const MENU_OPEN_WAIT: Duration = Duration::from_secs(1);

/// Whether a click step's target is an entry of the EQ menu that a pointer
/// cannot reach while the menu is closed (`click window <key>`, `click
/// actions`), so the menu's own button is clicked first. The opener's own
/// pointer/focus/coverage rules still apply. Its queued time is not response
/// time: the menu opens a frame or more after the button's release, so the
/// matching entry waits from that local release up to
/// [`MENU_OPEN_WAIT`] and the script ends only when the menu stays closed.
fn opens_menu_first(
    step: &Step,
    menu_open: bool,
    opening: Option<MenuOpening>,
    now: Duration,
) -> Result<MenuWait, String> {
    let Some(target) = entry_target(step) else {
        return Ok(MenuWait::Go);
    };
    if menu_open {
        return Ok(MenuWait::Go);
    }
    match opening {
        Some(MenuOpening::Clicking(for_entry)) if for_entry == target => Ok(MenuWait::Opening),
        Some(MenuOpening::Released {
            target: for_entry,
            since,
        }) if for_entry == target => {
            if now.saturating_sub(since) < MENU_OPEN_WAIT {
                Ok(MenuWait::Opening)
            } else {
                Err("the EQ menu did not open for the click".into())
            }
        }
        _ => Ok(MenuWait::OpenFirst),
    }
}

/// The EQ menu entry a click step names, if any.
fn entry_target(step: &Step) -> Option<ClickTarget> {
    match step {
        Step::Click(target)
        | Step::RightClick(target)
        | Step::ClickWith { target, .. }
        | Step::HoldClick(target, _)
            if matches!(target, ClickTarget::Toggle(_) | ClickTarget::ActionsWindow) =>
        {
            Some(*target)
        }
        _ => None,
    }
}

/// Whether the world answered a `create` step's request since it was sent:
/// done once it created the character, and the step's failure when it
/// refused it.
/// The value this selection's generation sends for the script's starting
/// city. Scripts name the city by its Titanium choice number; a generation
/// that sends its own value for the same city (the Mac-era start-zone IDs)
/// gets that value, found through the city's name in the generation's own
/// list for this race, class and deity. A number naming no city, or a city
/// the generation does not offer this combination, goes out as written, so
/// the server's refusal is what the script sees.
fn start_zone_for(
    rules: eq_client_core::creation::Rules,
    character: &eq_client_core::creation::NewCharacter,
    pvp: u32,
) -> u32 {
    let (race, class, deity) = (character.race, character.class, character.deity);
    let named = eq_client_core::creation::Rules::Titanium
        .cities(race, class, deity, pvp)
        .into_iter()
        .find(|city| city.start_zone == character.start_zone);
    named
        .and_then(|wanted| {
            rules
                .cities(race, class, deity, pvp)
                .into_iter()
                .find(|city| city.name == wanted.name)
        })
        .map_or(character.start_zone, |city| city.start_zone)
}

fn answered(
    world: &eq_client_core::world::ClientWorld,
    before: Option<u64>,
    name: &str,
    refusal_expected: bool,
) -> Result<bool, String> {
    use eq_client_core::creation::CreationOutcome;
    let Some(answer) = world
        .creation()
        .filter(|answer| Some(answer.count) != before && answer.name == name)
    else {
        return Ok(false);
    };
    match (answer.outcome, refusal_expected) {
        (CreationOutcome::Created, false) => Ok(true),
        (CreationOutcome::Created, true) => Err(format!(
            "character {name} was created where a refusal was expected"
        )),
        (refused, false) => Err(format!("character creation refused: {refused:?}")),
        (refused, true) => {
            info!(?refused, name, "Script saw the expected creation refusal");
            Ok(true)
        }
    }
}

/// Steps run only while someone watches the window, unless the session is
/// local-only or there is none. A window counts as focused before winit
/// reports anything (and a hidden one never gets a report), so only a
/// reported focus counts.
fn may_run(unattended: bool, reported_focus: Option<bool>, window_focused: bool) -> bool {
    unattended || (reported_focus == Some(true) && window_focused)
}

/// Posts a script's AA request for this admission, or says why it can't.
fn aa_request(
    request: parse::AaRequest,
    admission: Option<u64>,
    outbox: &crate::outbox::Outbox,
    online: &crate::online::OnlineState,
) -> Result<(), String> {
    use eq_client_core::ClientCommand;
    let world = online.world();
    if admission.is_some_and(|admission| world.session_id() != Some(admission)) {
        return Err("the AA step's admission has ended".into());
    }
    outbox
        .for_script(admission)
        .post(world, |stamp| match request {
            parse::AaRequest::Train(rank_id) => {
                ClientCommand::Advancement(stamp.on(AdvancementCommand::Train { rank_id }))
            }
            parse::AaRequest::Activate(rank_id) => {
                ClientCommand::Advancement(stamp.on(AdvancementCommand::Activate {
                    rank_id,
                    target: None,
                }))
            }
            parse::AaRequest::Split(percentage) => {
                ClientCommand::Advancement(stamp.on(AdvancementCommand::SetSplit { percentage }))
            }
        })
        .map_err(|refusal| refusal.text().to_owned())
}

/// The request for a script's `gm` line: what typing the line after `#`
/// sends, on any server, through the same chat pace (6.523). The server
/// decides what the line does (6.584). On a local Titanium test session a
/// bare `depop` with a current NPC target takes the fixture helper instead,
/// which carries the admission and reconciled NPC selection to the zone's
/// send owner; without that target it goes as typed too.
fn gm_request(
    command: &str,
    local: bool,
    world: &eq_client_core::world::ClientWorld,
) -> Result<eq_client_core::ClientCommand, String> {
    use eq_client_core::{ClientCommand, OutboundChat, SpawnKind};

    let words: Vec<_> = command.split_ascii_whitespace().collect();
    let command = parse::gm_command(&words)?;
    let titanium = match world.generation() {
        eq_client_core::GameDialect::Titanium => true,
        // The fixture helpers are Titanium EQEmu's.
        eq_client_core::GameDialect::EqMac | eq_client_core::GameDialect::Rof2 => false,
    };
    if local && titanium && parse::gm_fixture(&command) {
        let selection = world
            .session_id()
            .zip(world.target_intent())
            .filter(|(_, target)| {
                target
                    .spawn_id
                    .and_then(|id| world.spawn(id))
                    .is_some_and(|spawn| spawn.state.kind == SpawnKind::Npc)
            });
        if let Some((session_id, target)) = selection {
            return Ok(ClientCommand::Target(
                Stamp {
                    session_id,
                    created: std::time::Instant::now(),
                }
                .on(TargetCommand::DepopLocalNpc { target }),
            ));
        }
    }
    Ok(ClientCommand::SendChat(OutboundChat::Say(format!(
        "#{command}"
    ))))
}

/// Whether a button of the skin's character list or a chat tab is the one
/// a click names.
fn listed_control(
    target: ClickTarget,
    (character, chat_tab): (
        Option<&super::character_select::Action>,
        Option<&super::chat::TabButton>,
    ),
) -> bool {
    use super::character_select::Action;
    match target {
        ClickTarget::ChatTab(tab) => chat_tab.is_some_and(|button| button.0 == tab),
        ClickTarget::CharacterList(click) => {
            character.is_some_and(|action| match (click, action) {
                (CharacterClick::Slot(slot), Action::Choose(chosen)) => slot == *chosen,
                (CharacterClick::Enter, Action::Enter) | (CharacterClick::Quit, Action::Quit) => {
                    true
                }
                _ => false,
            })
        }
        _ => false,
    }
}

/// The Raid window's action a scripted click names.
const fn raid(click: RaidClick) -> super::raid::RaidAction {
    use super::raid::RaidAction;
    match click {
        RaidClick::Disband => RaidAction::Disband,
        RaidClick::Lock(locked) => RaidAction::Lock(locked),
        RaidClick::Move(group) => RaidAction::Move(group),
        RaidClick::MakeLeader => RaidAction::MakeLeader,
    }
}

/// Whether a control of the Training window, the confirmation dialog, a
/// skinned window's title bar or its Done button is the one a click names.
fn dialog_control(
    target: ClickTarget,
    (skill_row, train, closes, answer, title_box): (
        Option<&super::training::SkillRow>,
        bool,
        Option<&super::skinned::Closes>,
        Option<&super::confirm::AnswerButton>,
        Option<&super::skinned::TitleBox>,
    ),
    trade: Option<&super::trade::Action>,
) -> bool {
    match target {
        ClickTarget::Done(key) => done_button(key, closes, trade, title_box),
        ClickTarget::TitleBox(key, close) => title_box
            .is_some_and(|title_box| title_box.window.key() == key && title_box.close == close),
        ClickTarget::Answer(yes) => answer.is_some_and(|answer| answer.0 == yes),
        ClickTarget::Training(TrainingClick::Row(index)) => {
            skill_row.is_some_and(|row| row.index == index)
        }
        ClickTarget::Training(TrainingClick::Language(language)) => skill_row.is_some_and(|row| {
            row.subject == eq_client_core::training::TrainingSubject::Language(language)
        }),
        ClickTarget::Training(TrainingClick::Skill(skill)) => skill_row.is_some_and(|row| {
            row.subject == eq_client_core::training::TrainingSubject::Skill(skill)
        }),
        ClickTarget::Training(TrainingClick::Train) => train,
        ClickTarget::Training(TrainingClick::Done) => {
            closes.is_some_and(|closes| closes.0 == super::windows::WindowId::Training)
        }
        _ => false,
    }
}

/// Whether a control of the track window or the skills picker is the one
/// a click names: a row of either list, or Track.
fn tracking_control(
    target: ClickTarget,
    (row, track, pick): (
        Option<&super::tracking::TrackRow>,
        bool,
        Option<&super::abilities::picker::PickRow>,
    ),
) -> bool {
    match target {
        ClickTarget::TrackRow(index) => row.is_some_and(|row| row.index == index),
        ClickTarget::Track => track,
        ClickTarget::SkillRow(index) => pick.is_some_and(|row| row.index == index),
        _ => false,
    }
}

/// Whether a spellbook control is the one a click names: a list row, a
/// skin place, a page arrow or an ordering button.
fn book_control(
    target: ClickTarget,
    (row, place, turns, edit): (
        Option<&super::spellbook::BookEntry>,
        Option<&super::spellbook::BookPlace>,
        Option<&super::spellbook::TurnsPages>,
        Option<&super::book_delete::Action>,
    ),
) -> bool {
    match target {
        ClickTarget::BookRow(number) => row.is_some_and(|row| row.0 == number),
        ClickTarget::BookPlace(number) => place.is_some_and(|place| place.0 == number),
        ClickTarget::BookPage(forward) => turns.is_some_and(|turns| turns.0 == forward),
        ClickTarget::BookEdit(wanted) => edit.is_some_and(|action| *action == book(wanted)),
        _ => false,
    }
}

/// The spellbook button a scripted `book_edit` names.
const fn book(edit: BookEdit) -> super::book_delete::Action {
    use super::book_delete::Action;
    match edit {
        BookEdit::Earlier => Action::Earlier,
        BookEdit::Later => Action::Later,
        BookEdit::Delete => Action::Select,
        BookEdit::Confirm => Action::Confirm,
        BookEdit::Cancel => Action::Cancel,
    }
}

/// The loot or merchant window's action a scripted click names.
const fn trading(click: TradeClick) -> super::trade::Action {
    use super::trade::Action;
    match click {
        TradeClick::Take(place) => Action::Take { place, auto: false },
        TradeClick::TakeAll => Action::TakeAll,
        TradeClick::EndLoot => Action::EndLoot,
        TradeClick::Buy(slot) => Action::Buy(slot),
        TradeClick::Sell(slot) => Action::Sell(slot),
        TradeClick::EndShop => Action::EndShop,
        TradeClick::Choose(slot) => Action::Choose(slot),
        TradeClick::BuyChosen => Action::BuyChosen,
        TradeClick::SellChosen => Action::SellChosen,
    }
}

/// Whether a control is the button in a window's own body that closes it:
/// one that only closes the window, or the loot or merchant window's Done,
/// which ends the loot or the shopping as it closes. The title bar's close
/// box closes it too, but is `close_box`'s.
fn done_button(
    key: &str,
    closes: Option<&super::skinned::Closes>,
    trade: Option<&super::trade::Action>,
    title_box: Option<&super::skinned::TitleBox>,
) -> bool {
    use super::trade::Action;
    use super::windows::WindowId;
    let window = match (closes, trade) {
        (Some(closes), _) => closes.0,
        (None, Some(Action::EndLoot)) => WindowId::Loot,
        (None, Some(Action::EndShop)) => WindowId::Merchant,
        _ => return false,
    };
    title_box.is_none() && window.key() == key
}

/// The control a click or a hold presses, or why the script stops: none is
/// visible, or a named skin button or slider is greyed out, with the reason
/// its hover gives.
fn reach(
    target: ClickTarget,
    buttons: &Buttons,
    layout: &Layout,
    needs: &Query<&crate::outbox::Needs>,
    world: &eq_client_core::world::ClientWorld,
) -> Result<Entity, String> {
    if let ClickTarget::MapControl(crate::map::MapControl::Marker {
        admission,
        id,
        revision,
    }) = target
    {
        // A marker names the spawn the report named, or none: a reused id
        // is refused, as for a click in the scene (checklist 6.589).
        if !world.in_world() || world.session_id() != Some(admission) {
            return Err("that marker was reported in another admission".to_owned());
        }
        if world
            .spawn(id)
            .is_none_or(|spawn| spawn.revision != revision)
        {
            return Err("that spawn is gone or has changed".to_owned());
        }
    }
    // A script answers a duel's card as the player does, Yes or No: what a
    // user can do, a script can (Adam, 11-23).
    let entity = find(target, buttons, layout).ok_or("click target is not visible")?;
    match (target, needs.get(entity)) {
        // A spellbook edit needs the session to offer moving or deleting;
        // P99 holds deletion back, and the script is told so, as the
        // greyed button tells a person.
        (ClickTarget::Button(..) | ClickTarget::BookEdit(_), Ok(needs))
            if !needs.offered(world) =>
        {
            Err(format!("that button is greyed out: {}", needs.reason()))
        }
        (ClickTarget::Slider(..), Ok(needs)) if !needs.offered(world) => {
            Err(format!("that slider is greyed out: {}", needs.reason()))
        }
        _ => Ok(entity),
    }
}

/// The frontmost visible matching control in an open window. A semantic
/// action can have more than one button, such as the spellbook entry in
/// the EQ menu and the spellbook button beside the gems. Query iteration
/// order must not send the pointer to a copy under the menu's dismiss shield.
#[allow(clippy::too_many_lines)] // One arm per kind of target.
fn find(target: ClickTarget, buttons: &Buttons, layout: &Layout) -> Option<Entity> {
    let mut found = None;
    for (
        entity,
        _,
        visibility,
        slot,
        scribe,
        (store, destroy, drop),
        (row, place, (turns, book_edit), spell_gem, hot_button),
        gem,
        trade,
        tint,
        (give, character, chat_tab),
        (coins, pick, arrow, amount),
        (selector, tab, ability, attack, slash, checkbox, join, filter),
        (
            slider,
            drop_down,
            choice,
            (
                dialog,
                page,
                combine,
                map,
                (raid_row, raid_action, shows, skin_id, tracking, report_box),
            ),
        ),
    ) in buttons
    {
        let matches = match target {
            ClickTarget::ActionsWindow => selector
                .is_some_and(|selector| selector.0 == super::windows::WindowId::ActionsWindow),
            ClickTarget::Toggle(key) => selector.is_some_and(|selector| selector.0.key() == key),
            // A tab of the window's own tab box, not one on its pages.
            ClickTarget::Tab(index) => tab.is_some_and(|tab| tab.depth == 0 && tab.index == index),
            ClickTarget::Ability(page, index) => ability.is_some_and(|button| {
                use super::abilities::Page;
                button.index == index
                    && button.page
                        == match page {
                            AbilityPage::Combat => Page::Combat,
                            AbilityPage::Abilities => Page::Abilities,
                        }
            }),
            ClickTarget::Attack => attack,
            ClickTarget::Slash(command) => slash.is_some_and(|button| button.0 == command),
            ClickTarget::GroupJoin => join,
            ClickTarget::Option(toggle) => checkbox.is_some_and(|checkbox| checkbox.0 == toggle),
            ClickTarget::Filter(category) => filter.is_some_and(|button| button.0 == category),
            ClickTarget::Slider(name, _) => slider.is_some_and(|slider| slider.sets == sets(name)),
            ClickTarget::KeyFilter => drop_down.is_some_and(|drop_down| {
                drop_down.choosing() == super::skinned::Choosing::KeyFilter
            }),
            ClickTarget::BugType => drop_down
                .is_some_and(|drop_down| drop_down.choosing() == super::skinned::Choosing::BugType),
            ClickTarget::ReportBox(report) => report_box.is_some_and(|boxed| boxed.0 == report),
            ClickTarget::Choice(index) => choice.is_some_and(|choice| choice.index == index),
            ClickTarget::Answer(_)
            | ClickTarget::Training(_)
            | ClickTarget::TitleBox(..)
            | ClickTarget::Done(_) => dialog_control(target, dialog, trade),
            ClickTarget::Page(forward) => page.is_some_and(|page| page.0 == forward),
            ClickTarget::Combine(slot) => combine.is_some_and(|combine| combine.0.0 == slot),
            ClickTarget::Map(action) => map.0.is_some_and(|button| *button == action),
            ClickTarget::MapControl(control) => {
                let (_, (watch, search, marker, target, landmark, style)) = map;
                crate::map::is_control(control, (watch, search, marker, target, landmark, style))
            }
            ClickTarget::Raid(click) => raid_action.is_some_and(|action| *action == raid(click)),
            ClickTarget::RaidRow(grouped, index) => raid_row.is_some_and(|row| {
                row.index == index && (row.list == super::raid::RaidList::Grouped) == grouped
            }),
            ClickTarget::TrackRow(_) | ClickTarget::Track | ClickTarget::SkillRow(_) => {
                tracking_control(target, tracking)
            }
            ClickTarget::Buff(long, index) => effects_button(shows, long, index),
            ClickTarget::Button(key, id) => {
                skin_id.is_some_and(|skin| skin.id == id && skin.window.key() == key)
            }
            ClickTarget::Scroll(key, up) => arrow.is_some_and(|arrow| {
                arrow.window.is_some_and(|window| window.key() == key) && arrow.up == up
            }),
            ClickTarget::Slot(number) => slot.is_some_and(|slot| slot.0.0 == number),
            ClickTarget::Scribe => scribe,
            ClickTarget::Store => store,
            ClickTarget::Destroy => destroy == Some(&super::inventory::destruction::Action::Select),
            ClickTarget::Drop => drop,
            ClickTarget::World { .. }
            | ClickTarget::Spawn { .. }
            | ClickTarget::Object { .. }
            | ClickTarget::Door { .. } => false,
            ClickTarget::BookRow(_)
            | ClickTarget::BookPlace(_)
            | ClickTarget::BookPage(_)
            | ClickTarget::BookEdit(_) => book_control(target, (row, place, turns, book_edit)),
            ClickTarget::SpellGem(number) => spell_gem.is_some_and(|gem| gem.0 == number),
            ClickTarget::HotButton(number) => hot_button.is_some_and(|slot| slot.0 == number),
            ClickTarget::MemorizeGem(number) => gem.is_some_and(|gem| gem.0 == number),
            ClickTarget::Trade(click) => trade == Some(&trading(click)),
            ClickTarget::Tint(number, color) => tint_control(tint, number, color),
            ClickTarget::Give => give,
            ClickTarget::ChatTab(_) | ClickTarget::CharacterList(_) => {
                listed_control(target, (character, chat_tab))
            }
            ClickTarget::Coins(place, coin) => {
                coins.is_some_and(|coins| coins.place == place && coins.coin == coin)
            }
            ClickTarget::Pick(PickButton::Amount) => amount,
            ClickTarget::Pick(button) => pick.is_some_and(|action| Some(*action) == picks(button)),
        };
        if matches && visibility.get() && displayed(entity, layout) {
            let stack = layout.get(entity).map_or(0, |(.., z)| z.map_or(0, |z| z.0));
            if found.is_none_or(|(front, _)| stack > front) {
                found = Some((stack, entity));
            }
        }
    }
    found.map(|(_, entity)| entity)
}

fn tint_control(
    action: Option<&super::inventory::colors::Action>,
    number: i32,
    color: Option<usize>,
) -> bool {
    use super::inventory::colors::Action;
    action.is_some_and(|action| match (action, color) {
        (Action::Toggle(slot), None) => slot.0 == number,
        (Action::Set(slot, index), Some(color)) => slot.0 == number && *index == color,
        _ => false,
    })
}

/// Whether a control is this button of the skin's effects windows: the
/// lasting one, or the short one.
fn effects_button(shows: Option<&super::skinned::Shows>, long: bool, index: u32) -> bool {
    use eq_client_core::buffs::EffectWindow;
    let window = if long {
        EffectWindow::Long
    } else {
        EffectWindow::Short
    };
    shows == Some(&super::skinned::Shows::Buff(window, index))
}

/// What a slider a script names sets.
const fn sets(name: SliderClick) -> super::skinned::Sets {
    use super::skinned::Sets;
    match name {
        SliderClick::Level(level) => Sets::Level(level),
        SliderClick::Quantity => Sets::Quantity,
    }
}

/// What a quantity picker's button a script names does to the amount; the
/// number box does nothing to it.
const fn picks(button: PickButton) -> Option<super::inventory::SplitAction> {
    use super::inventory::SplitAction;
    Some(match button {
        PickButton::Less => SplitAction::Less,
        PickButton::More => SplitAction::More,
        PickButton::Min => SplitAction::Minimum,
        PickButton::Max => SplitAction::Maximum,
        PickButton::Confirm => SplitAction::Confirm,
        PickButton::Cancel => SplitAction::Cancel,
        PickButton::Amount => return None,
    })
}

/// Where a glide of the script pointer stands after a frame.
enum Glided {
    /// It is still on its way.
    Moving,
    /// It is over, with the control the pointer ended over, if any.
    Over(Option<Entity>),
}

/// One frame of the script pointer's glide to the middle of `target`, begun
/// on the first from where the pointer rests: it moves the pointer and
/// gives the control under it the hover a `hover` step gives.
fn glide(
    script: &mut Script,
    (target, now): (Entity, Duration),
    (aim, commands): (&mut pointer::Aim, &mut Commands),
    buttons: &mut Buttons,
) -> Glided {
    let glide = *script.glide.get_or_insert_with(|| pointer::Glide {
        from: aim.at(),
        began: now,
        target,
        at: None,
    });
    let elapsed = now.saturating_sub(glide.began);
    // A control that moves as the pointer heads for it is followed.
    let to = glide
        .at
        .or_else(|| aim.middle(glide.target))
        .unwrap_or(glide.from);
    let at = pointer::glide_at(glide.from, to, elapsed);
    aim.place(commands, at);
    let over = aim.under(at);
    point(script, over, commands, buttons);
    if elapsed < pointer::GLIDE {
        return Glided::Moving;
    }
    script.glide = None;
    Glided::Over(over)
}

/// One frame of scrolling `target` into view in the nearest list above it
/// that the wheel scrolls, as a player scrolls a list before clicking a row
/// it hides: true once the control shows whole in the list, at once when it
/// already does or lies in no such list. The script pointer first glides
/// just inside the list's edge nearest the control, then the wheel turns a
/// notch a frame toward it; a notch that leaves the list where it was, with
/// the control still not whole in view, is why the script stops.
fn scroll_to(
    script: &mut Script,
    (target, now): (Entity, Duration),
    (aim, commands): (&mut pointer::Aim, &mut Commands),
    buttons: &mut Buttons,
) -> Result<bool, String> {
    let Some(list) = script
        .scrolling
        .map(|scrolling| scrolling.list)
        .or_else(|| aim.wheel_list(target))
    else {
        return Ok(true);
    };
    let (Some(row), Some(view)) = (aim.rect(target), aim.rect(list)) else {
        return Ok(true);
    };
    // The wheel scrolls up and down, so only how high the control lies counts.
    let shows = row.min.y >= view.min.y - 0.5 && row.max.y <= view.max.y + 0.5;
    let up = row.min.y < view.min.y;
    if script.scrolling.is_none() {
        if shows {
            return Ok(true);
        }
        let x = row
            .center()
            .x
            .min(view.max.x - pointer::EDGE)
            .max(view.min.x + pointer::EDGE);
        let y = if up {
            view.min.y + pointer::EDGE
        } else {
            view.max.y - pointer::EDGE
        };
        script.scrolling = Some(pointer::Scrolling { list, before: None });
        script.glide = Some(pointer::Glide {
            from: aim.at(),
            began: now,
            target: list,
            at: Some(Vec2::new(x, y)),
        });
    }
    if script.glide.is_some()
        && matches!(
            glide(script, (list, now), (aim, commands), buttons),
            Glided::Moving
        )
    {
        return Ok(false);
    }
    if shows {
        script.scrolling = None;
        return Ok(true);
    }
    let scrolled = aim.scrolled(list);
    let Some(scrolling) = script.scrolling.as_mut() else {
        return Ok(true);
    };
    if scrolling
        .before
        .is_some_and(|before| before.to_bits() == scrolled.to_bits())
    {
        return Err("the target can't be scrolled into view".to_owned());
    }
    scrolling.before = Some(scrolled);
    let pixels = crate::windows::pointer::LINE_PIXELS;
    script.notch = Some((list, if up { pixels } else { -pixels }));
    Ok(false)
}

/// Rests the script pointer's hover on `over`, as a `hover` step rests it,
/// and clears the hover of the control it leaves.
fn point(
    script: &mut Script,
    over: Option<Entity>,
    commands: &mut Commands,
    buttons: &mut Buttons,
) {
    if script.pointed != over {
        if let Some(left) = script.pointed
            && let Ok((_, mut interaction, ..)) = buttons.get_mut(left)
            && *interaction == Interaction::Hovered
        {
            *interaction = Interaction::None;
        }
        if let Some(entered) = over {
            commands
                .entity(entered)
                .remove::<super::tooltip::ScriptPressed>();
        }
        script.pointed = over;
    }
    if let Some(over) = over
        && let Ok((_, mut interaction, ..)) = buttons.get_mut(over)
    {
        interaction.set_if_neq(Interaction::Hovered);
    }
}

/// A click on a thing in the scene (checklist 6.587): what it names,
/// where it has got to, where the script pointer is once it is on its way,
/// and how many clicks remain (a door takes two).
#[derive(Clone, Copy, Debug)]
struct SceneClick {
    thing: crate::target::Thing,
    stage: SceneStage,
    at: Option<Vec2>,
    clicks: u8,
}

/// Where a scene click has got to, frame by frame.
#[derive(Clone, Copy, Debug, PartialEq)]
enum SceneStage {
    /// Waiting for the scene's pick to say where the thing shows.
    Aiming,
    /// The pointer on its way: from, to (following a moving thing), since.
    Gliding(Vec2, Vec2, Duration),
    /// The button went down last frame.
    Pressed,
    /// The button came up last frame.
    Released,
}

impl SceneClick {
    fn new(thing: crate::target::Thing) -> Self {
        Self {
            thing,
            stage: SceneStage::Aiming,
            at: None,
            clicks: if matches!(thing, crate::target::Thing::Door(_)) {
                2
            } else {
                1
            },
        }
    }
}

/// One frame of a scene click under way (checklist 6.587), through the
/// scene's own pick: it aims where the pick names the thing, glides there,
/// presses as a person does, and lets go; a door takes a second click on
/// the same point. Ok(true) once done; Err(reason) when the pick names
/// something else, or nothing takes the press, and nothing was done.
fn scene_frame(
    script: &mut Script,
    (step, began, now): (&Step, Duration, Duration),
    (keys, mouse): (&mut Keyboard, &mut ButtonInput<MouseButton>),
    (aim, commands): (&mut pointer::Aim, &mut Commands),
    scene: &mut crate::target::ScenePointer,
) -> Result<bool, String> {
    let Some(mut click) = script.scene else {
        return Ok(true);
    };
    let refused = scene.refused.take();
    let acted = std::mem::take(&mut scene.acted);
    let verdict = scene.aim.take();
    match click.stage {
        SceneStage::Aiming => match verdict {
            None if now.saturating_sub(began) > MAX_WAIT => {
                return Err(click.thing.covered().to_owned());
            }
            None => {}
            Some(Err(reason)) => return Err(reason),
            Some(Ok(to)) => {
                let from = aim.at();
                aim.place(commands, from);
                click.at = Some(from);
                click.stage = SceneStage::Gliding(from, to, now);
            }
        },
        SceneStage::Gliding(from, to, since) => {
            // A thing that moves as the pointer heads for it is followed.
            let to = match &verdict {
                Some(Ok(point)) => *point,
                _ => to,
            };
            let elapsed = now.saturating_sub(since);
            let at = pointer::glide_at(from, to, elapsed);
            aim.place(commands, at);
            click.at = Some(at);
            click.stage = SceneStage::Gliding(from, to, since);
            if elapsed >= pointer::GLIDE {
                // Checked again where it lands, before the press.
                match verdict {
                    Some(Ok(_)) => {}
                    Some(Err(reason)) => return Err(reason),
                    None => return Err(click.thing.covered().to_owned()),
                }
                scene_press(script, step, keys, mouse);
                click.stage = SceneStage::Pressed;
            }
        }
        SceneStage::Pressed => {
            if let Some(reason) = refused {
                return Err(reason);
            }
            if !acted {
                // A window, a drag or a held key took the press, as it
                // would a person's.
                return Err(click.thing.covered().to_owned());
            }
            script.release_button(keys, mouse);
            click.stage = SceneStage::Released;
        }
        SceneStage::Released => {
            if let Some(reason) = refused {
                return Err(reason);
            }
            click.clicks = click.clicks.saturating_sub(1);
            if click.clicks == 0 {
                script.release_step(keys, mouse);
                return Ok(true);
            }
            // The door's second click, on the same point.
            scene_press(script, step, keys, mouse);
            click.stage = SceneStage::Pressed;
        }
    }
    script.scene = Some(click);
    Ok(false)
}

/// Presses the step's button for a scene click, with its modifiers held
/// down from the first press until the click is done.
fn scene_press(
    script: &mut Script,
    step: &Step,
    keys: &mut Keyboard,
    mouse: &mut ButtonInput<MouseButton>,
) {
    let button = if matches!(
        step,
        Step::RightClick(_) | Step::ClickWith { right: true, .. }
    ) {
        MouseButton::Right
    } else {
        MouseButton::Left
    };
    if let Step::ClickWith {
        keys: modifiers, ..
    } = step
        && script.held.is_empty()
    {
        for key in modifiers {
            keys.press(*key);
        }
        script.held.clone_from(modifiers);
    }
    keys.mark_pointer(button, None);
    mouse.press(button);
    script.clicked = Some(button);
}

/// The thing a scene target names, if the world still holds it as
/// reported; otherwise why the click is refused before anything moves.
fn scene_thing(
    target: ClickTarget,
    world: &eq_client_core::world::ClientWorld,
) -> Option<Result<crate::target::Thing, &'static str>> {
    use crate::target::Thing;
    let (admission, thing, known) = match target {
        ClickTarget::World { admission, x, y } => (admission, Thing::World(x, y), true),
        ClickTarget::Spawn {
            admission,
            id,
            revision,
        } => (
            admission,
            Thing::Spawn(id),
            world
                .spawn(id)
                .is_some_and(|spawn| spawn.revision == revision),
        ),
        ClickTarget::Object { admission, drop_id } => (
            admission,
            Thing::Object(drop_id),
            world.objects().entries().contains_key(&drop_id),
        ),
        ClickTarget::Door { admission, id } => (
            admission,
            Thing::Door(id),
            world.doors().entries().contains_key(&id),
        ),
        _ => return None,
    };
    Some(
        if !world.in_world() || world.session_id() != Some(admission) {
            Err("that scene target was reported in another admission")
        } else if known {
            Ok(thing)
        } else {
            Err(match thing {
                Thing::World(..) => "that world point is unavailable",
                Thing::Spawn(_) => "that spawn is gone or has changed",
                Thing::Object(_) => "that object is not in this zone's list",
                Thing::Door(_) => "that door is not in this zone's list",
            })
        },
    )
}

/// Lends the scene the script's pointer for the frame while a scene click
/// is under way; any other frame, including the first after a run stops or
/// fails, the scene reads the real pointer and nothing of the click is left.
pub(super) fn lease_scene(
    script: Option<Res<Script>>,
    scene: Option<ResMut<crate::target::ScenePointer>>,
) {
    let Some(mut scene) = scene else {
        return;
    };
    let request = script
        .and_then(|script| script.scene)
        .map(|click| crate::target::SceneRequest {
            thing: click.thing,
            at: click.at,
        });
    if request.is_some() {
        scene.request = request;
    } else if scene.request.is_some()
        || scene.aim.is_some()
        || scene.refused.is_some()
        || scene.acted
    {
        *scene = crate::target::ScenePointer::default();
    }
}

/// A click's aim this frame: none while the control the click names is
/// scrolled into view (see [`scroll_to`]) and the script pointer glides to
/// it, then that control, once the pointer has ended over it; or why the
/// script stops: the control is out of reach as [`reach`] says, cannot be
/// scrolled into view, or another control covers it where the pointer ends.
fn aim_click(
    script: &mut Script,
    (target, now): (ClickTarget, Duration),
    (aim, commands): (&mut pointer::Aim, &mut Commands),
    (buttons, layout, needs): (&mut Buttons, &Layout, &Query<&crate::outbox::Needs>),
    world: &eq_client_core::world::ClientWorld,
) -> Result<Option<Entity>, String> {
    let heading = if let Some(glide) = script.glide.filter(|_| script.scrolling.is_none()) {
        glide.target
    } else {
        let entity = reach(target, buttons, layout, needs, world)?;
        if !scroll_to(script, (entity, now), (&mut *aim, &mut *commands), buttons)? {
            return Ok(None);
        }
        entity
    };
    let Glided::Over(over) = glide(script, (heading, now), (&mut *aim, &mut *commands), buttons)
    else {
        return Ok(None);
    };
    // The click lands as it did without a pointer to glide, on the control
    // found as it lands, only if the pointer is over it.
    let entity = reach(target, buttons, layout, needs, world)?;
    if over == Some(entity) {
        Ok(Some(entity))
    } else {
        aim.report_cover(entity);
        Err("the click target is covered".to_owned())
    }
}

/// Marks a found control pressed, a slider where the setting is to go; the
/// focus system clears it next frame. No pointer rests on it, so it shows no
/// tooltip.
fn press(
    commands: &mut Commands,
    entity: Entity,
    target: ClickTarget,
    buttons: &mut Buttons,
    pointers: &mut Pointers,
) {
    commands
        .entity(entity)
        .insert(super::tooltip::ScriptPressed);
    let Ok((_, mut interaction, .., (slider, ..))) = buttons.get_mut(entity) else {
        return;
    };
    if let (ClickTarget::Slider(_, percent), Some(slider), Ok(mut pointer)) =
        (target, slider, pointers.get_mut(entity))
    {
        pointer.normalized = Some(Vec2::new(slider.across(f32::from(percent) / 100.0), 0.0));
    }
    *interaction = Interaction::Pressed;
}

/// Whether a node and every node above it are laid out, as a pointer needs
/// to reach it.
fn displayed(entity: Entity, layout: &Layout) -> bool {
    let mut next = Some(entity);
    while let Some((node, parent, _)) = next.and_then(|entity| layout.get(entity).ok()) {
        if node.display == Display::None {
            return false;
        }
        next = parent.map(ChildOf::parent);
    }
    true
}

/// Logs the doors nearest where a partial route ends, the likeliest reason it
/// ends short.
fn log_partial_route(online: &super::online::OnlineState, end: Vec3) {
    // Renderer (EQ y, EQ z, -EQ x) back to EQ x, y, z.
    let end = Vec3::new(-end.z, end.x, end.y);
    let mut doors: Vec<_> = online
        .world()
        .doors()
        .entries()
        .values()
        .map(|door| {
            let at = Vec3::new(door.position.x, door.position.y, door.position.z);
            (at.distance(end), door)
        })
        .collect();
    doors.sort_by(|a, b| a.0.total_cmp(&b.0));
    for (distance, door) in doors.into_iter().take(5) {
        info!(
            id = door.id,
            model = %door.model,
            open_type = door.open_type,
            incline = door.incline,
            action = ?door.action,
            x = door.position.x,
            y = door.position.y,
            z = door.position.z,
            distance,
            "Script route doors"
        );
    }
}

/// How long a clicked door may take to start opening before the walk treats
/// it as locked: longer than any server's answer to a click.
const DOOR_WAIT: Duration = Duration::from_secs(3);
/// How long an opened passage may take to finish its drawn motion, and may still
/// block the way after the walk has searched around it once: the swing, a
/// quarter turn in 0.8 s at the program's rate (read R49-28b), and a second
/// to spare.
const DOOR_SWING: Duration = Duration::from_millis(1800);
/// Clicks one door may take in one walk: the first, and one more if it shut
/// again before the walker got through.
const DOOR_CLICKS: u8 = 2;

/// How often a walk's follower trace logs where it heads, at debug level.
const TRACE_EVERY: Duration = Duration::from_secs(1);

/// Where a walk last headed: the waypoint it steered toward and that
/// waypoint's index in the last search's waypoints, how many were left, and
/// the route distance still to cover.
#[derive(Clone, Copy, Debug)]
struct Following {
    toward: Vec3,
    index: usize,
    ahead: usize,
    left: f32,
    /// When the follower trace last logged.
    traced: Option<Duration>,
}

/// A renderer point as EQ x, y, z, as the server and the client's own
/// reports give positions.
fn eq_point(point: Vec3) -> [f32; 3] {
    let at = eq_client_core::world_position(point.to_array(), 0.0);
    [at.x, at.y, at.z]
}

/// The line a walk logs when following stops shortening its route: where it
/// stands, where it last headed, and what the movement samples of the last
/// second asked and moved, so one line tells a blocked walker (asked, not
/// moved) from one going round in place (moved, not net) or one not asked to
/// move at all.
fn log_stall(
    again: bool,
    (feet, height): (Vec3, f32),
    following: Option<Following>,
    controls: &super::motion::Controls,
    world: &eq_client_core::movement::CollisionWorld,
) {
    let refused = controls.refused.as_deref();
    let now = std::time::Instant::now();
    let motion = controls.recent.last_second(now);
    let stance = Stance::at(world, controls, (feet, height), now);
    let feet = eq_point(feet);
    let toward = following.map(|following| eq_point(following.toward));
    let index = following.map(|following| following.index);
    let ahead = following.map(|following| following.ahead);
    let left = following.map(|following| following.left);
    let (samples, asked, moved, net) = (motion.samples, motion.asked, motion.moved, motion.net);
    if again {
        info!(
            ?refused,
            ?feet,
            ?toward,
            ?index,
            ?ahead,
            ?left,
            samples,
            asked,
            moved,
            net,
            ?stance,
            "Script walk stalled; searching again from here"
        );
    } else {
        info!(
            ?refused,
            ?feet,
            ?toward,
            ?index,
            ?ahead,
            ?left,
            samples,
            asked,
            moved,
            net,
            ?stance,
            "Script walk stalled after searching again"
        );
    }
}

/// How the player stands as the movement controller sees it, for the stall
/// lines: whether it falls and how far it has, the floor under it, the
/// zone's liquids there, and how long since a sample went out and since the
/// session answered one.
#[derive(Debug)]
#[allow(
    dead_code,
    reason = "the fields are read through Debug, in the stall lines"
)]
struct Stance {
    /// Upward velocity while the session simulates falls; None when it
    /// doesn't.
    velocity: Option<f32>,
    /// How far the feet have come down from the highest they were since
    /// they left the ground; None while they stand on it.
    fallen: Option<f32>,
    /// The floor the next step stands the feet on, in EQ z; None means it
    /// falls.
    support: Option<f32>,
    /// Where the feet come to rest below them, in EQ x, y, z.
    rest: Option<[f32; 3]>,
    /// Whether they are in deep water or lava, and whether coming to rest
    /// stays clear of both.
    submerged: bool,
    dry: bool,
    /// Whether a sample is out awaiting its answer, and why the latest
    /// frame sent none.
    waiting: bool,
    held: Option<super::motion::Held>,
    /// Seconds since the latest sample went out, since the session last
    /// answered one, and since the last sample the controls count as
    /// accepted (an answer, or a prediction paused).
    since_sent: Option<f32>,
    since_answer: Option<f32>,
    since_accepted: f32,
}

impl Stance {
    fn at(
        world: &eq_client_core::movement::CollisionWorld,
        controls: &super::motion::Controls,
        (feet, height): (Vec3, f32),
        now: std::time::Instant,
    ) -> Self {
        let since = |at: std::time::Instant| now.saturating_duration_since(at).as_secs_f32();
        let view = world.guard_view(feet, height);
        let airborne = controls.airborne.as_ref();
        Self {
            velocity: airborne.map(eq_client_core::movement::AirborneController::velocity),
            fallen: airborne
                .and_then(eq_client_core::movement::AirborneController::peak)
                .map(|peak| peak - feet.y),
            support: world
                .support(feet)
                .map(|floor| eq_point(Vec3::new(feet.x, floor, feet.z))[2]),
            rest: view.rest.map(eq_point),
            submerged: view.submerged,
            dry: view.dry,
            waiting: controls.waiting(),
            held: controls.held,
            since_sent: controls.last_sent.map(since),
            since_answer: controls.last_answer.map(since),
            since_accepted: since(controls.last_accepted),
        }
    }
}

/// How long a following walk may see no movement sample sent before it
/// says why.
const QUIET: std::time::Duration = std::time::Duration::from_secs(1);

/// Since when a following walk has seen no sample sent, and whether it has
/// said so for this pause.
#[derive(Clone, Copy)]
struct Quiet {
    since: std::time::Instant,
    said: bool,
}

/// Says once per pause, when a walk following its route has had no movement
/// sample sent for over [`QUIET`], why the latest frame held one back.
fn log_quiet(
    quiet: &mut Option<Quiet>,
    controls: &super::motion::Controls,
    now: std::time::Instant,
) {
    let mark = quiet.get_or_insert(Quiet {
        since: now,
        said: false,
    });
    if let Some(sent) = controls.last_sent.filter(|sent| *sent > mark.since) {
        *mark = Quiet {
            since: sent,
            said: false,
        };
    }
    let quiet_for = now.saturating_duration_since(mark.since);
    if !mark.said && quiet_for > QUIET {
        mark.said = true;
        info!(
            reason = ?controls.held,
            seconds = quiet_for.as_secs_f32(),
            waiting = controls.waiting(),
            speed = ?controls.speed,
            "Script walk samples paused"
        );
    }
}

/// A walk waiting on a closed door across its next leg.
#[derive(Clone, Copy, Debug, PartialEq)]
struct DoorWait {
    id: u8,
    /// When the walk first clicked it.
    asked: Option<Duration>,
    /// When the walk last clicked it, and when it was then seen opening.
    clicked: Option<Duration>,
    opened: Option<Duration>,
    clicks: u8,
    /// Whether the walk has searched again around the door as it stands open.
    rerouted: bool,
}

/// What the walk does at a closed door this frame.
#[derive(Debug, PartialEq)]
enum DoorAction {
    Click,
    Wait,
    /// The door stands open but its leaf is in the way: search again from
    /// here, around it, as a player steps round a door that swung toward them.
    Reroute,
    /// The door is a wall for this route, for this reason.
    Refuse(&'static str),
}

impl DoorWait {
    const fn new(id: u8) -> Self {
        Self {
            id,
            asked: None,
            clicked: None,
            opened: None,
            clicks: 0,
            rerouted: false,
        }
    }

    /// `open` is the door's state as drawn (None when unknown); a click is sent
    /// only to a door shown shut, since a click toggles it. `hinge` is how far
    /// its leaf is drawn swung open, 0 to 1 (None when it is not drawn): the
    /// walk searches round an open door only once the leaf it walks against
    /// stands fully open, however slowly the frames swing it.
    fn act(
        &mut self,
        open: Option<bool>,
        hinge: Option<f32>,
        within_use: bool,
        now: Duration,
    ) -> DoorAction {
        match open {
            None => DoorAction::Refuse("its state is unknown"),
            Some(true) => {
                let since = now.saturating_sub(*self.opened.get_or_insert(now));
                let swung = hinge.is_none_or(|hinge| hinge >= 1.0);
                if swung && !self.rerouted {
                    self.rerouted = true;
                    DoorAction::Reroute
                } else if since < DOOR_SWING {
                    DoorAction::Wait
                } else if self.rerouted {
                    DoorAction::Refuse("it opened but still blocks the way")
                } else {
                    DoorAction::Refuse("it never finished swinging")
                }
            }
            Some(false) => match (self.clicked, self.opened) {
                (Some(clicked), None) if now.saturating_sub(clicked) >= DOOR_WAIT => {
                    DoorAction::Refuse("it did not open")
                }
                (Some(_), None) => DoorAction::Wait,
                _ if self.clicks >= DOOR_CLICKS => DoorAction::Refuse("it shut again"),
                _ if !within_use => DoorAction::Refuse("it is out of reach"),
                _ => {
                    self.clicks += 1;
                    self.asked.get_or_insert(now);
                    self.clicked = Some(now);
                    self.opened = None;
                    // Each opening gets its own step round the leaf.
                    self.rerouted = false;
                    DoorAction::Click
                }
            },
        }
    }
}

/// What planned a route, as the route trace line names it.
struct Planned {
    planner: &'static str,
    legs: usize,
    clear: usize,
    drops: usize,
    repaired: usize,
    fallback: &'static str,
}

impl Planned {
    fn of(planned: Option<&eq_client_core::movement::Planned>) -> Self {
        use eq_client_core::movement::{Fallback, Planned as By};
        match planned {
            Some(By::Mesh {
                legs,
                clear,
                drops,
                repaired,
                fallback,
                ..
            }) => Self {
                planner: "mesh",
                legs: *legs,
                clear: *clear,
                drops: *drops,
                repaired: repaired.len(),
                fallback: match fallback {
                    None => "none",
                    Some(Fallback::OffMesh) => "off_mesh",
                    Some(Fallback::OtherIsland) => "other_island",
                    Some(Fallback::NoCorridor) => "no_corridor",
                    Some(Fallback::Leg { .. }) => "leg",
                },
            },
            Some(By::Grid) | None => Self {
                planner: "grid",
                legs: 0,
                clear: 0,
                drops: 0,
                repaired: 0,
                fallback: "none",
            },
        }
    }
}

/// The modeled passage doors a walk may open, open or shut now: a route consults
/// them only where one blocks a step, and the walk clicks only a shut one.
fn openable_doors(online: &super::online::OnlineState) -> Vec<u8> {
    online
        .world()
        .doors()
        .entries()
        .values()
        .filter(|door| {
            online.world().doors().supports_use(door.id)
                && super::doors::route_usable(door, online.world().generation())
        })
        .map(|door| door.id)
        .collect()
}

/// The player's feet at its accepted position and the goal's position, in
/// render coordinates: the world object `object` names, or else the
/// target's soles, as [`spawn_goal`] finds them on `floors`.
fn walk_ends(
    online: &super::online::OnlineState,
    client: eq_client_assets::ui::InstalledClient,
    body: super::PlayerBody,
    object: Option<u32>,
    place: Option<&walking::PlaceGoal>,
    floors: Option<&eq_client_core::movement::CollisionWorld>,
    target: Option<u16>,
) -> Option<(Vec3, Vec3)> {
    let world = online.world();
    let player = world.player()?;
    let goal = if let Some(place) = place {
        place.current(online)?
    } else if let Some(drop_id) = object {
        Vec3::from_array(eq_client_core::render_position(
            world.objects().entries().get(&drop_id)?.position,
        ))
    } else {
        let target = &target
            .or(world.target().selected)
            .and_then(|id| world.spawn(id))?
            .state;
        spawn_goal(
            floors,
            Vec3::from_array(eq_client_core::render_position(target.position)),
            super::entities::Drawn::of(client, world, (target.race, target.gender, target.size)),
        )
    };
    let origin = Vec3::from_array(eq_client_core::render_position(player.position));
    Some((origin - Vec3::Y * body.feet_offset, goal))
}

/// Where a walk to a spawn reported at `reported` (its body's middle, in
/// render coordinates) aims: its soles, where the client draws a standing
/// one, by [`eq_client_core::drawn_feet_offset`] and then onto the floor of
/// `floors` by [`eq_client_core::grounded_soles`]. Inferred, as those are:
/// item 6.231.
fn spawn_goal(
    floors: Option<&eq_client_core::movement::CollisionWorld>,
    reported: Vec3,
    drawn: super::entities::Drawn,
) -> Vec3 {
    let soles = reported - Vec3::Y * drawn.feet();
    floors.map_or(soles, |floors| {
        Vec3::new(
            soles.x,
            eq_client_core::grounded_soles(floors, soles, drawn.size),
            soles.z,
        )
    })
}

/// The zone's nearest world container of a tradeskill kind to the player.
fn nearest_station(online: &super::online::OnlineState, kind: u8) -> Option<u32> {
    let world = online.world();
    if !crate::outbox::offered(world, eq_client_core::Capability::WorldContainers) {
        return None;
    }
    let player = world.player()?;
    eq_client_core::ground::nearest_container(world.objects(), kind, player.position)
        .map(|object| object.drop_id)
}

/// Whether a `walk object` step is done at a flat `distance` from its object:
/// within `range` it is; short of it, the end of a partial route or running
/// out of time stops the script, since a later step such as `press f` would
/// act on nothing.
fn object_walk_end(
    distance: f32,
    range: f32,
    arrived: bool,
    out_of_time: bool,
) -> Result<bool, String> {
    if distance <= range {
        Ok(true)
    } else if arrived {
        Err(format!(
            "walk object ended {distance:.1} from its object; no walkable path reaches it"
        ))
    } else if out_of_time {
        Err("walk object ran out of time".to_owned())
    } else {
        Ok(false)
    }
}

/// Points the camera from the player toward the target and returns the flat
/// distance between them, or None without a player and a known target.
fn face(
    online: &super::online::OnlineState,
    players: &Query<&Transform, With<super::Player>>,
    cameras: &mut Query<&mut super::OrbitCamera>,
) -> Option<f32> {
    let spawn = online
        .world()
        .target()
        .selected
        .and_then(|id| online.world().spawn(id).map(|spawn| &spawn.state))?;
    face_toward(spawn.position, players, cameras)
}

/// Continuous guidance requests a normal turn, leaving the camera to its owner.
fn guide_target(
    script: &mut Script,
    online: &super::online::OnlineState,
    players: &Query<&Transform, With<super::Player>>,
) -> Option<f32> {
    let spawn = online
        .world()
        .target()
        .selected
        .and_then(|id| online.world().spawn(id))?;
    guide_toward(script, spawn.state.position, players)
}

fn guide_object(
    script: &mut Script,
    online: &super::online::OnlineState,
    players: &Query<&Transform, With<super::Player>>,
) -> Option<f32> {
    let object = online
        .world()
        .objects()
        .entries()
        .get(&script.approached?)?;
    guide_toward(script, object.position, players)
}

fn guide_toward(
    script: &mut Script,
    position: eq_client_core::WorldPosition,
    players: &Query<&Transform, With<super::Player>>,
) -> Option<f32> {
    let transform = players.single().ok()?;
    let to = Vec3::from_array(eq_client_core::render_position(position)) - transform.translation;
    let flat = Vec2::new(to.x, to.z);
    script.guidance =
        (flat.length() > f32::EPSILON).then(|| eq_client_core::world_heading(flat.x.atan2(flat.y)));
    Some(flat.length())
}

/// Points the camera from the player toward a position and returns the flat
/// distance between them, or None without a player.
fn face_toward(
    position: eq_client_core::WorldPosition,
    players: &Query<&Transform, With<super::Player>>,
    cameras: &mut Query<&mut super::OrbitCamera>,
) -> Option<f32> {
    let transform = players.single().ok()?;
    let to = Vec3::from_array(eq_client_core::render_position(position)) - transform.translation;
    let flat = Vec2::new(to.x, to.z);
    if flat.length() > f32::EPSILON {
        for mut camera in cameras.iter_mut() {
            camera.yaw = super::behind(flat.x.atan2(flat.y));
        }
    }
    Some(flat.length())
}

/// Whether what a wait step waits for has arrived: the character list, or
/// the player in a zone, the one named if any, with the loading screen
/// lifted so the next step acts on the zone and not on the cover.
fn arrived(step: &Step, online: &super::online::OnlineState, covered: bool) -> bool {
    let world = online.world();
    let in_zone = world.connected() && world.player().is_some() && !covered;
    match step {
        // The character list once the player is out of the world: a camp
        // waits for its logout, not the list left from before.
        Step::WaitSelect => online.selection.is_some() && world.player().is_none(),
        Step::WaitZone(zone) => in_zone && world.zone() == *zone,
        _ => in_zone,
    }
}

/// Whether the spawn a `wait_dead` step waits on has fallen: an NPC's
/// corpse now, which the servers leave under the dying NPC's own spawn ID,
/// or gone from the zone. With nothing targeted as the step started, or
/// once its time is up, the script stops for the reason given.
fn fallen(
    world: &eq_client_core::world::ClientWorld,
    awaited: Option<u16>,
    elapsed: Duration,
    limit: Duration,
) -> Result<bool, &'static str> {
    let Some(awaited) = awaited else {
        return Err("wait_dead needs a target");
    };
    if world
        .spawn(awaited)
        .is_none_or(|spawn| spawn.state.kind == eq_client_core::SpawnKind::NpcCorpse)
    {
        Ok(true)
    } else if elapsed > limit {
        Err("the target did not die in time")
    } else {
        Ok(false)
    }
}

/// What a `chase` step does on one frame.
#[derive(Debug, PartialEq)]
enum Chase {
    /// The target died or left the zone: the chase is over.
    Caught,
    /// The time ran out with the target still alive: the chase is over.
    OutOfTime,
    /// Keep after the target, facing where it is drawn now.
    Aim(eq_client_core::WorldPosition),
}

/// One frame of a `chase` step. A chase ends only on the target's death,
/// its leaving the zone, or the time limit; otherwise it aims where the
/// target is drawn: its last report carried on as the generation's program
/// carries it, from when that report was first seen.
fn chase(
    world: &eq_client_core::world::ClientWorld,
    awaited: Option<u16>,
    seen: &mut Option<(eq_client_core::WorldPosition, Duration)>,
    elapsed: Duration,
    limit: Duration,
) -> Result<Chase, &'static str> {
    let Some(id) = awaited else {
        return Err("chase needs a target");
    };
    let spawn = match world.spawn(id) {
        Some(spawn) if spawn.state.kind != eq_client_core::SpawnKind::NpcCorpse => &spawn.state,
        _ => return Ok(Chase::Caught),
    };
    if elapsed >= limit {
        return Ok(Chase::OutOfTime);
    }
    let since = match *seen {
        Some((position, at)) if position == spawn.position => at,
        _ => {
            *seen = Some((spawn.position, elapsed));
            elapsed
        }
    };
    Ok(Chase::Aim(eq_client_core::entities::carried(
        world.generation(),
        spawn,
        elapsed.saturating_sub(since),
    )))
}

/// Whether a chase moves forward: only while its target is beyond the distance.
/// Within it the player stands, auto-attack doing the rest.
fn runs(distance: Option<f32>, range: f32) -> bool {
    distance.is_some_and(|distance| distance > range)
}

#[cfg(test)]
mod tests {
    use eq_client_core::confirmations::DuelCommand;
    use eq_client_core::exchange::TradeCommand;
    use eq_client_core::inventory::InventoryCommand;
    use eq_client_core::movement::MotionCommand;
    use eq_client_core::{
        loot::LootCommand,
        stamp::{Stamp, Stamped},
    };
    use eq_client_core::{stamp::Admitted, targets::TargetAnswer};
    mod background_pointer;
    mod exchange_buttons;
    mod private;
    mod semantic;
    mod world_input;
    use super::*;
    use eq_client_assets::ui::InstalledClient;

    #[test]
    fn an_aa_step_posts_one_command_for_this_admission() {
        use eq_client_core::ClientCommand;
        use parse::AaRequest;
        let mut online = crate::online::OnlineState::new(true);
        let (tx, rx) = std::sync::mpsc::sync_channel(4);
        let outbox = crate::outbox::Outbox::new(Some(tx));
        // Before admission nothing leaves.
        assert!(aa_request(AaRequest::Train(42), None, &outbox, &online).is_err());
        assert!(rx.try_recv().is_err());
        crate::online::testing::admit(&mut online, 3, crate::online::testing::player(7));
        for (request, expected) in [
            (
                AaRequest::Train(42),
                AdvancementCommand::Train { rank_id: 42 },
            ),
            (
                AaRequest::Activate(42),
                AdvancementCommand::Activate {
                    rank_id: 42,
                    target: None,
                },
            ),
            (
                AaRequest::Split(0),
                AdvancementCommand::SetSplit { percentage: 0 },
            ),
        ] {
            assert_eq!(aa_request(request, Some(3), &outbox, &online), Ok(()));
            // A stamp's time is the moment of the step, so the admission and
            // what was asked are compared.
            let ClientCommand::Advancement(Stamped { stamp, command }) = rx.try_recv().unwrap()
            else {
                panic!("expected an advancement command: {expected:?}");
            };
            assert_eq!((stamp.session_id, command), (3, expected));
            // One command: the step neither repeats nor waits.
            assert!(rx.try_recv().is_err());
        }
        // A step written for an admission that has ended sends nothing.
        assert!(aa_request(AaRequest::Train(42), Some(2), &outbox, &online).is_err());
        assert!(rx.try_recv().is_err());
    }

    #[test]
    fn station_steps_require_the_station_offer_even_when_carried_combines_are_offered() {
        use eq_client_core::{
            Capability, WorldEvent,
            ground::{GroundObject, ObjectUpdate},
        };
        let mut online = crate::online::OnlineState::new(true);
        let player = crate::online::testing::player(7);
        crate::online::testing::admit(&mut online, 1, player.clone());
        crate::online::testing::news(
            &mut online,
            [WorldEvent::Entered {
                capabilities: vec![Capability::Tradeskills],
                choices: Vec::new(),
                session_id: 2,
                zone: "qeytoqrg".into(),
                player: Box::new(player),
                far_clip: None,
                spell_landing_flag: None,
                zone_id: 0,
            }],
        );
        crate::online::testing::objects(
            &mut online,
            &ObjectUpdate::Spawn(GroundObject {
                drop_id: 72,
                model: "FORGE".into(),
                object_type: 17,
                position: default(),
            }),
        );
        assert!(online.world().can(Capability::Tradeskills));
        assert_eq!(nearest_station(&online, 17), None);
    }

    /// Scripts name the starting city by its Titanium number: Titanium sends
    /// it as written, the Mac-era generation sends its own value for the same
    /// city, and a number naming no city goes out unchanged.
    #[test]
    fn a_scripts_starting_city_is_sent_as_the_generation_sends_it() {
        use eq_client_core::creation::{NewCharacter, Rules};
        // A human paladin of Rodcet Nife, from Qeynos (Titanium city 1).
        let qeynos = |start_zone| {
            NewCharacter::with_points_in("Scripted", (1, 3, 0), (212, start_zone), 0).unwrap()
        };
        assert_eq!(start_zone_for(Rules::Titanium, &qeynos(1), 0), 1);
        let mac = Rules::EqMac
            .cities(1, 3, 212, 0)
            .into_iter()
            .find(|city| city.name == "Qeynos")
            .expect("the Mac-era rules offer Qeynos to this paladin")
            .start_zone;
        assert_ne!(mac, 1);
        assert_eq!(start_zone_for(Rules::EqMac, &qeynos(1), 0), mac);
        assert_eq!(start_zone_for(Rules::EqMac, &qeynos(77), 0), 77);
    }

    /// A flat floor at height 0, 40 across, as a collision world and its
    /// triangles.
    fn flat_floor() -> (eq_client_core::movement::CollisionWorld, Vec<[[f32; 3]; 3]>) {
        let (a, b, c, d) = (
            [-20.0, 0.0, -20.0],
            [-20.0, 0.0, 20.0],
            [20.0, 0.0, 20.0],
            [20.0, 0.0, -20.0],
        );
        let triangles = vec![[a, b, c], [a, c, d]];
        let world =
            eq_client_core::movement::CollisionWorld::new(triangles.iter().copied()).unwrap();
        (world, triangles)
    }

    /// A human of size 6, as both clients draw one.
    const HUMAN: crate::entities::Drawn = crate::entities::Drawn {
        size: 6.0,
        scale: 1.2,
    };

    #[test]
    fn target_goals_keep_their_reported_floor_under_and_on_a_platform() {
        let collision =
            eq_client_core::movement::CollisionWorld::new([0.0, 53.0].into_iter().flat_map(|y| {
                [
                    [[-20.0, y, -20.0], [20.0, y, 20.0], [20.0, y, -20.0]],
                    [[-20.0, y, -20.0], [-20.0, y, 20.0], [20.0, y, 20.0]],
                ]
            }))
            .unwrap();
        for y in [0.0, 53.0] {
            let reported = Vec3::new(0.0, y + HUMAN.feet(), 0.0);
            let goal = spawn_goal(Some(&collision), reported, HUMAN);
            assert!(
                (goal.y - y).abs() < 1e-3,
                "wrong target floor: {reported:?} -> {goal:?}"
            );
        }
    }

    #[test]
    fn drop_permission_changes_in_the_driver_and_resets_on_stop_and_replacement() {
        let (mut app, _) = background(vec![
            Step::WithDrops(true),
            Step::Wait(Duration::from_millis(30)),
            Step::WithDrops(false),
            Step::Wait(Duration::from_millis(30)),
        ]);
        let (mut saw_true, mut saw_false) = (false, false);
        for ms in (0..200).step_by(10) {
            frame_at(&mut app, ms);
            if let Some(script) = app.world().get_resource::<Script>() {
                saw_true |= script.allow_drops;
                saw_false |= saw_true && !script.allow_drops;
            }
        }
        assert!(
            saw_true && saw_false,
            "the explicit permission command never ran"
        );
        app.insert_resource(
            Script::new(vec![
                Step::WithDrops(true),
                Step::Walk(1.0, Duration::from_secs(1)),
            ])
            .input_mode(InputMode::Background),
        );
        let old_identity =
            std::sync::Arc::clone(&app.world().resource::<Script>().progress.identity);
        let mut failed = false;
        for ms in (200..500).step_by(10) {
            frame_at(&mut app, ms);
            if let Some(script) = app.world().get_resource::<Script>()
                && script.status().phase() == Phase::Failed
            {
                assert!(!script.allow_drops);
                assert!(!script.acts.contains(&FORWARD));
                failed = true;
                break;
            }
        }
        assert!(failed, "the body/collision refusal never stopped the run");
        app.world_mut()
            .resource_mut::<crate::motion::Controls>()
            .script_drop_refused = Some((
            old_identity,
            std::time::Instant::now(),
            "old run drop refusal",
        ));
        app.insert_resource(
            Script::new(vec![Step::Wait(Duration::from_secs(1))]).input_mode(InputMode::Background),
        );
        for ms in (500..600).step_by(10) {
            frame_at(&mut app, ms);
            let script = app.world().resource::<Script>();
            assert!(!script.allow_drops);
            assert_ne!(
                script.status().phase(),
                Phase::Failed,
                "stale refusal stopped a replacement run"
            );
        }
    }

    #[test]
    fn a_walk_to_a_target_aims_at_its_soles_on_the_floor_not_its_middle() {
        use eq_client_core::movement::navmesh::{NavMesh, Settings};
        use eq_client_core::movement::{Route, RouteStep};
        let (world, triangles) = flat_floor();
        // A human of size 6, reported at its middle: 0.625 x 6 over its
        // soles; and one the server reports a little high.
        let offset = HUMAN.feet();
        for over in [0.0, 0.3] {
            let reported = Vec3::new(5.0, offset + over, 2.0);
            let goal = spawn_goal(Some(&world), reported, HUMAN);
            assert!(goal.y.abs() < 1e-3, "{over}: {goal}");
            assert_eq!((goal.x, goal.z), (5.0, 2.0));
        }
        // The mesh finds floor under the soles and none within its reach of
        // the middle.
        let reported = Vec3::new(5.0, offset, 2.0);
        let goal = spawn_goal(Some(&world), reported, HUMAN);
        let (mesh, _) = NavMesh::build(
            &triangles,
            &Settings::walker(6.0),
            2,
            &std::sync::atomic::AtomicBool::new(false),
        )
        .unwrap();
        assert!(mesh.locate(goal).is_some());
        assert!(mesh.locate(reported).is_none());
        // Feet on that floor within reach across have arrived at it.
        let feet = Vec3::new(5.5, 0.0, 2.0);
        let mut route = Route::new(feet, goal, 1.0, 6.0);
        assert_eq!(
            route.next(&world, feet, goal, 100, Duration::ZERO),
            RouteStep::Arrived
        );
    }

    #[test]
    fn with_no_floors_a_target_s_goal_is_its_drawn_soles() {
        let reported = Vec3::new(1.0, 10.0, -3.0);
        let goal = spawn_goal(None, reported, HUMAN);
        let lowered = reported.y - HUMAN.feet();
        assert!((goal.y - lowered).abs() < 1e-6);
        assert_eq!((goal.x, goal.z), (1.0, -3.0));
    }

    #[test]
    fn a_walk_aims_at_a_target_s_soles_and_at_an_object_s_base() {
        use eq_client_core::{WorldEvent, world_position};
        let (world, _) = flat_floor();
        let mut online = super::super::online::OnlineState::new(true);
        super::super::online::testing::admit(
            &mut online,
            1,
            super::super::online::testing::player(1),
        );
        let offset = HUMAN.feet();
        let mut npc = super::super::online::testing::pet(9, 0);
        npc.pet_owner = None;
        npc.race = 1;
        npc.size = 6.0;
        npc.position = world_position([4.0, offset, 1.0], 0.0);
        super::super::online::testing::news(&mut online, [WorldEvent::Spawns(vec![npc])]);
        online.select_target(Some(9));
        let body = super::super::PlayerBody {
            feet_offset: 3.0,
            height: 6.0,
            size: 6.0,
        };
        let (_, goal) = walk_ends(
            &online,
            InstalledClient::Titanium,
            body,
            None,
            None,
            Some(&world),
            None,
        )
        .unwrap();
        assert!(goal.y.abs() < 1e-3, "{goal}");
        assert!(
            (goal.x - 4.0).abs() < 1e-3 && (goal.z - 1.0).abs() < 1e-3,
            "{goal}"
        );
        // An object's position is its base: the walk aims there unchanged.
        let base = world_position([-6.0, 0.4, 3.0], 0.0);
        super::super::online::testing::news(
            &mut online,
            [WorldEvent::Objects(
                eq_client_core::ground::ObjectUpdate::Spawn(eq_client_core::ground::GroundObject {
                    drop_id: 40,
                    model: "IT63_ACTORDEF".into(),
                    position: base,
                    object_type: 15,
                }),
            )],
        );
        let (_, goal) = walk_ends(
            &online,
            InstalledClient::Titanium,
            body,
            Some(40),
            None,
            Some(&world),
            None,
        )
        .unwrap();
        assert_eq!(
            goal,
            Vec3::from_array(eq_client_core::render_position(base))
        );
    }

    #[test]
    fn a_menu_entry_click_opens_the_closed_menu_first_and_waits_for_it_once() {
        let entry = Step::Click(ClickTarget::Toggle("inventory"));
        let actions = Step::HoldClick(ClickTarget::ActionsWindow, Duration::from_millis(300));
        let button = Step::Click(ClickTarget::Button("selector", "EQButton"));
        let released_at = Duration::from_secs(40);
        for step in [&entry, &actions] {
            let target = entry_target(step).unwrap();
            let clicking = Some(MenuOpening::Clicking(target));
            let released = Some(MenuOpening::Released {
                target,
                since: released_at,
            });
            assert_eq!(
                opens_menu_first(step, false, None, Duration::ZERO),
                Ok(MenuWait::OpenFirst)
            );
            // Queuing or waiting for the pointer never spends response time.
            assert_eq!(
                opens_menu_first(step, false, clicking, released_at),
                Ok(MenuWait::Opening)
            );
            assert_eq!(
                opens_menu_first(step, false, released, released_at),
                Ok(MenuWait::Opening)
            );
            assert_eq!(
                opens_menu_first(
                    step,
                    false,
                    released,
                    released_at + Duration::from_millis(999)
                ),
                Ok(MenuWait::Opening)
            );
            assert_eq!(
                opens_menu_first(step, false, released, released_at + MENU_OPEN_WAIT),
                Err("the EQ menu did not open for the click".into())
            );
            assert_eq!(
                opens_menu_first(step, true, released, released_at + MENU_OPEN_WAIT),
                Ok(MenuWait::Go)
            );
        }
        // A different entry does not inherit another entry's old deadline.
        let another = Some(MenuOpening::Released {
            target: ClickTarget::ActionsWindow,
            since: Duration::ZERO,
        });
        assert_eq!(
            opens_menu_first(&entry, false, another, released_at),
            Ok(MenuWait::OpenFirst)
        );
        assert_eq!(
            opens_menu_first(&button, false, None, released_at),
            Ok(MenuWait::Go)
        );
        assert_eq!(
            opens_menu_first(&Step::Wait(Duration::ZERO), false, another, released_at),
            Ok(MenuWait::Go)
        );
    }

    #[test]
    fn a_create_step_waits_for_the_worlds_answer_and_fails_on_a_refusal() {
        use eq_client_core::{
            WorldEvent, WorldUpdate,
            creation::CreationOutcome,
            world::{ClientWorld, NoSpells},
        };
        let mut world = ClientWorld::default();
        let answer = |world: &mut ClientWorld, name: &str, outcome| {
            world.apply(
                &WorldUpdate::Game(WorldEvent::CharacterCreation {
                    name: name.into(),
                    outcome,
                }),
                std::time::Instant::now(),
                &NoSpells,
            );
        };
        // No answer yet, then a refusal: the step fails, naming it.
        assert_eq!(answered(&world, None, "Testcleric", false), Ok(false));
        answer(&mut world, "Testcleric", CreationOutcome::CreationRefused);
        assert_eq!(
            answered(&world, None, "Testcleric", false),
            Err("character creation refused: CreationRefused".into())
        );
        // A `create_refused` step passes on that same refusal.
        assert_eq!(answered(&world, None, "Testcleric", true), Ok(true));
        // A later step waits past the answer it saw sent, and past another
        // name's, then finishes on its own character's creation.
        let before = world.creation().map(|last| last.count);
        assert_eq!(answered(&world, before, "Testcleric", false), Ok(false));
        answer(&mut world, "Othername", CreationOutcome::Created);
        assert_eq!(answered(&world, before, "Testcleric", false), Ok(false));
        answer(&mut world, "Testcleric", CreationOutcome::Created);
        assert_eq!(answered(&world, before, "Testcleric", false), Ok(true));
        // A `create_refused` step fails when the character is created.
        assert_eq!(
            answered(&world, before, "Testcleric", true),
            Err("character Testcleric was created where a refusal was expected".into())
        );
    }

    #[test]
    fn a_chase_aims_where_its_target_is_drawn_and_ends_only_on_death_leaving_or_time() {
        use eq_client_core::{SpawnKind, WorldEvent, WorldPosition};
        let at = Duration::from_millis;
        let mut online = super::super::online::OnlineState::new(true);
        super::super::online::testing::admit(
            &mut online,
            1,
            super::super::online::testing::player(1),
        );
        let mut gnoll = super::super::online::testing::pet(9, 0);
        gnoll.pet_owner = None;
        gnoll.kind = SpawnKind::Npc;
        gnoll.position = WorldPosition {
            x: 10.0,
            y: 0.0,
            z: 0.0,
            heading: 128.0,
        };
        gnoll.velocity = [0.0; 3];
        gnoll.forward = 0.5;
        super::super::online::testing::news(&mut online, [WorldEvent::Spawns(vec![gnoll.clone()])]);
        let limit = at(90_000);
        let mut seen = None;
        let aim = |chase: Result<Chase, &'static str>| match chase {
            Ok(Chase::Aim(aim)) => aim.x,
            other => panic!("expected an aim, got {other:?}"),
        };
        // The aim carries the last report on as the generation's program
        // does, from when it was first seen: an NPC with an input of 0.5,
        // facing +X, at 11.64 a second once it settles.
        let world = online.world();
        let expected = eq_client_core::entities::carried(world.generation(), &gnoll, at(500)).x;
        assert!((aim(chase(world, Some(9), &mut seen, at(1_000), limit)) - 10.0).abs() < 1e-3);
        let half = aim(chase(world, Some(9), &mut seen, at(1_500), limit));
        assert!((half - expected).abs() < 1e-3 && half > 14.5, "{half}");
        // Beyond the distance the player runs; within it, it stands and the
        // chase goes on, never ending merely on reaching the target.
        assert!(runs(Some(12.0), 10.0));
        assert!(!runs(Some(8.0), 10.0));
        assert!(!runs(None, 10.0));
        assert!(matches!(
            chase(world, Some(9), &mut seen, at(2_000), limit),
            Ok(Chase::Aim(_))
        ));
        // Out of time with the target alive ends the chase.
        assert_eq!(
            chase(world, Some(9), &mut seen, limit, limit),
            Ok(Chase::OutOfTime)
        );
        // Its corpse, or its leaving the zone, ends it before the limit.
        let mut corpse = gnoll.clone();
        corpse.kind = SpawnKind::NpcCorpse;
        super::super::online::testing::news(&mut online, [WorldEvent::Spawns(vec![corpse])]);
        assert_eq!(
            chase(online.world(), Some(9), &mut seen, at(3_000), limit),
            Ok(Chase::Caught)
        );
        super::super::online::testing::news(&mut online, [WorldEvent::Despawn(9)]);
        assert_eq!(
            chase(online.world(), Some(9), &mut seen, at(3_000), limit),
            Ok(Chase::Caught)
        );
        assert_eq!(
            chase(online.world(), None, &mut seen, at(3_000), limit),
            Err("chase needs a target")
        );
    }

    #[test]
    fn a_walk_clicks_a_shut_door_once_then_waits_for_it_to_swing_open() {
        let at = Duration::from_secs;
        let mut wait = DoorWait::new(4);
        assert_eq!(
            wait.act(Some(false), Some(0.0), true, at(10)),
            DoorAction::Click
        );
        // No second click while the server's answer is on its way: a click toggles.
        assert_eq!(
            wait.act(Some(false), Some(0.0), true, at(11)),
            DoorAction::Wait
        );
        // Opening: never clicked, only waited on until the swing ends.
        assert_eq!(
            wait.act(Some(true), Some(0.4), true, at(12)),
            DoorAction::Wait
        );
        assert_eq!(wait.asked, Some(at(10)));
    }

    #[test]
    fn a_door_that_does_not_open_or_still_blocks_is_given_up() {
        let at = Duration::from_millis;
        let mut locked = DoorWait::new(4);
        assert_eq!(
            locked.act(Some(false), Some(0.0), true, at(0)),
            DoorAction::Click
        );
        assert_eq!(
            locked.act(Some(false), Some(0.0), true, at(2_999)),
            DoorAction::Wait
        );
        assert_eq!(
            locked.act(Some(false), Some(0.0), true, at(3_000)),
            DoorAction::Refuse("it did not open")
        );
        let mut stuck = DoorWait::new(4);
        stuck.act(Some(false), Some(0.0), true, at(0));
        assert_eq!(
            stuck.act(Some(true), Some(0.2), true, at(100)),
            DoorAction::Wait
        );
        // Swung open but in the way: one search around it first.
        assert_eq!(
            stuck.act(Some(true), Some(1.0), true, at(600)),
            DoorAction::Reroute
        );
        assert_eq!(
            stuck.act(Some(true), Some(1.0), true, at(900)),
            DoorAction::Wait
        );
        // Still across the way after that: the door is a wall.
        assert_eq!(
            stuck.act(Some(true), Some(1.0), true, at(1_900)),
            DoorAction::Refuse("it opened but still blocks the way")
        );
        let mut slow = DoorWait::new(4);
        slow.act(Some(false), Some(0.0), true, at(0));
        slow.act(Some(true), Some(0.0), true, at(100));
        assert_eq!(
            slow.act(Some(true), Some(0.9), true, at(1_899)),
            DoorAction::Wait
        );
        assert_eq!(
            slow.act(Some(true), Some(0.9), true, at(1_900)),
            DoorAction::Refuse("it never finished swinging")
        );
        assert_eq!(
            DoorWait::new(4).act(Some(false), Some(0.0), false, at(0)),
            DoorAction::Refuse("it is out of reach")
        );
        assert_eq!(
            DoorWait::new(4).act(None, Some(0.0), true, at(0)),
            DoorAction::Refuse("its state is unknown")
        );
    }

    #[test]
    fn a_door_that_shuts_again_is_clicked_once_more_then_given_up() {
        let at = Duration::from_millis;
        let mut wait = DoorWait::new(4);
        assert_eq!(
            wait.act(Some(false), Some(0.0), true, at(0)),
            DoorAction::Click
        );
        assert_eq!(
            wait.act(Some(true), Some(0.8), true, at(500)),
            DoorAction::Wait
        );
        // Shut again before the walker got through.
        assert_eq!(
            wait.act(Some(false), Some(0.6), true, at(900)),
            DoorAction::Click
        );
        assert_eq!(
            wait.act(Some(true), Some(0.8), true, at(1_400)),
            DoorAction::Wait
        );
        assert_eq!(
            wait.act(Some(false), Some(0.6), true, at(1_800)),
            DoorAction::Refuse("it shut again")
        );
    }

    #[test]
    fn a_door_that_shuts_again_gets_its_own_step_round_its_leaf_once_reopened() {
        let at = Duration::from_millis;
        let mut wait = DoorWait::new(4);
        assert_eq!(
            wait.act(Some(false), Some(0.0), true, at(0)),
            DoorAction::Click
        );
        assert_eq!(
            wait.act(Some(true), Some(0.8), true, at(500)),
            DoorAction::Wait
        );
        assert_eq!(
            wait.act(Some(true), Some(1.0), true, at(1_100)),
            DoorAction::Reroute
        );
        assert_eq!(
            wait.act(Some(false), Some(1.0), true, at(1_300)),
            DoorAction::Click
        );
        assert_eq!(
            wait.act(Some(true), Some(0.8), true, at(1_500)),
            DoorAction::Wait
        );
        assert_eq!(
            wait.act(Some(true), Some(1.0), true, at(2_100)),
            DoorAction::Reroute
        );
    }

    #[test]
    fn a_door_drawn_open_slowly_is_searched_round_only_once_its_leaf_stands_open() {
        // Slow frames: each draws at most a tenth of a second of swing, so a
        // quarter turn in 0.8 s takes eight of them, whatever time passes
        // between them.
        let frame = Duration::from_millis(250);
        let mut wait = DoorWait::new(4);
        assert_eq!(
            wait.act(Some(false), Some(0.0), true, Duration::ZERO),
            DoorAction::Click
        );
        let mut swing = 0.0;
        let mut now = Duration::ZERO;
        let mut rerouted_at = None;
        // Within the swing's bound: past it, a leaf still across the way
        // after the search round it makes the door a wall.
        for _ in 0..8 {
            now += frame;
            swing = super::super::doors::advance_hinge(
                swing,
                super::super::doors::QUARTER_TURN,
                frame.as_secs_f32(),
            );
            let hinge = swing / super::super::doors::QUARTER_TURN;
            match wait.act(Some(true), Some(hinge), true, now) {
                DoorAction::Reroute => {
                    assert!(rerouted_at.is_none(), "one search round the leaf");
                    assert_eq!(hinge, 1.0, "searched round a leaf still swinging");
                    rerouted_at = Some(now);
                }
                DoorAction::Wait => (),
                other => panic!("{other:?} at {now:?}"),
            }
        }
        assert_eq!(rerouted_at, Some(frame * 8));
    }

    #[test]
    fn an_object_walk_goes_on_only_within_its_range() {
        // Within range it is done, whatever the route says.
        assert_eq!(object_walk_end(12.0, 12.0, false, false), Ok(true));
        assert_eq!(object_walk_end(3.0, 12.0, true, true), Ok(true));
        // Short of it, it walks on until the route ends or time runs out,
        // and either stops the script.
        assert_eq!(object_walk_end(30.0, 12.0, false, false), Ok(false));
        assert_eq!(
            object_walk_end(18.34, 12.0, true, false),
            Err("walk object ended 18.3 from its object; no walkable path reaches it".to_owned())
        );
        assert_eq!(
            object_walk_end(30.0, 12.0, false, true),
            Err("walk object ran out of time".to_owned())
        );
    }

    #[test]
    fn headroom_bank_route_waits_for_auto_duck_then_follows_with_ducked_height() {
        use crate::online::testing;
        use eq_client_core::{
            PostureState, WorldEvent,
            movement::{CollisionWorld, Route},
            world_position,
        };
        let (mut app, _) = background(Vec::new());
        let body = crate::PlayerBody {
            feet_offset: 3.75,
            height: 6.677_319_5,
            size: 6.0,
        };
        let from = Vec3::new(0.0, 2.0, -5.0);
        let goal = Vec3::new(0.0, 4.0, 8.0);
        let mut faces = vec![
            [[-20.0, 2.0, -20.0], [-20.0, 2.0, 20.0], [20.0, 2.0, 20.0]],
            [[-20.0, 2.0, -20.0], [20.0, 2.0, 20.0], [20.0, 2.0, -20.0]],
        ];
        let mut roof = faces.clone();
        for face in &mut roof {
            for vertex in face.iter_mut() {
                vertex[1] = 12.0;
            }
            face.swap(1, 2);
        }
        faces.extend(roof);
        // Last two-unit bank step onto floor4 under underside12. The
        // approach fits standing; the top requires the permitted Duck.
        faces.extend([
            [[-20.0, 4.0, 0.0], [-20.0, 4.0, 20.0], [20.0, 4.0, 20.0]],
            [[-20.0, 4.0, 0.0], [20.0, 4.0, 20.0], [20.0, 4.0, 0.0]],
            [[-20.0, 2.0, 0.0], [-20.0, 4.0, 0.0], [20.0, 4.0, 0.0]],
            [[-20.0, 2.0, 0.0], [20.0, 4.0, 0.0], [20.0, 2.0, 0.0]],
        ]);
        app.insert_resource(crate::Collision(Some(CollisionWorld::new(faces).unwrap())));
        app.world_mut().spawn((
            crate::Player,
            body,
            Transform::from_translation(from + Vec3::Y * 3.75),
        ));
        {
            let mut online = app.world_mut().resource_mut::<crate::online::OnlineState>();
            let mut player = testing::player(7);
            player.position = world_position((from + Vec3::Y * 3.75).to_array(), 0.0);
            testing::admit(&mut online, 1, player);
            let mut banker = testing::pet(9, 0);
            banker.pet_owner = None;
            banker.position = world_position((goal + Vec3::Y * 3.75).to_array(), 0.0);
            testing::news(
                &mut online,
                [
                    WorldEvent::Spawns(vec![banker]),
                    WorldEvent::Posture {
                        spawn_id: 7,
                        posture: PostureState::Standing,
                    },
                ],
            );
            online.select_target(Some(9));
        }
        let mut script = Script::new(Vec::new())
            .offline_preview(true)
            .input_mode(InputMode::Background);
        script.current = Some((Step::Walk(1.0, Duration::from_secs(30)), Duration::ZERO));
        script.route = Some(Route::new(from, goal, 1.0, body.height));
        script.acts = vec![FORWARD];
        app.insert_resource(script);
        {
            let mut controls = app.world_mut().resource_mut::<crate::motion::Controls>();
            controls.headroom_refused = true;
            controls.headroom_retry = true; // emitted only by an armed standing refusal
            controls.last_sent = Some(std::time::Instant::now());
        }
        // Waiting for an observed posture is not the route's three-second
        // steering stall. This tests the real script driver, without a game.
        for ms in [100, 1_000, 2_000, 3_000, 4_000] {
            frame_at(&mut app, ms);
            assert_eq!(
                app.world().resource::<Script>().status().phase(),
                Phase::Running
            );
        }
        testing::news(
            &mut app.world_mut().resource_mut::<crate::online::OnlineState>(),
            [WorldEvent::Posture {
                spawn_id: 7,
                posture: PostureState::Ducking,
            }],
        );
        frame_at(&mut app, 4_100);
        let script = app.world().resource::<Script>();
        assert_eq!(script.status().phase(), Phase::Running);
        assert!(script.route.as_ref().unwrap().height() < body.height);
        assert!(script.acts.contains(&FORWARD));
        // The same route must stop if its ducked proposal is also refused.
        app.world_mut()
            .resource_mut::<crate::motion::Controls>()
            .headroom_retry = false;
        frame_at(&mut app, 4_200);
        assert_eq!(
            app.world().resource::<Script>().status().phase(),
            Phase::Failed
        );
    }

    #[test]
    fn a_zone_wait_ends_once_the_loading_screen_has_lifted() {
        let mut online = crate::online::OnlineState::new(true);
        let zone = Step::WaitZone("qeytoqrg".into());
        assert!(!arrived(&zone, &online, false));
        crate::online::testing::admit(&mut online, 1, crate::online::testing::player(7));
        // The zone is admitted, but the cover is still up.
        assert!(!arrived(&zone, &online, true));
        assert!(!arrived(&Step::WaitOnline, &online, true));
        assert!(arrived(&zone, &online, false));
        assert!(arrived(&Step::WaitOnline, &online, false));
        assert!(!arrived(&Step::WaitZone("qeynos2".into()), &online, false));
    }

    #[test]
    fn done_is_a_window_body_button_that_closes_it() {
        use super::super::skinned::{Closes, TitleBox};
        use super::super::trade::Action;
        use super::super::windows::WindowId;
        let bank = Closes(WindowId::Bank);
        let container = Closes(WindowId::WorldContainer);
        assert!(done_button("bank", Some(&bank), None, None));
        assert!(done_button("world-container", Some(&container), None, None));
        // Another window's Done, or a button that does something else.
        assert!(!done_button("bank", Some(&container), None, None));
        assert!(!done_button("bank", None, Some(&Action::BuyChosen), None));
        assert!(!done_button("bank", None, None, None));
        // The loot and merchant windows' Done end the loot or the shopping.
        assert!(done_button("loot", None, Some(&Action::EndLoot), None));
        assert!(done_button("merchant", None, Some(&Action::EndShop), None));
        assert!(!done_button("loot", None, Some(&Action::EndShop), None));
        // The title bar's close box is `close_box`'s.
        let close_box = TitleBox {
            window: WindowId::Bank,
            close: true,
        };
        assert!(!done_button("bank", Some(&bank), None, Some(&close_box)));
        let close_box = TitleBox {
            window: WindowId::Loot,
            close: true,
        };
        assert!(!done_button(
            "loot",
            None,
            Some(&Action::EndLoot),
            Some(&close_box)
        ));
    }

    /// Keys for [`scripted_keyboard`]'s system to press (true) or release.
    #[derive(Resource, Default)]
    struct Queued(Vec<(KeyCode, bool)>);

    /// A chat app whose line is open, with a system pressing and releasing
    /// the queued keys through the keyboard a script's steps press.
    fn scripted_keyboard() -> App {
        let mut online = crate::online::OnlineState::new(true);
        crate::online::testing::admit(&mut online, 1, crate::online::testing::player(1));
        let mut app = App::new();
        crate::keys::testing::install(&mut app);
        app.init_resource::<ButtonInput<KeyCode>>()
            .init_resource::<ButtonInput<MouseButton>>()
            .init_resource::<Queued>()
            .init_resource::<crate::chat::ChatState>()
            .init_resource::<crate::windows::pointer::Wheel>()
            .add_message::<bevy::input::keyboard::KeyboardInput>()
            .insert_resource(online)
            .insert_resource(crate::outbox::Outbox::new(None))
            .add_systems(
                Update,
                (
                    |mut queued: ResMut<Queued>, mut keyboard: Keyboard| {
                        for (key, down) in queued.0.drain(..) {
                            if down {
                                keyboard.press(key);
                            } else {
                                keyboard.release(key);
                            }
                        }
                    },
                    crate::chat::input,
                )
                    .chain(),
            );
        app.world_mut()
            .resource_mut::<crate::keys::Typing>()
            .composing = true;
        app
    }

    fn run_keys(app: &mut App, keys: &[(KeyCode, bool)]) {
        app.world_mut().resource_mut::<Queued>().0 = keys.to_vec();
        app.update();
    }

    #[test]
    fn a_scripted_escape_closes_the_chat_line_as_a_real_one_does() {
        let mut app = scripted_keyboard();
        run_keys(&mut app, &[(KeyCode::Escape, true)]);
        let typing = app.world().resource::<crate::keys::Typing>();
        assert!(!typing.composing && typing.escape_consumed);
    }

    #[test]
    fn mixed_enter_events_attribute_submission_to_the_actual_submitting_key() {
        for scripted_first in [false, true] {
            let mut app = scripted_keyboard();
            let command = [
                KeyCode::Slash,
                KeyCode::KeyS,
                KeyCode::KeyO,
                KeyCode::KeyC,
                KeyCode::KeyI,
                KeyCode::KeyA,
                KeyCode::KeyL,
                KeyCode::Space,
                KeyCode::KeyC,
                KeyCode::KeyA,
                KeyCode::KeyN,
                KeyCode::KeyC,
                KeyCode::KeyE,
                KeyCode::KeyL,
            ];
            let keys: Vec<_> = command
                .into_iter()
                .flat_map(|key| [(key, true), (key, false)])
                .collect();
            run_keys(&mut app, &keys);
            run_keys(
                &mut app,
                &[(KeyCode::Escape, true), (KeyCode::Escape, false)],
            );
            assert_eq!(
                app.world().resource::<crate::chat::ChatState>().draft(),
                "/social cancel"
            );
            assert!(!app.world().resource::<crate::keys::Typing>().composing);
            app.init_resource::<AuthoredInput>().add_systems(
                Update,
                (move |mut keyboard: Keyboard, mut ran: Local<bool>| {
                    if std::mem::replace(&mut *ran, true) {
                        return;
                    }
                    for scripted in [scripted_first, !scripted_first] {
                        if scripted {
                            keyboard.press(KeyCode::Enter);
                            keyboard.release(KeyCode::Enter);
                        } else {
                            for state in [
                                bevy::input::ButtonState::Pressed,
                                bevy::input::ButtonState::Released,
                            ] {
                                keyboard.typed.write(bevy::input::keyboard::KeyboardInput {
                                    key_code: KeyCode::Enter,
                                    logical_key: bevy::input::keyboard::Key::Enter,
                                    state,
                                    text: None,
                                    repeat: false,
                                    window: Entity::PLACEHOLDER,
                                });
                            }
                        }
                    }
                })
                .before(crate::chat::input),
            );
            app.update();
            let chat = app.world().resource::<crate::chat::ChatState>();
            let native_cancel =
                chat.socials.request.as_ref().is_some_and(|queued| {
                    matches!(queued.request, crate::socials::Request::Cancel)
                });
            assert_eq!(native_cancel, scripted_first);
            assert_eq!(
                app.world().resource::<crate::keys::Typing>().composing,
                !scripted_first
            );
        }
    }

    #[test]
    fn chat_input_report_observes_scripted_enter_and_escape_results() {
        let mut app = scripted_keyboard();
        let report = |app: &App| {
            app.world()
                .resource::<crate::chat::ChatState>()
                .input_report(Some(app.world().resource::<crate::keys::Typing>()))
        };
        run_keys(&mut app, &[(KeyCode::Escape, true)]);
        assert_eq!(report(&app)["composing"], false);
        run_keys(
            &mut app,
            &[(KeyCode::Escape, false), (KeyCode::Enter, true)],
        );
        assert_eq!(
            report(&app),
            serde_json::json!({
                "composing": true,
                "composition_window": {"kind": "main"},
                "owner_window": {"kind": "main"},
                "tell_recipient": null,
                "other_text_input_active": false,
            })
        );
        run_keys(
            &mut app,
            &[(KeyCode::Enter, false), (KeyCode::Escape, true)],
        );
        assert_eq!(report(&app)["composing"], false);
        assert_eq!(report(&app)["composition_window"], serde_json::Value::Null);
    }

    #[test]
    fn scripted_keys_type_what_a_us_keyboard_types() {
        let mut app = scripted_keyboard();
        let draft = |app: &App| {
            app.world()
                .resource::<crate::chat::ChatState>()
                .draft()
                .to_owned()
        };
        // Shift makes the next letter upper case; a held key types once.
        run_keys(
            &mut app,
            &[
                (KeyCode::ShiftLeft, true),
                (KeyCode::KeyH, true),
                (KeyCode::KeyH, true),
                (KeyCode::ShiftLeft, false),
                (KeyCode::KeyH, false),
                (KeyCode::KeyI, true),
                (KeyCode::KeyI, false),
                (KeyCode::Space, true),
                (KeyCode::Digit2, true),
                (KeyCode::Slash, true),
            ],
        );
        assert_eq!(draft(&app), "Hi 2/");
        // A Ctrl chord types nothing.
        run_keys(
            &mut app,
            &[(KeyCode::ControlLeft, true), (KeyCode::KeyA, true)],
        );
        assert_eq!(draft(&app), "Hi 2/");
        run_keys(
            &mut app,
            &[(KeyCode::ControlLeft, false), (KeyCode::KeyA, false)],
        );
        run_keys(&mut app, &[(KeyCode::Backspace, true)]);
        assert_eq!(draft(&app), "Hi 2");
    }

    #[test]
    fn a_skin_button_is_pressed_by_its_name_unless_it_is_greyed() {
        use crate::outbox::Needs;
        use crate::skinned::SkinId;
        use crate::windows::WindowId;
        #[derive(Resource, Default)]
        struct Reached(Vec<Result<bool, String>>);
        let mut app = App::new();
        app.init_resource::<Reached>();
        for (id, needs) in [("FakeDone", Needs::Nothing), ("FakeGrey", Needs::Missing)] {
            app.world_mut().spawn((
                Node::default(),
                Button,
                InheritedVisibility::VISIBLE,
                SkinId {
                    window: WindowId::Bank,
                    id: id.into(),
                },
                needs,
            ));
        }
        app.add_systems(
            Update,
            |buttons: Buttons,
             layout: Layout,
             needs: Query<&Needs>,
             skins: Query<&SkinId>,
             mut reached: ResMut<Reached>| {
                let world = crate::online::OnlineState::new(true);
                for target in [
                    ClickTarget::Button("bank", "FakeDone"),
                    ClickTarget::Button("bank", "FakeGrey"),
                    ClickTarget::Button("bank", "FakeNone"),
                    ClickTarget::Button("merchant", "FakeDone"),
                ] {
                    let found = reach(target, &buttons, &layout, &needs, world.world());
                    reached.0.push(
                        found.map(|entity| {
                            skins.get(entity).is_ok_and(|skin| skin.id == "FakeDone")
                        }),
                    );
                }
            },
        );
        app.update();
        let reached = &app.world().resource::<Reached>().0;
        assert_eq!(reached[0], Ok(true));
        assert_eq!(
            reached[1],
            Err(format!(
                "that button is greyed out: {}",
                crate::outbox::MISSING
            ))
        );
        // No such button, or none in that window.
        assert_eq!(reached[2], Err("click target is not visible".into()));
        assert_eq!(reached[3], Err("click target is not visible".into()));
    }

    #[test]
    fn a_spellbook_edit_button_is_pressed_by_its_action_unless_it_is_greyed() {
        use crate::book_delete::Action;
        use crate::outbox::Needs;
        #[derive(Resource, Default)]
        struct Reached(Vec<Result<Action, String>>);
        let mut app = App::new();
        app.init_resource::<Reached>();
        for (action, needs) in [
            (Action::Earlier, Needs::Nothing),
            (Action::Later, Needs::Nothing),
            (Action::Confirm, Needs::Nothing),
            (Action::Cancel, Needs::Nothing),
            // Withheld, as P99 withholds deleting spells.
            (Action::Select, Needs::Missing),
        ] {
            app.world_mut().spawn((
                Node::default(),
                Button,
                InheritedVisibility::VISIBLE,
                action,
                needs,
            ));
        }
        app.add_systems(
            Update,
            |buttons: Buttons,
             layout: Layout,
             needs: Query<&Needs>,
             actions: Query<&Action>,
             mut reached: ResMut<Reached>| {
                let world = crate::online::OnlineState::new(true);
                for edit in [
                    BookEdit::Earlier,
                    BookEdit::Later,
                    BookEdit::Confirm,
                    BookEdit::Cancel,
                    BookEdit::Delete,
                ] {
                    let found = reach(
                        ClickTarget::BookEdit(edit),
                        &buttons,
                        &layout,
                        &needs,
                        world.world(),
                    );
                    reached
                        .0
                        .push(found.map(|entity| *actions.get(entity).unwrap()));
                }
            },
        );
        app.update();
        let reached = &app.world().resource::<Reached>().0;
        assert_eq!(
            reached[..4],
            [
                Ok(Action::Earlier),
                Ok(Action::Later),
                Ok(Action::Confirm),
                Ok(Action::Cancel)
            ]
        );
        assert_eq!(
            reached[4],
            Err(format!(
                "that button is greyed out: {}",
                crate::outbox::MISSING
            ))
        );
    }

    /// A zone with the player (7) and three gnolls (9 to 11) in it, and a
    /// gnoll's death.
    fn gnolls() -> (
        crate::online::OnlineState,
        impl Fn(u32) -> eq_client_core::WorldEvent,
    ) {
        use crate::online::testing;
        let mut online = crate::online::OnlineState::new(true);
        testing::admit(&mut online, 1, testing::player(7));
        for spawn_id in 9..=11 {
            let mut gnoll = testing::pet(spawn_id, 7);
            gnoll.pet_owner = None;
            testing::spawn_entry(&mut online, spawn_id, gnoll);
        }
        let death = |spawn_id| {
            eq_client_core::WorldEvent::Death(eq_client_core::Death {
                spawn_id,
                killer_id: 7,
                corpse_id: spawn_id,
                bind_zone_id: 0,
                corpse_name: None,
            })
        };
        (online, death)
    }

    #[test]
    fn a_death_wait_ends_once_its_target_is_a_corpse_or_gone() {
        use crate::online::testing;
        let (mut online, death) = gnolls();
        let (soon, limit) = (Duration::from_secs(1), Duration::from_secs(90));
        assert_eq!(fallen(online.world(), Some(9), soon, limit), Ok(false));
        // Another spawn's death leaves it waiting.
        testing::news(&mut online, [death(10)]);
        assert_eq!(fallen(online.world(), Some(9), soon, limit), Ok(false));
        // The target's own does not: its corpse keeps its spawn ID.
        testing::news(&mut online, [death(9)]);
        assert_eq!(fallen(online.world(), Some(9), soon, limit), Ok(true));
        // A target that leaves the zone ends it too.
        assert_eq!(fallen(online.world(), Some(11), soon, limit), Ok(false));
        testing::news(&mut online, [eq_client_core::WorldEvent::Despawn(11)]);
        assert_eq!(fallen(online.world(), Some(11), soon, limit), Ok(true));
    }

    #[test]
    fn a_death_wait_stops_without_a_target_or_once_its_time_is_up() {
        let (online, _) = gnolls();
        let limit = Duration::from_secs(90);
        // Nothing targeted as it started: it stops at once.
        assert_eq!(
            fallen(online.world(), None, Duration::ZERO, limit),
            Err("wait_dead needs a target")
        );
        // Still fighting at the limit, it waits; past it, it stops.
        assert_eq!(fallen(online.world(), Some(9), limit, limit), Ok(false));
        assert_eq!(
            fallen(
                online.world(),
                Some(9),
                limit + Duration::from_millis(1),
                limit
            ),
            Err("the target did not die in time")
        );
    }

    /// What typing `#line` sends, as `gm_request` answers it.
    #[allow(
        clippy::unnecessary_wraps,
        reason = "compared with gm_request's result as it is"
    )]
    fn typed(line: &str) -> Result<eq_client_core::ClientCommand, String> {
        Ok(eq_client_core::ClientCommand::SendChat(
            eq_client_core::OutboundChat::Say(format!("#{line}")),
        ))
    }

    #[test]
    fn any_gm_line_goes_as_typed_on_any_session_and_generation() {
        use crate::online::{OnlineState, testing as session};
        use eq_client_core::GameDialect;
        let mut online = OnlineState::new(true);
        session::admit(&mut online, 1, session::player(7));
        let lines = [
            "summon",
            "show zone_status",
            "set invulnerable on",
            "stun 8000",
            "setlanguage 28 20",
            "traindisc 52 55",
            "guild rename 3 Other",
            "spawn ScriptFixture 60 1 0 200",
            "spawn ScriptFixture 60 1 0 200 2 1 0 0 0 3",
            "depop 1",
            "depopzone",
            "givemoney 0 0 5 0",
        ];
        for generation in [GameDialect::Titanium, GameDialect::EqMac, GameDialect::Rof2] {
            session::generation(&mut online, generation);
            for line in lines {
                for local in [false, true] {
                    assert_eq!(
                        gm_request(line, local, online.world()),
                        typed(line),
                        "{line} {generation:?} {local}"
                    );
                }
            }
        }
        // Spaces collapse as the words do; only what the chat line cannot
        // take is refused.
        assert_eq!(
            gm_request("  show   buffs ", false, online.world()),
            typed("show buffs")
        );
        assert!(gm_request("", false, online.world()).is_err());
        assert!(gm_request("#summon", false, online.world()).is_err());
        assert!(gm_request("bell\u{7}", false, online.world()).is_err());
        assert_eq!(
            gm_request("emote caf\u{e9}", false, online.world()),
            typed("emote caf\u{e9}")
        );
        let longest = "x".repeat(eq_client_core::chat::MAX_TEXT - 1);
        assert_eq!(gm_request(&longest, false, online.world()), typed(&longest));
        assert!(gm_request(&format!("{longest}x"), false, online.world()).is_err());
    }

    #[test]
    fn the_depop_helper_runs_only_locally_for_the_reconciled_current_npc() {
        use crate::online::{OnlineState, testing as session};
        use eq_client_core::{ClientCommand, SpawnKind, WorldEvent, targets::TargetState};

        let mut online = OnlineState::new(true);
        session::admit(&mut online, 1, session::player(7));
        let mut npc = session::pet(8, 0);
        npc.kind = SpawnKind::Npc;
        npc.pet_owner = None;
        let mut corpse = npc.clone();
        corpse.kind = SpawnKind::NpcCorpse;
        corpse.spawn_id = 9;
        session::spawns(&mut online, vec![npc.clone(), corpse]);
        let target = |spawn_id, revision| {
            WorldEvent::TargetAnswer(Admitted {
                session_id: 1,
                event: TargetAnswer::Changed {
                    request_id: 0,
                    state: TargetState {
                        revision,
                        spawn_id: Some(spawn_id),
                        available: true,
                    },
                },
            })
        };
        for (spawn_id, revision) in [(7, 1), (9, 2)] {
            session::news(&mut online, [target(spawn_id, revision)]);
            // No NPC chosen: the line goes as typed, and the server answers.
            assert_eq!(gm_request("depop", true, online.world()), typed("depop"));
        }
        session::news(&mut online, [target(8, 3)]);
        assert!(matches!(
            gm_request("depop", true, online.world()),
            Ok(ClientCommand::Target(Stamped {
                stamp: Stamp { session_id: 1, .. },
                command: TargetCommand::DepopLocalNpc {
                    target: TargetState {
                        revision: 3,
                        spawn_id: Some(8),
                        available: true
                    },
                    ..
                }
            }))
        ));
        // Off a local session the helper never runs: the line goes as typed.
        assert_eq!(gm_request("depop", false, online.world()), typed("depop"));
        assert_eq!(
            gm_request("depop 1", true, online.world()),
            typed("depop 1")
        );
        assert_eq!(
            gm_request("depopzone", true, online.world()),
            typed("depopzone")
        );
        session::generation(&mut online, eq_client_core::GameDialect::EqMac);
        assert_eq!(gm_request("depop", true, online.world()), typed("depop"));
        session::generation(&mut online, eq_client_core::GameDialect::Titanium);

        // A reused spawn ID cannot inherit the original selection.
        session::news(
            &mut online,
            [WorldEvent::Despawn(8), WorldEvent::Spawns(vec![npc])],
        );
        assert_eq!(gm_request("depop", true, online.world()), typed("depop"));
        online.select_target(Some(8));
        assert_eq!(gm_request("depop", true, online.world()), typed("depop"));
    }

    #[test]
    fn scripted_clicks_reach_only_buttons_in_open_windows() {
        use bevy::ecs::system::SystemState;
        let mut world = World::new();
        let button = |world: &mut World, display| {
            let frame = world
                .spawn(Node {
                    display,
                    ..default()
                })
                .id();
            world
                .spawn((
                    Node::default(),
                    Interaction::None,
                    InheritedVisibility::VISIBLE,
                    super::super::give::GiveButton,
                    ChildOf(frame),
                ))
                .id()
        };
        let closed = button(&mut world, Display::None);
        let mut state = SystemState::<(Commands, Buttons, Layout, Pointers)>::new(&mut world);
        let (_, buttons, layout, _) = state.get_mut(&mut world).unwrap();
        assert_eq!(find(ClickTarget::Give, &buttons, &layout), None);
        let open = button(&mut world, Display::Flex);
        let (mut commands, mut buttons, layout, mut pointers) = state.get_mut(&mut world).unwrap();
        assert_eq!(find(ClickTarget::Give, &buttons, &layout), Some(open));
        press(
            &mut commands,
            open,
            ClickTarget::Give,
            &mut buttons,
            &mut pointers,
        );
        state.apply(&mut world);
        assert_eq!(world.get::<Interaction>(open), Some(&Interaction::Pressed));
        assert!(
            world
                .get::<super::super::tooltip::ScriptPressed>(open)
                .is_some()
        );
        assert_eq!(world.get::<Interaction>(closed), Some(&Interaction::None));
    }

    #[test]
    fn scripted_loot_buttons_reach_the_normal_request_with_both_destinations() {
        use crate::online::{OnlineState, testing};
        use eq_client_core::{
            ClientCommand, Coins, WorldEvent,
            loot::{LootResponse, LootUpdate},
        };
        for (auto, own) in [(false, false), (true, false), (false, true), (true, true)] {
            let target = ClickTarget::Trade(TradeClick::Take(0));
            let click = if auto {
                Step::RightClick(target)
            } else {
                Step::Click(target)
            };
            let (mut app, _) = background(vec![
                Step::Press(vec![KeyCode::KeyL]),
                Step::Wait(Duration::from_millis(100)),
                click,
                Step::Wait(Duration::from_secs(2)),
            ]);
            let online = scripted_loot_world(own);
            let rx = scripted_loot_input(&mut app, online);
            frame_at(&mut app, 0);
            assert!(matches!(
                rx.try_recv(),
                Ok(ClientCommand::Looting(Stamped {
                    command: LootCommand::Open { corpse_id: 9, .. },
                    ..
                }))
            ));
            let mut item = crate::preview::items().remove(0);
            item.details.flags.clear();
            if own {
                item.details.flags.push("NO DROP".into());
            }
            testing::news(
                &mut app.world_mut().resource_mut::<OnlineState>(),
                [
                    WorldEvent::Loot(LootUpdate::Opened {
                        response: LootResponse::Normal,
                        coins: Coins::default(),
                    }),
                    WorldEvent::Loot(LootUpdate::Item {
                        place: 0,
                        item: Box::new(item),
                    }),
                    WorldEvent::Loot(LootUpdate::Listed { corpse_id: 9 }),
                ],
            );
            for ms in [10, 120, 250, 400, 550, 700, 850, 1000] {
                frame_at(&mut app, ms);
                assert_eq!(
                    app.world().resource::<crate::confirm::Asked>().question(),
                    None
                );
            }
            assert!(matches!(
                rx.try_recv(),
                Ok(ClientCommand::Looting(Stamped { command: LootCommand::Take { corpse_id: 9, own_id: 7, place: 0, auto: sent, .. }, .. })) if sent == auto
            ));
            assert!(
                rx.try_recv().is_err(),
                "one scripted gesture queues one request"
            );
            assert!(
                app.world()
                    .resource::<OnlineState>()
                    .world()
                    .loot()
                    .unwrap()
                    .items
                    .contains_key(&0)
            );
        }
    }

    fn scripted_loot_world(own: bool) -> crate::online::OnlineState {
        use crate::online::{OnlineState, testing};
        let mut online = OnlineState::new(true);
        testing::admit(&mut online, 5, testing::player(7));
        testing::inventory(
            &mut online,
            eq_client_core::inventory::InventoryUpdate::Snapshot(Vec::new()),
        );
        let mut corpse = testing::pet(9, 7);
        corpse.kind = eq_client_core::SpawnKind::NpcCorpse;
        corpse.name = if own {
            "eXaMpLe's_corpse679"
        } else {
            "Test corpse"
        }
        .into();
        testing::spawns(&mut online, vec![corpse]);
        online.select_target(Some(9));
        online
    }

    #[test]
    fn scripted_loot_confirmation_answers_while_the_question_is_open() {
        for auto in [false, true] {
            for accept in [false, true] {
                let target = ClickTarget::Trade(TradeClick::Take(0));
                let (mut app, _) = background(vec![
                    Step::Press(vec![KeyCode::KeyL]),
                    Step::Wait(Duration::from_millis(100)),
                    if auto {
                        Step::RightClick(target)
                    } else {
                        Step::Click(target)
                    },
                    Step::Wait(Duration::from_millis(400)),
                    Step::Click(ClickTarget::Answer(accept)),
                ]);
                let rx = scripted_loot_input(&mut app, scripted_loot_world(false));
                app.add_systems(
                    Update,
                    (crate::confirm::buttons, crate::confirm::window)
                        .chain()
                        .before(crate::trade::no_drop::confirm),
                );
                let dialog = app
                    .world_mut()
                    .spawn(Node {
                        display: Display::None,
                        ..default()
                    })
                    .id();
                app.world_mut().spawn((
                    Button,
                    crate::confirm::AnswerButton(accept),
                    ChildOf(dialog),
                    laid_out(Vec2::new(600.0, 360.0), 40.0, 20),
                ));
                frame_at(&mut app, 0);
                assert!(matches!(
                    rx.try_recv(),
                    Ok(eq_client_core::ClientCommand::Looting(Stamped {
                        command: LootCommand::Open { .. },
                        ..
                    }))
                ));
                scripted_loot_listing(&mut app, 0, true);
                let mut saw_question = false;
                for ms in (10..=1600).step_by(10) {
                    let visible = app
                        .world()
                        .resource::<crate::confirm::Asked>()
                        .question()
                        .is_some();
                    saw_question |= visible;
                    app.world_mut().get_mut::<Node>(dialog).unwrap().display = if visible {
                        Display::Flex
                    } else {
                        Display::None
                    };
                    frame_at(&mut app, ms);
                }
                assert!(
                    saw_question,
                    "another corpse must ask before the scripted answer"
                );
                assert_eq!(
                    app.world().resource::<crate::confirm::Asked>().question(),
                    None
                );
                if accept {
                    assert!(
                        matches!(rx.try_recv(), Ok(eq_client_core::ClientCommand::Looting(Stamped { command: LootCommand::Take { auto: sent, .. }, .. })) if sent==auto)
                    );
                }
                assert!(rx.try_recv().is_err(), "No sends nothing; Yes sends once");
                assert!(
                    app.world()
                        .resource::<crate::online::OnlineState>()
                        .world()
                        .loot()
                        .unwrap()
                        .items
                        .contains_key(&0)
                );
            }
        }
    }

    #[test]
    fn script_loot_explains_an_occupied_cursor_for_both_buttons_on_a_listed_item() {
        use eq_client_core::inventory::{InventorySlot, InventoryUpdate};
        for click in ["click", "right_click"] {
            let steps = parse::parse(
                &format!("press(\"L\")\nwait(100)\n{click}(\"loot\", 0)\nwait(500)"),
                Path::new("synthetic"),
            )
            .unwrap();
            let (mut app, _) = background(steps);
            let rx = scripted_loot_input(&mut app, scripted_loot_world(false));
            frame_at(&mut app, 0);
            assert!(matches!(
                rx.try_recv(),
                Ok(eq_client_core::ClientCommand::Looting(Stamped {
                    command: LootCommand::Open { .. },
                    ..
                }))
            ));
            scripted_loot_listing(&mut app, 0, false);
            let mut held = crate::preview::items().remove(0);
            held.slot = InventorySlot::CURSOR;
            crate::online::testing::inventory(
                &mut app.world_mut().resource_mut::<crate::online::OnlineState>(),
                InventoryUpdate::Snapshot(vec![held]),
            );
            for ms in (10..=1000).step_by(10) {
                frame_at(&mut app, ms);
            }
            let lines = app
                .world()
                .resource::<crate::chat::ChatState>()
                .history
                .lines(eq_client_core::chat::ChatTab::System);
            assert_eq!(
                lines
                    .iter()
                    .filter(|(_, line)| line.message.text == "Your cursor must be empty to loot.")
                    .count(),
                1,
                "{click}"
            );
            assert!(rx.try_recv().is_err());
        }
    }

    #[test]
    fn script_right_click_on_row_one_ignores_an_empty_row_zero_hover() {
        for competing_hover in [false, true] {
            let steps = parse::parse(
                "press(\"L\")\nwait(100)\nright_click(\"loot\", 1)\nwait(1000)",
                Path::new("synthetic"),
            )
            .unwrap();
            let (mut app, _) = background(steps);
            let rx = scripted_loot_input(&mut app, scripted_loot_world(false));
            app.world_mut().spawn((
                Button,
                crate::trade::Action::Take {
                    place: 1,
                    auto: false,
                },
                Node::default(),
                Interaction::None,
                laid_out(Vec2::new(300.0, 200.0), 50.0, 10),
            ));
            frame_at(&mut app, 0);
            assert!(matches!(
                rx.try_recv(),
                Ok(eq_client_core::ClientCommand::Looting(Stamped {
                    command: LootCommand::Open { corpse_id: 9, .. },
                    ..
                }))
            ));
            // The first pickup's server result left only row one populated.
            scripted_loot_listing(&mut app, 1, false);
            if competing_hover {
                let world = app.world_mut();
                let mut controls = world.query::<(&crate::trade::Action, &mut Interaction)>();
                for (action, mut interaction) in controls.iter_mut(world) {
                    if matches!(action, crate::trade::Action::Take { place: 0, .. }) {
                        *interaction = Interaction::Hovered;
                    }
                }
            }
            for ms in (10..=1500).step_by(10) {
                frame_at(&mut app, ms);
            }
            assert!(matches!(
                rx.try_recv(),
                Ok(eq_client_core::ClientCommand::Looting(Stamped {
                    command: LootCommand::Take {
                        place: 1,
                        auto: true,
                        ..
                    },
                    ..
                }))
            ));
            assert!(rx.try_recv().is_err());
            let world = app.world().resource::<crate::online::OnlineState>().world();
            assert!(world.loot().unwrap().items.contains_key(&1));
            assert!(
                !world
                    .inventory()
                    .items()
                    .contains_key(&eq_client_core::inventory::InventorySlot::CURSOR)
            );
        }
    }

    fn scripted_loot_listing(app: &mut App, place: u16, no_drop: bool) {
        use eq_client_core::{
            Coins, WorldEvent,
            loot::{LootResponse, LootUpdate},
        };
        let mut item = crate::preview::items().remove(0);
        item.details.flags = if no_drop {
            vec!["NO DROP".into()]
        } else {
            Vec::new()
        };
        crate::online::testing::news(
            &mut app.world_mut().resource_mut::<crate::online::OnlineState>(),
            [
                WorldEvent::Loot(LootUpdate::Opened {
                    response: LootResponse::Normal,
                    coins: Coins::default(),
                }),
                WorldEvent::Loot(LootUpdate::Item {
                    place,
                    item: Box::new(item),
                }),
                WorldEvent::Loot(LootUpdate::Listed { corpse_id: 9 }),
            ],
        );
    }

    fn scripted_loot_input(
        app: &mut App,
        online: crate::online::OnlineState,
    ) -> std::sync::mpsc::Receiver<eq_client_core::ClientCommand> {
        let (tx, rx) = std::sync::mpsc::sync_channel(8);
        app.insert_resource(online)
            .insert_resource(crate::outbox::Outbox::new(Some(tx)))
            .init_resource::<crate::confirm::Asked>()
            .add_systems(
                Update,
                (
                    crate::online::carry_as,
                    crate::trade::input,
                    crate::trade::no_drop::confirm,
                )
                    .chain(),
            );
        app.world_mut()
            .resource_mut::<crate::ViewerSettings>()
            .0
            .installed_client = eq_client_assets::ui::InstalledClient::Titanium;
        app.world_mut()
            .resource_mut::<crate::options::OptionsState>()
            .options
            .loot_no_drop = eq_client_core::no_drop::LootNoDrop::Ask;
        crate::keys::testing::install(app);
        // Direct looting has no native default. Bind the key that the fixture presses.
        crate::keys::testing::bind(
            app,
            crate::keys::Act::Loot,
            crate::keys::Chord::key(KeyCode::KeyL),
        );
        app.world_mut().spawn((
            Button,
            crate::trade::Action::Take {
                place: 0,
                auto: false,
            },
            Interaction::None,
            Node::default(),
            laid_out(Vec2::new(200.0, 200.0), 50.0, 10),
        ));
        rx
    }

    #[test]
    fn scripted_drop_click_uses_the_inventory_button_and_ordinary_confirmation() {
        drop_script(false);
    }

    #[test]
    fn script_world_click_runs_the_scene_release_and_default_confirmation() {
        drop_script(true);
    }

    #[allow(clippy::too_many_lines)] // Run both initiators through the same complete UI fixture.
    fn drop_script(world_gesture: bool) {
        use crate::{
            confirm::{AnswerButton, Asked, Question},
            inventory::ground_drop::{DropButton, input},
            online::{OnlineState, testing},
            windows::{Shown, WindowId},
        };
        use eq_client_core::inventory::{InventorySlot, InventoryUpdate};

        let (mut app, _) = background(vec![
            Step::Click(if world_gesture {
                ClickTarget::World {
                    admission: 7,
                    x: 400,
                    y: 300,
                }
            } else {
                ClickTarget::Drop
            }),
            Step::Wait(Duration::from_millis(100)),
            Step::Click(ClickTarget::Answer(true)),
        ]);
        let mut online = OnlineState::new(true);
        testing::admit(&mut online, 7, testing::player(9));
        testing::empty_carried_coins(&mut online);
        let mut item = crate::preview::items().remove(0);
        item.slot = InventorySlot::CURSOR;
        item.bag_slots = 0;
        item.stack_count = None;
        item.rules.ground_drop_serial = std::num::NonZeroU32::new(17);
        testing::inventory(&mut online, InventoryUpdate::Snapshot(vec![item.clone()]));
        let (sender, receiver) = std::sync::mpsc::sync_channel(4);
        app.insert_resource(online)
            .insert_resource(crate::outbox::Outbox::new(Some(sender)))
            .init_resource::<Asked>()
            .add_systems(
                Update,
                (crate::confirm::buttons, input, crate::confirm::window).chain(),
            );
        if world_gesture {
            app.init_resource::<crate::entities::NearbyEntities>()
                .add_systems(
                    Update,
                    (crate::target::input, crate::target::aim)
                        .chain()
                        .before(input),
                );
            let mut camera = Camera::default();
            camera.computed.clip_from_view =
                Mat4::perspective_infinite_reverse_rh(std::f32::consts::FRAC_PI_4, 4.0 / 3.0, 0.1);
            camera.computed.target_info = Some(bevy::camera::RenderTargetInfo {
                physical_size: UVec2::new(800, 600),
                scale_factor: 1.0,
            });
            app.world_mut().spawn((
                camera,
                GlobalTransform::from_translation(Vec3::new(0.0, 0.0, 10.0)),
                crate::OrbitCamera {
                    focus: Vec3::ZERO,
                    radius: 10.0,
                    yaw: 0.0,
                    pitch: 0.0,
                    pulled: None,
                    view: default(),
                    look: 0.0,
                },
            ));
        } else {
            app.world_mut()
                .resource_mut::<Shown>()
                .open(WindowId::Inventory);
            app.world_mut().spawn((
                Button,
                DropButton,
                laid_out(Vec2::new(240.0, 360.0), 40.0, 1),
            ));
        }
        let dialog = app.world_mut().spawn(Node::default()).id();
        app.world_mut().spawn((
            Button,
            AnswerButton(true),
            ChildOf(dialog),
            laid_out(Vec2::new(600.0, 360.0), 40.0, 2),
        ));
        let mut asked = false;
        for ms in (0..=1_500).step_by(10) {
            let visible = app
                .world()
                .resource::<Shown>()
                .is_open(WindowId::Confirmation);
            app.world_mut().get_mut::<Node>(dialog).unwrap().display = if visible {
                Display::Flex
            } else {
                Display::None
            };
            frame_at(&mut app, ms);
            if matches!(
                app.world().resource::<Asked>().question(),
                Some(Question::DropItem { .. })
            ) {
                asked = true;
                assert!(receiver.try_recv().is_err());
            }
        }
        assert!(asked);
        let eq_client_core::ClientCommand::Inventory(Stamped {
            stamp,
            command: InventoryCommand::Drop(request),
        }) = receiver.try_recv().unwrap()
        else {
            panic!("expected one confirmed drop");
        };
        assert_eq!(
            (stamp.session_id, request.own_id, request.item),
            (7, 9, item)
        );
        assert!(receiver.try_recv().is_err());
    }

    /// A duel question shown, its Yes laid out as the skin draws it (with
    /// its skin id), and a script running one step at it: the script
    /// accepts as the player's click does, once, and the question closes.
    fn a_script_step_accepts_a_duel(step: Step) {
        use crate::{
            confirm::{AnswerButton, Asked, QuestionText},
            online::{OnlineState, testing},
            skinned::SkinId,
            windows::{Shown, WindowId},
        };
        use eq_client_core::{
            WorldEvent,
            confirmations::{ConsentId, ConsentKind},
            socials::DuelQuestion,
        };

        let (mut app, _) = background(vec![step]);
        let mut online = OnlineState::new(true);
        testing::admit(&mut online, 7, testing::player(9));
        let id = ConsentId {
            session_id: 7,
            kind: ConsentKind::Duel,
            sequence: 1,
        };
        testing::news(
            &mut online,
            [WorldEvent::DuelOffer(DuelQuestion { id, challenger: 5 })],
        );
        let (sender, receiver) = std::sync::mpsc::sync_channel(4);
        app.insert_resource(online)
            .insert_resource(crate::outbox::Outbox::new(Some(sender)))
            .init_resource::<Asked>()
            .init_resource::<crate::chat::ChatState>()
            .init_resource::<crate::spellbook::SpellNames>()
            .add_systems(
                Update,
                (
                    crate::confirm::buttons,
                    crate::confirm::window,
                    crate::confirm::show,
                )
                    .chain(),
            );
        app.world_mut()
            .resource_mut::<Shown>()
            .open(WindowId::Confirmation);
        let dialog = app.world_mut().spawn(Node::default()).id();
        app.world_mut()
            .spawn((QuestionText, Text::default(), ChildOf(dialog)));
        app.world_mut().spawn((
            Button,
            AnswerButton(true),
            SkinId {
                window: WindowId::Confirmation,
                id: "Yes_Button".into(),
            },
            ChildOf(dialog),
            laid_out(Vec2::new(600.0, 360.0), 40.0, 2),
        ));
        for ms in (0..=1_000).step_by(10) {
            frame_at(&mut app, ms);
        }
        // The Yes went out once, as the player's own click sends it.
        let sent: Vec<_> = receiver.try_iter().collect();
        assert!(
            matches!(
                sent.as_slice(),
                [eq_client_core::ClientCommand::Duel(Stamped { stamp: Stamp { session_id: 7, .. }, command: DuelCommand::Answer { offer_id, accept: true } })] if *offer_id == id
            ),
            "{sent:?}"
        );
        assert!(
            app.world()
                .resource::<OnlineState>()
                .world()
                .duel()
                .is_none()
        );
    }

    #[test]
    fn a_script_can_accept_a_duel() {
        a_script_step_accepts_a_duel(Step::Click(ClickTarget::Answer(true)));
    }

    /// Named by its skin id, the Yes is the same control.
    #[test]
    fn a_script_can_accept_a_duel_by_the_buttons_skin_id() {
        a_script_step_accepts_a_duel(Step::Click(ClickTarget::Button(
            "confirmation",
            "Yes_Button",
        )));
    }

    /// A held click presses a control as a click does.
    #[test]
    fn a_script_can_accept_a_duel_with_a_held_click() {
        a_script_step_accepts_a_duel(Step::HoldClick(
            ClickTarget::Answer(true),
            Duration::from_millis(200),
        ));
    }

    #[test]
    fn scripted_drop_click_cannot_open_confirmation_when_capability_is_withheld() {
        use crate::{
            confirm::Asked,
            inventory::ground_drop::{DropButton, input},
            online::{OnlineState, testing},
            windows::{Shown, WindowId},
        };
        use eq_client_core::{
            Capability, WorldEvent,
            inventory::{InventorySlot, InventoryUpdate},
        };

        let (mut app, _) = background(vec![Step::Click(ClickTarget::Drop)]);
        let mut online = OnlineState::new(true);
        testing::news(
            &mut online,
            [WorldEvent::Entered {
                capabilities: Capability::ALL
                    .into_iter()
                    .filter(|capability| *capability != Capability::GroundDropping)
                    .collect(),
                choices: vec![],
                session_id: 7,
                zone: "fixture".into(),
                player: Box::new(testing::player(9)),
                far_clip: None,
                spell_landing_flag: None,
                zone_id: 0,
            }],
        );
        testing::connect(&mut online, true);
        testing::empty_carried_coins(&mut online);
        let mut item = crate::preview::items().remove(0);
        item.slot = InventorySlot::CURSOR;
        item.bag_slots = 0;
        item.stack_count = None;
        item.rules.ground_drop_serial = std::num::NonZeroU32::new(17);
        testing::inventory(&mut online, InventoryUpdate::Snapshot(vec![item]));
        let (sender, receiver) = std::sync::mpsc::sync_channel(1);
        app.insert_resource(online)
            .insert_resource(crate::outbox::Outbox::new(Some(sender)))
            .init_resource::<Asked>()
            .add_systems(Update, input);
        app.world_mut()
            .resource_mut::<Shown>()
            .open(WindowId::Inventory);
        let button = app
            .world_mut()
            .spawn((
                Button,
                DropButton,
                laid_out(Vec2::new(240.0, 360.0), 40.0, 1),
            ))
            .id();

        for ms in (0..=1_500).step_by(10) {
            frame_at(&mut app, ms);
            assert!(app.world().resource::<Asked>().question().is_none());
        }
        assert_eq!(
            app.world().get::<Node>(button).unwrap().display,
            Display::None
        );
        assert!(receiver.try_recv().is_err());
    }

    /// An offline app driving `steps`, with the real pointer outside its
    /// window and the script pointer's arrow, on a clock the test sets.
    fn pointing(steps: Vec<Step>) -> App {
        let mut app = crate::testing::app();
        app.insert_resource(Time::<Real>::new(std::time::Instant::now()))
            .init_resource::<crate::windows::Moves>()
            .add_message::<bevy::input::keyboard::KeyboardInput>()
            .add_message::<bevy::window::WindowFocused>()
            .add_message::<AppExit>()
            .insert_resource(Script::new(steps).offline_preview(true))
            .add_systems(Startup, pointer::spawn)
            .add_systems(Update, (drive, pointer::draw).chain());
        app
    }

    /// Production `PreUpdate` input/drive/click order, without any OS window or
    /// network connection. The script has public-session input permissions.
    pub(super) fn background(steps: Vec<Step>) -> (App, Entity) {
        let mut app = crate::testing::app();
        app.insert_resource(Time::<Real>::new(std::time::Instant::now()))
            .init_resource::<crate::windows::Moves>()
            .add_message::<bevy::input::keyboard::KeyboardInput>()
            .add_message::<bevy::input::keyboard::KeyboardFocusLost>()
            .add_message::<bevy::input::mouse::MouseButtonInput>()
            .add_message::<bevy::input::mouse::MouseWheel>()
            .add_message::<bevy::input::mouse::MouseMotion>()
            .add_message::<bevy::window::WindowFocused>()
            .add_message::<AppExit>()
            .init_resource::<SeenKeys>()
            .add_systems(
                PreUpdate,
                (
                    bevy::input::keyboard::keyboard_input_system,
                    bevy::input::mouse::mouse_button_input_system,
                )
                    .in_set(bevy::input::InputSystems),
            )
            .add_systems(Update, collect_keys);
        crate::install_script(&mut app, (None, None), true, InputMode::Background);
        app.insert_resource(Script::new(steps).input_mode(InputMode::Background));
        let window = app
            .world_mut()
            .query_filtered::<Entity, With<PrimaryWindow>>()
            .single(app.world())
            .unwrap();
        app.world_mut().get_mut::<Window>(window).unwrap().focused = false;
        (app, window)
    }

    #[derive(Default, Resource)]
    struct SeenKeys(Vec<bevy::input::keyboard::KeyboardInput>);

    #[allow(clippy::needless_pass_by_value)] // Bevy system parameters are wrappers.
    fn collect_keys(
        mut events: MessageReader<bevy::input::keyboard::KeyboardInput>,
        mut seen: ResMut<SeenKeys>,
    ) {
        seen.0.extend(events.read().cloned());
    }

    fn native_key(app: &mut App, window: Entity, key_code: KeyCode, pressed: bool) {
        use bevy::input::{ButtonState, keyboard::KeyboardInput};
        let state = if pressed {
            ButtonState::Pressed
        } else {
            ButtonState::Released
        };
        let (logical_key, text) = parse::typed(key_code, false, false);
        app.world_mut().write_message(KeyboardInput {
            key_code,
            logical_key,
            state,
            text: text.filter(|_| pressed).map(Into::into),
            repeat: false,
            window,
        });
    }

    fn set_focus(app: &mut App, window: Entity, focused: bool) {
        app.world_mut().get_mut::<Window>(window).unwrap().focused = focused;
        app.world_mut()
            .write_message(bevy::window::WindowFocused { window, focused });
    }

    fn pressed_give() -> (App, Entity, Entity) {
        let (mut app, window) = background(vec![Step::HoldClick(
            ClickTarget::Give,
            Duration::from_secs(2),
        )]);
        let (give, _) = give_and_attack(&mut app);
        for ms in [0, 10, 260] {
            frame_at(&mut app, ms);
        }
        assert_eq!(interaction(&app, give), Interaction::Pressed);
        assert!(
            app.world()
                .resource::<ButtonInput<MouseButton>>()
                .pressed(MouseButton::Left)
        );
        (app, window, give)
    }

    #[test]
    fn background_runs_use_public_permissions_and_do_not_repeat_held_input() {
        use bevy::ecs::system::RunSystemOnce;
        let (mut app, window) = background(vec![Step::Hold(
            vec![KeyCode::KeyW],
            Duration::from_millis(100),
        )]);
        frame_at(&mut app, 0);
        assert!(app.world().resource::<Script>().unattended());
        assert!(!app.world().resource::<Script>().local);
        assert!(!app.world().resource::<Script>().offline);
        assert!(app.world().resource::<Script>().pointer_owned());
        assert!(
            app.world_mut()
                .run_system_once(|keys: crate::keys::Keys| keys.focused())
                .unwrap()
        );
        set_focus(&mut app, window, false);
        app.world_mut()
            .write_message(bevy::input::keyboard::KeyboardFocusLost);
        frame_at(&mut app, 20);
        let keys = app.world().resource::<ButtonInput<KeyCode>>();
        assert!(keys.pressed(KeyCode::KeyW));
        assert!(!keys.just_pressed(KeyCode::KeyW));
        set_focus(&mut app, window, true);
        app.world_mut()
            .get_mut::<Window>(window)
            .unwrap()
            .set_cursor_position(Some(Vec2::new(10.0, 10.0)));
        for ms in [40, 100, 110] {
            frame_at(&mut app, ms);
        }
        assert!(!app.world().contains_resource::<Script>());
        assert_eq!(
            app.world().resource::<RunStatus>().phase(),
            Phase::Completed
        );
        let events = &app.world().resource::<SeenKeys>().0;
        assert_eq!(
            events
                .iter()
                .filter(|event| event.state.is_pressed())
                .count(),
            1
        );
        assert_eq!(
            events
                .iter()
                .filter(|event| !event.state.is_pressed())
                .count(),
            1
        );
        assert_eq!(*app.world().resource::<InputMode>(), InputMode::Background);
    }

    #[test]
    fn a_run_that_fails_stops_autorun_once_and_a_relatched_autorun_stays_on() {
        // The real status copy (`observe`) rewrites the status every frame
        // while the finished run stays loaded; the stop acts only when the
        // run first reads Failed.
        let autorun = |app: &App| app.world().resource::<crate::motion::Controls>().autorun();
        let (mut app, window) = background(Vec::new());
        app.init_resource::<crate::motion::Controls>().add_systems(
            Update,
            crate::motion::stop_autorun_after_failed_script.after(observe),
        );
        app.insert_resource(Script::new(vec![Step::Hold(
            vec![KeyCode::KeyW],
            Duration::from_secs(1),
        )]));
        app.world_mut()
            .resource_mut::<crate::motion::Controls>()
            .set_autorun(true);
        set_focus(&mut app, window, true);
        frame_at(&mut app, 0);
        frame_at(&mut app, 10);
        assert!(autorun(&app), "the run is under way");
        set_focus(&mut app, window, false);
        frame_at(&mut app, 20);
        assert_eq!(app.world().resource::<RunStatus>().phase(), Phase::Failed);
        assert!(
            app.world().get_resource::<Script>().is_some(),
            "the run stays loaded"
        );
        assert!(!autorun(&app), "a failed run takes the latch off");
        app.world_mut()
            .resource_mut::<crate::motion::Controls>()
            .set_autorun(true);
        for ms in (30..=200).step_by(10) {
            frame_at(&mut app, ms);
        }
        assert!(autorun(&app), "the player's latch after the run stays on");
        // A run that completes leaves the latch.
        app.insert_resource(Script::new(vec![Step::Wait(Duration::from_millis(10))]));
        set_focus(&mut app, window, true);
        for ms in (210..=400).step_by(10) {
            frame_at(&mut app, ms);
        }
        assert_eq!(
            app.world().resource::<RunStatus>().phase(),
            Phase::Completed
        );
        assert!(autorun(&app), "a completed run leaves the latch");
    }

    #[test]
    fn default_public_runs_still_wait_for_focus_and_cancel_on_focus_loss() {
        let (mut app, window) = background(Vec::new());
        app.insert_resource(Script::new(vec![Step::Hold(
            vec![KeyCode::KeyW],
            Duration::from_secs(1),
        )]));
        frame_at(&mut app, 0);
        assert_eq!(
            app.world().resource::<RunStatus>().phase(),
            Phase::WaitingForFocus
        );
        set_focus(&mut app, window, true);
        frame_at(&mut app, 10);
        assert!(
            app.world()
                .resource::<ButtonInput<KeyCode>>()
                .pressed(KeyCode::KeyW)
        );
        set_focus(&mut app, window, false);
        frame_at(&mut app, 20);
        assert_eq!(app.world().resource::<RunStatus>().phase(), Phase::Failed);
        assert!(
            !app.world()
                .resource::<ButtonInput<KeyCode>>()
                .pressed(KeyCode::KeyW)
        );
    }

    #[test]
    fn background_waits_for_native_ownership_and_rechecks_before_the_first_action() {
        let (mut app, window) = background(vec![Step::Press(vec![KeyCode::KeyA])]);
        set_focus(&mut app, window, true);
        app.world_mut()
            .get_mut::<Window>(window)
            .unwrap()
            .set_cursor_position(Some(Vec2::new(10.0, 10.0)));
        native_key(&mut app, window, KeyCode::KeyW, true);
        frame_at(&mut app, 0);
        assert_eq!(
            app.world().resource::<RunStatus>().phase(),
            Phase::WaitingForInput
        );
        assert!(!app.world().resource::<Script>().pointer_owned());
        frame_at(&mut app, 10);
        assert_eq!(
            app.world().resource::<RunStatus>().phase(),
            Phase::WaitingForInput
        );
        native_key(&mut app, window, KeyCode::KeyW, false);
        frame_at(&mut app, 20);
        assert_eq!(
            app.world().resource::<RunStatus>().phase(),
            Phase::WaitingForInput
        );
        frame_at(&mut app, 30);
        assert!(
            app.world()
                .resource::<ButtonInput<KeyCode>>()
                .pressed(KeyCode::KeyA)
        );
        frame_at(&mut app, 40);
        assert!(
            !app.world()
                .resource::<ButtonInput<KeyCode>>()
                .pressed(KeyCode::KeyA)
        );
        assert_eq!(
            app.world()
                .resource::<SeenKeys>()
                .0
                .iter()
                .filter(|e| e.key_code == KeyCode::KeyA && e.state.is_pressed())
                .count(),
            1
        );
    }

    #[test]
    fn passive_background_observation_keeps_wait_select_and_reports_running() {
        for (focused, pointer) in [(true, false), (false, true), (true, true)] {
            let (mut app, window) = background(vec![
                Step::WaitSelect,
                Step::Report("observed selection".into()),
                Step::Wait(Duration::from_millis(10)),
            ]);
            set_focus(&mut app, window, focused);
            if pointer {
                app.world_mut()
                    .get_mut::<Window>(window)
                    .unwrap()
                    .set_cursor_position(Some(Vec2::new(10.0, 10.0)));
            }
            for ms in [0, 10] {
                frame_at(&mut app, ms);
                let script = app.world().resource::<Script>();
                assert!(script.pointer_owned());
                assert!(matches!(script.current, Some((Step::WaitSelect, _))));
                assert_eq!(app.world().resource::<RunStatus>().phase(), Phase::Running);
            }
            // Only actual selection state satisfies the wait, even while watched.
            app.world_mut()
                .resource_mut::<crate::online::OnlineState>()
                .selection = Some(crate::character_select::Selection::new(1, Vec::new()));
            for ms in [20, 30, 40, 50, 60] {
                frame_at(&mut app, ms);
            }
            assert!(!app.world().contains_resource::<Script>());
            assert_eq!(
                app.world().resource::<RunStatus>().phase(),
                Phase::Completed
            );
            assert_eq!(
                app.world()
                    .resource::<SeenKeys>()
                    .0
                    .iter()
                    .filter(|event| event.state.is_pressed())
                    .count(),
                0
            );
        }
    }

    #[test]
    fn a_paused_background_run_yields_its_pointer_until_explicitly_resumed() {
        let (mut app, window) = background(vec![
            Step::Wait(Duration::from_millis(10)),
            Step::Press(vec![KeyCode::KeyA]),
        ]);
        frame_at(&mut app, 0);
        app.world_mut()
            .resource_mut::<RunControl>()
            .request(Request::Pause);
        frame_at(&mut app, 10);
        frame_at(&mut app, 20);
        assert_eq!(app.world().resource::<RunStatus>().phase(), Phase::Paused);
        assert!(!app.world().resource::<Script>().pointer_owned());
        set_focus(&mut app, window, true);
        frame_at(&mut app, 30);
        assert_eq!(app.world().resource::<RunStatus>().phase(), Phase::Paused);
        app.world_mut()
            .resource_mut::<RunControl>()
            .request(Request::Resume);
        frame_at(&mut app, 40);
        assert!(
            app.world()
                .resource::<ButtonInput<KeyCode>>()
                .pressed(KeyCode::KeyA)
        );
    }

    #[test]
    fn native_same_key_survives_background_cancellation_without_a_synthetic_release() {
        let (mut app, window) = background(vec![Step::Hold(
            vec![KeyCode::KeyW],
            Duration::from_secs(1),
        )]);
        frame_at(&mut app, 0);
        set_focus(&mut app, window, true);
        native_key(&mut app, window, KeyCode::KeyW, true);
        frame_at(&mut app, 10);
        assert!(!app.world().contains_resource::<Script>());
        assert_eq!(app.world().resource::<RunStatus>().phase(), Phase::Failed);
        assert!(
            app.world()
                .resource::<ButtonInput<KeyCode>>()
                .pressed(KeyCode::KeyW)
        );
        assert!(
            app.world()
                .resource::<SeenKeys>()
                .0
                .iter()
                .all(|event| event.state.is_pressed())
        );
        native_key(&mut app, window, KeyCode::KeyW, false);
        frame_at(&mut app, 20);
        assert!(
            !app.world()
                .resource::<ButtonInput<KeyCode>>()
                .pressed(KeyCode::KeyW)
        );
    }

    #[test]
    fn background_yields_to_wheel_input_and_other_app_windows() {
        use bevy::input::mouse::{MouseScrollUnit, MouseWheel};
        let (mut app, window) = background(vec![Step::Hold(
            vec![KeyCode::KeyW],
            Duration::from_secs(1),
        )]);
        frame_at(&mut app, 0);
        app.world_mut().write_message(MouseWheel {
            unit: MouseScrollUnit::Line,
            x: 0.0,
            y: 1.0,
            window,
            phase: bevy::input::touch::TouchPhase::Moved,
        });
        frame_at(&mut app, 10);
        assert!(!app.world().contains_resource::<Script>());
        assert!(
            !app.world()
                .resource::<ButtonInput<KeyCode>>()
                .pressed(KeyCode::KeyW)
        );

        let (mut app, _) = background(vec![Step::Press(vec![KeyCode::KeyA])]);
        let other = app.world_mut().spawn(Window::default()).id();
        native_key(&mut app, other, KeyCode::KeyW, true);
        frame_at(&mut app, 0);
        assert_eq!(
            app.world().resource::<RunStatus>().phase(),
            Phase::WaitingForInput
        );
        assert!(
            !app.world()
                .resource::<ButtonInput<KeyCode>>()
                .pressed(KeyCode::KeyA)
        );
    }

    #[test]
    fn passive_focus_and_pointer_observation_preserve_a_background_mouse_hold() {
        for pointer_return in [false, true] {
            let (mut app, window, give) = pressed_give();
            if pointer_return {
                app.world_mut()
                    .get_mut::<Window>(window)
                    .unwrap()
                    .set_cursor_position(Some(Vec2::new(10.0, 10.0)));
            } else {
                set_focus(&mut app, window, true);
            }
            frame_at(&mut app, 270);
            assert!(app.world().contains_resource::<Script>());
            assert_eq!(app.world().resource::<RunStatus>().phase(), Phase::Running);
            assert!(
                app.world()
                    .resource::<ButtonInput<MouseButton>>()
                    .pressed(MouseButton::Left)
            );
            assert_eq!(interaction(&app, give), Interaction::Pressed);
            assert!(
                !app.world()
                    .resource::<crate::clicks::LeftButton>()
                    .clicked(give)
            );
        }
    }

    #[test]
    fn a_native_same_button_press_is_preserved_when_the_script_yields() {
        let (mut app, window, give) = pressed_give();
        app.world_mut()
            .write_message(bevy::input::mouse::MouseButtonInput {
                button: MouseButton::Left,
                state: bevy::input::ButtonState::Pressed,
                window,
            });
        frame_at(&mut app, 270);
        assert!(!app.world().contains_resource::<Script>());
        assert!(
            app.world()
                .resource::<ButtonInput<MouseButton>>()
                .pressed(MouseButton::Left)
        );
        assert_eq!(interaction(&app, give), Interaction::None);
        assert!(
            !app.world()
                .resource::<crate::clicks::LeftButton>()
                .clicked(give)
        );
    }

    #[test]
    fn stop_runtime_limit_and_session_loss_cancel_background_mouse_presses() {
        use crate::online::testing as session;
        use eq_client_core::world::Link;
        for cause in ["stop", "runtime", "session"] {
            let (mut app, _, give) = pressed_give();
            let ms = match cause {
                "stop" => {
                    app.world_mut()
                        .resource_mut::<RunControl>()
                        .request(Request::Stop);
                    270
                }
                "runtime" => {
                    u64::try_from(eq_client_script::length::DEFAULT_RUNTIME.as_millis()).unwrap()
                        + 1
                }
                _ => {
                    let mut online = app.world_mut().resource_mut::<crate::online::OnlineState>();
                    online.enabled = true;
                    session::admit(&mut online, 1, session::player(7));
                    app.world_mut().resource_mut::<Script>().session = RunSession::Admitted;
                    session::link(
                        &mut app.world_mut().resource_mut::<crate::online::OnlineState>(),
                        Link::Ended,
                    );
                    270
                }
            };
            frame_at(&mut app, ms);
            assert!(!app.world().contains_resource::<Script>());
            assert!(
                !app.world()
                    .resource::<ButtonInput<MouseButton>>()
                    .pressed(MouseButton::Left),
                "{cause}"
            );
            assert!(
                !app.world()
                    .resource::<crate::clicks::LeftButton>()
                    .clicked(give),
                "{cause}"
            );
            assert_eq!(interaction(&app, give), Interaction::None, "{cause}");
        }
    }

    #[test]
    fn background_clicks_keep_real_geometry_and_coverage_checks() {
        let (mut app, _) = background(vec![Step::Click(ClickTarget::Give)]);
        let (give, _) = give_and_attack(&mut app);
        app.world_mut()
            .spawn((Button, laid_out(Vec2::new(240.0, 360.0), 100.0, 10)));
        for ms in [0, 10, 260, 270] {
            frame_at(&mut app, ms);
        }
        assert_ne!(interaction(&app, give), Interaction::Pressed);
        assert_eq!(app.world().resource::<RunStatus>().phase(), Phase::Failed);
        assert!(
            !app.world()
                .resource::<ButtonInput<MouseButton>>()
                .pressed(MouseButton::Left)
        );
    }

    #[test]
    fn viewer_factory_preserves_mode_and_separates_local_offline_permissions() {
        for mode in [InputMode::Attended, InputMode::Background] {
            for online in [false, true] {
                let config = crate::ViewerConfig {
                    script_input_mode: mode,
                    ..default()
                };
                let run = Script::for_viewer(
                    Program::parse("wait(10)", Path::new(".")).unwrap(),
                    &config,
                    online,
                );
                assert_eq!(run.input_mode, mode);
                assert!(!run.local);
                assert_eq!(run.offline, !online);
                assert!(!run.owns_input);
            }
        }
    }

    /// Runs a frame `ms` into the run.
    pub(super) fn frame_at(app: &mut App, ms: u64) {
        let mut time = app.world_mut().resource_mut::<Time<Real>>();
        let startup = time.startup();
        time.update_with_instant(startup + Duration::from_millis(ms));
        app.update();
    }

    #[test]
    fn regaining_focus_during_a_wait_preserves_a_requested_boundary_pause() {
        use bevy::window::WindowFocused;

        let steps = vec![
            Step::Wait(Duration::from_secs(1)),
            Step::Press(vec![KeyCode::KeyA]),
        ];
        let mut app = pointing(Vec::new());
        app.insert_resource(Script::new(steps))
            .init_resource::<RunControl>();
        let window = app
            .world_mut()
            .query_filtered::<Entity, With<PrimaryWindow>>()
            .single(app.world())
            .unwrap();
        for (ms, focused, expected) in [
            (0, true, Phase::Running),
            (10, false, Phase::WaitingForFocus),
            (20, true, Phase::Pausing),
        ] {
            if expected == Phase::Pausing {
                app.world_mut()
                    .resource_mut::<RunControl>()
                    .request(Request::Pause);
            }
            app.world_mut()
                .write_message(WindowFocused { window, focused });
            frame_at(&mut app, ms);
            assert_eq!(app.world().resource::<Script>().status().phase(), expected);
        }
        frame_at(&mut app, 1_000);
        assert_eq!(
            app.world().resource::<Script>().status().phase(),
            Phase::Paused
        );
    }

    #[test]
    fn pausing_and_single_stepping_release_input_between_actions() {
        let mut app = pointing(vec![
            Step::Hold(vec![KeyCode::KeyW], Duration::from_millis(100)),
            Step::Press(vec![KeyCode::KeyA]),
            Step::Wait(Duration::from_millis(10)),
        ]);
        app.init_resource::<RunControl>()
            .init_resource::<RunStatus>()
            .add_systems(Update, observe.after(drive));
        frame_at(&mut app, 0);
        app.world_mut()
            .resource_mut::<RunControl>()
            .request(Request::Pause);
        frame_at(&mut app, 50);
        assert!(
            app.world()
                .resource::<ButtonInput<KeyCode>>()
                .pressed(KeyCode::KeyW)
        );
        assert_eq!(app.world().resource::<RunStatus>().phase(), Phase::Pausing);
        frame_at(&mut app, 100);
        assert!(
            !app.world()
                .resource::<ButtonInput<KeyCode>>()
                .pressed(KeyCode::KeyW)
        );
        assert_eq!(app.world().resource::<RunStatus>().phase(), Phase::Paused);
        assert_eq!(app.world().resource::<RunStatus>().progress(), (1, 3));

        app.world_mut()
            .resource_mut::<RunControl>()
            .request(Request::Step);
        frame_at(&mut app, 5_000);
        assert!(
            app.world()
                .resource::<ButtonInput<KeyCode>>()
                .pressed(KeyCode::KeyA)
        );
        frame_at(&mut app, 5_010);
        let status = app.world().resource::<RunStatus>();
        assert_eq!(status.phase(), Phase::Paused);
        assert_eq!(status.progress(), (2, 3));
        assert_eq!(status.elapsed(), Duration::from_millis(110));
        assert!(
            !app.world()
                .resource::<ButtonInput<KeyCode>>()
                .pressed(KeyCode::KeyA)
        );

        app.world_mut()
            .resource_mut::<RunControl>()
            .request(Request::Stop);
        frame_at(&mut app, 5_020);
        assert!(!app.world().contains_resource::<Script>());
        let status = app.world().resource::<RunStatus>();
        assert_eq!(status.phase(), Phase::Stopped);
        assert_eq!(status.progress(), (2, 3));
    }

    #[test]
    fn terminal_disconnect_releases_a_hold_but_zoning_does_not_end_the_run() {
        use crate::online::testing as session;
        use eq_client_core::world::Link;

        let mut app = pointing(vec![
            Step::Hold(vec![KeyCode::KeyW], Duration::from_secs(10)),
            Step::Press(vec![KeyCode::KeyA]),
        ]);
        {
            let mut online = app.world_mut().resource_mut::<crate::online::OnlineState>();
            online.enabled = true;
            session::admit(&mut online, 1, session::player(7));
        }
        frame_at(&mut app, 0);
        assert!(
            app.world()
                .resource::<ButtonInput<KeyCode>>()
                .pressed(KeyCode::KeyW)
        );
        session::link(
            &mut app.world_mut().resource_mut::<crate::online::OnlineState>(),
            Link::Zoning,
        );
        frame_at(&mut app, 10);
        assert!(app.world().contains_resource::<Script>());
        session::link(
            &mut app.world_mut().resource_mut::<crate::online::OnlineState>(),
            Link::Ended,
        );
        frame_at(&mut app, 20);
        assert!(!app.world().contains_resource::<Script>());
        let keys = app.world().resource::<ButtonInput<KeyCode>>();
        assert!(!keys.pressed(KeyCode::KeyW));
        assert!(!keys.pressed(KeyCode::KeyA));
        let status = app.world().resource::<RunStatus>();
        assert_eq!(status.phase(), Phase::Failed);
        assert_eq!(status.events().back().unwrap().message, "Session ended");
    }

    /// A run of `source` offline at the player's chosen length.
    fn lengthened(source: &str, length: RunLength) -> App {
        let mut app = pointing(Vec::new());
        app.init_resource::<RunControl>()
            .init_resource::<RunStatus>()
            .add_systems(Update, observe.after(drive));
        let program = Program::parse(source, Path::new(".")).unwrap();
        app.insert_resource(
            Script::from_program(program)
                .offline_preview(true)
                .run_length(length),
        );
        app
    }

    #[test]
    fn the_players_length_sets_the_time_cap() {
        let minute = 60_000;
        for (length, stopped_by) in [
            (RunLength::Default, Some(15)),
            (RunLength::Minutes(30), Some(30)),
            (RunLength::Unlimited, None),
        ] {
            let mut app = lengthened("while True:\n    pass\n", length);
            let mut stopped = None;
            for minutes in [0, 14, 16, 29, 31, 24 * 60, 7 * 24 * 60] {
                frame_at(&mut app, minutes * minute);
                if stopped.is_none() && !app.world().contains_resource::<Script>() {
                    stopped = Some(minutes);
                }
            }
            match stopped_by {
                Some(cap) => {
                    // Stopped by the first frame past its cap.
                    let first_past = [0, 14, 16, 29, 31].into_iter().find(|m| *m > cap);
                    assert_eq!(stopped, first_past, "{length:?}");
                    let status = app.world().resource::<RunStatus>();
                    assert_eq!(
                        status.events().back().unwrap().message,
                        "maximum runtime reached",
                        "{length:?}"
                    );
                }
                None => assert_eq!(stopped, None, "{length:?}"),
            }
        }
    }

    #[test]
    fn stop_ends_an_unlimited_spin_next_frame_and_releases_held_keys() {
        // A loop with no cap runs one statement a frame, past the default's
        // 5,000, so the client keeps drawing; Stop still lands.
        let mut app = lengthened("while True:\n    pass\n", RunLength::Unlimited);
        for frame in 0..5_200 {
            frame_at(&mut app, frame * 16);
        }
        let statements = app
            .world()
            .resource::<Script>()
            .status()
            .flow()
            .unwrap()
            .statements();
        assert!(statements > 5_000, "{statements}");
        app.world_mut()
            .resource_mut::<RunControl>()
            .request(Request::Stop);
        frame_at(&mut app, 5_200 * 16);
        assert!(!app.world().contains_resource::<Script>());
        // A held key is let go when Stop lands, at any length.
        let mut app = lengthened(
            "hold(\"W\", 10000)\nwhile True:\n    pass\n",
            RunLength::Unlimited,
        );
        frame_at(&mut app, 0);
        frame_at(&mut app, 100);
        assert!(
            app.world()
                .resource::<ButtonInput<KeyCode>>()
                .pressed(KeyCode::KeyW)
        );
        app.world_mut()
            .resource_mut::<RunControl>()
            .request(Request::Stop);
        frame_at(&mut app, 200);
        assert!(!app.world().contains_resource::<Script>());
        assert!(
            !app.world()
                .resource::<ButtonInput<KeyCode>>()
                .pressed(KeyCode::KeyW)
        );
    }

    #[test]
    fn a_source_error_retains_its_line_after_the_executor_is_removed() {
        let mut app = pointing(Vec::new());
        let program = Program::parse("# needs a target\n\nface()\n", Path::new(".")).unwrap();
        app.insert_resource(Script::from_program(program).offline_preview(true));
        frame_at(&mut app, 0);
        assert_eq!(
            app.world().resource::<Script>().status().phase(),
            Phase::Failed
        );
        frame_at(&mut app, 10);
        assert!(!app.world().contains_resource::<Script>());
        let status = app.world().resource::<RunStatus>();
        assert_eq!(status.line(), Some(3));
        assert_eq!(status.phase(), Phase::Failed);
        assert!(status.events().back().unwrap().message.contains("target"));
    }

    const GIVE_TARGET: u16 = 42;

    fn give_app(
        capacity: usize,
    ) -> (
        App,
        std::sync::mpsc::Receiver<eq_client_core::ClientCommand>,
    ) {
        use crate::online::{OnlineState, testing as session};
        use eq_client_core::inventory::{InventorySlot, InventoryUpdate};

        let mut app = pointing(Vec::new());
        let window = app
            .world_mut()
            .query_filtered::<Entity, With<PrimaryWindow>>()
            .single(app.world())
            .unwrap();
        set_focus(&mut app, window, true);
        let program = Program::parse("give()\nreport(\"after give\")\n", Path::new(".")).unwrap();
        let mut online = OnlineState::new(true);
        session::admit(&mut online, 9, session::player(7));
        session::spawns(&mut online, vec![session::pet(GIVE_TARGET, 99)]);
        online.select_target(Some(GIVE_TARGET));
        let mut item = crate::preview::items().into_iter().next().unwrap();
        item.slot = InventorySlot::CURSOR;
        session::inventory(&mut online, InventoryUpdate::Snapshot(vec![item]));
        let (tx, rx) = std::sync::mpsc::sync_channel(capacity);
        app.insert_resource(Script::from_program(program))
            .insert_resource(online)
            .insert_resource(crate::outbox::Outbox::new(Some(tx)));
        (app, rx)
    }

    fn assert_give_stops(app: &mut App, reason: &str) {
        frame_at(app, 0);
        frame_at(app, 10);
        assert!(!app.world().contains_resource::<Script>());
        let status = app.world().resource::<RunStatus>();
        assert_eq!(status.phase(), Phase::Failed);
        assert_eq!(status.line(), Some(1));
        assert_eq!(status.progress(), (0, 2));
        assert_eq!(status.events().back().unwrap().message, reason);
    }

    #[test]
    fn scripted_give_stops_before_the_next_line_when_the_offer_is_inapplicable() {
        use crate::{
            online::{OnlineState, testing as session},
            outbox::{Outbox, Refusal},
        };
        use eq_client_core::{WorldEvent, exchange::ExchangeUpdate, inventory::InventoryUpdate};

        type Setup = fn(&mut OnlineState);
        let cases: [(Setup, &str); 5] = [
            (|online| online.select_target(None), "give needs a target"),
            (
                |online| session::inventory(online, InventoryUpdate::Snapshot(Vec::new())),
                "give needs an item or coins on the cursor",
            ),
            (
                |online| online.select_target(Some(7)),
                "give needs an NPC or another player",
            ),
            (
                |online| session::spawns(online, vec![session::pet(GIVE_TARGET, 100)]),
                "give target is no longer available",
            ),
            (
                |online| {
                    online.offer_trade(GIVE_TARGET);
                    session::news(
                        online,
                        [WorldEvent::Exchange(ExchangeUpdate::Opened {
                            with: u32::from(GIVE_TARGET),
                        })],
                    );
                    assert!(online.world().exchange().unwrap().open);
                },
                "give cannot start while an exchange is pending or open",
            ),
        ];
        for (setup, reason) in cases {
            let (mut app, rx) = give_app(1);
            setup(&mut app.world_mut().resource_mut::<OnlineState>());
            assert_give_stops(&mut app, reason);
            assert!(rx.try_recv().is_err());
            assert_eq!(
                app.world().resource::<Outbox>().take_refused(),
                Vec::<Refusal>::new()
            );
        }
    }

    #[test]
    fn scripted_give_reports_a_full_or_closed_queue_only_in_the_script_result() {
        use crate::{
            chat::ChatState,
            online::OnlineState,
            outbox::{self, Refusal},
        };
        use bevy::ecs::system::RunSystemOnce;
        use eq_client_core::chat::ChatTab;

        for refusal in [Refusal::Busy, Refusal::Ended] {
            // A rendezvous channel is full until a receiver waits for a send.
            let (mut app, rx) = give_app(0);
            let rx = (refusal == Refusal::Busy).then_some(rx);
            assert_give_stops(&mut app, refusal.text());
            assert!(rx.is_none_or(|rx| rx.try_recv().is_err()));
            app.world_mut().run_system_once(outbox::show).unwrap();
            assert!(
                !app.world()
                    .resource::<ChatState>()
                    .history
                    .lines(ChatTab::All)
                    .iter()
                    .any(|(_, line)| line.message.text == refusal.text())
            );
            assert!(
                app.world()
                    .resource::<OnlineState>()
                    .world()
                    .exchange()
                    .is_none()
            );
        }
    }

    #[test]
    fn scripted_give_queues_one_offer_and_advances_before_the_server_answers() {
        use eq_client_core::{ClientCommand, inventory::InventorySlot};

        let (mut app, rx) = give_app(2);
        frame_at(&mut app, 0);
        assert!(matches!(
            rx.try_recv().unwrap(),
            ClientCommand::Trade(Stamped {
                stamp: Stamp { session_id: 9, .. },
                command: TradeCommand::Offer {
                    with_id: GIVE_TARGET,
                    ..
                }
            })
        ));
        frame_at(&mut app, 10);
        frame_at(&mut app, 20);
        let status = app.world().resource::<RunStatus>();
        assert_eq!(status.phase(), Phase::Completed);
        assert_eq!(status.progress(), (2, 2));
        let world = app.world().resource::<crate::online::OnlineState>().world();
        let exchange = world.exchange().unwrap();
        assert_eq!(exchange.with, GIVE_TARGET);
        assert!(!exchange.open);
        assert!(
            world
                .inventory()
                .items()
                .contains_key(&InventorySlot::CURSOR)
        );
        // The following Report reads a counter boundary; it cannot repeat
        // the offer, send a move or wait for the trade server's answer.
        assert!(matches!(
            rx.try_recv(),
            Ok(ClientCommand::Motion(Stamped {
                stamp: Stamp { session_id: 9, .. },
                command: MotionCommand::PacketSnapshot { request_id: 1 }
            }))
        ));
        assert!(rx.try_recv().is_err());
    }

    /// A node laid out square around `middle`, `side` across and `stack`
    /// high in the stack.
    fn laid_out(middle: Vec2, side: f32, stack: u32) -> impl Bundle {
        (
            InheritedVisibility::VISIBLE,
            ComputedNode {
                size: Vec2::splat(side),
                ..default()
            },
            UiGlobalTransform::from_xy(middle.x, middle.y),
            bevy::ui::ComputedStackIndex(stack),
        )
    }

    /// The give button, at the window's left, and the attack button, between
    /// it and the window's middle, where the script pointer starts.
    fn give_and_attack(app: &mut App) -> (Entity, Entity) {
        let give = app
            .world_mut()
            .spawn((
                Button,
                super::super::give::GiveButton,
                laid_out(Vec2::new(240.0, 360.0), 40.0, 1),
            ))
            .id();
        let attack = app
            .world_mut()
            .spawn((
                Button,
                super::super::skinned::AttackButton,
                laid_out(Vec2::new(440.0, 360.0), 60.0, 2),
            ))
            .id();
        (give, attack)
    }

    fn interaction(app: &App, entity: Entity) -> Interaction {
        *app.world().get::<Interaction>(entity).unwrap()
    }

    #[test]
    fn a_map_control_click_presses_the_row_it_names() {
        use crate::map::{Control, MapControl, MarkerAction};
        use crate::online::testing as session;
        let online = || {
            let mut online = crate::online::OnlineState::new(true);
            session::admit(&mut online, 7, session::player(7));
            session::spawns(&mut online, vec![session::pet(42, 7)]);
            online
        };
        let (admission, revision) = {
            let online = online();
            let world = online.world();
            (
                world.session_id().unwrap(),
                world.spawn(42).unwrap().revision,
            )
        };
        let rows = |app: &mut App| {
            let other = app
                .world_mut()
                .spawn((
                    Button,
                    Control::Remove("a gnoll".into()),
                    laid_out(Vec2::new(240.0, 300.0), 40.0, 1),
                ))
                .id();
            let wanted = app
                .world_mut()
                .spawn((
                    Button,
                    Control::Remove("a rare guard".into()),
                    laid_out(Vec2::new(240.0, 360.0), 40.0, 1),
                ))
                .id();
            let marker = app
                .world_mut()
                .spawn((
                    Button,
                    MarkerAction::Select(42),
                    laid_out(Vec2::new(500.0, 200.0), 12.0, 1),
                ))
                .id();
            (other, wanted, marker)
        };
        for (control, pressed) in [
            (MapControl::RemoveWatch("a rare guard"), 1),
            (
                MapControl::Marker {
                    admission,
                    id: 42,
                    revision,
                },
                2,
            ),
        ] {
            let mut app = pointing(vec![
                Step::Click(ClickTarget::MapControl(control)),
                Step::Wait(Duration::from_secs(1)),
            ]);
            app.insert_resource(online());
            let (other, wanted, marker) = rows(&mut app);
            let mut ms = 0;
            while ![other, wanted, marker]
                .iter()
                .any(|entity| interaction(&app, *entity) == Interaction::Pressed)
            {
                assert!(ms < 1000, "{control:?}");
                frame_at(&mut app, ms);
                ms += 16;
            }
            let entities = [other, wanted, marker];
            for (index, entity) in entities.iter().enumerate() {
                assert_eq!(
                    interaction(&app, *entity) == Interaction::Pressed,
                    index == pressed,
                    "{control:?}"
                );
            }
        }
    }

    #[test]
    fn the_reported_markers_leave_out_a_spawn_the_map_cannot_place() {
        use crate::online::testing as session;
        let mut online = crate::online::OnlineState::new(true);
        session::admit(&mut online, 7, session::player(7));
        let mut lost = session::pet(43, 7);
        lost.position.x = f32::NAN;
        session::spawns(&mut online, vec![session::pet(42, 7), lost]);
        let (count, listed) = report::map_markers(&online, None);
        assert_eq!(count, 1);
        assert_eq!(
            listed.iter().map(|(_, id, _)| *id).collect::<Vec<_>>(),
            [42]
        );
    }

    #[test]
    fn a_map_marker_reported_before_its_spawn_changed_is_refused() {
        use crate::map::{MapControl, MarkerAction};
        use crate::online::testing as session;
        let online = || {
            let mut online = crate::online::OnlineState::new(true);
            session::admit(&mut online, 7, session::player(7));
            session::spawns(&mut online, vec![session::pet(42, 7)]);
            online
        };
        let (admission, revision) = {
            let online = online();
            let world = online.world();
            (
                world.session_id().unwrap(),
                world.spawn(42).unwrap().revision,
            )
        };
        for (marker, reason) in [
            (
                MapControl::Marker {
                    admission,
                    id: 42,
                    revision: revision + 1,
                },
                "that spawn is gone or has changed",
            ),
            (
                MapControl::Marker {
                    admission: admission + 1,
                    id: 42,
                    revision,
                },
                "that marker was reported in another admission",
            ),
        ] {
            let mut app = pointing(vec![Step::Click(ClickTarget::MapControl(marker))]);
            app.insert_resource(online())
                .init_resource::<RunStatus>()
                .add_systems(Update, observe.after(drive));
            let shown = app
                .world_mut()
                .spawn((
                    Button,
                    MarkerAction::Select(42),
                    laid_out(Vec2::new(500.0, 200.0), 12.0, 1),
                ))
                .id();
            for ms in [0, 16, 32, 48] {
                frame_at(&mut app, ms);
            }
            let status = app.world().resource::<RunStatus>();
            assert_eq!(status.phase(), Phase::Failed);
            assert_eq!(
                status.events().back().map(|event| event.message.as_str()),
                Some(reason)
            );
            assert_eq!(interaction(&app, shown), Interaction::None);
        }
    }

    #[test]
    fn a_script_stops_before_pressing_an_unavailable_run_speed_slider() {
        use crate::{
            online::{OnlineState, testing},
            options::OptionsState,
            outbox::{Needs, UNAVAILABLE},
            skinned::{SkinSlider, slide},
        };
        use bevy::ui::RelativeCursorPosition;
        use eq_client_core::{WorldEvent, options::Level};

        let mut online = OnlineState::new(true);
        testing::news(
            &mut online,
            [WorldEvent::Entered {
                capabilities: Vec::new(),
                choices: Vec::new(),
                session_id: 9,
                zone: "qeytoqrg".into(),
                player: Box::new(testing::player(7)),
                far_clip: None,
                spell_landing_flag: None,
                zone_id: 0,
            }],
        );
        testing::connect(&mut online, true);
        let level = Level::RunSpeed;
        let capability = level.needs().unwrap();
        assert_eq!(online.world().session_id(), Some(9));
        assert!(!online.world().can(capability));
        let program = Program::parse(
            "click(\"slider\", \"run_boost\", 100)\nreport(\"after click\")\n",
            Path::new("."),
        )
        .unwrap();
        let mut app = pointing(Vec::new());
        let window = app
            .world_mut()
            .query_filtered::<Entity, With<PrimaryWindow>>()
            .single(app.world())
            .unwrap();
        set_focus(&mut app, window, true);
        app.insert_resource(online)
            .insert_resource(Script::from_program(program))
            .add_systems(Update, slide.after(drive));
        app.world_mut()
            .resource_mut::<OptionsState>()
            .options
            .set_level(level, 120);
        let slider = app
            .world_mut()
            .spawn((
                Button,
                SkinSlider::test_level(level),
                Needs::Capability(capability),
                RelativeCursorPosition::default(),
                laid_out(Vec2::new(240.0, 360.0), 80.0, 1),
            ))
            .id();
        for ms in [0, 10, 260, 270, 280, 290] {
            frame_at(&mut app, ms);
            assert_ne!(interaction(&app, slider), Interaction::Pressed);
        }
        assert!(!app.world().contains_resource::<Script>());
        let status = app.world().resource::<RunStatus>();
        assert_eq!(status.phase(), Phase::Failed);
        assert_eq!(status.line(), Some(1));
        assert_eq!(status.progress(), (0, 2));
        assert_eq!(
            status.events().back().unwrap().message,
            format!("that slider is greyed out: {UNAVAILABLE}")
        );
        assert_eq!(
            app.world().resource::<OptionsState>().options.level(level),
            120
        );
    }

    #[test]
    fn scripts_set_each_combat_color_through_the_ordinary_slider_input() {
        use crate::{
            options::OptionsState,
            skinned::{SkinSlider, slide},
        };
        use bevy::ui::RelativeCursorPosition;
        use eq_client_core::options::Level;
        for level in [
            Level::CombatTextOutgoingRed,
            Level::CombatTextOutgoingGreen,
            Level::CombatTextOutgoingBlue,
            Level::CombatTextIncomingRed,
            Level::CombatTextIncomingGreen,
            Level::CombatTextIncomingBlue,
        ] {
            let program = Program::parse(
                &format!("click(\"slider\", \"{}\", 67)\n", level.key()),
                Path::new("."),
            )
            .unwrap();
            let mut app = pointing(Vec::new());
            let window = app
                .world_mut()
                .query_filtered::<Entity, With<PrimaryWindow>>()
                .single(app.world())
                .unwrap();
            set_focus(&mut app, window, true);
            let mut online = crate::online::OnlineState::new(true);
            crate::online::testing::admit(&mut online, 9, crate::online::testing::player(7));
            crate::online::testing::connect(&mut online, true);
            app.insert_resource(online)
                .insert_resource(Script::from_program(program))
                .add_systems(Update, slide.after(drive));
            app.world_mut().spawn((
                Button,
                crate::skinned::color_picker::ScriptChannel,
                SkinSlider::channel(level),
                RelativeCursorPosition::default(),
                laid_out(Vec2::new(240.0, 360.0), 80.0, 1),
            ));
            for ms in (0..=2_000).step_by(10) {
                frame_at(&mut app, ms);
            }
            assert_eq!(
                app.world().resource::<RunStatus>().phase(),
                Phase::Completed
            );
            assert_eq!(
                app.world().resource::<OptionsState>().options.level(level),
                67
            );
        }
    }

    /// The interface scale each time a script's one line changed it, from
    /// `start`, and whether the run completed.
    fn scale_script(line: &str, start: u16) -> (Vec<u16>, Phase) {
        use crate::{
            options::OptionsState,
            skinned::{SkinSlider, slide},
        };
        use bevy::ui::RelativeCursorPosition;
        use eq_client_core::options::Level;

        /// The interface scale each frame the options changed.
        #[derive(Resource, Default)]
        struct Changes(Vec<u16>);
        #[allow(clippy::needless_pass_by_value)] // Bevy system parameters are value wrappers.
        fn count(state: Res<OptionsState>, mut changes: ResMut<Changes>) {
            if state.is_changed() && !state.is_added() {
                changes.0.push(state.options.level(Level::UiScale));
            }
        }

        let program =
            Program::parse(&format!("{line}\nreport(\"after\")\n"), Path::new(".")).unwrap();
        let mut app = pointing(Vec::new());
        let window = app
            .world_mut()
            .query_filtered::<Entity, With<PrimaryWindow>>()
            .single(app.world())
            .unwrap();
        set_focus(&mut app, window, true);
        let mut online = crate::online::OnlineState::new(true);
        crate::online::testing::news(
            &mut online,
            [eq_client_core::WorldEvent::Entered {
                capabilities: Vec::new(),
                choices: Vec::new(),
                session_id: 9,
                zone: "qeytoqrg".into(),
                player: Box::new(crate::online::testing::player(7)),
                far_clip: None,
                spell_landing_flag: None,
                zone_id: 0,
            }],
        );
        crate::online::testing::connect(&mut online, true);
        app.insert_resource(online)
            .insert_resource(Script::from_program(program))
            .init_resource::<Changes>()
            .add_systems(Update, (slide, count).chain().after(drive));
        app.world_mut()
            .resource_mut::<OptionsState>()
            .options
            .set_level(Level::UiScale, start);
        app.world_mut().spawn((
            Button,
            SkinSlider::test_level(Level::UiScale),
            RelativeCursorPosition::default(),
            laid_out(Vec2::new(240.0, 360.0), 80.0, 1),
        ));
        for ms in (0..=2_000).step_by(10) {
            frame_at(&mut app, ms);
        }
        (
            app.world().resource::<Changes>().0.clone(),
            app.world().resource::<RunStatus>().phase(),
        )
    }

    #[test]
    fn a_scripts_click_on_the_interface_scale_sets_it_once() {
        assert_eq!(
            scale_script("click(\"slider\", \"ui_scale\", 67)", 100),
            (vec![150], Phase::Completed)
        );
    }

    #[test]
    fn a_scripts_right_click_on_the_interface_scale_returns_it_to_100() {
        assert_eq!(
            scale_script("right_click(\"slider\", \"ui_scale\", 50)", 50),
            (vec![100], Phase::Completed)
        );
    }

    #[test]
    fn a_scripts_held_click_on_the_interface_scale_sets_it_as_it_lets_go() {
        assert_eq!(
            scale_script("hold_click(800, \"slider\", \"ui_scale\", 0)", 100),
            (vec![50], Phase::Completed)
        );
    }

    fn script_pointer(app: &App) -> Option<Vec2> {
        app.world().get_resource::<ScriptPointer>().map(|at| at.0)
    }

    /// The next command, which must be an inventory move.
    fn sent_move(
        commands: &std::sync::mpsc::Receiver<eq_client_core::ClientCommand>,
        what: &str,
    ) -> eq_client_core::inventory::InventoryMove {
        match commands.try_recv().unwrap() {
            eq_client_core::ClientCommand::Inventory(Stamped {
                command: InventoryCommand::Move(sent),
                ..
            }) => sent,
            other => panic!("expected {what}: {other:?}"),
        }
    }

    #[test]
    fn inventory_script_click_queues_from_projection_before_worker_feedback() {
        use crate::online::testing;
        use bevy::ecs::system::RunSystemOnce;
        use eq_client_core::inventory::{InventorySlot, InventoryUpdate};
        let mut online = crate::online::OnlineState::new(true);
        testing::admit(&mut online, 7, testing::player(7));
        testing::inventory(
            &mut online,
            InventoryUpdate::Snapshot(
                crate::preview::items()
                    .into_iter()
                    .filter(|item| item.slot != InventorySlot::CURSOR)
                    .collect(),
            ),
        );
        let (tx, rx) = std::sync::mpsc::sync_channel(4);
        let mut app = pointing(vec![Step::Click(ClickTarget::Slot(24))]);
        app.insert_resource(online)
            .insert_resource(crate::outbox::Outbox::new(Some(tx)));
        let first = app
            .world_mut()
            .spawn((
                Button,
                Interaction::Pressed,
                crate::inventory::SlotButton(InventorySlot(251)),
                crate::clicks::OnPress,
            ))
            .id();
        // This setup deliberately picks the whole stack; plain clicks now
        // open the quantity picker before any move can be posted.
        app.world_mut()
            .resource_mut::<ButtonInput<KeyCode>>()
            .press(KeyCode::ShiftLeft);
        app.world_mut()
            .run_system_once(crate::inventory::input)
            .unwrap();
        app.world_mut()
            .resource_mut::<ButtonInput<KeyCode>>()
            .release(KeyCode::ShiftLeft);
        app.world_mut().despawn(first);
        let first = sent_move(&rx, "first move");
        assert_eq!(
            first.quantity,
            eq_client_core::inventory::MoveQuantity::Whole
        );
        assert!(
            app.world()
                .resource::<crate::online::OnlineState>()
                .world()
                .inventory_moves_pending()
        );
        let target = app
            .world_mut()
            .spawn((
                Button,
                crate::inventory::SlotButton(InventorySlot(24)),
                laid_out(Vec2::new(640.0, 360.0), 40.0, 1),
            ))
            .id();
        let mut pressed = false;
        for ms in (0..=1000).step_by(10) {
            frame_at(&mut app, ms);
            if interaction(&app, target) == Interaction::Pressed {
                pressed = true;
                break;
            }
        }
        assert!(pressed, "the script must not wait for worker feedback");
        app.world_mut()
            .run_system_once(crate::inventory::input)
            .unwrap();
        let second = sent_move(&rx, "second move before any worker reply");
        assert_eq!(
            (second.from, second.to),
            (InventorySlot::CURSOR, InventorySlot(24))
        );
        assert_eq!(second.revision, first.revision + 1);
        assert_eq!(
            second.sequence.unwrap().after,
            Some(first.sequence.unwrap().id)
        );
        let online = app.world().resource::<crate::online::OnlineState>();
        assert!(
            online
                .world()
                .inventory()
                .items()
                .contains_key(&InventorySlot(24))
        );
        assert!(
            !online
                .world()
                .inventory()
                .items()
                .contains_key(&InventorySlot::CURSOR)
        );
        assert!(online.world().inventory().predicted());
        assert!(online.world().inventory_moves_pending());
    }

    #[test]
    fn a_click_glides_the_pointer_hovering_what_it_crosses_then_presses_its_control() {
        let mut app = pointing(vec![Step::Click(ClickTarget::Give)]);
        let (give, attack) = give_and_attack(&mut app);
        let arrow = |app: &mut App| {
            let world = app.world_mut();
            let mut arrows = world.query_filtered::<&Node, With<pointer::PointerArt>>();
            let node = arrows.single(world).unwrap();
            (node.display, node.left, node.top)
        };
        // The step starts; the glide begins on the next frame, from the
        // window's middle.
        frame_at(&mut app, 0);
        frame_at(&mut app, 0);
        assert_eq!(script_pointer(&app), Some(Vec2::new(640.0, 360.0)));
        // Halfway through its time the pointer is halfway there, over the
        // attack button, which it hovers; nothing is pressed yet.
        frame_at(&mut app, 125);
        let halfway = script_pointer(&app).unwrap();
        assert!(
            halfway.distance(Vec2::new(440.0, 360.0)) < 0.01,
            "{halfway}"
        );
        assert_eq!(interaction(&app, attack), Interaction::Hovered);
        assert_eq!(interaction(&app, give), Interaction::None);
        assert!(
            !app.world()
                .resource::<ButtonInput<MouseButton>>()
                .pressed(MouseButton::Left)
        );
        assert_eq!(arrow(&mut app).0, Display::Flex);
        // Once it has left the attack button, that button's hover clears.
        frame_at(&mut app, 200);
        assert!(script_pointer(&app).unwrap().x < 410.0);
        assert_eq!(interaction(&app, attack), Interaction::None);
        // At the end of the glide the pointer rests on the give button's
        // middle and the click presses it.
        frame_at(&mut app, 250);
        assert_eq!(script_pointer(&app), Some(Vec2::new(240.0, 360.0)));
        assert_eq!(interaction(&app, give), Interaction::Pressed);
        assert_eq!(interaction(&app, attack), Interaction::None);
        assert!(
            app.world()
                .get::<super::super::tooltip::ScriptPressed>(give)
                .is_some()
        );
        assert!(
            app.world()
                .resource::<ButtonInput<MouseButton>>()
                .pressed(MouseButton::Left)
        );
        assert_eq!(arrow(&mut app), (Display::Flex, px(240), px(360)));
        // The click is let go, the script ends, and the arrow is hidden and
        // the script pointer forgotten.
        frame_at(&mut app, 266);
        frame_at(&mut app, 282);
        frame_at(&mut app, 298);
        assert!(app.world().get_resource::<Script>().is_none());
        assert_eq!(script_pointer(&app), None);
        assert_eq!(arrow(&mut app).0, Display::None);
    }

    #[test]
    fn a_modified_click_holds_its_keys_from_the_press_until_after_the_release() {
        let mut app = pointing(vec![
            Step::ClickWith {
                keys: vec![KeyCode::AltLeft],
                target: ClickTarget::Give,
                right: true,
            },
            Step::Wait(Duration::from_secs(1)),
        ]);
        let (give, _) = give_and_attack(&mut app);
        let held = |app: &App| {
            (
                app.world()
                    .resource::<ButtonInput<MouseButton>>()
                    .pressed(MouseButton::Right),
                app.world()
                    .resource::<ButtonInput<KeyCode>>()
                    .pressed(KeyCode::AltLeft),
            )
        };
        for ms in [0, 0, 125] {
            frame_at(&mut app, ms);
            assert_eq!(held(&app), (false, false), "{ms}");
        }
        // The press: the button and the modifier go down together.
        frame_at(&mut app, 250);
        assert_eq!(interaction(&app, give), Interaction::Pressed);
        assert_eq!(held(&app), (true, true));
        // The release: the button goes up first, as a person lets go,
        // so a control that acts on the release still reads Alt.
        frame_at(&mut app, 266);
        assert_eq!(held(&app), (false, true));
        // The modifier goes up the frame after, and the next step runs.
        frame_at(&mut app, 282);
        assert_eq!(held(&app), (false, false));
        frame_at(&mut app, 298);
        assert!(matches!(
            app.world().resource::<Script>().current,
            Some((Step::Wait(_), _))
        ));
    }

    #[test]
    fn a_run_stopped_during_a_modified_click_lets_its_keys_go() {
        for stop_at in [270, 286] {
            let (mut app, _) = background(vec![
                Step::ClickWith {
                    keys: vec![KeyCode::ShiftLeft, KeyCode::ControlLeft],
                    target: ClickTarget::Give,
                    right: false,
                },
                Step::Wait(Duration::from_secs(1)),
            ]);
            let (give, _) = give_and_attack(&mut app);
            for ms in [0, 10, 260] {
                frame_at(&mut app, ms);
            }
            assert_eq!(interaction(&app, give), Interaction::Pressed);
            if stop_at == 286 {
                // Between the button's release and the modifiers'.
                frame_at(&mut app, 270);
            }
            app.world_mut()
                .resource_mut::<RunControl>()
                .request(Request::Stop);
            frame_at(&mut app, stop_at);
            assert!(!app.world().contains_resource::<Script>(), "{stop_at}");
            let keys = app.world().resource::<ButtonInput<KeyCode>>();
            assert!(
                !keys.any_pressed([KeyCode::ShiftLeft, KeyCode::ControlLeft]),
                "{stop_at}"
            );
            assert!(
                !app.world()
                    .resource::<ButtonInput<MouseButton>>()
                    .pressed(MouseButton::Left),
                "{stop_at}"
            );
        }
    }

    /// What a stand-in scene saw of a script's scene click each frame:
    /// where its pointer was, and whether the left button went down or up.
    #[derive(Default, Resource)]
    struct SceneSeen(Vec<(Vec2, bool, bool)>);

    /// Plays the scene's side of a scene click: aims at (100, 100) and
    /// takes each press there (checklist 6.587).
    #[allow(clippy::needless_pass_by_value)] // Bevy system parameters are wrappers.
    fn stand_in_scene(
        mut scene: ResMut<crate::target::ScenePointer>,
        mut mouse: ResMut<ButtonInput<MouseButton>>,
        mut seen: ResMut<SceneSeen>,
    ) {
        let (down, up) = (
            mouse.just_pressed(MouseButton::Left),
            mouse.just_released(MouseButton::Left),
        );
        // A frame's presses are new only that frame, as Bevy's input has it.
        mouse.clear();
        let Some(request) = scene.request.take() else {
            return;
        };
        if let Some(at) = request.at {
            seen.0.push((at, down, up));
            scene.acted |= down;
        }
        scene.aim = Some(Ok(Vec2::new(100.0, 100.0)));
    }

    /// A pointing app with a spawn 42 (revision as admitted) and door 0 in
    /// an admitted world, and the stand-in scene; the admission is returned.
    fn scene_app(steps: impl FnOnce(u64, u64) -> Vec<Step>) -> App {
        use crate::online::testing as session;
        let mut online = crate::online::OnlineState::new(true);
        session::admit(&mut online, 7, session::player(7));
        session::spawns(&mut online, vec![session::pet(42, 7)]);
        let admission = online.world().session_id().unwrap();
        let revision = online.world().spawn(42).unwrap().revision;
        let mut app = pointing(steps(admission, revision));
        app.insert_resource(online)
            .init_resource::<crate::target::ScenePointer>()
            .init_resource::<SceneSeen>()
            .add_systems(Update, (lease_scene, stand_in_scene).chain().after(drive));
        app
    }

    fn stop_reason(app: &App) -> Option<String> {
        app.world()
            .get_resource::<RunStatus>()
            .filter(|status| status.phase() == Phase::Failed)
            .and_then(|status| status.events().back())
            .map(|event| event.message.clone())
    }

    #[test]
    fn a_spawn_click_glides_to_where_the_scene_names_it_presses_and_lets_go() {
        let mut app = scene_app(|admission, revision| {
            vec![
                Step::Click(ClickTarget::Spawn {
                    admission,
                    id: 42,
                    revision,
                }),
                Step::Wait(Duration::from_secs(1)),
            ]
        });
        for ms in (0..=400).step_by(16) {
            frame_at(&mut app, ms);
        }
        let seen = &app.world().resource::<SceneSeen>().0;
        // One press and one release, both where the scene aimed.
        let presses: Vec<_> = seen.iter().filter(|(_, down, _)| *down).collect();
        assert_eq!(presses.len(), 1, "{seen:?}");
        assert_eq!(presses[0].0, Vec2::new(100.0, 100.0));
        assert_eq!(seen.iter().filter(|(_, _, up)| *up).count(), 1, "{seen:?}");
        assert_eq!(script_pointer(&app), Some(Vec2::new(100.0, 100.0)));
        assert!(matches!(
            app.world().resource::<Script>().current,
            Some((Step::Wait(_), _))
        ));
        // Done: the scene reads the real pointer again.
        let scene = app.world().resource::<crate::target::ScenePointer>();
        assert!(scene.request.is_none() && scene.aim.is_none());
    }

    #[test]
    fn a_door_click_presses_twice_on_one_point() {
        let mut app = scene_app(|admission, _| {
            vec![
                Step::Click(ClickTarget::Door { admission, id: 0 }),
                Step::Wait(Duration::from_secs(1)),
            ]
        });
        crate::online::testing::doors(
            &mut app.world_mut().resource_mut::<crate::online::OnlineState>(),
            &eq_client_core::doors::decode(0x4c24, &{
                let mut bytes = [0u8; 80];
                bytes[..4].copy_from_slice(b"TEST");
                bytes
            })
            .unwrap()
            .unwrap(),
            std::time::Instant::now(),
        );
        for ms in (0..=400).step_by(16) {
            frame_at(&mut app, ms);
        }
        let seen = &app.world().resource::<SceneSeen>().0;
        let presses: Vec<_> = seen.iter().filter(|(_, down, _)| *down).collect();
        assert_eq!(presses.len(), 2, "{seen:?}");
        assert_eq!(presses[0].0, presses[1].0);
        assert_eq!(seen.iter().filter(|(_, _, up)| *up).count(), 2, "{seen:?}");
        assert!(stop_reason(&app).is_none());
    }

    #[test]
    fn a_stale_scene_target_stops_before_the_pointer_moves() {
        for (target, reason) in [
            (
                |admission, revision| ClickTarget::Spawn {
                    admission: admission + 1,
                    id: 42,
                    revision,
                },
                "that scene target was reported in another admission",
            ),
            (
                |admission, revision| ClickTarget::Spawn {
                    admission,
                    id: 42,
                    revision: revision + 1,
                },
                "that spawn is gone or has changed",
            ),
            (
                |admission, _| ClickTarget::Object {
                    admission,
                    drop_id: 9,
                },
                "that object is not in this zone's list",
            ),
            (
                |admission, _| ClickTarget::Door { admission, id: 3 },
                "that door is not in this zone's list",
            ),
        ] as [(fn(u64, u64) -> ClickTarget, &str); 4]
        {
            let mut app =
                scene_app(|admission, revision| vec![Step::Click(target(admission, revision))]);
            app.init_resource::<RunStatus>()
                .add_systems(Update, observe.after(drive));
            for ms in [0, 16, 32, 48] {
                frame_at(&mut app, ms);
            }
            assert_eq!(stop_reason(&app).as_deref(), Some(reason));
            assert_eq!(app.world().resource::<SceneSeen>().0, []);
            assert!(
                !app.world()
                    .resource::<ButtonInput<MouseButton>>()
                    .pressed(MouseButton::Left)
            );
        }
    }

    #[test]
    fn a_refused_press_stops_the_run_and_a_stop_hands_the_scene_back() {
        let mut app = scene_app(|admission, revision| {
            vec![Step::Click(ClickTarget::Spawn {
                admission,
                id: 42,
                revision,
            })]
        });
        app.init_resource::<RunStatus>()
            .add_systems(Update, observe.after(drive));
        let mut ms = 0;
        while app
            .world()
            .resource::<SceneSeen>()
            .0
            .iter()
            .all(|(_, down, _)| !down)
        {
            assert!(ms < 1000);
            frame_at(&mut app, ms);
            ms += 16;
        }
        // The scene's pick named something else on the press.
        {
            let mut scene = app
                .world_mut()
                .resource_mut::<crate::target::ScenePointer>();
            scene.acted = false;
            scene.refused = Some("that spawn is covered or off screen from here".into());
        }
        frame_at(&mut app, ms);
        assert_eq!(
            stop_reason(&app).as_deref(),
            Some("that spawn is covered or off screen from here")
        );
        frame_at(&mut app, ms + 16);
        let scene = app.world().resource::<crate::target::ScenePointer>();
        assert!(scene.request.is_none() && scene.refused.is_none() && !scene.acted);
        assert!(
            !app.world()
                .resource::<ButtonInput<MouseButton>>()
                .pressed(MouseButton::Left)
        );
    }

    #[test]
    fn a_spawn_replaced_mid_glide_stops_the_click_and_nothing_is_pressed() {
        let mut app = scene_app(|admission, revision| {
            vec![Step::Click(ClickTarget::Spawn {
                admission,
                id: 42,
                revision,
            })]
        });
        app.init_resource::<RunStatus>()
            .add_systems(Update, observe.after(drive));
        for ms in [0, 16, 32, 48, 64] {
            frame_at(&mut app, ms);
        }
        assert!(app.world().resource::<Script>().scene.is_some());
        // The spawn leaves and its id comes back on another.
        {
            let mut online = app.world_mut().resource_mut::<crate::online::OnlineState>();
            let before = online.world().spawn(42).unwrap().revision;
            crate::online::testing::spawns(&mut online, vec![crate::online::testing::pet(42, 7)]);
            assert_ne!(online.world().spawn(42).unwrap().revision, before);
        }
        for ms in (80..=400).step_by(16) {
            frame_at(&mut app, ms);
        }
        assert_eq!(
            stop_reason(&app).as_deref(),
            Some("that spawn is gone or has changed")
        );
        let seen = &app.world().resource::<SceneSeen>().0;
        assert!(seen.iter().all(|(_, down, _)| !down), "{seen:?}");
    }

    #[test]
    fn a_run_stopped_mid_glide_hands_the_scene_its_real_pointer() {
        let mut app = scene_app(|admission, revision| {
            vec![Step::ClickWith {
                keys: vec![KeyCode::ShiftLeft],
                target: ClickTarget::Spawn {
                    admission,
                    id: 42,
                    revision,
                },
                right: true,
            }]
        });
        app.init_resource::<RunControl>();
        for ms in [0, 16, 32, 48, 64] {
            frame_at(&mut app, ms);
        }
        assert!(app.world().resource::<Script>().scene.is_some());
        app.world_mut()
            .resource_mut::<RunControl>()
            .request(Request::Stop);
        frame_at(&mut app, 80);
        frame_at(&mut app, 96);
        assert!(!app.world().contains_resource::<Script>());
        let scene = app.world().resource::<crate::target::ScenePointer>();
        assert!(scene.request.is_none() && scene.aim.is_none());
    }

    #[test]
    fn a_run_stopped_with_the_button_down_lets_go_of_it_and_its_keys() {
        let mut app = scene_app(|admission, revision| {
            vec![Step::ClickWith {
                keys: vec![KeyCode::ShiftLeft],
                target: ClickTarget::Spawn {
                    admission,
                    id: 42,
                    revision,
                },
                right: true,
            }]
        });
        app.init_resource::<RunControl>();
        let mut ms = 0;
        while !app
            .world()
            .resource::<ButtonInput<MouseButton>>()
            .pressed(MouseButton::Right)
        {
            assert!(ms < 1000);
            frame_at(&mut app, ms);
            ms += 16;
        }
        // Pressed: the button and Shift are down.
        assert!(
            app.world()
                .resource::<ButtonInput<KeyCode>>()
                .pressed(KeyCode::ShiftLeft)
        );
        app.world_mut()
            .resource_mut::<RunControl>()
            .request(Request::Stop);
        frame_at(&mut app, ms);
        frame_at(&mut app, ms + 16);
        assert!(!app.world().contains_resource::<Script>());
        assert!(
            !app.world()
                .resource::<ButtonInput<KeyCode>>()
                .pressed(KeyCode::ShiftLeft)
        );
        assert!(
            !app.world()
                .resource::<ButtonInput<MouseButton>>()
                .pressed(MouseButton::Right)
        );
        let scene = app.world().resource::<crate::target::ScenePointer>();
        assert!(scene.request.is_none() && scene.aim.is_none() && !scene.acted);
    }

    #[test]
    fn a_hover_glides_there_hovering_what_it_crosses_and_rests_on_its_control() {
        let mut app = pointing(vec![
            Step::Hover(ClickTarget::Give),
            Step::Wait(Duration::from_secs(1)),
        ]);
        let (give, attack) = give_and_attack(&mut app);
        frame_at(&mut app, 0);
        frame_at(&mut app, 0);
        frame_at(&mut app, 125);
        assert_eq!(interaction(&app, attack), Interaction::Hovered);
        assert_eq!(interaction(&app, give), Interaction::None);
        frame_at(&mut app, 250);
        assert_eq!(script_pointer(&app), Some(Vec2::new(240.0, 360.0)));
        assert_eq!(interaction(&app, attack), Interaction::None);
        assert_eq!(interaction(&app, give), Interaction::Hovered);
        // The hover stays on it as a hover step's does.
        frame_at(&mut app, 400);
        assert_eq!(app.world().resource::<Script>().hovering, Some(give));
        assert_eq!(interaction(&app, give), Interaction::Hovered);
    }

    #[test]
    fn a_window_click_prefers_the_menu_entry_over_the_same_action_in_the_hud() {
        for covered in [false, true] {
            let mut app = pointing(vec![Step::Click(ClickTarget::Toggle("spellbook"))]);
            app.world_mut()
                .resource_mut::<crate::windows::menu::Menu>()
                .open = true;
            let spawn = |app: &mut App, at, stack| {
                app.world_mut()
                    .spawn((
                        Button,
                        crate::windows::SelectorButton(crate::windows::WindowId::Spellbook),
                        laid_out(at, 40.0, stack),
                    ))
                    .id()
            };
            let hud = spawn(&mut app, Vec2::new(80.0, 80.0), 1);
            let menu = spawn(&mut app, Vec2::new(400.0, 300.0), 10);
            // The menu's outside-click shield legitimately covers the HUD copy.
            app.world_mut()
                .spawn((Button, laid_out(Vec2::new(250.0, 250.0), 600.0, 5)));
            if covered {
                app.world_mut().spawn((
                    Node::default(),
                    bevy::ui::FocusPolicy::Block,
                    laid_out(Vec2::new(400.0, 300.0), 40.0, 11),
                ));
            }
            for ms in [0, 0, 125, 250] {
                frame_at(&mut app, ms);
            }
            assert_eq!(interaction(&app, hud), Interaction::None);
            assert_eq!(
                interaction(&app, menu),
                if covered {
                    Interaction::None
                } else {
                    Interaction::Pressed
                }
            );
            if !covered {
                assert_eq!(script_pointer(&app), Some(Vec2::new(400.0, 300.0)));
            }
        }
    }

    #[test]
    fn a_click_stops_on_a_covered_target_but_not_under_its_own_tooltip() {
        // The tooltip its glide raises lies over the control and is ignored,
        // even were it to block the pointer.
        let mut app = pointing(vec![Step::Click(ClickTarget::Give)]);
        let (give, _) = give_and_attack(&mut app);
        app.world_mut().spawn((
            Node::default(),
            super::super::tooltip::TooltipBox,
            bevy::ui::FocusPolicy::Block,
            laid_out(Vec2::new(240.0, 360.0), 200.0, 9),
        ));
        for ms in [0, 0, 125, 250] {
            frame_at(&mut app, ms);
        }
        assert_eq!(interaction(&app, give), Interaction::Pressed);
        // A window over the control takes the pointer: the script stops
        // rather than press what it cannot reach.
        let mut app = pointing(vec![
            Step::Click(ClickTarget::Give),
            Step::Wait(Duration::from_secs(1)),
        ]);
        let (give, _) = give_and_attack(&mut app);
        app.world_mut().spawn((
            Node::default(),
            bevy::ui::FocusPolicy::Block,
            laid_out(Vec2::new(250.0, 360.0), 40.0, 5),
        ));
        for ms in [0, 0, 125, 250] {
            frame_at(&mut app, ms);
        }
        assert_eq!(interaction(&app, give), Interaction::None);
        assert!(
            !app.world()
                .resource::<ButtonInput<MouseButton>>()
                .pressed(MouseButton::Left)
        );
        let script = app.world().resource::<Script>();
        assert!(script.current.is_none() && script.steps.is_empty());
    }

    #[test]
    fn a_hover_stops_on_a_covered_target_rather_than_rest_where_it_does_not_point() {
        let mut app = pointing(vec![
            Step::Hover(ClickTarget::Give),
            Step::Wait(Duration::from_secs(1)),
        ]);
        let (give, _) = give_and_attack(&mut app);
        // A window over the control takes the pointer as the glide ends.
        app.world_mut().spawn((
            Node::default(),
            bevy::ui::FocusPolicy::Block,
            laid_out(Vec2::new(250.0, 360.0), 40.0, 5),
        ));
        for ms in [0, 0, 125, 250] {
            frame_at(&mut app, ms);
        }
        assert_eq!(interaction(&app, give), Interaction::None);
        let script = app.world().resource::<Script>();
        assert_eq!(script.hovering, None);
        assert!(script.current.is_none() && script.steps.is_empty());
    }

    /// Where a row of [`merchant_list`] lies with its list unscrolled.
    #[derive(Component)]
    struct Unscrolled(Vec2);

    /// A merchant's list of `rows` wares, 18 rows of 20 pixels showing, and
    /// as much content to scroll as `content` rows fill, in an app driving
    /// `steps` that scrolls it as the wheel does and lays out its rows
    /// where its scroll puts them.
    fn merchant_list(steps: Vec<Step>, rows: u32, content: u32) -> (App, Entity, Vec<Entity>) {
        /// Lays the rows out where the list's scroll puts them, as the UI's
        /// layout does after the lists have taken the wheel.
        #[allow(clippy::needless_pass_by_value)] // Bevy system parameters are value wrappers.
        fn lay_out(
            lists: Query<&ScrollPosition, With<crate::trade::MerchantRows>>,
            mut rows: Query<(&Unscrolled, &mut UiGlobalTransform)>,
        ) {
            let scrolled = lists.single().map_or(0.0, |position| position.y);
            for (unscrolled, mut transform) in &mut rows {
                *transform = UiGlobalTransform::from_xy(unscrolled.0.x, unscrolled.0.y - scrolled);
            }
        }
        let mut app = pointing(steps);
        app.add_message::<bevy::input::mouse::MouseWheel>()
            .add_systems(
                Update,
                (
                    crate::windows::pointer::wheel,
                    pointer::turn,
                    super::super::skinned::scroll_lists,
                    lay_out,
                )
                    .chain()
                    .after(drive),
            );
        // The list spans 540 to 740 across and 120 to 480 down.
        #[allow(clippy::cast_precision_loss, reason = "a handful of rows")]
        let list = app
            .world_mut()
            .spawn((
                crate::trade::MerchantRows::new(Vec::new()),
                crate::windows::pointer::TakesWheel,
                ScrollPosition::default(),
                Node {
                    overflow: Overflow::scroll_y(),
                    ..default()
                },
                InheritedVisibility::VISIBLE,
                ComputedNode {
                    size: Vec2::new(200.0, 360.0),
                    content_size: Vec2::new(200.0, 20.0 * content as f32),
                    inverse_scale_factor: 1.0,
                    ..default()
                },
                UiGlobalTransform::from_xy(640.0, 300.0),
                bevy::ui::ComputedStackIndex(1),
            ))
            .id();
        #[allow(clippy::cast_precision_loss, reason = "a handful of rows")]
        let rows = (0..rows)
            .map(|slot| {
                let middle = Vec2::new(640.0, 130.0 + 20.0 * slot as f32);
                app.world_mut()
                    .spawn((
                        Button,
                        crate::trade::Action::Choose(slot),
                        Node::default(),
                        Unscrolled(middle),
                        InheritedVisibility::VISIBLE,
                        ComputedNode {
                            size: Vec2::new(200.0, 20.0),
                            ..default()
                        },
                        UiGlobalTransform::from_xy(middle.x, middle.y),
                        bevy::ui::ComputedStackIndex(2),
                        ChildOf(list),
                    ))
                    .id()
            })
            .collect();
        (app, list, rows)
    }

    fn scrolled(app: &App, list: Entity) -> f32 {
        app.world().get::<ScrollPosition>(list).unwrap().y
    }

    fn stopped(app: &App) -> bool {
        let script = app.world().resource::<Script>();
        script.current.is_none() && script.steps.is_empty()
    }

    #[test]
    fn a_move_holds_its_command_and_a_face_turns_until_the_server_has_the_heading() {
        let admitted = |app: &mut App, heading: f32| {
            let mut player = crate::online::testing::player(1);
            player.position.heading = heading;
            let mut online = app.world_mut().resource_mut::<crate::online::OnlineState>();
            crate::online::testing::admit(&mut online, 1, player);
        };
        let mut app = pointing(vec![
            Step::Move(MoveCommand::Forward, Duration::from_millis(500)),
            Step::FaceHeading(128.0),
            Step::Wait(Duration::from_secs(1)),
        ]);
        admitted(&mut app, 120.0);
        frame_at(&mut app, 0);
        // The step holds the command itself and no key, so it moves the same
        // under every key table, the Titanium program's included.
        assert_eq!(app.world().resource::<Script>().acts(), [Act::Forward]);
        assert_eq!(
            app.world()
                .resource::<ButtonInput<KeyCode>>()
                .get_pressed()
                .count(),
            0
        );
        for ms in [600, 610, 620] {
            frame_at(&mut app, ms);
        }
        let script = app.world().resource::<Script>();
        assert_eq!(script.acts(), &[] as &[Act]);
        assert_eq!(script.facing(), Some(128.0));
        assert!(matches!(script.current, Some((Step::FaceHeading(_), _))));
        // Once the server has the heading, the next step runs and the
        // facing is the player's again.
        admitted(&mut app, 127.8);
        frame_at(&mut app, 700);
        frame_at(&mut app, 710);
        let script = app.world().resource::<Script>();
        assert_eq!(script.facing(), None);
        assert!(matches!(script.current, Some((Step::Wait(_), _))));
        // A heading the server never takes stops the script in time.
        let mut app = pointing(vec![Step::FaceHeading(128.0)]);
        admitted(&mut app, 0.0);
        frame_at(&mut app, 0);
        frame_at(&mut app, 4_000);
        assert!(!stopped(&app));
        frame_at(&mut app, 5_100);
        assert!(stopped(&app));
    }

    #[test]
    fn a_click_on_a_row_scrolled_out_of_view_turns_the_wheel_until_it_shows() {
        let (mut app, list, rows) = merchant_list(
            vec![
                Step::Click(ClickTarget::Trade(TradeClick::Choose(28))),
                Step::Wait(Duration::from_secs(1)),
            ],
            30,
            30,
        );
        // The pointer glides first to the list's bottom edge, under the row.
        for ms in [0, 0, 125] {
            frame_at(&mut app, ms);
        }
        assert_eq!(scrolled(&app, list), 0.0);
        frame_at(&mut app, 250);
        assert_eq!(script_pointer(&app), Some(Vec2::new(640.0, 476.0)));
        // Then the wheel turns down a notch a frame until the row shows
        // whole, the list scrolled as far as it goes.
        let mut seen = vec![scrolled(&app, list)];
        let mut ms = 250;
        while interaction(&app, rows[28]) != Interaction::Pressed && ms < 2000 {
            ms += 16;
            frame_at(&mut app, ms);
            seen.push(scrolled(&app, list));
        }
        assert_eq!(
            interaction(&app, rows[28]),
            Interaction::Pressed,
            "{seen:?}"
        );
        let notches: Vec<_> = seen.iter().copied().filter(|y| *y > 0.0).collect();
        assert_eq!(notches.first(), Some(&24.0));
        assert!(notches.windows(2).all(|pair| pair[1] - pair[0] <= 24.0));
        assert_eq!(scrolled(&app, list), 240.0);
        // The row is clicked where it now shows, wholly inside the list.
        assert_eq!(script_pointer(&app), Some(Vec2::new(640.0, 450.0)));
        assert!(
            app.world()
                .resource::<ButtonInput<MouseButton>>()
                .pressed(MouseButton::Left)
        );
        frame_at(&mut app, ms + 16);
        let script = app.world().resource::<Script>();
        assert!(matches!(script.current, Some((Step::Wait(_), _))));
        assert!(script.scrolling.is_none());
    }

    #[test]
    fn a_click_on_a_row_in_view_scrolls_nothing() {
        let (mut app, list, rows) = merchant_list(
            vec![Step::Click(ClickTarget::Trade(TradeClick::Choose(3)))],
            30,
            30,
        );
        for ms in [0, 0, 125, 250] {
            frame_at(&mut app, ms);
        }
        assert_eq!(interaction(&app, rows[3]), Interaction::Pressed);
        assert_eq!(script_pointer(&app), Some(Vec2::new(640.0, 190.0)));
        assert_eq!(scrolled(&app, list), 0.0);
    }

    #[test]
    fn a_row_the_list_cannot_scroll_to_stops_the_script() {
        // The list's content ends with what shows: the wheel moves nothing.
        let (mut app, list, rows) = merchant_list(
            vec![
                Step::Click(ClickTarget::Trade(TradeClick::Choose(28))),
                Step::Wait(Duration::from_secs(1)),
            ],
            30,
            18,
        );
        for ms in [0, 0, 125, 250, 266] {
            frame_at(&mut app, ms);
        }
        assert!(stopped(&app));
        assert_eq!(scrolled(&app, list), 0.0);
        assert_eq!(interaction(&app, rows[28]), Interaction::None);
        // It stopped at the list's edge, never gliding to the row.
        assert_eq!(script_pointer(&app), Some(Vec2::new(640.0, 476.0)));
        assert!(app.world().resource::<Script>().scrolling.is_none());
    }

    #[test]
    fn attended_scripts_wait_for_a_reported_focus() {
        assert!(!may_run(false, None, true));
        assert!(!may_run(false, Some(false), false));
        assert!(may_run(false, Some(true), true));
        assert!(may_run(true, None, true) && may_run(true, Some(false), false));
    }

    #[test]
    fn workbench_runs_keep_focus_observed_before_the_script_existed() {
        use bevy::window::WindowFocused;

        let mut app = pointing(Vec::new());
        app.world_mut().remove_resource::<Script>();
        let window = app
            .world_mut()
            .query_filtered::<Entity, With<PrimaryWindow>>()
            .single(app.world())
            .unwrap();
        app.world_mut().write_message(WindowFocused {
            window,
            focused: true,
        });
        // Let the startup event expire before Run creates its first script.
        for ms in [0, 10, 20] {
            frame_at(&mut app, ms);
        }
        for ms in [30, 40] {
            app.insert_resource(Script::new(vec![Step::Wait(Duration::from_secs(1))]));
            frame_at(&mut app, ms);
            assert_eq!(
                app.world().resource::<Script>().status().phase,
                Phase::Running
            );
        }

        app.world_mut().remove_resource::<Script>();
        app.world_mut().write_message(WindowFocused {
            window,
            focused: false,
        });
        frame_at(&mut app, 50);
        app.insert_resource(Script::new(vec![Step::Wait(Duration::from_secs(1))]));
        frame_at(&mut app, 60);
        assert_eq!(
            app.world().resource::<Script>().status().phase,
            Phase::WaitingForFocus
        );

        // A different window cannot satisfy the attended-run requirement.
        let other = app.world_mut().spawn_empty().id();
        app.world_mut().write_message(WindowFocused {
            window: other,
            focused: true,
        });
        frame_at(&mut app, 70);
        assert_eq!(
            app.world().resource::<Script>().status().phase,
            Phase::WaitingForFocus
        );
        app.world_mut().write_message(WindowFocused {
            window,
            focused: true,
        });
        frame_at(&mut app, 80);
        assert_eq!(
            app.world().resource::<Script>().status().phase,
            Phase::Running
        );
    }

    #[test]
    fn following_queues_only_complete_appended_lines() {
        let path =
            std::env::temp_dir().join(format!("eq-client-follow-{}.txt", std::process::id()));
        std::fs::write(&path, "wait(10)\n").unwrap();
        let mut script = Script::following(Vec::new(), path.clone(), 8);
        script.poll(Duration::ZERO);
        assert!(script.steps.is_empty());
        std::fs::write(&path, "wait(10)\nreport(\"a\")\nwait(2)").unwrap();
        script.poll(Duration::from_secs(1));
        assert_eq!(
            script.steps.front().map(|queued| &queued.step),
            Some(&Step::Report("a".into()))
        );
        assert_eq!(script.steps.front().unwrap().line, Some(2));
        // An invalid batch is skipped whole; later batches still run.
        std::fs::write(&path, "wait(10)\nreport(\"a\")\nwait(20)\nbogus\n").unwrap();
        script.poll(Duration::from_secs(2));
        assert_eq!(script.steps.len(), 1);
        std::fs::write(&path, "wait(10)\nreport(\"a\")\nwait(20)\nbogus\nquit()\n").unwrap();
        script.poll(Duration::from_secs(3));
        assert_eq!(
            script.steps.back().map(|queued| &queued.step),
            Some(&Step::Quit)
        );
        assert_eq!(script.steps.back().unwrap().line, Some(5));
        let _ = std::fs::remove_file(&path);
    }

    fn structured_preview(source: &str) -> App {
        let program = Program::parse(source, std::path::Path::new(".")).unwrap();
        let mut app = pointing(Vec::new());
        app.insert_resource(Script::from_program(program).offline_preview(true))
            .init_resource::<RunControl>()
            .init_resource::<RunStatus>()
            .add_systems(Update, observe.after(drive));
        app
    }

    #[test]
    fn structured_runs_dispatch_only_the_taken_branch_and_pace_repeated_actions() {
        let mut app = structured_preview(
            "n: int = 0\nfor _ in range(2):\n    n = n + 1\n    if n == 1:\n        press(\"A\")\n    else:\n        press(\"B\")\n",
        );
        for ms in [0, 10, 20, 30, 40] {
            frame_at(&mut app, ms);
        }
        let status = app.world().resource::<RunStatus>();
        let flow = status.flow().unwrap();
        assert_eq!(flow.loops(), [(2, 1, Some(2))]);
        assert_eq!(flow.branch(), Some((4, true)));
        assert_eq!(flow.variables(), ["n: int = 1"]);
        assert!(
            app.world()
                .resource::<ButtonInput<KeyCode>>()
                .pressed(KeyCode::KeyA)
        );

        for ms in [50, 60, 70, 80, 139] {
            frame_at(&mut app, ms);
        }
        let keys = app.world().resource::<ButtonInput<KeyCode>>();
        assert!(!keys.pressed(KeyCode::KeyA));
        assert!(!keys.pressed(KeyCode::KeyB));
        frame_at(&mut app, 140);
        assert!(
            app.world()
                .resource::<ButtonInput<KeyCode>>()
                .pressed(KeyCode::KeyB)
        );
        frame_at(&mut app, 150);
        frame_at(&mut app, 160);
        let status = app.world().resource::<RunStatus>();
        assert_eq!(status.phase(), Phase::Completed);
        assert_eq!(status.progress(), (2, 2));
        let flow = status.flow().unwrap();
        assert_eq!(flow.branch(), Some((4, false)));
        assert_eq!(flow.variables(), ["n: int = 2"]);
        assert_eq!(flow.loops(), []);
    }

    fn debugging(source: &str, dots: &[usize], run_to: Option<usize>) -> App {
        let program = Program::parse(source, std::path::Path::new(".")).unwrap();
        let statements = program.statement_lines();
        for dot in dots {
            assert!(statements.contains(dot), "line {dot} takes no dot");
        }
        let mut app = pointing(Vec::new());
        app.insert_resource(
            Script::from_program(program)
                .offline_preview(true)
                .with_breakpoints(dots.iter().copied().collect(), run_to),
        )
        .init_resource::<RunControl>()
        .init_resource::<RunStatus>()
        .add_systems(Update, observe.after(drive));
        app
    }

    /// Runs to the end, answering each pause with `answer`, and gives each
    /// pause's line and why it paused.
    fn pauses(app: &mut App, mut answer: impl FnMut(usize) -> Request) -> Vec<(usize, String)> {
        let mut found = Vec::new();
        for ms in 0..2_000 {
            frame_at(app, ms * 10);
            if !app.world().contains_resource::<Script>() {
                assert_eq!(
                    app.world().resource::<RunStatus>().phase(),
                    Phase::Completed
                );
                return found;
            }
            let status = app.world().resource::<RunStatus>();
            if status.phase() == Phase::Paused {
                let line = status.line().unwrap();
                let why = status.events().back().unwrap().message.clone();
                found.push((line, why));
                let request = answer(found.len());
                app.world_mut()
                    .resource_mut::<RunControl>()
                    .request(request);
            }
        }
        panic!("the run did not finish: {found:?}");
    }

    fn lines(found: &[(usize, String)]) -> Vec<usize> {
        found.iter().map(|(line, _)| *line).collect()
    }

    #[test]
    fn breakpoints_pause_before_each_kind_of_statement_every_time_it_is_reached() {
        let source = "n: int = 0\n\
            for i in range(2):\n\
            \x20   if i == 0:\n\
            \x20       n += 1\n\
            \x20   elif n == 9:\n\
            \x20       pass\n\
            \x20   else:\n\
            \x20       n += 2\n\
            while n < 5, limit=10:\n\
            \x20   n += 1\n\
            \x20   if n == 5:\n\
            \x20       break\n\
            \x20   continue\n\
            report(\"done\")\n";
        let mut app = debugging(source, &[1, 2, 3, 5, 7, 9, 12, 13, 14], None);
        let found = pauses(&mut app, |_| Request::Resume);
        // The for header pauses on each pass and on the check that ends it.
        // elif and else pause only when the branches before them were false.
        assert_eq!(lines(&found), [1, 2, 3, 2, 3, 5, 7, 2, 9, 13, 9, 12, 14]);
        assert!(
            found
                .iter()
                .all(|(_, why)| why.starts_with("Paused at breakpoint, line"))
        );
    }

    #[test]
    fn an_else_pauses_once_on_entry_even_when_its_branch_starts_with_a_loop() {
        let source = "if False:\n    pass\nelse:\n    for _ in range(3):\n        wait(1)\n";
        let mut app = debugging(source, &[3], None);
        assert_eq!(lines(&pauses(&mut app, |_| Request::Resume)), [3]);
        // An else that holds only pass takes a dot too.
        let source = "if False:\n    wait(1)\nelse:\n    pass\nwait(1)\n";
        let mut app = debugging(source, &[3], None);
        assert_eq!(lines(&pauses(&mut app, |_| Request::Resume)), [3]);
        // A taken if never enters its else.
        let source = "if True:\n    wait(1)\nelse:\n    pass\n";
        let mut app = debugging(source, &[3], None);
        assert_eq!(
            lines(&pauses(&mut app, |_| Request::Resume)),
            Vec::<usize>::new()
        );
    }

    #[test]
    fn breakpoints_in_an_action_only_script_pause_on_their_lines() {
        let source = "wait(1)\n# a comment\npress(\"A\")\nwait(1)\n";
        let program = Program::parse(source, std::path::Path::new(".")).unwrap();
        assert_eq!(program.statement_lines(), [1, 3, 4].into_iter().collect());
        let mut app = debugging(source, &[3, 4], None);
        assert_eq!(lines(&pauses(&mut app, |_| Request::Resume)), [3, 4]);
        // Step from a breakpoint runs that line and pauses before the next.
        let mut app = debugging(source, &[3], None);
        let found = pauses(&mut app, |count| {
            if count == 1 {
                Request::Step
            } else {
                Request::Resume
            }
        });
        // The pause between actions shows the statement that runs next.
        assert_eq!(lines(&found), [3, 4]);
        assert_eq!(found[1].1, "Paused between actions");
    }

    #[test]
    fn step_out_leaves_the_innermost_block_by_any_way_out() {
        // From an if branch, then from the loop around it.
        let source = "for i in range(3):\n    if i == 0:\n        wait(1)\n        wait(1)\n    wait(1)\nreport(\"after\")\n";
        let mut app = debugging(source, &[3], None);
        let found = pauses(&mut app, |_| Request::StepOut);
        assert_eq!(lines(&found), [3, 5, 6]);
        assert_eq!(found[1].1, "Stepped out of block, line 5");
        // A break leaves both the if and the loop without the if's own end.
        let source =
            "for i in range(3):\n    if i == 1:\n        break\n    wait(1)\nreport(\"after\")\n";
        let mut app = debugging(source, &[3], None);
        assert_eq!(lines(&pauses(&mut app, |_| Request::StepOut)), [3, 5]);
        // A while nested in a for: out of the while only.
        let source = "n: int = 0\nfor i in range(2):\n    while n < 2, limit=5:\n        n += 1\n    wait(1)\n";
        let mut app = debugging(source, &[], Some(4));
        assert_eq!(lines(&pauses(&mut app, |_| Request::StepOut)), [4, 5]);
        // A breakpoint met on the way out pauses there and ends the Step out.
        let source = "for i in range(2):\n    wait(1)\n    wait(1)\nwait(1)\n";
        let mut app = debugging(source, &[2], None);
        let found = pauses(&mut app, |count| {
            if count == 1 {
                Request::StepOut
            } else {
                Request::Resume
            }
        });
        assert_eq!(lines(&found), [2, 2]);
        // With no block around it, Step out runs to the end.
        let source = "wait(1)\nwait(1)\nwait(1)\n";
        let mut app = debugging(source, &[1], None);
        assert_eq!(lines(&pauses(&mut app, |_| Request::StepOut)), [1]);
    }

    const CALLS: &str = "def inner():\n    wait(1)\n    wait(1)\ndef outer():\n    inner()\n    wait(1)\nouter()\nwait(1)\n";

    #[test]
    fn step_over_into_and_out_follow_calls() {
        // Step over a call runs all of it and pauses after it.
        let mut app = debugging(CALLS, &[7], None);
        let found = pauses(&mut app, |_| Request::Step);
        assert_eq!(lines(&found), [7, 8]);
        assert_eq!(found[1].1, "Stepped over call, line 8");
        // Step into goes through every statement, into each call and back.
        let mut app = debugging(CALLS, &[7], None);
        assert_eq!(
            lines(&pauses(&mut app, |_| Request::StepInto)),
            [7, 5, 2, 3, 6, 8]
        );
        // Step out from inside a call pauses back in its caller, a level at
        // a time, and at the top level runs on to the end.
        let mut app = debugging(CALLS, &[2], None);
        let found = pauses(&mut app, |_| Request::StepOut);
        assert_eq!(lines(&found), [2, 6, 8]);
        assert_eq!(found[1].1, "Stepped out of call, line 6");
        // A breakpoint inside a call stepped over still pauses there.
        let mut app = debugging(CALLS, &[3, 5], None);
        let found = pauses(&mut app, |count| {
            if count == 1 {
                Request::Step
            } else {
                Request::Resume
            }
        });
        assert_eq!(lines(&found), [5, 3]);
    }

    #[test]
    fn a_dot_on_a_def_line_pauses_on_every_call_and_shows_the_call_stack() {
        let source = "def inner():\n    wait(1)\ndef outer():\n    inner()\n    inner()\nouter()\n";
        let mut app = debugging(source, &[1], None);
        let mut stacks = Vec::new();
        for ms in 0..2_000 {
            frame_at(&mut app, ms * 10);
            if !app.world().contains_resource::<Script>() {
                break;
            }
            let status = app.world().resource::<RunStatus>();
            if status.phase() == Phase::Paused {
                stacks.push((status.line(), status.flow().unwrap().calls().to_vec()));
                app.world_mut()
                    .resource_mut::<RunControl>()
                    .request(Request::Resume);
            }
        }
        let call = |name: &str, line: usize| (name.to_owned(), line);
        assert_eq!(
            stacks,
            [
                (Some(1), vec![call("outer", 4), call("inner", 1)]),
                (Some(1), vec![call("outer", 5), call("inner", 1)]),
            ]
        );
        assert_eq!(
            app.world().resource::<RunStatus>().phase(),
            Phase::Completed
        );
    }

    #[test]
    fn recursive_calls_step_over_and_out_by_depth() {
        let source = "def tour(n: int):\n    if n > 0:\n        tour(n - 1)\n    wait(1)\ntour(2)\nwait(1)\n";
        // Over the outermost recursive call: the inner ones run inside it.
        let mut app = debugging(source, &[5], None);
        assert_eq!(lines(&pauses(&mut app, |_| Request::Step)), [5, 6]);
        // Out of the deepest call returns one level, to the wait after the
        // call in the call above.
        let mut app = debugging(source, &[], Some(4));
        let found = pauses(&mut app, |_| Request::StepOut);
        assert_eq!(lines(&found), [4, 4, 4, 6]);
        assert!(
            found[1..3]
                .iter()
                .all(|(_, why)| why.starts_with("Stepped out of call"))
        );
    }

    #[test]
    fn run_to_cursor_pauses_once_and_time_paused_is_not_counted() {
        let source = "for i in range(3):\n    wait(1)\n    wait(1)\n";
        let mut app = debugging(source, &[], Some(3));
        let found = pauses(&mut app, |_| Request::Resume);
        assert_eq!(found, [(3, "Paused at cursor, line 3".to_owned())]);
        // From a pause, Run to cursor resumes to the line asked for.
        let mut app = debugging(source, &[2], None);
        let found = pauses(&mut app, |count| {
            if count == 1 {
                Request::RunTo(3)
            } else {
                Request::Resume
            }
        });
        assert_eq!(lines(&found), [2, 3, 2, 2]);

        let mut app = debugging("wait(1)\nwait(1)\n", &[2], None);
        frame_at(&mut app, 0);
        frame_at(&mut app, 10);
        frame_at(&mut app, 20);
        assert_eq!(app.world().resource::<RunStatus>().phase(), Phase::Paused);
        frame_at(&mut app, 600_000);
        app.world_mut()
            .resource_mut::<RunControl>()
            .request(Request::Resume);
        frame_at(&mut app, 600_010);
        frame_at(&mut app, 600_020);
        let status = app.world().resource::<RunStatus>();
        assert!(
            status.elapsed() < Duration::from_secs(1),
            "{:?}",
            status.elapsed()
        );
    }

    #[test]
    fn dots_changed_while_paused_apply_when_the_run_continues() {
        let source = "for i in range(3):\n    wait(1)\n    wait(1)\n";
        let mut app = debugging(source, &[2], None);
        let mut found = Vec::new();
        for ms in 0..2_000 {
            frame_at(&mut app, ms * 10);
            if !app.world().contains_resource::<Script>() {
                break;
            }
            let status = app.world().resource::<RunStatus>();
            if status.phase() == Phase::Paused {
                found.push(status.line().unwrap());
                let mut control = app.world_mut().resource_mut::<RunControl>();
                if found.len() == 1 {
                    // The dot moved from line 2 to line 3 in the editor.
                    control.set_breakpoints([3].into());
                }
                control.request(Request::Resume);
            }
        }
        assert_eq!(found, [2, 3, 3, 3]);
        assert_eq!(
            app.world().resource::<RunStatus>().breakpoints(),
            &[3].into()
        );
    }

    #[test]
    fn dots_changed_while_paused_show_before_the_run_continues() {
        let source = "wait(1)\nwait(1)\nwait(1)\n";
        let mut app = debugging(source, &[1], None);
        let mut ms = 0;
        while app.world().resource::<RunStatus>().phase() != Phase::Paused {
            frame_at(&mut app, ms);
            ms += 10;
            assert!(ms < 20_000, "never paused");
        }
        app.world_mut()
            .resource_mut::<RunControl>()
            .set_breakpoints([1, 3].into());
        frame_at(&mut app, ms);
        let status = app.world().resource::<RunStatus>();
        assert_eq!(status.phase(), Phase::Paused);
        assert_eq!(status.breakpoints(), &[1, 3].into());
    }

    #[test]
    fn run_to_cursor_pauses_on_else_and_def_lines() {
        // An else line is entered by its edge.
        let source = "if False:\n    wait(1)\nelse:\n    wait(1)\nwait(1)\n";
        let mut app = debugging(source, &[], Some(3));
        let found = pauses(&mut app, |_| Request::Resume);
        assert_eq!(found, [(3, "Paused at cursor, line 3".to_owned())]);
        // So is a def line, on its call.
        let source = "def f():\n    wait(1)\nf()\nwait(1)\n";
        let mut app = debugging(source, &[], Some(1));
        let found = pauses(&mut app, |_| Request::Resume);
        assert_eq!(found, [(1, "Paused at cursor, line 1".to_owned())]);
        // From a pause too, and only once.
        let source = "def f():\n    wait(1)\nf()\nf()\n";
        let mut app = debugging(source, &[3], None);
        let found = pauses(&mut app, |count| {
            if count == 1 {
                Request::RunTo(1)
            } else {
                Request::Resume
            }
        });
        assert_eq!(lines(&found), [3, 1]);
    }

    #[test]
    fn run_to_cursor_on_the_paused_line_runs_until_it_comes_round_again() {
        let source = "for i in range(2):\n    wait(1)\nwait(1)\n";
        let mut app = debugging(source, &[2], None);
        let found = pauses(&mut app, |count| {
            if count == 1 {
                Request::RunTo(2)
            } else {
                Request::Resume
            }
        });
        assert_eq!(
            found,
            [
                (2, "Paused at breakpoint, line 2".to_owned()),
                (2, "Paused at cursor, line 2".to_owned()),
            ]
        );
        // The same after a pause between actions, from Step.
        let source = "for i in range(2):\n    wait(1)\n    wait(1)\n";
        let mut app = debugging(source, &[2], None);
        let found = pauses(&mut app, |count| match count {
            1 => Request::Step,
            2 => Request::RunTo(3),
            _ => Request::Resume,
        });
        assert_eq!(
            found,
            [
                (2, "Paused at breakpoint, line 2".to_owned()),
                (3, "Paused between actions".to_owned()),
                (2, "Paused at breakpoint, line 2".to_owned()),
                (3, "Paused at cursor, line 3".to_owned()),
            ]
        );
    }

    #[test]
    fn a_loop_without_actions_can_pause_step_and_stop() {
        let mut app =
            structured_preview("while True, limit=100:\n    for _ in range(100):\n        pass\n");
        frame_at(&mut app, 0);
        app.world_mut()
            .resource_mut::<RunControl>()
            .request(Request::Pause);
        frame_at(&mut app, 1);
        let status = app.world().resource::<RunStatus>();
        assert_eq!(status.phase(), Phase::Paused);
        assert_eq!(status.flow().unwrap().statements(), 1);

        app.world_mut()
            .resource_mut::<RunControl>()
            .request(Request::Step);
        frame_at(&mut app, 2);
        frame_at(&mut app, 3);
        let status = app.world().resource::<RunStatus>();
        assert_eq!(status.phase(), Phase::Paused);
        assert_eq!(
            status.flow().unwrap().loops(),
            [(1, 1, Some(100)), (2, 1, Some(100))]
        );
        assert_eq!(status.flow().unwrap().statements(), 2);

        app.world_mut()
            .resource_mut::<RunControl>()
            .request(Request::Stop);
        frame_at(&mut app, 4);
        let status = app.world().resource::<RunStatus>();
        assert_eq!(status.phase(), Phase::Stopped);
        assert_eq!(status.flow().unwrap().statements(), 2);
        assert!(!app.world().contains_resource::<Script>());
    }

    #[test]
    fn a_condition_with_unknown_state_stops_on_its_line() {
        let mut app = structured_preview(
            "# offline\nif player.mana == 0:\n    report(\"empty\")\nelse:\n    report(\"present\")",
        );
        frame_at(&mut app, 0);
        let status = app.world().resource::<RunStatus>();
        assert_eq!(status.phase(), Phase::Failed);
        assert_eq!(status.line(), Some(2));
        assert_eq!(status.progress().0, 0);
        assert!(
            status
                .events()
                .back()
                .unwrap()
                .message
                .contains("condition is unknown")
        );
    }

    #[test]
    fn follow_rejects_a_structured_append_before_any_branch_action_can_escape() {
        let path =
            std::env::temp_dir().join(format!("eq-client-flow-follow-{}.txt", std::process::id()));
        std::fs::write(&path, "wait(10)\nif False:\n").unwrap();
        let mut script = Script::following(Vec::new(), path.clone(), 8);
        script.poll(Duration::ZERO);
        assert_eq!(script.status().phase(), Phase::Failed);
        assert_eq!(script.status().line(), Some(2));
        assert!(script.steps.is_empty());
        std::fs::write(&path, "wait(10)\nif False:\n    quit()\n").unwrap();
        script.poll(Duration::from_secs(1));
        assert!(script.steps.is_empty());
        let _ = std::fs::remove_file(&path);
    }

    #[test]
    fn follow_stops_on_a_bom_prefixed_header_before_the_next_batch() {
        let path = std::env::temp_dir().join(format!(
            "eq-client-bom-flow-follow-{}.txt",
            std::process::id()
        ));
        let prefix = "wait(10)\n";
        let header = "\u{feff}\u{feff}if False:";
        std::fs::write(&path, format!("{prefix}{header}")).unwrap();
        let mut script = Script::following(Vec::new(), path.clone(), prefix.len());
        script.poll(Duration::ZERO);
        assert!(script.steps.is_empty());
        assert!(script.follow.is_some());

        std::fs::write(&path, format!("{prefix}{header}\n")).unwrap();
        script.poll(Duration::from_secs(1));
        assert_eq!(script.status().phase(), Phase::Failed);
        assert_eq!(script.status().line(), Some(2));
        assert!(script.follow.is_none());

        std::fs::write(&path, format!("{prefix}{header}\n    quit()\n")).unwrap();
        script.poll(Duration::from_secs(2));
        assert!(script.steps.is_empty());
        let _ = std::fs::remove_file(&path);
    }

    #[test]
    fn camera_heading_makes_w_walk_along_that_heading() {
        for heading in [0.0_f32, 100.0, 256.0, 400.0] {
            let yaw = super::super::behind(eq_client_core::render_heading(heading));
            let walk = super::super::camera_relative_direction(0.0, 1.0, yaw);
            let expected = eq_client_core::world_heading(walk.x.atan2(walk.z));
            let error = (expected - heading).rem_euclid(512.0);
            assert!(error.min(512.0 - error) < 0.01, "{heading} -> {expected}");
        }
    }
}
