//! The in-client scenario workbench. Documents, execution and presentation stay
//! separate; the command-line runner and this window use the same `Script`.

mod editor;
mod help;
#[cfg(test)]
mod hotbar_tests;
mod icons;
mod input;
mod lengths;
mod library;
mod view;

use std::path::PathBuf;

use bevy::{input_focus::InputFocus, prelude::*, text::EditableText};

use crate::{
    background::Background,
    script::{Phase, Request, RunControl, RunStatus, Script},
    windows::{Shown, WindowId},
};
use document::Document;
use eq_client_script::workbench::{breakpoints, document, syntax};

/// Loads a hotbutton's saved file with the Scripts library's normal path rules.
pub(crate) fn hotbutton_program(
    path: &std::path::Path,
    root: &std::path::Path,
) -> Result<crate::script::Program, String> {
    library::prepare(root, path, false)?;
    let source = crate::script::read_source(path).map_err(|error| error.to_string())?;
    let program = crate::script::Program::parse(&source, path.parent().unwrap_or(root))
        .map_err(|error| error.to_string())?;
    if program.statement_count() == 0 {
        return Err("This script has no statements.".into());
    }
    Ok(program)
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
enum Tab {
    #[default]
    Editor,
    Execution,
    Help,
}

#[derive(Clone, Debug)]
enum Replace {
    New,
    Open(PathBuf),
}

enum FileResult {
    Open(Result<(PathBuf, String), String>),
    Save(Result<(PathBuf, String), String>),
}

/// Why Run to cursor and dots leave alone a run started elsewhere.
const FOREIGN_RUN: &str = "This run was not started from the editor's script; Run to cursor and dots apply only to runs started here.";

#[derive(Resource, Default)]
struct Workbench {
    library: library::Library,
    library_collapsed: bool,
    document: Document,
    path: String,
    tab: Tab,
    help_page: usize,
    message: String,
    confirm: Option<Replace>,
    job: Background<FileResult>,
    generation: u64,
    /// Replaces the widgets only when the document itself was loaded or reset.
    revision: u64,
    /// The editor caret's line, for Run to cursor.
    caret_line: Option<usize>,
    /// The statement line picked in the Execution source while paused;
    /// Run to cursor goes there instead of the caret. Each run starts
    /// without one.
    run_target: Option<usize>,
    /// Rows the Execution source is scrolled from following the next line,
    /// negative towards the top; the run's next step returns it to 0.
    source_scroll: isize,
    /// The run length the next Run uses: the launch's
    /// `--script-run-length`, the default unless given, until the player
    /// chooses another with the selector.
    run_length: crate::script::RunLength,
}

impl Workbench {
    fn hotbutton(
        &self,
        bindings: &mut crate::hud::hotbar::Bindings,
    ) -> Result<crate::hud::hotbar::Action, String> {
        if self.document.dirty() {
            return Err("Save your edits before making a script hotbutton.".into());
        }
        let path = self
            .document
            .path
            .as_ref()
            .ok_or("Save this script as an .eqscript file first.")?;
        if self.library.path(&self.path)? != *path {
            return Err("Save or reload the named file before making its hotbutton.".into());
        }
        bindings.script_binding(path.clone()).map_err(str::to_owned)
    }

    fn busy(&self) -> bool {
        self.job.pending(Some(self.generation))
    }

    /// Whether the run shows this document's text, so the document's
    /// statement lines, caret and dots describe it. A run started from the
    /// command line or the control protocol has a source of its own.
    fn describes(&self, status: &RunStatus) -> bool {
        status.source() == self.document.text
    }

    fn replace(&mut self, action: Replace) {
        if self.document.dirty() {
            self.confirm = Some(action);
            self.message = "Unsaved edits. Choose Discard edits to continue, or Cancel.".into();
        } else {
            self.replace_now(action);
        }
    }

    fn replace_now(&mut self, action: Replace) {
        self.generation = self.generation.wrapping_add(1);
        self.confirm = None;
        match action {
            Replace::New => {
                self.document = Document::new(String::new(), None);
                self.path.clear();
                self.revision = self.revision.wrapping_add(1);
                self.message = "New document. Enter a file path to save it.".into();
            }
            Replace::Open(path) => {
                self.message = "Reading script…".into();
                let root = self.library.root.clone();
                self.job.start(self.generation, move || {
                    FileResult::Open((|| {
                        if let Some(root) = root.filter(|root| path.starts_with(root)) {
                            library::prepare(&root, &path, false)?;
                        }
                        document::read(&path).map(|text| (path, text))
                    })())
                });
            }
        }
    }

    fn save(&mut self) {
        if self.path.trim().is_empty() {
            self.message = "Enter a script name, such as tests/camera.eqscript.".into();
            return;
        }
        let path = match self.library.path(&self.path) {
            Ok(path) => path,
            Err(error) => {
                self.message = error;
                return;
            }
        };
        let Some(root) = self.library.root.clone() else {
            return;
        };
        let save = self.document.save(path.clone());
        self.generation = self.generation.wrapping_add(1);
        self.message = "Saving script…".into();
        self.job.start(self.generation, move || {
            FileResult::Save(library::prepare(&root, &path, true).and_then(|()| save.write()))
        });
    }
}

/// Installs the workbench on every launch, independent of CLI script options.
pub(crate) fn install(app: &mut App) {
    seed(app);
    editor::install(app);
    lengths::install(app);
    app.add_systems(Startup, view::spawn)
        .add_systems(
            PreUpdate,
            (release_running_editor, input::forward)
                .chain()
                .after(bevy::input::InputSystems)
                .before(bevy::input_focus::InputFocusSystems::Dispatch)
                .before(crate::script::drive),
        )
        .add_systems(
            Update,
            claim_keyboard
                .before(crate::character_create::input)
                .before(crate::chat::input)
                .in_set(crate::Stage::Typing),
        )
        .add_systems(
            PostUpdate,
            (read_fields, library::actions, controls)
                .chain()
                .after(bevy::text::EditableTextSystems)
                .after(bevy_egui::EguiPostUpdateSet::EndPass),
        )
        .add_systems(
            Update,
            (
                library::poll,
                poll,
                library::draw,
                view::refresh,
                view::length_label,
                view::scroll,
                library::scroll,
            )
                .chain()
                .in_set(crate::Stage::Present),
        );
}

/// Construct launch state independently of the native editor surface.
fn seed(app: &mut App) {
    let config = &app.world().resource::<crate::ViewerSettings>().0;
    let mut workbench = Workbench {
        run_length: config.script_run_length,
        ..Workbench::default()
    };
    workbench.library.root = config
        .eq_directory
        .as_ref()
        .map(|directory| directory.join("Scripts"));
    if let Some(program) = &config.script {
        workbench.document = Document::new(program.source().to_owned(), config.script_path.clone());
        workbench.path = config
            .script_path
            .as_ref()
            .map_or_else(String::new, |path| workbench.library.relative(path));
        workbench.tab = Tab::Execution;
    }
    if config.script_editor {
        app.world_mut()
            .resource_mut::<Shown>()
            .open(WindowId::Scripts);
    }
    app.insert_resource(workbench);
}

/// Script-injected keys must never be interpreted as edits to their own source.
#[allow(clippy::needless_pass_by_value)]
fn release_running_editor(
    script: Option<Res<Script>>,
    state: Res<Workbench>,
    fields: Query<&view::Field>,
    mut focus: ResMut<InputFocus>,
) {
    if focus
        .get()
        .and_then(|entity| fields.get(entity).ok())
        .is_some_and(|field| !keeps_keyboard(field, script.as_deref(), state.busy()))
    {
        focus.clear();
    }
}

/// Whether a field may hold the keyboard. During a run only a paused run's
/// source does: read-only, for its caret and dots, and it still keeps the
/// keys from movement and the game's bindings.
fn keeps_keyboard(field: &view::Field, script: Option<&Script>, busy: bool) -> bool {
    !busy
        && script.is_none_or(|script| {
            matches!(field, view::Field::Source) && script.status().phase() == Phase::Paused
        })
}

#[allow(clippy::needless_pass_by_value)]
fn read_fields(
    fields: Query<(&view::Field, &EditableText), Changed<EditableText>>,
    mut state: ResMut<Workbench>,
    script: Option<Res<Script>>,
) {
    if script.is_some() || state.busy() {
        return;
    }
    for (field, editor) in &fields {
        let text = editor.value().to_string();
        match field {
            view::Field::Path => state.path = text,
            view::Field::Source => state.document.text = text,
        }
    }
}

/// Prevent editing keys leaking into movement, chat, inventory or login.
#[allow(clippy::needless_pass_by_value, clippy::too_many_arguments)]
fn claim_keyboard(
    mut typing: ResMut<crate::keys::Typing>,
    mut focus: ResMut<InputFocus>,
    fields: Query<(&view::Field, &Interaction)>,
    frames: Query<&crate::windows::Frame, With<view::Root>>,
    shown: Res<Shown>,
    state: Res<Workbench>,
    script: Option<Res<Script>>,
    mouse: Res<ButtonInput<MouseButton>>,
) {
    let ours = focus.get().is_some_and(|entity| fields.contains(entity));
    let hidden = !shown.displayed(WindowId::Scripts)
        || state.tab != Tab::Editor
        || frames.iter().any(crate::windows::Frame::minimized);
    // The source editor routes ordered pointer events itself, including a
    // complete click between frames. Bevy may already report Hovered here.
    let source = focus.get().is_some_and(|entity| {
        fields
            .get(entity)
            .is_ok_and(|(field, _)| matches!(field, view::Field::Source))
    });
    let outside = !source
        && mouse.just_pressed(MouseButton::Left)
        && !fields
            .iter()
            .any(|(_, interaction)| *interaction == Interaction::Pressed);
    let usable = focus
        .get()
        .and_then(|entity| fields.get(entity).ok())
        .is_none_or(|(field, _)| keeps_keyboard(field, script.as_deref(), state.busy()));
    if ours && (hidden || outside || !usable) {
        focus.clear();
    }
    typing.editing_script = focus.get().is_some_and(|entity| fields.contains(entity));
    if typing.editing_script {
        typing.composing = false;
        typing.counting = false;
    }
}

/// Route explicit user actions; loading, saving and opening Help never run code.
#[allow(
    clippy::needless_pass_by_value,
    clippy::too_many_arguments,
    clippy::too_many_lines
)]
fn controls(
    mut commands: Commands,
    buttons: crate::clicks::Clicks<view::Action>,
    picks: crate::clicks::Clicks<view::PickLine>,
    mut state: ResMut<Workbench>,
    (status, mut control): (Res<RunStatus>, ResMut<RunControl>),
    script: Option<Res<Script>>,
    settings: Res<crate::ViewerSettings>,
    (online, book_hand): (
        Res<crate::online::OnlineState>,
        Res<crate::spellbook::BookHand>,
    ),
    mut focus: ResMut<InputFocus>,
    (mut bindings, mut carry, profile): (
        ResMut<crate::hud::hotbar::Bindings>,
        ResMut<crate::hud::hotbar::carry::Carry>,
        Res<crate::profile_files::Profile>,
    ),
) {
    // The editor is read-only while a run lasts, so for a run started from
    // it the check describes the source the Execution view shows.
    for view::PickLine(line) in picks.iter() {
        if status.phase() != Phase::Paused {
            continue;
        }
        if !state.describes(&status) {
            state.message = FOREIGN_RUN.into();
            continue;
        }
        let statements = state.document.check().statements.clone();
        match statements.and_then(|statements| breakpoints::statement_at(*line, &statements)) {
            Some(target) => {
                state.run_target = Some(target);
                state.message = format!("Run to cursor goes to line {target}.");
            }
            None => state.message = "No statement on or below that line.".into(),
        }
    }
    for action in buttons.iter() {
        use view::Action;
        match action {
            // During a run the editor shows the run's source read-only;
            // while paused its caret and dots work.
            Action::Tab(tab) => state.tab = *tab,
            Action::ToggleLibrary => state.library_collapsed = !state.library_collapsed,
            Action::Help(page) => {
                state.help_page = *page;
                state.tab = Tab::Help;
            }
            Action::Pause if script.is_some() => control.request(Request::Pause),
            Action::Resume if status.phase() == Phase::Paused => control.request(Request::Resume),
            Action::Step if status.phase() == Phase::Paused => control.request(Request::Step),
            Action::StepInto if status.phase() == Phase::Paused => {
                control.request(Request::StepInto);
            }
            Action::StepOut if status.phase() == Phase::Paused => {
                control.request(Request::StepOut);
            }
            // The editor is read-only while a run lasts, so for a run started
            // from it the caret and check still describe the run's snapshot.
            Action::RunToCursor if status.phase() == Phase::Paused && !state.describes(&status) => {
                state.message = FOREIGN_RUN.into();
            }
            Action::RunToCursor if status.phase() == Phase::Paused => {
                let statements = state.document.check().statements.clone();
                match state
                    .run_target
                    .or(state.caret_line)
                    .zip(statements)
                    .and_then(|(line, statements)| breakpoints::statement_at(line, &statements))
                {
                    Some(line) => {
                        // The run holds the line from here; the pick is used.
                        state.run_target = None;
                        state.message.clear();
                        control.request(Request::RunTo(line));
                    }
                    None => {
                        state.message =
                            "Click a source line above to choose where Run to cursor stops.".into();
                    }
                }
            }
            Action::Stop if script.is_some() => control.request(Request::Stop),
            Action::Hotbutton if script.is_none() && !state.busy() => {
                if profile.key_ref().is_none() {
                    state.message = "Enter a character before making a script hotbutton.".into();
                } else if crate::hud::hotbar::carry::cursor_busy(online.world(), &book_hand) {
                    state.message = "Clear your cursor before making a script hotbutton.".into();
                } else {
                    match state.hotbutton(&mut bindings) {
                        Ok(binding) => {
                            carry.put(binding);
                            focus.clear();
                            state.message = "Click a hotbar slot to place this saved script. Press to start, pause or resume; right-click to stop.".into();
                        }
                        Err(error) => state.message = error,
                    }
                }
            }
            Action::Cancel => {
                state.confirm = None;
                state.message.clear();
            }
            _ if script.is_some() || state.busy() => (),
            Action::Discard => {
                if let Some(action) = state.confirm.take() {
                    state.replace_now(action);
                }
            }
            Action::New => state.replace(Replace::New),
            Action::Open => match state.library.path(&state.path) {
                Ok(path) => state.replace(Replace::Open(path)),
                Err(error) => state.message = error,
            },
            Action::Reload => {
                if let Some(path) = state.document.path.clone() {
                    state.replace(Replace::Open(path));
                } else {
                    state.message = "This document has not been loaded or saved yet.".into();
                }
            }
            Action::Save => state.save(),
            Action::SetLength(length) => {
                state.run_length = *length;
                state.message = match state.run_length {
                    crate::script::RunLength::Default => {
                        "Runs keep the default bounds: 15 minutes, 5,000 statements, 500 actions and loops of 100.".into()
                    }
                    crate::script::RunLength::Unlimited => {
                        "Runs go until they end or you press Stop. Paces, waits and the server's rules still apply.".into()
                    }
                    length @ crate::script::RunLength::Minutes(_) => format!(
                        "Runs may go {} with no count of statements, actions or loops. Paces and waits still apply.",
                        length.span()
                    ),
                };
            }
            Action::Run | Action::RunToCursor => match state.document.program() {
                Ok(program) if program.statement_count() == 0 => {
                    state.message = "Add a statement before running.".into();
                }
                Ok(program) => {
                    // Dots on lines without a statement are kept but not used.
                    let statements = program.statement_lines();
                    let dots = state
                        .document
                        .breakpoints
                        .intersection(&statements)
                        .copied()
                        .collect();
                    let run_to = if matches!(action, Action::RunToCursor) {
                        let Some(line) = state
                            .caret_line
                            .and_then(|line| breakpoints::statement_at(line, &statements))
                        else {
                            state.message = "Place the caret on or above a statement.".into();
                            continue;
                        };
                        Some(line)
                    } else {
                        None
                    };
                    state.run_target = None;
                    let script = Script::for_viewer(program, &settings.0, online.enabled)
                        .run_length(state.run_length)
                        .with_breakpoints(dots, run_to);
                    commands.insert_resource(script.status().clone());
                    commands.insert_resource(RunControl::default());
                    commands.insert_resource(script);
                    focus.clear();
                    state.tab = Tab::Execution;
                    state.message = "Running the current buffer; the file is unchanged.".into();
                }
                Err(error) => state.message = error.to_string(),
            },
            Action::Pause
            | Action::Resume
            | Action::Step
            | Action::StepInto
            | Action::StepOut
            | Action::Stop
            | Action::Hotbutton
            | Action::Length => (),
        }
    }
}

/// Install only this document's result, preserving the buffer on every failure.
fn poll(mut state: ResMut<Workbench>) {
    let generation = state.generation;
    let Some(result) = state.job.poll(Some(generation)) else {
        return;
    };
    match result {
        FileResult::Open(Ok((path, text))) => {
            state.path = state.library.relative(&path);
            let reloaded = state.document.path.as_ref() == Some(&path);
            let previous = std::mem::replace(&mut state.document, Document::loaded(path, text));
            // Reload keeps the dots on their lines; another file starts clean.
            if reloaded {
                state.document.breakpoints = breakpoints::follow(
                    &previous.breakpoints,
                    &previous.text,
                    &state.document.text,
                );
            }
            state.revision = state.revision.wrapping_add(1);
            state.message = "Loaded. Run starts the scenario.".into();
        }
        FileResult::Save(Ok((path, text))) => {
            state.document.saved(path, text);
            state.library.invalidate();
            state.message = "Saved.".into();
        }
        FileResult::Open(Err(error)) | FileResult::Save(Err(error)) => state.message = error,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::script::Step;
    use bevy::input_focus::FocusCause;

    #[test]
    fn workbench_startup_opens_only_when_the_editor_is_explicitly_requested() {
        use crate::script::{InputMode, Program};
        for editor in [false, true] {
            for mode in [InputMode::Attended, InputMode::Background] {
                for controlled in [false, true] {
                    for scripted in [false, true] {
                        let mut app = crate::testing::app();
                        app.world_mut().resource_mut::<crate::ViewerSettings>().0 =
                            crate::ViewerConfig {
                                script_editor: editor,
                                script_input_mode: mode,
                                script_control: controlled.then(|| PathBuf::from("new-control")),
                                script: scripted.then(|| {
                                    Program::parse("wait(1)\n", std::path::Path::new(".")).unwrap()
                                }),
                                script_path: scripted.then(|| PathBuf::from("scenario.eqscript")),
                                ..default()
                            };
                        // Production construction, without running native graphics or input.
                        seed(&mut app);
                        assert_eq!(
                            app.world().resource::<Shown>().displayed(WindowId::Scripts),
                            editor,
                            "editor={editor}, mode={mode:?}, control={controlled}, script={scripted}"
                        );
                        if scripted {
                            assert_eq!(
                                app.world().resource::<Workbench>().document.text,
                                "wait(1)\n"
                            );
                            assert_eq!(app.world().resource::<Workbench>().tab, Tab::Execution);
                        }
                    }
                }
            }
        }
    }

    #[test]
    fn run_controls_are_icons_named_by_tooltip_above_both_script_areas() {
        let mut app = crate::testing::app();
        app.init_resource::<Workbench>()
            .init_resource::<InputFocus>()
            .init_resource::<Assets<Font>>()
            .init_resource::<Assets<Image>>()
            .init_resource::<RunStatus>()
            .init_resource::<RunControl>()
            .init_resource::<crate::escape::Escape>()
            .add_systems(Startup, view::spawn)
            .add_systems(Update, view::refresh);
        app.world_mut()
            .resource_mut::<Shown>()
            .open(WindowId::Scripts);
        app.update();
        let mut buttons = app.world_mut().query::<(
            &view::Action,
            &crate::tooltip::Tooltip,
            &BackgroundColor,
            &Children,
        )>();
        let mut seen = Vec::new();
        let mut lengths = 0;
        for (action, tooltip, color, children) in buttons.iter(app.world()) {
            // The run length selector is text: it names the length.
            if matches!(action, view::Action::Length) {
                lengths += 1;
                continue;
            }
            let usable = matches!(action, view::Action::Run | view::Action::RunToCursor);
            assert_eq!(
                color.0,
                crate::theme::button(usable, false, Interaction::None),
                "{}",
                tooltip.0
            );
            assert!(
                children
                    .iter()
                    .all(|child| app.world().get::<ImageNode>(child).is_some()),
                "{} is drawn as an icon",
                tooltip.0
            );
            // Its icon is bright only while it can be pressed.
            let icon = app
                .world()
                .get::<view::IconOf>(children[0])
                .copied()
                .unwrap();
            let shown = app.world().get::<ImageNode>(children[0]).unwrap().color;
            assert_eq!(shown, icon.tint(usable), "{}", tooltip.0);
            seen.push(tooltip.0.clone());
        }
        seen.sort();
        assert_eq!(lengths, 2, "a run length selector beside each set");
        // One set over the editor's script and one over the run's source.
        assert_eq!(
            seen,
            [
                "Pause",
                "Pause",
                "Resume",
                "Resume",
                "Run",
                "Run",
                "Run to cursor",
                "Run to cursor",
                "Step into",
                "Step into",
                "Step out",
                "Step out",
                "Step over",
                "Step over",
                "Stop",
                "Stop",
            ]
        );
    }

    #[test]
    fn a_paused_run_takes_its_run_to_cursor_line_from_a_click_on_the_execution_source() {
        let source = "wait(1)\n\nwait(1)\nwait(1)\n";
        let mut app = crate::testing::app();
        app.init_resource::<Workbench>()
            .init_resource::<InputFocus>()
            .init_resource::<Assets<Font>>()
            .init_resource::<Assets<Image>>()
            .insert_resource(RunStatus::paused_at(source, 1))
            .init_resource::<RunControl>()
            .init_resource::<crate::escape::Escape>()
            .add_systems(Startup, view::spawn)
            .add_systems(
                Update,
                (crate::skinned::close, controls, view::refresh, view::scroll).chain(),
            );
        app.world_mut().resource_mut::<Workbench>().document.text = source.into();
        app.world_mut().resource_mut::<Workbench>().tab = Tab::Execution;
        app.world_mut()
            .resource_mut::<Shown>()
            .open(WindowId::Scripts);
        app.update();
        app.update();
        let row = |app: &mut App, line: usize| {
            app.world_mut()
                .query::<(Entity, &view::PickLine)>()
                .iter(app.world())
                .find_map(|(entity, pick)| (pick.0 == line).then_some(entity))
                .unwrap()
        };
        // The next line's marker is drawn, not a glyph the font lacks.
        let first = row(&mut app, 1);
        let marked = app
            .world()
            .get::<Children>(first)
            .unwrap()
            .iter()
            .filter_map(|child| app.world().get::<icons::Marker>(child).copied())
            .collect::<Vec<_>>();
        assert_eq!(marked, [icons::Marker::Next]);
        // The blank line 2 picks the statement after it.
        let blank = row(&mut app, 2);
        crate::clicks::testing::click(&mut app, blank);
        let state = app.world().resource::<Workbench>();
        assert_eq!(state.run_target, Some(3));
        assert_eq!(state.message, "Run to cursor goes to line 3.");
        app.update();
        let picked = row(&mut app, 3);
        assert_eq!(
            app.world().get::<BackgroundColor>(picked).unwrap().0,
            crate::theme::READY
        );
        let run_to = app
            .world_mut()
            .query::<(Entity, &view::Action)>()
            .iter(app.world())
            .find_map(|(entity, action)| {
                matches!(action, view::Action::RunToCursor).then_some(entity)
            })
            .unwrap();
        crate::clicks::testing::click(&mut app, run_to);
        assert_eq!(
            app.world().resource::<RunControl>().pending(),
            Some(Request::RunTo(3))
        );
        // The run holds the line now, so the shading and the note go.
        app.update();
        let state = app.world().resource::<Workbench>();
        assert_eq!(state.run_target, None);
        assert_eq!(state.message, "");
        let picked = row(&mut app, 3);
        assert_ne!(
            app.world().get::<BackgroundColor>(picked).unwrap().0,
            crate::theme::READY
        );
    }

    #[test]
    fn a_run_started_elsewhere_takes_no_line_from_the_editor() {
        let source = "wait(1)\n\nwait(1)\nwait(1)\n";
        let mut app = crate::testing::app();
        app.init_resource::<Workbench>()
            .init_resource::<InputFocus>()
            .init_resource::<Assets<Font>>()
            .init_resource::<Assets<Image>>()
            .insert_resource(RunStatus::paused_at(source, 1))
            .init_resource::<RunControl>()
            .init_resource::<crate::escape::Escape>()
            .add_systems(Startup, view::spawn)
            .add_systems(
                Update,
                (crate::skinned::close, controls, view::refresh, view::scroll).chain(),
            );
        // The document holds other text than the run's.
        app.world_mut().resource_mut::<Workbench>().document.text = "wait(2)\nwait(2)\n".into();
        app.world_mut().resource_mut::<Workbench>().caret_line = Some(2);
        app.world_mut().resource_mut::<Workbench>().tab = Tab::Execution;
        app.world_mut()
            .resource_mut::<Shown>()
            .open(WindowId::Scripts);
        app.update();
        app.update();
        let blank = app
            .world_mut()
            .query::<(Entity, &view::PickLine)>()
            .iter(app.world())
            .find_map(|(entity, pick)| (pick.0 == 2).then_some(entity))
            .unwrap();
        crate::clicks::testing::click(&mut app, blank);
        let state = app.world().resource::<Workbench>();
        assert_eq!(state.run_target, None);
        assert_eq!(state.message, FOREIGN_RUN);
        app.world_mut().resource_mut::<Workbench>().message.clear();
        let run_to = app
            .world_mut()
            .query::<(Entity, &view::Action)>()
            .iter(app.world())
            .find_map(|(entity, action)| {
                matches!(action, view::Action::RunToCursor).then_some(entity)
            })
            .unwrap();
        crate::clicks::testing::click(&mut app, run_to);
        assert_eq!(app.world().resource::<RunControl>().pending(), None);
        assert_eq!(app.world().resource::<Workbench>().message, FOREIGN_RUN);
    }

    #[test]
    fn dots_changed_while_paused_redraw_the_execution_source() {
        let source = "wait(1)\nwait(1)\n";
        let mut app = crate::testing::app();
        app.init_resource::<Workbench>()
            .init_resource::<InputFocus>()
            .init_resource::<Assets<Font>>()
            .init_resource::<Assets<Image>>()
            .insert_resource(RunStatus::paused_at(source, 1))
            .init_resource::<RunControl>()
            .init_resource::<crate::escape::Escape>()
            .add_systems(Startup, view::spawn)
            .add_systems(
                Update,
                (crate::skinned::close, controls, view::refresh, view::scroll).chain(),
            );
        app.world_mut().resource_mut::<Workbench>().document.text = source.into();
        app.world_mut().resource_mut::<Workbench>().tab = Tab::Execution;
        app.world_mut()
            .resource_mut::<Shown>()
            .open(WindowId::Scripts);
        app.update();
        app.update();
        let markers = |app: &mut App, line: usize| {
            let row = app
                .world_mut()
                .query::<(Entity, &view::PickLine)>()
                .iter(app.world())
                .find_map(|(entity, pick)| (pick.0 == line).then_some(entity))
                .unwrap();
            app.world()
                .get::<Children>(row)
                .map(|children| {
                    children
                        .iter()
                        .filter_map(|child| app.world().get::<icons::Marker>(child).copied())
                        .collect::<Vec<_>>()
                })
                .unwrap_or_default()
        };
        assert_eq!(markers(&mut app, 2), []);
        // Same line, same phase: only the dots differ.
        app.world_mut()
            .insert_resource(RunStatus::paused_at(source, 1).with_breakpoints(&[2]));
        app.update();
        assert_eq!(markers(&mut app, 2), [icons::Marker::Dot]);
    }

    #[test]
    fn a_run_shows_the_editor_and_the_wheel_scrolls_the_execution_source() {
        let source = "wait(1)\n".repeat(60);
        let mut app = crate::testing::app();
        app.init_resource::<Workbench>()
            .init_resource::<InputFocus>()
            .init_resource::<Assets<Font>>()
            .init_resource::<Assets<Image>>()
            .insert_resource(RunStatus::paused_at(&source, 30))
            .init_resource::<RunControl>()
            .init_resource::<crate::escape::Escape>()
            .init_resource::<crate::windows::pointer::Wheel>()
            .add_systems(Startup, view::spawn)
            .add_systems(
                Update,
                (crate::skinned::close, controls, view::refresh, view::scroll).chain(),
            );
        app.world_mut().resource_mut::<Workbench>().document.text = source.clone();
        app.world_mut().resource_mut::<Workbench>().tab = Tab::Execution;
        app.world_mut()
            .resource_mut::<Shown>()
            .open(WindowId::Scripts);
        app.update();
        app.update();
        let shown = |app: &mut App| {
            app.world_mut()
                .query::<&view::PickLine>()
                .iter(app.world())
                .map(|pick| pick.0)
                .min()
                .unwrap()
        };
        let following = shown(&mut app);
        assert!(following > 1 && following <= 30, "{following}");
        // A wheel turned up over the source shows earlier lines.
        let surface = app
            .world_mut()
            .query_filtered::<Entity, With<view::SourceLines>>()
            .single(app.world())
            .unwrap();
        *app.world_mut()
            .resource_mut::<crate::windows::pointer::Wheel>() = crate::windows::pointer::Wheel {
            pixels: 54.0,
            lines: 3.0,
            surface: Some(surface),
        };
        app.update();
        *app.world_mut()
            .resource_mut::<crate::windows::pointer::Wheel>() =
            crate::windows::pointer::Wheel::default();
        app.update();
        assert_eq!(shown(&mut app), following - 3);
        // The next step follows the run again.
        app.world_mut()
            .insert_resource(RunStatus::paused_at(&source, 31));
        app.update();
        app.update();
        assert_eq!(shown(&mut app), following + 1);
        // The Editor tab opens during the run.
        let editor = app
            .world_mut()
            .query::<(Entity, &view::Action)>()
            .iter(app.world())
            .find_map(|(entity, action)| {
                matches!(action, view::Action::Tab(Tab::Editor)).then_some(entity)
            })
            .unwrap();
        app.insert_resource(Script::from_program(
            crate::script::Program::parse(&source, std::path::Path::new(".")).unwrap(),
        ));
        crate::clicks::testing::click(&mut app, editor);
        assert_eq!(app.world().resource::<Workbench>().tab, Tab::Editor);
    }

    #[test]
    fn views_build_and_run_uses_an_immutable_buffer_snapshot() {
        let mut app = crate::testing::app();
        app.init_resource::<Workbench>()
            .init_resource::<InputFocus>()
            .init_resource::<Assets<Font>>()
            .init_resource::<Assets<Image>>()
            .init_resource::<RunStatus>()
            .init_resource::<RunControl>()
            .init_resource::<crate::escape::Escape>()
            .add_systems(Startup, view::spawn)
            .add_systems(
                Update,
                (crate::skinned::close, controls, view::refresh, view::scroll).chain(),
            );
        app.world_mut()
            .resource_mut::<Shown>()
            .open(WindowId::Scripts);
        app.update();
        let files = app
            .world_mut()
            .query::<(Entity, &view::Action)>()
            .iter(app.world())
            .find_map(|(entity, action)| {
                matches!(action, view::Action::ToggleLibrary).then_some(entity)
            })
            .unwrap();
        crate::clicks::testing::click(&mut app, files);
        assert_eq!(
            app.world_mut()
                .query_filtered::<&Node, With<view::LibraryPane>>()
                .single(app.world())
                .unwrap()
                .display,
            Display::None
        );
        crate::clicks::testing::click(&mut app, files);
        assert_eq!(
            app.world_mut()
                .query_filtered::<&Node, With<view::LibraryPane>>()
                .single(app.world())
                .unwrap()
                .display,
            Display::Flex
        );
        let run = app
            .world_mut()
            .query::<(Entity, &view::Action)>()
            .iter(app.world())
            .find_map(|(entity, action)| matches!(action, view::Action::Run).then_some(entity))
            .unwrap();
        let source = app.world().resource::<Workbench>().document.text.clone();
        crate::clicks::testing::click(&mut app, run);
        assert_eq!(app.world().resource::<Script>().status().source(), source);
        app.world_mut().resource_mut::<Workbench>().document.text = "wait(10)\n".into();
        assert_eq!(app.world().resource::<Script>().status().source(), source);
        app.world_mut().resource_mut::<Workbench>().tab = Tab::Help;
        app.update();
        assert!(app.world().contains_resource::<Script>());
        let close = app
            .world_mut()
            .query_filtered::<Entity, With<crate::skinned::Closes>>()
            .single(app.world())
            .unwrap();
        assert!(app.world().get::<crate::windows::Minimize>(close).is_none());
        crate::clicks::testing::click(&mut app, close);
        assert!(!app.world().resource::<Shown>().displayed(WindowId::Scripts));
        assert_eq!(app.world().resource::<Script>().status().source(), source);
        assert_eq!(
            app.world().resource::<Workbench>().document.text,
            "wait(10)\n"
        );
        app.world_mut()
            .resource_mut::<Shown>()
            .open(WindowId::Scripts);
        app.update();
        let root = app
            .world_mut()
            .query_filtered::<&Node, With<view::Root>>()
            .single(app.world())
            .unwrap();
        assert_eq!(root.display, Display::Flex);
    }

    #[test]
    fn replacing_a_dirty_document_requires_an_explicit_discard() {
        let mut state = Workbench::default();
        state.document.text.push_str("wait(50)\n");
        let text = state.document.text.clone();
        state.replace(Replace::New);
        assert!(state.confirm.is_some());
        assert_eq!(state.document.text, text);
        state.confirm = None; // Cancel is lossless.
        assert_eq!(state.document.text, text);
        state.replace_now(Replace::New);
        assert_eq!(state.document.text, "");
    }

    #[test]
    fn failed_or_stale_file_loads_do_not_replace_the_document() {
        let mut app = App::new();
        app.init_resource::<Workbench>().add_systems(Update, poll);
        let text = app.world().resource::<Workbench>().document.text.clone();
        app.world_mut()
            .resource_mut::<Workbench>()
            .job
            .start(0, || FileResult::Open(Err("missing".into())));
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(5);
        while app.world().resource::<Workbench>().busy() {
            app.update();
            assert!(std::time::Instant::now() < deadline);
            std::thread::yield_now();
        }
        let state = app.world().resource::<Workbench>();
        assert_eq!(state.document.text, text);
        assert_eq!(state.message, "missing");
        let mut state = app.world_mut().resource_mut::<Workbench>();
        state.job.start(0, || {
            FileResult::Open(Ok(("old.eqscript".into(), "wait(1)".into())))
        });
        state.generation = 1;
        app.update();
        assert_eq!(app.world().resource::<Workbench>().document.text, text);
    }

    #[test]
    fn an_editor_has_exclusive_keyboard_focus_and_hiding_releases_it() {
        let mut app = crate::testing::app();
        app.init_resource::<Workbench>()
            .init_resource::<InputFocus>()
            .add_systems(Update, claim_keyboard);
        let field = app
            .world_mut()
            .spawn((view::Field::Source, Interaction::None))
            .id();
        app.world_mut()
            .resource_mut::<Shown>()
            .open(WindowId::Scripts);
        app.world_mut()
            .resource_mut::<InputFocus>()
            .set(field, FocusCause::Pressed);
        app.update();
        assert!(app.world().resource::<crate::keys::Typing>().editing_script);
        *app.world_mut().get_mut::<Interaction>(field).unwrap() = Interaction::Hovered;
        {
            let mut mouse = app.world_mut().resource_mut::<ButtonInput<MouseButton>>();
            mouse.press(MouseButton::Left);
            mouse.release(MouseButton::Left);
        }
        app.update();
        assert!(app.world().resource::<crate::keys::Typing>().editing_script);
        app.world_mut()
            .resource_mut::<Shown>()
            .close(WindowId::Scripts);
        app.update();
        assert!(!app.world().resource::<crate::keys::Typing>().editing_script);
        assert!(app.world().resource::<InputFocus>().get().is_none());
    }

    #[test]
    fn a_paused_runs_source_keeps_the_keyboard_from_the_game() {
        let mut app = crate::testing::app();
        app.init_resource::<Workbench>()
            .init_resource::<InputFocus>()
            .insert_resource(
                Script::new(vec![Step::Wait(std::time::Duration::from_secs(1))]).paused(),
            )
            .add_systems(Update, (release_running_editor, claim_keyboard).chain());
        app.world_mut()
            .resource_mut::<Shown>()
            .open(WindowId::Scripts);
        let source = app
            .world_mut()
            .spawn((view::Field::Source, Interaction::None))
            .id();
        let path = app
            .world_mut()
            .spawn((view::Field::Path, Interaction::None))
            .id();
        app.world_mut()
            .resource_mut::<InputFocus>()
            .set(source, FocusCause::Pressed);
        app.update();
        // The read-only source keeps the keys, so Backspace can't open the map.
        assert_eq!(app.world().resource::<InputFocus>().get(), Some(source));
        assert!(app.world().resource::<crate::keys::Typing>().editing_script);
        // The name field is not the run's, so it never takes them.
        app.world_mut()
            .resource_mut::<InputFocus>()
            .set(path, FocusCause::Pressed);
        app.update();
        assert!(app.world().resource::<InputFocus>().get().is_none());
        assert!(!app.world().resource::<crate::keys::Typing>().editing_script);
    }

    #[test]
    fn a_running_script_cannot_type_into_its_source() {
        let mut app = App::new();
        app.init_resource::<Workbench>()
            .init_resource::<InputFocus>()
            .insert_resource(Script::new(vec![Step::Wait(
                std::time::Duration::from_secs(1),
            )]))
            .add_systems(Update, release_running_editor);
        let field = app.world_mut().spawn(view::Field::Source).id();
        app.world_mut()
            .resource_mut::<InputFocus>()
            .set(field, FocusCause::Pressed);
        app.update();
        assert!(app.world().resource::<InputFocus>().get().is_none());
    }
}
