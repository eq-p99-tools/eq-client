//! Server dialogs and the read-only equipment reported for a player.
use crate::{
    clicks::Clicks,
    online::OnlineState,
    outbox::Outbox,
    theme::{self, Size},
    windows::{self, Shown, Stack, WindowId},
};
use bevy::prelude::*;
use eq_client_core::confirmations::AnswerCommand;
use eq_client_core::inspection::InspectCommand;
use eq_client_core::{
    Capability, ClientCommand, SpawnKind,
    inspection::PlayerInspection,
    popups::{PopupAction, PopupOffer},
    targets::TargetState,
    world::ClientWorld,
};
use std::time::Instant;

mod stml;

#[derive(Clone, Copy, Component)]
pub(super) struct DialogButton {
    admission: u64,
    serial: u64,
    action: PopupAction,
}

#[derive(Clone, Copy, Component)]
pub(super) struct InspectButton {
    admission: u64,
    target: TargetState,
}

#[derive(Component)]
pub(super) struct ScrollBody;

pub(super) fn respond(
    world: &ClientWorld,
    outbox: &Outbox,
    admission: u64,
    serial: u64,
    action: PopupAction,
    now: Instant,
) -> Result<(), &'static str> {
    let offer = world
        .popup(now)
        .ok_or("There is no current server dialog")?;
    if (offer.session_id, offer.serial) != (admission, serial) || !offer.popup.allows(action) {
        return Err("The server dialog or its button changed");
    }
    outbox
        .try_post(world, |stamp| {
            ClientCommand::Answer(stamp.on(AnswerCommand::Popup { serial, action }))
        })
        .map_err(crate::outbox::Refusal::text)
}

fn inspect_target(world: &ClientWorld) -> Option<(u64, TargetState)> {
    if !world.can(Capability::PlayerInspection) {
        return None;
    }
    let target = world.target_intent()?;
    let id = target.spawn_id?;
    if world.is_player(id)
        || world
            .spawn(id)
            .is_some_and(|spawn| spawn.state.kind == SpawnKind::Player)
    {
        Some((world.session_id()?, target))
    } else {
        None
    }
}

pub(super) fn inspect(
    world: &ClientWorld,
    outbox: &Outbox,
    admission: u64,
    spawn: u16,
    revision: u64,
) -> Result<(), &'static str> {
    let (current, target) = inspect_target(world).ok_or("Select a player to inspect")?;
    if (current, target.spawn_id, target.revision) != (admission, Some(spawn), revision) {
        return Err("The selected player changed");
    }
    outbox
        .try_post(world, |stamp| {
            ClientCommand::Inspect(stamp.on(InspectCommand::Player { target }))
        })
        .map_err(crate::outbox::Refusal::text)
}

#[allow(clippy::needless_pass_by_value)]
pub(super) fn buttons(
    online: Res<OnlineState>,
    outbox: ResMut<Outbox>,
    mut chat: ResMut<crate::chat::ChatState>,
    dialogs: Clicks<DialogButton>,
    escape: Res<crate::escape::Escape>,
    dialog_buttons: Query<&DialogButton>,
    inspect_buttons: Clicks<InspectButton>,
    real: crate::real_clock::RealClock,
) {
    let button = if *escape == crate::escape::Escape::Close(WindowId::ServerDialog) {
        dialog_buttons
            .iter()
            .find(|button| button.action == PopupAction::Dismiss)
    } else {
        dialogs.iter().next()
    };
    if let Some(button) = button {
        if let Err(reason) = respond(
            online.world(),
            &outbox,
            button.admission,
            button.serial,
            button.action,
            real.now(),
        ) {
            chat.refuse(reason);
        }
    } else if let Some(button) = inspect_buttons.iter().next()
        && let Some(id) = button.target.spawn_id
        && let Err(reason) = inspect(
            online.world(),
            &outbox,
            button.admission,
            id,
            button.target.revision,
        )
    {
        chat.refuse(reason);
    }
}

#[allow(clippy::needless_pass_by_value)]
pub(super) fn inspect_button(
    mut commands: Commands,
    online: Res<OnlineState>,
    panels: Query<Entity, With<crate::target::TargetPanel>>,
    buttons: Query<(Entity, &ChildOf, &InspectButton)>,
) {
    let wanted = inspect_target(online.world());
    for panel in &panels {
        let mut exists = false;
        for (entity, parent, button) in &buttons {
            if parent.parent() != panel {
                continue;
            }
            if wanted == Some((button.admission, button.target)) {
                exists = true;
            } else {
                commands.entity(entity).despawn();
            }
        }
        if let Some((admission, target)) = wanted
            && !exists
        {
            commands.entity(panel).with_children(|body| {
                theme::button_with(
                    body,
                    InspectButton { admission, target },
                    "Inspect player",
                    Size::Small,
                );
            });
        }
    }
}

type RenderedPopup = Option<((u64, u64), Entity)>;
type RenderedInspection = Option<(PlayerInspection, Entity)>;

/// The note this admission answers inspections with, and whether the
/// session was told it. The program answers others' inspections whatever
/// its `InspectOthers` option says, which gates only the player's own
/// right-click inspects (read R49-16 b), so the note is told whenever one is
/// known.
#[derive(Debug, Default)]
pub(super) struct NoteSync {
    admission: Option<u64>,
    note: Option<String>,
    told: bool,
}

impl NoteSync {
    /// Reads the note once for each admission.
    fn load(&mut self, admission: u64, note: impl FnOnce() -> Option<String>) {
        if self.admission != Some(admission) {
            self.admission = Some(admission);
            self.note = note();
            self.told = false;
        }
    }

    /// The note to tell the session now, if one is known and not yet told.
    fn due(&self) -> Option<String> {
        (!self.told).then(|| self.note.clone()).flatten()
    }

    const fn told(&mut self) {
        self.told = true;
    }
}

/// Reads the exact installed character's note. Missing or unreadable text
/// leaves automatic replies disabled, since `EQEmu` persists the reply text.
#[allow(clippy::needless_pass_by_value)]
pub(super) fn sync_note(
    online: Res<OnlineState>,
    outbox: ResMut<Outbox>,
    profile: Res<crate::profile_files::Profile>,
    settings: Option<Res<crate::ViewerSettings>>,
    mut sync: Local<NoteSync>,
) {
    let world = online.world();
    let (Some(admission), Some((character, server))) = (world.session_id(), profile.names()) else {
        return;
    };
    // The note goes wherever the session answers inspections: Titanium
    // offers both, and the Mac era answers but doesn't ask (6.621).
    if !world.in_world() || !world.can(Capability::InspectAnswer) {
        return;
    }
    sync.load(admission, || {
        settings
            .as_ref()
            .and_then(|settings| settings.0.official_settings())
            .and_then(|official| official.inspect_text(character, server))
    });
    if let Some(note) = sync.due()
        && outbox
            .try_post(world, |stamp| {
                ClientCommand::Inspect(stamp.on(InspectCommand::SetNote { note: Some(note) }))
            })
            .is_ok()
    {
        sync.told();
    }
}

#[allow(clippy::needless_pass_by_value)]
pub(super) fn present(
    mut commands: Commands,
    mut online: ResMut<OnlineState>,
    (mut shown, mut stack): (ResMut<Shown>, ResMut<Stack>),
    escape: Res<crate::escape::Escape>,
    mut art: crate::sheets::Art,
    (mut popup, mut inspection): (Local<RenderedPopup>, Local<RenderedInspection>),
    real: crate::real_clock::RealClock,
) {
    let offer = online.world().popup(real.now());
    let key = offer.map(|offer| (offer.session_id, offer.serial));
    if key != popup.as_ref().map(|(key, _)| *key) {
        if let Some((_, entity)) = popup.take() {
            commands.entity(entity).despawn();
        }
        let id = WindowId::ServerDialog;
        if let (Some(key), Some(offer)) = (key, offer) {
            shown.open(id);
            *popup = Some((key, dialog(&mut commands, offer)));
        } else {
            shown.close(id);
        }
    }
    let id = WindowId::PlayerInspection;
    if (!shown.is_open(id) || *escape == crate::escape::Escape::Close(id))
        && inspection
            .as_ref()
            .is_some_and(|(previous, _)| online.world().player_inspection() == Some(previous))
    {
        online.close_player_inspection();
    }
    let report = online.world().player_inspection();
    if report != inspection.as_ref().map(|(report, _)| report) {
        if let Some((_, entity)) = inspection.take() {
            commands.entity(entity).despawn();
        }
        if let Some(report) = report {
            shown.open(id);
            stack.raise(id);
            let panel = equipment(&mut commands, &mut art, report);
            *inspection = Some((report.clone(), panel));
        } else {
            shown.close(id);
        }
    }
}

fn frame(commands: &mut Commands, id: WindowId, width: f32, height: f32) -> Entity {
    windows::frame(
        commands,
        id,
        Node {
            width: px(width),
            max_width: percent(92),
            max_height: percent(75),
            height: px(height),
            flex_direction: FlexDirection::Column,
            row_gap: px(8),
            padding: UiRect::all(px(12)),
            ..default()
        },
    )
}

fn scroller() -> impl Bundle {
    (
        ScrollBody,
        windows::pointer::TakesWheel,
        ScrollPosition::default(),
        Node {
            overflow: Overflow::scroll_y(),
            flex_grow: 1.0,
            min_width: px(0),
            min_height: px(0),
            flex_direction: FlexDirection::Column,
            row_gap: px(4),
            padding: UiRect::all(px(6)),
            ..default()
        },
        BackgroundColor(theme::WELL),
    )
}

fn dialog(commands: &mut Commands, offer: &PopupOffer) -> Entity {
    let panel = windows::resizable_frame(
        commands,
        WindowId::ServerDialog,
        Node {
            // Client usability minima, not native decoration measurements.
            min_width: px(240),
            min_height: px(180),
            flex_direction: FlexDirection::Column,
            row_gap: px(8),
            padding: UiRect::all(px(12)),
            overflow: Overflow::clip(),
            ..default()
        },
        Vec2::new(460.0, 320.0),
        u64::from_be_bytes(*b"dialog01"),
    );
    let popup = &offer.popup;
    commands.entity(panel).with_children(|body| {
        let title = if popup.title.trim().is_empty() {
            "Server dialog"
        } else {
            &popup.title
        };
        windows::title_bar_with_label(body, panel, WindowId::ServerDialog, title);
        body.spawn(scroller())
            .insert((windows::KeepsPress, bevy::ui::FocusPolicy::Block))
            .with_children(|body| stml::Document::parse(&popup.text).spawn(body));
        body.spawn(Node {
            column_gap: px(8),
            justify_content: JustifyContent::End,
            flex_shrink: 0.0,
            ..default()
        })
        .with_children(|buttons| {
            let add = |buttons: &mut ChildSpawnerCommands, action, label| {
                theme::button_with(
                    buttons,
                    DialogButton {
                        admission: offer.session_id,
                        serial: offer.serial,
                        action,
                    },
                    label,
                    Size::Body,
                );
            };
            if popup.asks_question() {
                add(buttons, PopupAction::Positive, "Yes");
                add(buttons, PopupAction::Negative, "No");
            } else if popup.allows(PopupAction::Positive) {
                add(buttons, PopupAction::Positive, "OK");
            }
            add(buttons, PopupAction::Dismiss, "Close");
        });
        windows::resize_border(body, panel);
    });
    panel
}

const SLOT_NAMES: [&str; 22] = [
    "Charm",
    "Left ear",
    "Head",
    "Face",
    "Right ear",
    "Neck",
    "Shoulders",
    "Arms",
    "Back",
    "Left wrist",
    "Right wrist",
    "Range",
    "Hands",
    "Primary",
    "Secondary",
    "Left finger",
    "Right finger",
    "Chest",
    "Legs",
    "Feet",
    "Waist",
    "Ammo",
];

fn equipment(
    commands: &mut Commands,
    art: &mut crate::sheets::Art,
    view: &PlayerInspection,
) -> Entity {
    let panel = frame(commands, WindowId::PlayerInspection, 390.0, 490.0);
    commands.entity(panel).with_children(|body| {
        body.spawn(theme::text(&view.name, Size::Heading, theme::INK_WARM));
        body.spawn(scroller()).with_children(|list| {
            if !view.report.text.is_empty() {
                list.spawn(theme::text(
                    &view.report.text,
                    Size::Body,
                    theme::INK_BRIGHT,
                ));
            }
            let mut any = false;
            for (label, slot) in SLOT_NAMES.into_iter().zip(&view.report.equipment) {
                if slot.name.is_empty() && slot.icon.is_none() {
                    continue;
                }
                any = true;
                list.spawn(Node {
                    align_items: AlignItems::Center,
                    column_gap: px(7),
                    ..default()
                })
                .with_children(|row| {
                    if let Some(image) = slot.icon.and_then(|icon| art.item(icon)) {
                        row.spawn((
                            image,
                            Node {
                                width: px(24),
                                height: px(24),
                                flex_shrink: 0.0,
                                ..default()
                            },
                        ));
                    }
                    let name = if slot.name.is_empty() {
                        "Name unavailable"
                    } else {
                        &slot.name
                    };
                    row.spawn(theme::text(
                        format!("{label}  ·  {name}"),
                        Size::Body,
                        theme::INK,
                    ));
                });
            }
            if !any {
                list.spawn(theme::text(
                    "No equipment details received",
                    Size::Body,
                    theme::INK_DIM,
                ));
            }
        });
    });
    panel
}

#[allow(clippy::needless_pass_by_value)]
pub(super) fn scroll(
    wheel: Res<windows::pointer::Wheel>,
    mut bodies: Query<(&ComputedNode, &mut ScrollPosition), With<ScrollBody>>,
) {
    if let Some(entity) = wheel.surface
        && let Ok((node, mut position)) = bodies.get_mut(entity)
    {
        windows::scroll_by(&mut position, node, wheel.pixels);
    }
}

/// Registers the server's dialogs: their buttons in the frame's input, and
/// their presentation with the item windows raised before it and the popups
/// restacked after it.
pub(crate) struct DialogsPlugin;

impl Plugin for DialogsPlugin {
    fn build(&self, app: &mut App) {
        app.add_systems(Update, buttons.in_set(crate::Stage::Input))
            .add_systems(
                Update,
                (
                    crate::items::raise,
                    present,
                    crate::windows::restack_popups,
                    inspect_button,
                    scroll,
                )
                    .chain()
                    .in_set(crate::Stage::Present),
            );
    }
}

#[cfg(test)]
mod tests;
