//! The skin's sliders, drop-downs and lists, drawn with its own pieces and
//! tied to what the client keeps: the Options window's Far Clip Plane, Max
//! FPS, Mouselook Sensitivity and Sound Volume sliders, its key list with the filter above
//! it, and the quantity window's slider and number box. A control the client
//! keeps nothing for is drawn greyed out, as its buttons are.
use super::{Area, WindowId, at, border, picture, to_f32};
use crate::inventory::{InventoryState, SplitAction};
use crate::keys::{Chord, KeyGroup, KeyMap, Typing};
use crate::options::OptionsState;
use crate::theme::{self, Size};
use bevy::{prelude::*, ui::RelativeCursorPosition};
use eq_client_assets::sidl::{Combobox, Listbox, Slider};
use eq_client_core::options::{DisplayChoice, Level, UiFont};

/// The quality-of-life page's interface scale slider and the label that shows its
/// value, cut from the skin's own.
pub(super) const UI_SCALE_SLIDER: &str = "EQC_QoL_UiScaleSlider";
pub(super) const UI_SCALE_VALUE: &str = "EQC_QoL_UiScaleValueLabel";
pub(super) const RUN_SPEED_SLIDER: &str = "EQC_QoL_RunSpeedSlider";
pub(super) const RUN_SPEED_VALUE: &str = "EQC_QoL_RunSpeedValueLabel";

/// The Options window's sliders this client keeps settings for, with the
/// labels that show their values, by screen ID.
const LEVEL_SLIDERS: [(&str, &str, Level); 17] = [
    (
        "ODP_FadeDelaySlider",
        "ODP_FadeDelayValueLabel",
        Level::FadeDelay,
    ),
    (
        "ODP_FadeDurationSlider",
        "ODP_FadeDurationValueLabel",
        Level::FadeDuration,
    ),
    (
        "ODP_WindowAlphaSlider",
        "ODP_WindowAlphaValueLabel",
        Level::WindowAlpha,
    ),
    (
        "ODP_FadeToAlphaSlider",
        "ODP_FadeToAlphaValueLabel",
        Level::FadeToAlpha,
    ),
    (
        "ODP_ClipPlaneSlider",
        "ODP_ClipPlaneValueLabel",
        Level::ClipPlane,
    ),
    (
        "ODP_MaxFPSSlider",
        "ODP_MaxFPSSliderValueLabel",
        Level::MaxFps,
    ),
    (
        "OMP_MouseSensitivitySlider",
        "OMP_MouseSensitivityValueLabel",
        Level::MouseSensitivity,
    ),
    (
        "ODP_SpellParticlesOpacitySlider",
        "ODP_SpellParticlesOpacityValueLabel",
        Level::SpellParticleOpacity,
    ),
    (
        "ODP_EnvironmentParticlesOpacitySlider",
        "ODP_EnvironmentParticlesOpacityValueLabel",
        Level::EnvironmentParticleOpacity,
    ),
    (
        "ODP_ActorParticlesOpacitySlider",
        "ODP_ActorParticlesOpacityValueLabel",
        Level::ActorParticleOpacity,
    ),
    ("ODP_GammaSlider", "ODP_GammaValueLabel", Level::Gamma),
    (
        "ODP_LODBiasSlider",
        "ODP_LODBiasSliderValueLabel",
        Level::LodBias,
    ),
    (UI_SCALE_SLIDER, UI_SCALE_VALUE, Level::UiScale),
    (RUN_SPEED_SLIDER, RUN_SPEED_VALUE, Level::RunSpeed),
    (
        "OGP_SoundVolumeSlider",
        "OGP_SoundVolumeValueLabel",
        Level::SoundVolume,
    ),
    (
        "OGP_SoundRealismSlider",
        "OGP_SoundRealismValueLabel",
        Level::SoundRealism,
    ),
    (
        "OGP_MusicVolumeSlider",
        "OGP_MusicVolumeValueLabel",
        Level::MusicVolume,
    ),
];

/// The Keyboard page's list of key assignments, and the drop-down that
/// filters it.
const KEY_LIST: &str = "OKP_KeyboardAssignmentList";
const KEY_FILTER: &str = "OKP_KeyboardFilterCombobox";

/// The quantity window's slider, and the box that shows its number.
const QUANTITY_SLIDER: &str = "QTYW_Slider";
pub(super) const AMOUNT_BOX: &str = "QTYW_SliderInput";

/// How tall a list's heading and each of its rows are.
const ROW_HEIGHT: f32 = 15.0;

/// What a skin's slider sets.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Sets {
    /// One of the Options window's settings.
    Level(Level),
    /// How many the quantity window picks up.
    Quantity,
}

/// What a slider sets, if the client keeps something for it.
pub(super) fn slider_sets(id: Option<&str>, owner: WindowId) -> Option<Sets> {
    let id = id?;
    match owner {
        WindowId::Options => LEVEL_SLIDERS
            .iter()
            .find(|(slider, _, _)| *slider == id)
            .map(|(_, _, level)| Sets::Level(*level)),
        WindowId::AdvancedDisplay => match id {
            "ADOW_ActorClipPlaneSlider" => Some(Sets::Level(Level::ActorClipPlane)),
            "ADOW_ShadowClipPlaneSlider" => Some(Sets::Level(Level::ShadowClipPlane)),
            _ => None,
        },
        WindowId::Quantity => (id == QUANTITY_SLIDER).then_some(Sets::Quantity),
        _ => None,
    }
}

/// What a slider's value label shows: the setting, if the client keeps one
/// for the slider, or nothing.
pub(super) enum ValueLabel {
    Shows(Level),
    /// The mode of one kind of server filter, on the Filters page.
    Filter(eq_client_core::filters::FilterCategory),
    /// The Filters page's note on when a change reaches the server.
    FilterNote,
    Blank,
}

/// What a label shows, if it is one of the Options window's sliders' value
/// labels; a slider the client keeps nothing for shows no value, rather
/// than the skin's sample.
pub(super) fn value_label(name: &str, owner: WindowId) -> Option<ValueLabel> {
    if owner == WindowId::Options && name == super::filters::NOTE_ID {
        return Some(ValueLabel::FilterNote);
    }
    if owner != WindowId::Options || !name.ends_with("ValueLabel") {
        return None;
    }
    if let Some(category) = super::filters::filter_value(name) {
        return Some(ValueLabel::Filter(category));
    }
    Some(
        LEVEL_SLIDERS
            .iter()
            .find(|(_, label, _)| *label == name)
            .map(|(_, _, level)| *level)
            .map_or(ValueLabel::Blank, ValueLabel::Shows),
    )
}

/// A slider the client keeps something for: pressing or dragging along it
/// sets it.
#[derive(Component, Clone, Copy, Debug)]
pub(crate) struct SkinSlider {
    pub(crate) sets: Sets,
    /// The slider's width.
    width: f32,
    /// The thumb's width.
    thumb: f32,
    /// What a press chooses for a setting that rescales the layout
    /// ([`Level::rescales_layout`]), shown by the thumb and value label and
    /// set only once the press ends. A slider taken away mid-drag, with its
    /// window closed, takes its choice with it, and the setting stays.
    held: Option<u16>,
}

impl SkinSlider {
    /// A semantic channel target for scripts using the original option keys.
    pub(crate) const fn channel(level: Level) -> Self {
        Self {
            sets: Sets::Level(level),
            width: 1.0,
            thumb: 0.0,
            held: None,
        }
    }

    #[cfg(test)]
    pub(crate) const fn test_level(level: Level) -> Self {
        Self {
            sets: Sets::Level(level),
            width: 150.0,
            thumb: 15.0,
            held: None,
        }
    }

    /// The setting's place along the slider for the pointer at this point
    /// across it, from -0.5 at its left edge to 0.5 at its right: the
    /// thumb's middle follows the pointer.
    fn fraction(&self, across: f32) -> f32 {
        let travel = (self.width - self.thumb).max(1.0);
        ((across + 0.5) * self.width - self.thumb / 2.0) / travel
    }

    /// Where across the slider the pointer puts the setting at this place
    /// along it, for a script's press.
    pub(crate) fn across(&self, fraction: f32) -> f32 {
        let travel = (self.width - self.thumb).max(1.0);
        (fraction * travel + self.thumb / 2.0) / self.width.max(1.0) - 0.5
    }
}

/// A slider's thumb, which sits where its setting does along the track.
#[derive(Component, Clone, Copy, Debug)]
pub(crate) struct SliderThumb {
    sets: Sets,
    /// How far the thumb travels from the track's left.
    travel: f32,
}

/// A label that shows a slider's setting.
#[derive(Component, Clone, Copy, Debug)]
pub(crate) struct LevelValue(pub(crate) Level);

/// A slider: its track between its end caps, and its thumb where its
/// setting is.
pub(super) fn slider(
    window: &mut ChildSpawnerCommands,
    art: &mut crate::sheets::Art,
    slider: &Slider,
    inside: &Area,
    owner: WindowId,
) {
    let area = slider.area;
    let look = &slider.look;
    let sets = slider_sets(slider.id.as_deref(), owner);
    let size = |piece: Option<&eq_client_assets::sidl::Piece>| {
        piece.map_or((0.0, 0.0), |piece| {
            (to_f32(piece.width), to_f32(piece.height))
        })
    };
    let thumb_piece = if sets.is_some() {
        look.thumb.normal.as_ref()
    } else {
        look.thumb.disabled.as_ref().or(look.thumb.normal.as_ref())
    };
    let (thumb_width, thumb_height) = size(thumb_piece);
    let travel = (area.width - thumb_width).max(0.0);
    let mut node = window.spawn(at(
        inside.x + area.x,
        inside.y + area.y,
        area.width,
        area.height,
    ));
    if let Some(sets) = sets {
        node.insert((
            Button,
            SkinSlider {
                sets,
                width: area.width,
                thumb: thumb_width,
                held: None,
            },
            RelativeCursorPosition::default(),
        ));
        if let Sets::Level(level) = sets
            && let Some(capability) = level.needs()
        {
            node.insert(crate::outbox::Needs::Capability(capability));
        }
        if sets == Sets::Level(Level::RunSpeed) {
            node.insert(crate::tooltip::Tooltip(
                "Scale forward running from 1.00x to 1.40x. Use 1.00x for ordinary speed."
                    .to_owned(),
            ));
        }
        if sets == Sets::Level(Level::UiScale) {
            node.insert(crate::tooltip::Tooltip(
                "Draw this client's windows from 50 % to 200 % of the desktop's size. \
                 The new size takes effect when you let go. Right-click for 100 %, \
                 or type /uiscale 100."
                    .to_owned(),
            ));
        }
    } else {
        node.insert(super::missing());
    }
    node.with_children(|track| {
        let (left, left_height) = size(look.cap_left.as_ref());
        let (right, right_height) = size(look.cap_right.as_ref());
        let (_, height) = size(look.background.as_ref());
        let middle = |height: f32| (area.height - height) / 2.0;
        if let Some(piece) = &look.cap_left {
            picture(
                track,
                art,
                piece,
                at(0.0, middle(left_height), left, left_height),
            );
        }
        if let Some(piece) = &look.background {
            let width = (area.width - left - right).max(0.0);
            picture(track, art, piece, at(left, middle(height), width, height));
        }
        if let Some(piece) = &look.cap_right {
            picture(
                track,
                art,
                piece,
                at(
                    area.width - right,
                    middle(right_height),
                    right,
                    right_height,
                ),
            );
        }
        if let Some(image) = thumb_piece.and_then(|piece| art.cut(piece)) {
            let mut thumb = track.spawn((
                image,
                at(0.0, middle(thumb_height), thumb_width, thumb_height),
            ));
            if let Some(sets) = sets {
                thumb.insert(SliderThumb { sets, travel });
            }
        }
    });
}

type SliderInputs<'w, 's> = Query<
    'w,
    's,
    (
        &'static Interaction,
        &'static mut SkinSlider,
        &'static RelativeCursorPosition,
        Has<super::color_picker::ScriptChannel>,
        Has<crate::tooltip::ScriptPressed>,
    ),
>;

/// Sets a slider's setting from where the pointer presses or drags it.
///
/// A setting that rescales the layout ([`Level::rescales_layout`]) is held
/// on the slider while the press lasts and set once as it ends, by the
/// mouse's release or a script's one-frame press. Set each frame, the new
/// scale would move the window and the slider under a pointer that holds
/// still, the pointer would then read near one end, and the scale would
/// swing between its ends frame after frame. A right-click on such a
/// slider returns the setting to its default.
#[allow(clippy::needless_pass_by_value)] // Bevy system parameters are value wrappers.
pub(crate) fn slide(
    mut sliders: SliderInputs,
    online: Res<crate::online::OnlineState>,
    mouse: Option<Res<ButtonInput<MouseButton>>>,
    mut state: ResMut<OptionsState>,
    mut inventory: ResMut<InventoryState>,
) {
    let down = |button| mouse.as_ref().is_some_and(|mouse| mouse.pressed(button));
    let left = down(MouseButton::Left);
    // A right-click, the player's or a script's (which also marks the
    // control pressed), and not part of a left drag.
    let right_click = !left
        && mouse
            .as_ref()
            .is_some_and(|mouse| mouse.just_pressed(MouseButton::Right));
    let right_held = !left && down(MouseButton::Right);
    for (interaction, mut slider, cursor, picker, scripted) in &mut sliders {
        if picker && !scripted {
            continue;
        }

        let pressed = (*interaction == Interaction::Pressed)
            .then_some(cursor.normalized)
            .flatten()
            .map(|at| slider.fraction(at.x));
        let level = match slider.sets {
            Sets::Level(level)
                if level.needs().is_none_or(|capability| {
                    crate::outbox::offered(online.world(), capability)
                }) =>
            {
                level
            }
            Sets::Level(_) => continue,
            Sets::Quantity => {
                if let Some(along) = pressed {
                    inventory.slide_amount(along);
                }
                continue;
            }
        };
        let value = if level.rescales_layout() {
            if right_click && *interaction != Interaction::None {
                if slider.held.is_some() {
                    slider.held = None;
                }
                Some(eq_client_core::options::Options::default().level(level))
            } else if *interaction == Interaction::Pressed && !right_held {
                if let Some(along) = pressed {
                    let value = level.at(along);
                    if slider.held != Some(value) {
                        slider.held = Some(value);
                    }
                }
                continue;
            } else if slider.held.is_some() && left {
                // The left button still holds the press the slider took.
                continue;
            } else if slider.held.is_some() {
                slider.held.take()
            } else {
                None
            }
        } else {
            pressed.map(|along| level.at(along))
        };
        if let Some(value) = value
            && state.options.level(level) != value
        {
            state.options.set_level(level, value);
        }
    }
}

/// Puts each slider's thumb where its setting is, and each value label's
/// words to it.
#[allow(clippy::needless_pass_by_value)] // Bevy system parameters are value wrappers.
pub(crate) fn show_sliders(
    state: Res<OptionsState>,
    inventory: Res<InventoryState>,
    sliders: Query<&SkinSlider>,
    mut thumbs: Query<(&SliderThumb, &mut Node)>,
    mut labels: Query<(&LevelValue, &mut Text)>,
) {
    // What a press holds shows in place of the setting, which waits for
    // the press to end.
    let shown = |level: Level| {
        sliders
            .iter()
            .find_map(|slider| slider.held.filter(|_| slider.sets == Sets::Level(level)))
            .unwrap_or_else(|| state.options.level(level))
    };
    for (thumb, mut node) in &mut thumbs {
        let along = match thumb.sets {
            Sets::Level(level) => level.fraction(shown(level)),
            Sets::Quantity => inventory.amount_along().unwrap_or(0.0),
        };
        let left = px(along * thumb.travel);
        if node.left != left {
            node.left = left;
        }
    }
    for (LevelValue(level), mut text) in &mut labels {
        let words = level.words(shown(*level));
        if text.0 != words {
            text.0 = words;
        }
    }
}

/// The quantity window's number box, which a click gives the keyboard.
#[derive(Component)]
pub(crate) struct AmountBox;

/// The quantity window's number, in its box.
#[derive(Component)]
pub(crate) struct Amount;

/// The digit a key types, from the row above the letters or the keypad.
const fn digit(key: KeyCode) -> Option<u32> {
    Some(match key {
        KeyCode::Digit0 | KeyCode::Numpad0 => 0,
        KeyCode::Digit1 | KeyCode::Numpad1 => 1,
        KeyCode::Digit2 | KeyCode::Numpad2 => 2,
        KeyCode::Digit3 | KeyCode::Numpad3 => 3,
        KeyCode::Digit4 | KeyCode::Numpad4 => 4,
        KeyCode::Digit5 | KeyCode::Numpad5 => 5,
        KeyCode::Digit6 | KeyCode::Numpad6 => 6,
        KeyCode::Digit7 | KeyCode::Numpad7 => 7,
        KeyCode::Digit8 | KeyCode::Numpad8 => 8,
        KeyCode::Digit9 | KeyCode::Numpad9 => 9,
        _ => return None,
    })
}

/// The quantity window's number box: a click gives it the keyboard, and
/// then it takes typing as an edit box does, with the caret at the number's
/// end: a digit adds to the number and Backspace takes the last one away.
/// Enter accepts the number, and Escape gives the keyboard back. It reads
/// keys as they are pressed, so a script's keys type too. How the official
/// box takes typing is not checked yet.
#[allow(clippy::needless_pass_by_value)] // Bevy system parameters are value wrappers.
pub(crate) fn type_amount(
    input: Res<ButtonInput<KeyCode>>,
    (mut online, outbox): (
        ResMut<crate::online::OnlineState>,
        Res<crate::outbox::Outbox>,
    ),
    mut typing: ResMut<Typing>,
    mut state: ResMut<InventoryState>,
    boxes: Query<&Interaction, (With<AmountBox>, Changed<Interaction>)>,
) {
    if typing.editing_script {
        typing.counting = false;
        return;
    }
    if state.picked().is_none() {
        if typing.counting {
            typing.counting = false;
        }
        return;
    }
    if boxes
        .iter()
        .any(|interaction| *interaction == Interaction::Pressed)
    {
        typing.counting = true;
        typing.composing = false;
    }
    if !typing.counting {
        return;
    }
    for key in input.get_just_pressed() {
        if let Some(digit) = digit(*key) {
            state.type_digit(digit);
        }
        match key {
            KeyCode::Backspace => state.erase_digit(),
            KeyCode::Enter | KeyCode::NumpadEnter => {
                typing.counting = false;
                state.split_action(SplitAction::Confirm, &mut online, &outbox);
            }
            KeyCode::Escape => {
                typing.counting = false;
                typing.escape_consumed = true;
            }
            _ => (),
        }
    }
}

/// Writes the quantity window's number in its box, with the caret after it
/// while the box has the keyboard; a number typed away leaves the box empty.
#[allow(clippy::needless_pass_by_value)] // Bevy system parameters are value wrappers.
pub(crate) fn show_amount(
    state: Res<InventoryState>,
    typing: Res<Typing>,
    mut numbers: Query<&mut Text, With<Amount>>,
) {
    let Some((amount, _)) = state.picked() else {
        return;
    };
    let mut words = if amount == 0 {
        String::new()
    } else {
        amount.to_string()
    };
    if typing.counting {
        words.push('|');
    }
    for mut text in &mut numbers {
        if text.0 != words {
            text.0.clone_from(&words);
        }
    }
}

/// What a drop-down the client keeps a choice for chooses.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Choosing {
    /// Which keys the Keyboard page lists.
    KeyFilter,
    /// Stock dropdown whose selected index is stored in the character options.
    OptionLevel(Level),
    ItemDropping,
    Display(DisplayChoice),
    Font,
    /// Which incoming player trade requests to take.
    PlayerTrade,
    FilterMode(Option<eq_client_core::filters::FilterCategory>),
    /// The bug report's category.
    BugType,
}

/// The Keyboard page's filter: the choice its drop-down shows, by name.
#[derive(Resource, Clone, Debug, Default, PartialEq, Eq)]
pub(crate) struct KeyFilter(pub(crate) Option<String>);

/// A drop-down the client keeps a choice for: a click opens its list of
/// choices, and another closes it.
#[derive(Component, Debug)]
pub(crate) struct DropDown {
    choosing: Choosing,
    choices: Vec<String>,
    /// How tall the open list may grow.
    list_height: f32,
    filter_labels: Vec<String>,
    /// The open list.
    open: Option<Entity>,
    /// How the skin draws its box, which its open list is drawn in too.
    look: Option<eq_client_assets::sidl::WindowTemplate>,
}

/// The words a drop-down shows: what is chosen.
#[derive(Component, Clone, Copy, Debug)]
pub(crate) struct ChosenWords;

/// One of an open drop-down's choices.
#[derive(Component, Clone, Debug)]
pub(crate) struct DropDownChoice {
    drop_down: Entity,
    choosing: Choosing,
    choice: String,
    /// Its place in the list, from zero.
    pub(crate) index: usize,
}

impl DropDown {
    /// What the drop-down chooses.
    pub(crate) const fn choosing(&self) -> Choosing {
        self.choosing
    }
}

/// What a drop-down chooses, if the client keeps a choice for it.
fn choosing(id: Option<&str>, owner: WindowId) -> Option<Choosing> {
    match (owner, id) {
        (WindowId::Options, Some("OGP_ItemDroppingCombobox")) => Some(Choosing::ItemDropping),
        (WindowId::Options, Some("OGP_FontSelector")) => Some(Choosing::Font),
        (WindowId::Options, Some("ODP_SkyCombobox")) => Some(Choosing::Display(DisplayChoice::Sky)),
        (WindowId::Options, Some("ODP_LoadScreenCombobox")) => {
            Some(Choosing::Display(DisplayChoice::LoadingScreen))
        }
        (WindowId::AdvancedDisplay, Some("ADOW_SkyReflectionSizeCombobox")) => {
            Some(Choosing::Display(DisplayChoice::SkyReflectionSize))
        }
        (WindowId::AdvancedDisplay, Some("ADOW_SkyUpdateIntervalCombobox")) => {
            Some(Choosing::Display(DisplayChoice::SkyUpdateInterval))
        }
        (WindowId::Options, Some("OGP_PlayerTradeCombobox")) => Some(Choosing::PlayerTrade),
        (WindowId::Options, Some("FilterComboBox" | "OFP_FilterComboBox")) => {
            Some(Choosing::FilterMode(None))
        }
        (WindowId::Options, Some("ODP_SpellParticlesDensityCombobox")) => {
            Some(Choosing::OptionLevel(Level::SpellParticleDensity))
        }
        (WindowId::Options, Some("ODP_EnvironmentParticlesDensityCombobox")) => {
            Some(Choosing::OptionLevel(Level::EnvironmentParticleDensity))
        }
        (WindowId::Options, Some("ODP_ActorParticlesDensityCombobox")) => {
            Some(Choosing::OptionLevel(Level::ActorParticleDensity))
        }
        (WindowId::Options, Some("ODP_SpellParticlesNearClipCombobox")) => {
            Some(Choosing::OptionLevel(Level::SpellParticleNearClip))
        }
        (WindowId::Options, Some("ODP_EnvironmentParticlesNearClipCombobox")) => {
            Some(Choosing::OptionLevel(Level::EnvironmentParticleNearClip))
        }
        (WindowId::Options, Some("ODP_ActorParticlesNearClipCombobox")) => {
            Some(Choosing::OptionLevel(Level::ActorParticleNearClip))
        }
        (WindowId::Options, Some("ODP_SpellParticlesFilterCombobox")) => {
            Some(Choosing::OptionLevel(Level::SpellParticleFilter))
        }
        (WindowId::Options, Some("ODP_ActorParticlesFilterCombobox")) => {
            Some(Choosing::OptionLevel(Level::ActorParticleFilter))
        }
        (WindowId::Options, Some(KEY_FILTER)) => Some(Choosing::KeyFilter),
        (WindowId::Options, Some(id)) => {
            super::filters::authored(id).map(|c| Choosing::FilterMode(Some(c)))
        }
        (WindowId::BugReport, Some("BugTypes")) => Some(Choosing::BugType),
        _ => None,
    }
}

fn stock_choices(choosing: Choosing, combobox: &Combobox) -> Vec<String> {
    match choosing {
        Choosing::KeyFilter | Choosing::OptionLevel(_) => combobox.choices.clone(),
        Choosing::FilterMode(_) | Choosing::Font => Vec::new(),
        Choosing::ItemDropping if combobox.choices.len() == 3 => combobox.choices.clone(),
        Choosing::ItemDropping => ["With confirmation", "Without confirmation", "Never"]
            .map(str::to_owned)
            .into(),
        Choosing::PlayerTrade if combobox.choices.len() == 3 => combobox.choices.clone(),
        Choosing::PlayerTrade => ["Everyone", "Party members only", "No one"]
            .map(str::to_owned)
            .into(),
        Choosing::BugType => crate::report_windows::category_names(),
        Choosing::Display(kind) => kind
            .labels()
            .iter()
            .map(|label| (*label).to_owned())
            .collect(),
    }
}

/// A drop-down: its frame, the choice in it and the button beside it.
pub(super) fn combobox(
    window: &mut ChildSpawnerCommands,
    art: &mut crate::sheets::Art,
    combobox: &Combobox,
    inside: &Area,
    owner: WindowId,
) {
    let area = combobox.anchors.map_or(combobox.area, |anchors| {
        anchors.within(inside.width, inside.height)
    });
    let choosing = choosing(combobox.id.as_deref(), owner);
    let mut node = window.spawn(at(
        inside.x + area.x,
        inside.y + area.y,
        area.width,
        area.height,
    ));
    if let Some(choosing) = choosing {
        node.insert((
            Button,
            DropDown {
                choosing,
                // The program fills the bug categories itself; this client
                // lists them in its own words.
                choices: stock_choices(choosing, combobox),
                list_height: combobox.list_height,
                filter_labels: if matches!(choosing, Choosing::FilterMode(Some(_))) {
                    combobox.choices.clone()
                } else {
                    Vec::new()
                },
                open: None,
                look: combobox.template.clone(),
            },
        ));
    } else {
        node.insert((BackgroundColor(theme::INSET), super::missing()));
    }
    node.with_children(|frame| {
        let mut client = Area {
            x: 0.0,
            y: 0.0,
            width: area.width,
            height: area.height,
        };
        if let Some(template) = &combobox.template {
            client = border(frame, art, &template.border, (area.width, area.height));
        }
        let look = &combobox.button;
        let arrow = if choosing.is_some() {
            look.normal.as_ref()
        } else {
            look.disabled.as_ref().or(look.normal.as_ref())
        };
        let (arrow_width, arrow_height) = arrow.map_or((0.0, 0.0), |piece| {
            (to_f32(piece.width), to_f32(piece.height))
        });
        if let Some(piece) = arrow {
            picture(
                frame,
                art,
                piece,
                at(
                    client.x + client.width - arrow_width,
                    client.y + (client.height - arrow_height) / 2.0,
                    arrow_width,
                    arrow_height,
                ),
            );
        }
        // One the client keeps no choice for shows none, rather than a
        // choice it would not make.
        let mut text = frame.spawn((
            theme::text("", Size::Small, theme::INK_BRIGHT),
            TextLayout::new(Justify::Left, LineBreak::NoWrap),
            Node {
                position_type: PositionType::Absolute,
                left: px(client.x + 4.0),
                top: px(client.y + (client.height - 13.0) / 2.0),
                ..default()
            },
        ));
        if choosing.is_some() {
            text.insert(ChosenWords);
        }
    });
}

/// Opens and closes drop-downs, and takes a choice from an open one. An
/// open list is drawn in its box's skin: its background and border, with
/// the choices inside.
#[allow(clippy::needless_pass_by_value)] // Bevy system parameters are value wrappers.
pub(crate) fn drop_downs(
    mut commands: Commands,
    mut art: crate::sheets::Art,
    mut drop_downs: Query<(Entity, Ref<Interaction>, &mut DropDown, &ComputedNode)>,
    choices: Query<(&Interaction, &DropDownChoice), Changed<Interaction>>,
    (options, selected, online): super::option_lists::ChoiceData,
    mut filter: ResMut<KeyFilter>,
    (mut reports, mut fonts): (
        ResMut<crate::report_windows::ReportWindows>,
        Option<ResMut<theme::FontChoice>>,
    ),
) {
    let mut options = options;
    for (interaction, choice) in &choices {
        if *interaction != Interaction::Pressed {
            continue;
        }
        match choice.choosing {
            Choosing::FilterMode(category) => {
                if let (Some(o), Some(selected), Some(online)) = (
                    options.as_deref_mut(),
                    selected.as_deref(),
                    online.as_deref(),
                ) {
                    let c = category.unwrap_or(selected.filter);
                    if let Some(mode) = c
                        .modes(online.world().generation())
                        .into_iter()
                        .find(|m| super::filters::matches_mode(*m, &choice.choice))
                    {
                        o.options.chat_filters.set(c, mode);
                    }
                }
            }
            Choosing::ItemDropping => {
                use eq_client_core::options::NoSafeDrop;
                if let Some(options) = options.as_deref_mut()
                    && let Some(mode) =
                        [NoSafeDrop::Ask, NoSafeDrop::Fast, NoSafeDrop::Never].get(choice.index)
                {
                    options.options.no_safe_drop = *mode;
                }
            }
            Choosing::OptionLevel(level) => {
                if let (Some(o), Ok(index)) = (options.as_deref_mut(), u16::try_from(choice.index))
                    && level.accepts(index)
                {
                    o.options.set_level(level, index);
                    if level == Level::SpellParticleDensity {
                        commands.insert_resource(crate::local_settings::ParticleDensity::default());
                    }
                }
            }
            Choosing::PlayerTrade => {
                use eq_client_core::exchange::PlayerTrade;
                if let Some(options) = options.as_deref_mut()
                    && let Some(policy) = [
                        PlayerTrade::Everyone,
                        PlayerTrade::PartyOnly,
                        PlayerTrade::NoOne,
                    ]
                    .get(choice.index)
                {
                    options.options.player_trade = *policy;
                }
            }
            Choosing::KeyFilter => filter.0 = Some(choice.choice.clone()),
            Choosing::BugType => reports.bug.category = choice.index,
            Choosing::Display(kind) => {
                if let Some(options) = options.as_deref_mut() {
                    options.options.presentation.select(kind, choice.index);
                }
            }
            Choosing::Font => {
                if let Some(fonts) = fonts.as_deref_mut() {
                    fonts.pending = UiFont::named(if choice.index == 0 {
                        ""
                    } else {
                        &choice.choice
                    });
                }
            }
        }
        if let Ok((_, _, mut drop_down, _)) = drop_downs.get_mut(choice.drop_down)
            && let Some(list) = drop_down.open.take()
        {
            commands.entity(list).despawn();
        }
    }
    for (entity, interaction, mut drop_down, node) in &mut drop_downs {
        if !interaction.is_changed() || *interaction != Interaction::Pressed {
            continue;
        }
        if let Some(list) = drop_down.open.take() {
            commands.entity(list).despawn();
            continue;
        }
        let Some(chosen) = choices_for_open(
            &mut drop_down,
            selected.as_deref().zip(online.as_deref()),
            fonts.as_deref(),
        ) else {
            continue;
        };
        let list = open_choices(
            &mut commands,
            &mut art,
            entity,
            (&drop_down, chosen),
            (node.size() * node.inverse_scale_factor()).into(),
        );
        drop_down.open = Some(list);
    }
}

fn choices_for_open(
    drop_down: &mut DropDown,
    source: Option<(&super::option_lists::Selection, &crate::online::OnlineState)>,
    fonts: Option<&theme::FontChoice>,
) -> Option<Choosing> {
    let mut chosen = drop_down.choosing;
    if let Choosing::FilterMode(category) = chosen
        && let Some((s, online)) = source
    {
        let category = category.unwrap_or(s.filter);
        chosen = Choosing::FilterMode(Some(category));
        drop_down.choices = category
            .modes(online.world().generation())
            .into_iter()
            .map(|mode| super::filters::mode_label(&drop_down.filter_labels, mode).to_owned())
            .collect();
    }
    if chosen == Choosing::Font {
        let fonts = fonts?;
        drop_down.choices.clone_from(&fonts.families);
    }
    Some(chosen)
}

fn open_choices(
    commands: &mut Commands,
    art: &mut crate::sheets::Art,
    entity: Entity,
    (drop_down, chosen): (&DropDown, Choosing),
    (width, height): (f32, f32),
) -> Entity {
    let rows = f32::from(u16::try_from(drop_down.choices.len()).unwrap_or(u16::MAX));
    let list_height = (rows * ROW_HEIGHT + 4.0).min(drop_down.list_height);
    let insets = drop_down
        .look
        .as_ref()
        .map(|look| super::border_insets(&look.border));
    let padding = insets.map_or(UiRect::all(px(2)), |insets| UiRect {
        left: px(insets.left + 2.0),
        right: px(insets.right + 2.0),
        top: px(insets.top + 2.0),
        bottom: px(insets.bottom + 2.0),
    });
    let mut list = commands.spawn((
        Node {
            position_type: PositionType::Absolute,
            left: px(0),
            top: px(height),
            width: percent(100),
            height: px(list_height),
            flex_direction: FlexDirection::Column,
            padding,
            // Without the skin's box, the client's own edge.
            border: if drop_down.look.is_none() {
                UiRect::all(px(1))
            } else {
                UiRect::ZERO
            },
            overflow: Overflow::scroll_y(),
            ..default()
        },
        ScrollPosition::default(),
        super::ScrolledView,
        crate::windows::pointer::TakesWheel,
        GlobalZIndex(100),
        ChildOf(entity),
    ));
    dress(
        &mut list,
        art,
        drop_down.look.as_ref(),
        (width, list_height),
    );
    let list = list.id();
    for (index, choice) in drop_down.choices.iter().enumerate() {
        commands.spawn((
            Button,
            DropDownChoice {
                drop_down: entity,
                choosing: chosen,
                choice: choice.clone(),
                index,
            },
            Node {
                height: px(ROW_HEIGHT),
                flex_shrink: 0.0,
                padding: UiRect::horizontal(px(3)),
                ..default()
            },
            BackgroundColor(Color::NONE),
            ChildOf(list),
            children![(
                theme::text(choice.as_str(), Size::Small, theme::INK_BRIGHT),
                TextLayout::new(Justify::Left, LineBreak::NoWrap),
            )],
        ));
    }
    list
}

/// Draws an open drop-down's list in its box's skin, background and
/// border, over the client's fill: a skin's background may let what lies
/// beneath show through, as the Velious skin's do, and an open list covers
/// other words. Without the skin's box it keeps the client's own look.
fn dress(
    list: &mut EntityCommands,
    art: &mut crate::sheets::Art,
    look: Option<&eq_client_assets::sidl::WindowTemplate>,
    size: (f32, f32),
) {
    list.insert(BackgroundColor(theme::INSET));
    let Some(look) = look else {
        list.insert(BorderColor::all(theme::EDGE));
        return;
    };
    if let Some(image) = look
        .background
        .as_deref()
        .and_then(|file| art.texture(file))
    {
        list.insert(ImageNode {
            image,
            image_mode: NodeImageMode::Tiled {
                tile_x: true,
                tile_y: true,
                stretch_value: 1.0,
            },
            ..default()
        });
    }
    list.with_children(|list| {
        border(list, art, &look.border, size);
    });
}

/// Lights the choice under the pointer in an open drop-down.
pub(crate) fn light_choices(
    mut choices: Query<(&Interaction, &mut BackgroundColor), With<DropDownChoice>>,
) {
    for (interaction, mut background) in &mut choices {
        let wanted = if *interaction == Interaction::None {
            Color::NONE
        } else {
            theme::BUTTON
        };
        if background.0 != wanted {
            background.0 = wanted;
        }
    }
}

/// Shows each drop-down's choice: the key filter's, or the skin's last
/// choice, "All", until one is made.
#[allow(clippy::needless_pass_by_value)] // Bevy system parameters are value wrappers.
pub(crate) fn show_choices(
    density: Option<Res<crate::local_settings::ParticleDensity>>,
    (options, selected): (
        Option<Res<OptionsState>>,
        Option<Res<super::option_lists::Selection>>,
    ),
    filter: Res<KeyFilter>,
    reports: Res<crate::report_windows::ReportWindows>,
    fonts: Option<Res<theme::FontChoice>>,
    drop_downs: Query<(&DropDown, &Children)>,
    mut words: Query<(&ChosenWords, &mut Text)>,
) {
    for (drop_down, children) in &drop_downs {
        let shown = match drop_down.choosing {
            Choosing::FilterMode(category) => {
                selected.as_deref().zip(options.as_deref()).map(|(s, o)| {
                    super::filters::mode_label(
                        &drop_down.filter_labels,
                        o.options.chat_filters.get(category.unwrap_or(s.filter)),
                    )
                    .to_owned()
                })
            }
            Choosing::ItemDropping => options.as_deref().and_then(|s| {
                use eq_client_core::options::NoSafeDrop;
                let n = match s.options.no_safe_drop {
                    NoSafeDrop::Ask => 0,
                    NoSafeDrop::Fast => 1,
                    NoSafeDrop::Never => 2,
                };
                drop_down.choices.get(n).cloned()
            }),
            Choosing::OptionLevel(level) => options.as_deref().and_then(|state| {
                let index = if level == Level::SpellParticleDensity {
                    density.as_deref().and_then(|d| d.0).map(u16::from)
                } else {
                    None
                };
                drop_down
                    .choices
                    .get(usize::from(
                        index.unwrap_or_else(|| state.options.level(level)),
                    ))
                    .cloned()
            }),
            Choosing::PlayerTrade => options.as_deref().and_then(|s| {
                use eq_client_core::exchange::PlayerTrade;
                let n = match s.options.player_trade {
                    PlayerTrade::Everyone => 0,
                    PlayerTrade::PartyOnly => 1,
                    PlayerTrade::NoOne => 2,
                };
                drop_down.choices.get(n).cloned()
            }),
            Choosing::KeyFilter => filter
                .0
                .clone()
                .or_else(|| drop_down.choices.last().cloned()),
            Choosing::BugType => Some(reports.bug.category().name().to_owned()),
            Choosing::Display(kind) => options.as_deref().and_then(|options| {
                drop_down
                    .choices
                    .get(options.options.presentation.selected(kind))
                    .cloned()
            }),
            Choosing::Font => options.as_deref().map(|options| {
                let active = options.options.presentation.ui_font;
                let name = fonts
                    .as_deref()
                    .and_then(|fonts| fonts.pending)
                    .unwrap_or(active);
                theme::font_caption(&name).to_owned()
            }),
        }
        .unwrap_or_default();
        for child in children {
            if let Ok((ChosenWords, mut text)) = words.get_mut(*child)
                && text.0 != shown
            {
                text.0.clone_from(&shown);
            }
        }
    }
}

/// What a list shows, if the client fills it.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Listing {
    FilterCategories,
    ChatColors,
    InstalledSkins,
    /// The client's key assignments, as the key filter chooses.
    Keys,
    /// The skills a guildmaster teaches.
    Training,
    /// The spawns Tracking finds.
    Tracking,
    /// What an Actions window ability button can hold.
    SkillSelect,
    /// The player's skills.
    Skills,
    /// A merchant's wares.
    Merchant,
    /// The members of the player's raid in a raid group, or in none.
    Raid(crate::raid::RaidList),
    /// The received guild roster.
    Guild,
}

/// A list's rows, which the client fills and the wheel scrolls.
#[derive(Component, Clone, Debug)]
pub(crate) struct ListRows {
    listing: Listing,
    /// Each column's width, from the left.
    columns: Vec<f32>,
    /// Whether the rows were filled yet.
    filled: bool,
    /// The key filter the rows were last filled for.
    filter: Option<String>,
}

/// What a list shows, if the client fills it.
fn listing(id: Option<&str>, owner: WindowId) -> Option<Listing> {
    match (owner, id) {
        (WindowId::Options, Some("ColorChooseList" | "OCP_ColorChooseList")) => {
            Some(Listing::ChatColors)
        }
        (WindowId::Options, Some("FilterList" | "OFP_FilterList")) => {
            Some(Listing::FilterCategories)
        }
        (WindowId::Options, Some(KEY_LIST)) => Some(Listing::Keys),
        (WindowId::Training, Some("SkillList")) => Some(Listing::Training),
        (WindowId::Tracking, Some("TRW_TrackingList")) => Some(Listing::Tracking),
        (WindowId::SkillSelect, Some("SKSW_SkillSelectorList")) => Some(Listing::SkillSelect),
        (WindowId::LoadSkin, Some("SkinList")) => Some(Listing::InstalledSkins),
        (WindowId::Skills, Some("SkillList")) => Some(Listing::Skills),
        (WindowId::Guild, Some("MemberList")) => Some(Listing::Guild),
        (WindowId::Merchant, Some("ItemList")) => Some(Listing::Merchant),
        (WindowId::Raid, Some("RAID_PlayerList")) => {
            Some(Listing::Raid(crate::raid::RaidList::Grouped))
        }
        (WindowId::Raid, Some("RAID_NotInGroupPlayerList")) => {
            Some(Listing::Raid(crate::raid::RaidList::Ungrouped))
        }
        _ => None,
    }
}

/// A list: its frame, its columns' headings, and its rows under them.
pub(super) fn listbox(
    window: &mut ChildSpawnerCommands,
    art: &mut crate::sheets::Art,
    list: &Listbox,
    inside: &Area,
    owner: WindowId,
) {
    let area = list
        .anchors
        .map(|anchors| anchors.within(inside.width, inside.height))
        .or(list.area)
        .unwrap_or(Area {
            x: 0.0,
            y: 0.0,
            width: inside.width,
            height: inside.height,
        });
    let listing = listing(list.id.as_deref(), owner);
    // A press anywhere on the list stays on it, its rows and headings
    // included, rather than dragging its window. Nothing of it draws outside
    // its box, as columns wider than the skin makes it would.
    let mut drawn = window.spawn((
        Node {
            overflow: Overflow::clip(),
            ..at(
                inside.x + area.x,
                inside.y + area.y,
                area.width,
                area.height,
            )
        },
        BackgroundColor(theme::INSET),
        crate::windows::KeepsPress,
    ));
    if owner.is_chat() {
        if let Some(anchors) = list.anchors {
            drawn.insert(super::reflow::Geometry(anchors));
        } else if list.area.is_none() {
            drawn.insert(super::reflow::Geometry::inset(0.0, 0.0, 0.0, 0.0));
        }
    }
    if listing.is_none() {
        drawn.insert(super::missing());
    }
    drawn.with_children(|frame| {
        let mut client = Area {
            x: 0.0,
            y: 0.0,
            width: area.width,
            height: area.height,
        };
        if let Some(template) = &list.template {
            client = border(frame, art, &template.border, (area.width, area.height));
        }
        let ink = if listing.is_some() {
            theme::INK_BRIGHT
        } else {
            theme::INK_DIM
        };
        // A list the client fills scrolls, with the skin's scrollbar down
        // its right where the skin gives it one.
        let bar = list.scrollbar.as_ref().filter(|_| listing.is_some());
        let bar_width = bar.map_or(0.0, super::scrollbar::width);
        let heading = headings(frame, art, list, (&client, ink));
        let mut rows = frame.spawn((
            Node {
                flex_direction: FlexDirection::Column,
                overflow: Overflow::scroll_y(),
                ..at(
                    client.x + 2.0,
                    client.y + heading + 2.0,
                    (client.width - 4.0 - bar_width).max(0.0),
                    (client.height - heading - 4.0).max(0.0),
                )
            },
            ScrollPosition::default(),
        ));
        if owner.is_chat() {
            let insets = list
                .template
                .as_ref()
                .map_or_else(super::frame::Insets::default, |template| {
                    super::border_insets(&template.border)
                });
            rows.insert(super::reflow::Geometry::inset(
                client.x + 2.0,
                client.y + heading + 2.0,
                insets.right + 2.0 + bar_width,
                insets.bottom + 2.0,
            ));
        }
        let scrolled = rows.id();
        if let Some(listing) = listing {
            let columns = list.columns.iter().map(|column| column.width).collect();
            filled_by(&mut rows, listing, columns);
        }
        if let Some(look) = bar {
            super::scrollbar::spawn(frame, art, look, &client, (scrolled, Some(owner)));
        }
    });
}

/// Marks a list's rows for what fills them, with each column's width, and
/// lets the wheel scroll them.
fn filled_by(rows: &mut EntityCommands, listing: Listing, columns: Vec<f32>) {
    let wheel = crate::windows::pointer::TakesWheel;
    match listing {
        Listing::FilterCategories => {
            rows.insert((super::option_lists::FilterRows::new(&columns), wheel))
        }
        Listing::ChatColors => {
            super::option_lists::chat_rows(rows, &columns);
            rows.insert((super::option_lists::ColorRows, wheel))
        }
        Listing::Keys => rows.insert((
            ListRows {
                listing,
                columns,
                filled: false,
                filter: None,
            },
            wheel,
        )),
        Listing::Training => rows.insert((crate::training::SkillRows::new(columns), wheel)),
        Listing::Tracking => rows.insert((crate::tracking::TrackRows::new(columns), wheel)),
        Listing::SkillSelect => {
            rows.insert((crate::abilities::picker::PickRows::new(columns), wheel))
        }
        Listing::InstalledSkins => rows.insert((crate::skin::browser::List, wheel)),
        Listing::Skills => rows.insert((crate::skills::SkillsList::new(columns), wheel)),
        Listing::Merchant => rows.insert((crate::trade::MerchantRows::new(columns), wheel)),
        Listing::Raid(list) => rows.insert((crate::raid::RaidRows::new(list, columns), wheel)),
        Listing::Guild => rows.insert((crate::guild::roster::GuildRows::new(columns), wheel)),
    };
}

/// Each of a list's column headings across the top of its inside, on the
/// skin's heading frame where it has one; returns how high they are, which
/// is the frame's height.
pub(crate) fn headings(
    frame: &mut ChildSpawnerCommands,
    art: &mut crate::sheets::Art,
    list: &Listbox,
    (client, ink): (&Area, Color),
) -> f32 {
    let header = list.header.as_deref();
    let height = header
        .and_then(super::frame::heading_height)
        .unwrap_or(ROW_HEIGHT);
    let mut x = client.x;
    for column in &list.columns {
        frame
            .spawn(at(x, client.y, column.width, height))
            .with_children(|cell| {
                if let Some(look) = header {
                    super::frame::heading(cell, art, look);
                }
                // A column headed by a picture, as a price's coins are,
                // shows it in the middle of its heading.
                if let Some(piece) = column.header.as_ref().and_then(|look| look.middle.as_ref()) {
                    let (wide, tall) = (to_f32(piece.width), to_f32(piece.height));
                    picture(
                        cell,
                        art,
                        piece,
                        at(
                            ((column.width - wide) / 2.0).max(0.0),
                            ((height - tall) / 2.0).max(0.0),
                            wide.min(column.width),
                            tall.min(height),
                        ),
                    );
                    return;
                }
                cell.spawn((
                    theme::text(column.heading.as_str(), Size::Small, ink),
                    TextLayout::new(Justify::Left, LineBreak::NoWrap),
                    at(
                        2.0,
                        (height - ROW_HEIGHT) / 2.0 + 1.0,
                        column.width - 4.0,
                        ROW_HEIGHT,
                    ),
                ));
            });
        x += column.width;
    }
    height
}

/// Fills each list the client fills, again whenever what it shows changes:
/// the key list with the keys the filter chooses.
#[allow(clippy::needless_pass_by_value)] // Bevy system parameters are value wrappers.
pub(crate) fn fill_lists(
    mut commands: Commands,
    filter: Res<KeyFilter>,
    keys: Res<KeyMap>,
    bindings: Res<crate::keys::bindings::Bindings>,
    mut lists: Query<(Entity, &mut ListRows, Option<&Children>)>,
) {
    for (entity, mut rows, children) in &mut lists {
        let wanted = match rows.listing {
            Listing::Keys => filter.0.clone(),
            // The Training, Skills, merchant, Raid and Guild windows' lists fill
            // themselves.
            Listing::ChatColors
            | Listing::FilterCategories
            | Listing::Training
            | Listing::Tracking
            | Listing::SkillSelect
            | Listing::Skills
            | Listing::InstalledSkins
            | Listing::Merchant
            | Listing::Guild
            | Listing::Raid(_) => continue,
        };
        if rows.filled && rows.filter == wanted && !keys.is_changed() && !bindings.is_changed() {
            continue;
        }
        if let Some(children) = children {
            for child in children {
                commands.entity(*child).despawn();
            }
        }
        let group = wanted.as_deref().and_then(KeyGroup::named);
        for (act, chords) in keys.assignments() {
            if group.is_some_and(|group| act.group() != group) {
                continue;
            }
            let cells = [
                act.command(),
                chords[0].map(Chord::label).unwrap_or_default(),
                chords[1].map(Chord::label).unwrap_or_default(),
            ];
            let row = commands
                .spawn((
                    Node {
                        height: px(ROW_HEIGHT),
                        flex_shrink: 0.0,
                        ..default()
                    },
                    ChildOf(entity),
                ))
                .id();
            for (column, (mut words, width)) in cells.into_iter().zip(&rows.columns).enumerate() {
                let assignment = crate::keys::bindings::Assignment {
                    act,
                    slot: column.saturating_sub(1),
                };
                if column > 0 && bindings.active == Some(assignment) {
                    "Press key...".clone_into(&mut words);
                }
                let mut cell = commands.spawn((
                    theme::text(words, Size::Small, theme::INK_BRIGHT),
                    TextLayout::new(Justify::Left, LineBreak::NoWrap),
                    Node {
                        width: px(*width),
                        flex_shrink: 0.0,
                        overflow: Overflow::clip(),
                        ..default()
                    },
                    ChildOf(row),
                ));
                if column > 0 {
                    cell.insert((
                        Button,
                        assignment,
                        crate::tooltip::Tooltip(
                            "Click to assign a key. Escape cancels; Delete clears.".to_owned(),
                        ),
                    ));
                }
            }
        }
        rows.filled = true;
        rows.filter = wanted;
    }
}

/// The lists the wheel scrolls: those the client fills, and the text boxes.
type ScrolledList = Or<(
    With<ListRows>,
    With<super::option_lists::FilterRows>,
    With<super::option_lists::ColorRows>,
    With<crate::training::SkillRows>,
    With<crate::skills::SkillsList>,
    With<crate::trade::MerchantRows>,
    With<crate::raid::RaidRows>,
    With<crate::guild::roster::GuildRows>,
    With<super::ScrolledView>,
    With<super::ScrolledText>,
)>;

/// Scrolls the list or text box the wheel turns.
#[allow(clippy::needless_pass_by_value)] // Bevy system parameters are value wrappers.
pub(crate) fn scroll_lists(
    wheel: Res<crate::windows::pointer::Wheel>,
    mut lists: Query<(&ComputedNode, &mut ScrollPosition), ScrolledList>,
) {
    if let Some((node, mut position)) = wheel.surface.and_then(|list| lists.get_mut(list).ok()) {
        crate::windows::scroll_by(&mut position, node, wheel.pixels);
    }
}

impl KeyGroup {
    /// The group a key filter's choice names; None for "All" and for a
    /// name the client has no group for.
    fn named(choice: &str) -> Option<Self> {
        Some(match choice {
            "Movement" => Self::Movement,
            "Commands" => Self::Commands,
            "Spell casting" => Self::SpellCasting,
            "Target" => Self::Target,
            "Camera" => Self::Camera,
            "Chat" => Self::Chat,
            "UI" => Self::Ui,
            "Hotbar 1" => Self::Hotbar(1),
            "Hotbar 2" => Self::Hotbar(2),
            "Hotbar 3" => Self::Hotbar(3),
            "Hotbar 4" => Self::Hotbar(4),
            _ => return None,
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_run_speed_slider_updates_the_setting_and_value_label() {
        let mut app = App::new();
        app.init_resource::<OptionsState>()
            .init_resource::<InventoryState>()
            .insert_resource(crate::online::OnlineState::new(false))
            .add_systems(Update, (slide, show_sliders).chain());
        let slider = SkinSlider::test_level(Level::RunSpeed);
        let input = app
            .world_mut()
            .spawn((
                Interaction::Pressed,
                slider,
                RelativeCursorPosition::default(),
            ))
            .id();
        let label = app
            .world_mut()
            .spawn((LevelValue(Level::RunSpeed), Text::default()))
            .id();
        for (along, percent, words) in [
            (0.5, 120, "1.20x"),
            (1.0, 140, "1.40x"),
            (0.0, 100, "1.00x"),
        ] {
            app.world_mut()
                .get_mut::<RelativeCursorPosition>(input)
                .unwrap()
                .normalized = Some(Vec2::new(slider.across(along), 0.0));
            app.update();
            assert_eq!(
                app.world()
                    .resource::<OptionsState>()
                    .options
                    .level(Level::RunSpeed),
                percent
            );
            assert_eq!(app.world().get::<Text>(label).unwrap().0, words);
        }
    }

    /// The interface scale each frame the options changed, after the first.
    #[derive(Resource, Default)]
    struct Changes(Vec<u16>);

    #[allow(clippy::needless_pass_by_value)] // Bevy system parameters are value wrappers.
    fn count_changes(state: Res<OptionsState>, mut changes: ResMut<Changes>) {
        if state.is_changed() && !state.is_added() {
            changes.0.push(state.options.level(Level::UiScale));
        }
    }

    /// An app with the interface scale slider and its value label, the
    /// slider pressed.
    fn scale_slider() -> (App, Entity, Entity) {
        let mut app = App::new();
        app.init_resource::<OptionsState>()
            .init_resource::<InventoryState>()
            .init_resource::<Changes>()
            .init_resource::<ButtonInput<MouseButton>>()
            .insert_resource(crate::online::OnlineState::new(false))
            .add_systems(Update, (slide, show_sliders, count_changes).chain());
        let input = app
            .world_mut()
            .spawn((
                Interaction::Pressed,
                SkinSlider::test_level(Level::UiScale),
                RelativeCursorPosition::default(),
            ))
            .id();
        let label = app
            .world_mut()
            .spawn((LevelValue(Level::UiScale), Text::default()))
            .id();
        (app, input, label)
    }

    fn point(app: &mut App, slider: Entity, value: u16) {
        let across = SkinSlider::test_level(Level::UiScale).across(Level::UiScale.fraction(value));
        app.world_mut()
            .get_mut::<RelativeCursorPosition>(slider)
            .unwrap()
            .normalized = Some(Vec2::new(across, 0.0));
    }

    fn scale(app: &App) -> u16 {
        app.world()
            .resource::<OptionsState>()
            .options
            .level(Level::UiScale)
    }

    #[test]
    fn the_interface_scale_holds_a_drag_and_sets_it_once_as_the_press_ends() {
        let (mut app, slider, label) = scale_slider();
        // A scale set mid-drag would move the slider under the pointer, so
        // the pointer reads near one end and then the other frame after
        // frame. Held, none of it reaches the setting or the layout.
        for value in [200, 50, 200, 50, 125] {
            point(&mut app, slider, value);
            app.update();
            assert_eq!(scale(&app), 100);
            assert_eq!(
                app.world().get::<Text>(label).unwrap().0,
                format!("{value} %")
            );
        }
        assert_eq!(app.world().resource::<Changes>().0, Vec::<u16>::new());
        *app.world_mut().get_mut::<Interaction>(slider).unwrap() = Interaction::None;
        app.update();
        app.update();
        assert_eq!(scale(&app), 125);
        assert_eq!(app.world().get::<Text>(label).unwrap().0, "125 %");
        assert_eq!(app.world().resource::<Changes>().0, [125]);
    }

    #[test]
    fn a_one_frame_press_on_the_interface_scale_sets_it_once() {
        let (mut app, slider, _) = scale_slider();
        point(&mut app, slider, 150);
        app.update();
        *app.world_mut().get_mut::<Interaction>(slider).unwrap() = Interaction::None;
        for _ in 0..3 {
            app.update();
        }
        assert_eq!(scale(&app), 150);
        assert_eq!(app.world().resource::<Changes>().0, [150]);
    }

    #[test]
    fn closing_the_window_mid_drag_keeps_the_interface_scale() {
        let (mut app, slider, label) = scale_slider();
        point(&mut app, slider, 200);
        app.update();
        app.world_mut().despawn(slider);
        app.update();
        assert_eq!(scale(&app), 100);
        assert_eq!(app.world().get::<Text>(label).unwrap().0, "100 %");
        assert_eq!(app.world().resource::<Changes>().0, Vec::<u16>::new());
    }

    #[test]
    fn a_right_click_returns_the_interface_scale_to_its_default() {
        let (mut app, slider, _) = scale_slider();
        app.world_mut()
            .resource_mut::<OptionsState>()
            .options
            .set_level(Level::UiScale, 50);
        *app.world_mut().get_mut::<Interaction>(slider).unwrap() = Interaction::Hovered;
        app.update();
        assert_eq!(scale(&app), 50);
        app.world_mut()
            .resource_mut::<ButtonInput<MouseButton>>()
            .press(MouseButton::Right);
        app.update();
        assert_eq!(scale(&app), 100);
        // Away from the slider a right-click leaves the scale alone.
        app.world_mut()
            .resource_mut::<OptionsState>()
            .options
            .set_level(Level::UiScale, 50);
        *app.world_mut().get_mut::<Interaction>(slider).unwrap() = Interaction::None;
        let mut mouse = app.world_mut().resource_mut::<ButtonInput<MouseButton>>();
        mouse.release(MouseButton::Right);
        mouse.clear();
        mouse.press(MouseButton::Right);
        app.update();
        assert_eq!(scale(&app), 50);
    }

    #[test]
    fn a_scripts_right_click_returns_the_interface_scale_to_its_default() {
        // A script's right-click marks the slider pressed where it points, as
        // its left click does; the right button makes it the reset, with
        // nothing held to set as the press ends.
        let (mut app, slider, _) = scale_slider();
        app.world_mut()
            .resource_mut::<OptionsState>()
            .options
            .set_level(Level::UiScale, 50);
        point(&mut app, slider, 125);
        app.world_mut()
            .resource_mut::<ButtonInput<MouseButton>>()
            .press(MouseButton::Right);
        app.update();
        assert_eq!(scale(&app), 100);
        app.world_mut().resource_mut::<Changes>().0.clear();
        // The right button held, then let go: nothing more is set.
        app.world_mut()
            .resource_mut::<ButtonInput<MouseButton>>()
            .clear();
        app.update();
        app.world_mut()
            .resource_mut::<ButtonInput<MouseButton>>()
            .release(MouseButton::Right);
        *app.world_mut().get_mut::<Interaction>(slider).unwrap() = Interaction::None;
        app.update();
        app.update();
        assert_eq!(scale(&app), 100);
        assert_eq!(app.world().resource::<Changes>().0, Vec::<u16>::new());
    }

    #[test]
    fn the_held_interface_scale_waits_for_the_left_button() {
        // The press can lose its pressed mark while the button still holds
        // it; the held size waits for the button.
        let (mut app, slider, label) = scale_slider();
        app.world_mut()
            .resource_mut::<ButtonInput<MouseButton>>()
            .press(MouseButton::Left);
        point(&mut app, slider, 175);
        app.update();
        *app.world_mut().get_mut::<Interaction>(slider).unwrap() = Interaction::None;
        app.world_mut()
            .get_mut::<RelativeCursorPosition>(slider)
            .unwrap()
            .normalized = None;
        app.update();
        assert_eq!(scale(&app), 100);
        assert_eq!(app.world().get::<Text>(label).unwrap().0, "175 %");
        app.world_mut()
            .resource_mut::<ButtonInput<MouseButton>>()
            .release(MouseButton::Left);
        app.update();
        assert_eq!(scale(&app), 175);
        assert_eq!(app.world().resource::<Changes>().0, [175]);
    }

    #[test]
    fn camera_key_rows_offer_editable_bindings_and_show_the_captured_key() {
        use crate::keys::{Act, bindings};
        let mut app = crate::testing::app();
        app.world_mut()
            .resource_mut::<crate::windows::Shown>()
            .open(WindowId::Options);
        app.world_mut().resource_mut::<KeyFilter>().0 = Some("Camera".to_owned());
        let list = app
            .world_mut()
            .spawn((
                Node::default(),
                ListRows {
                    listing: Listing::Keys,
                    columns: vec![180.0, 90.0, 90.0],
                    filled: false,
                    filter: None,
                },
            ))
            .id();
        app.add_systems(Update, (bindings::capture, fill_lists).chain());
        app.update();
        // Free Camera, its up and down, and the look keys.
        assert_eq!(app.world().get::<Children>(list).unwrap().len(), 6);
        let world = app.world_mut();
        let mut cells = world.query::<(Entity, &bindings::Assignment, &Text)>();
        let (button, _, text) = cells
            .iter(world)
            .find(|(_, cell, _)| cell.act == Act::FreeCamera && cell.slot == 0)
            .unwrap();
        assert_eq!(text.0, "");
        crate::clicks::testing::click(&mut app, button);
        let world = app.world_mut();
        assert!(
            world
                .query::<&Text>()
                .iter(world)
                .any(|text| text.0 == "Press key...")
        );
        world
            .resource_mut::<ButtonInput<KeyCode>>()
            .press(KeyCode::F8);
        app.update();
        let world = app.world_mut();
        assert!(
            world
                .query::<(&bindings::Assignment, &Text)>()
                .iter(world)
                .any(|(cell, text)| cell.act == Act::FreeCamera
                    && cell.slot == 0
                    && text.0 == "F8")
        );
    }

    #[test]
    fn a_scripted_press_lands_where_the_setting_is() {
        let slider = SkinSlider {
            sets: Sets::Level(Level::MaxFps),
            width: 100.0,
            thumb: 10.0,
            held: None,
        };
        for fraction in [0.0, 0.25, 1.0] {
            assert!((slider.fraction(slider.across(fraction)) - fraction).abs() < 1e-6);
        }
    }

    #[test]
    fn the_thumbs_middle_follows_the_pointer() {
        let slider = SkinSlider {
            sets: Sets::Level(Level::ClipPlane),
            width: 100.0,
            thumb: 10.0,
            held: None,
        };
        // The pointer at the left edge holds the thumb against it.
        assert!(slider.fraction(-0.5) < 0.0);
        assert_eq!(Level::ClipPlane.at(slider.fraction(-0.5)), 0);
        // Halfway across is halfway along.
        assert!((slider.fraction(0.0) - 0.5).abs() < 1e-6);
        assert_eq!(Level::ClipPlane.at(slider.fraction(0.5)), 100);
    }

    #[test]
    fn only_the_controls_the_client_keeps_something_for_are_wired() {
        assert_eq!(
            slider_sets(Some("ODP_MaxFPSSlider"), WindowId::Options),
            Some(Sets::Level(Level::MaxFps))
        );
        assert_eq!(
            slider_sets(Some("OGP_SoundVolumeSlider"), WindowId::Options),
            Some(Sets::Level(Level::SoundVolume))
        );
        assert_eq!(
            slider_sets(Some("OGP_SoundRealismSlider"), WindowId::Options),
            Some(Sets::Level(Level::SoundRealism))
        );
        assert_eq!(
            slider_sets(Some("OGP_MusicVolumeSlider"), WindowId::Options),
            Some(Sets::Level(Level::MusicVolume))
        );
        assert_eq!(
            slider_sets(Some("ODP_GammaSlider"), WindowId::Options),
            Some(Sets::Level(Level::Gamma))
        );
        assert_eq!(
            slider_sets(Some("ODP_MaxFPSSlider"), WindowId::Inventory),
            None
        );
        assert_eq!(
            slider_sets(Some(QUANTITY_SLIDER), WindowId::Quantity),
            Some(Sets::Quantity)
        );
        assert_eq!(slider_sets(Some(QUANTITY_SLIDER), WindowId::Options), None);
        assert!(matches!(
            value_label("OMP_MouseSensitivityValueLabel", WindowId::Options),
            Some(ValueLabel::Shows(Level::MouseSensitivity))
        ));
        assert!(matches!(
            value_label("ODP_GammaValueLabel", WindowId::Options),
            Some(ValueLabel::Shows(Level::Gamma))
        ));
        assert!(value_label("ODP_GammaLabel", WindowId::Options).is_none());
        assert_eq!(
            choosing(Some(KEY_FILTER), WindowId::Options),
            Some(Choosing::KeyFilter)
        );
        assert_eq!(
            choosing(Some("ODP_SkyCombobox"), WindowId::Options),
            Some(Choosing::Display(DisplayChoice::Sky))
        );
        assert_eq!(
            choosing(
                Some("ADOW_SkyReflectionSizeCombobox"),
                WindowId::AdvancedDisplay
            ),
            Some(Choosing::Display(DisplayChoice::SkyReflectionSize))
        );
        assert_eq!(
            slider_sets(Some("ADOW_ActorClipPlaneSlider"), WindowId::AdvancedDisplay),
            Some(Sets::Level(Level::ActorClipPlane))
        );
        assert_eq!(
            choosing(Some("OGP_FontSelector"), WindowId::Options),
            Some(Choosing::Font)
        );
        assert_eq!(
            choosing(Some("BugTypes"), WindowId::BugReport),
            Some(Choosing::BugType)
        );
        assert_eq!(choosing(Some("BugTypes"), WindowId::Options), None);
        assert_eq!(
            listing(Some(KEY_LIST), WindowId::Options),
            Some(Listing::Keys)
        );
        assert_eq!(
            listing(Some("OFP_FilterList"), WindowId::Options),
            Some(Listing::FilterCategories)
        );
        assert_eq!(listing(Some("FilterList"), WindowId::Inventory), None);
        assert_eq!(
            listing(Some("MemberList"), WindowId::Guild),
            Some(Listing::Guild)
        );
        assert_eq!(listing(Some("NoteList"), WindowId::Guild), None);
        assert_eq!(listing(Some("TributeList"), WindowId::Guild), None);
    }

    #[test]
    fn a_click_on_the_number_box_lets_the_player_type_the_amount() {
        use eq_client_core::money::{Coin, CoinPlace};
        let mut app = crate::testing::app();
        app.add_systems(Update, (type_amount, show_amount).chain());
        let number_box = app
            .world_mut()
            .spawn((Button, AmountBox, Interaction::None))
            .id();
        let number = app.world_mut().spawn((Amount, Text::default())).id();
        crate::online::testing::news(
            &mut app.world_mut().resource_mut::<crate::online::OnlineState>(),
            [eq_client_core::WorldEvent::Coins(eq_client_core::Coins {
                gold: 40,
                ..Default::default()
            })],
        );
        app.world_mut()
            .resource_mut::<InventoryState>()
            .select_coins(CoinPlace::Purse, Coin::Gold, 40);
        let press = |app: &mut App, key: KeyCode| {
            app.world_mut()
                .resource_mut::<ButtonInput<KeyCode>>()
                .press(key);
            app.update();
            app.world_mut()
                .resource_mut::<ButtonInput<KeyCode>>()
                .reset_all();
        };
        let click = |app: &mut App| {
            *app.world_mut().get_mut::<Interaction>(number_box).unwrap() = Interaction::Pressed;
            app.update();
        };
        let shown = |app: &App| app.world().get::<Text>(number).unwrap().0.clone();
        let picked = |app: &App| app.world().resource::<InventoryState>().picked();
        let counting = |app: &App| app.world().resource::<Typing>().counting;
        // Keys belong to the game until the box is clicked.
        press(&mut app, KeyCode::Digit1);
        assert_eq!(picked(&app), Some((40, 40)));
        assert_eq!(shown(&app), "40");
        click(&mut app);
        assert!(counting(&app));
        let mut keys = bevy::ecs::system::SystemState::<crate::keys::Keys>::new(app.world_mut());
        assert!(!keys.get(app.world()).unwrap().focused());
        assert_eq!(shown(&app), "40|");
        // Typing goes on from the number's end.
        press(&mut app, KeyCode::Backspace);
        press(&mut app, KeyCode::Backspace);
        assert_eq!(shown(&app), "|");
        press(&mut app, KeyCode::Numpad1);
        press(&mut app, KeyCode::Digit2);
        assert_eq!(picked(&app), Some((12, 40)));
        assert_eq!(shown(&app), "12|");
        // Escape gives the keyboard back, and nothing else takes it.
        press(&mut app, KeyCode::Escape);
        assert!(!counting(&app));
        assert!(app.world().resource::<Typing>().escape_consumed);
        assert_eq!(shown(&app), "12");
        // Enter accepts the number: the coins go to the cursor.
        click(&mut app);
        press(&mut app, KeyCode::Enter);
        assert!(!counting(&app));
        assert!(picked(&app).is_none());
        let taken = app
            .world_mut()
            .resource_mut::<InventoryState>()
            .take_coins()
            .unwrap();
        assert_eq!((taken.coin, taken.amount), (Coin::Gold, 12));
    }

    #[test]
    fn the_filters_names_choose_their_groups_and_all_chooses_none() {
        assert_eq!(
            KeyGroup::named("Spell casting"),
            Some(KeyGroup::SpellCasting)
        );
        assert_eq!(KeyGroup::named("Hotbar 1"), Some(KeyGroup::Hotbar(1)));
        assert_eq!(KeyGroup::named("All"), None);
        // The key list keeps every act under one of the filter's groups.
        let keys = KeyMap::default();
        for (act, _) in keys.assignments() {
            let group = act.group();
            assert!(!act.command().is_empty(), "{act:?}");
            assert!(
                [
                    "Movement",
                    "Commands",
                    "Spell casting",
                    "Target",
                    "Camera",
                    "Chat",
                    "UI",
                    "Hotbar 1",
                ]
                .iter()
                .any(|name| KeyGroup::named(name) == Some(group)),
                "{act:?}"
            );
        }
    }
}
