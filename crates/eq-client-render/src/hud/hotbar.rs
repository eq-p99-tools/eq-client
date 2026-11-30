//! The hotbar's bindings, kept per character; activating a binding uses the
//! normal command validators.
use crate::profile_files::CharacterProfile;
use crate::theme::{self, Size};
use bevy::prelude::*;
use eq_client_core::{
    hotbar::{Hotbar, Pages},
    qol::Fix,
    world::ClientWorld,
};
use std::time::Instant;
pub(crate) mod carry;
mod item_art;
#[cfg(test)]
mod item_tests;
pub(crate) mod page;
pub(crate) mod scripts;
pub(crate) use carry::{Pickable, Source};

pub(crate) use eq_client_core::hotbar::Binding as Action;
pub(crate) use item_art::update as item_artwork;

#[derive(Resource)]
pub(crate) struct Bindings(pub(crate) [Option<Action>; 10], page::State, scripts::Files);

impl Default for Bindings {
    fn default() -> Self {
        Self(
            Hotbar::default().0,
            page::State::default(),
            scripts::Files::default(),
        )
    }
}

pub(crate) use crate::profile_files::Store;

/// One file owner shared by the load before input and save after input.
#[derive(Resource, Default)]
pub(crate) struct Files(Store);

/// Apply profile changes before page and action routing. The later persistence
/// system shares the same file owner and saves this frame's binding edits.
pub(crate) fn prepare(
    settings: Res<crate::ViewerSettings>,
    profile: Res<crate::profile_files::Profile>,
    bindings: ResMut<Bindings>,
    files: ResMut<Files>,
) {
    persist(settings, profile, bindings, files);
}

/// Loads the hotbar of whoever is playing, and saves a change to their own
/// file. A character with no file of their own starts from the official
/// client's hotbuttons, read from their ini in the installation, or from
/// the defaults; before a character enters, the defaults stand.
#[allow(clippy::needless_pass_by_value)] // Bevy system parameters are value wrappers.
pub(crate) fn persist(
    settings: Res<crate::ViewerSettings>,
    profile: Res<crate::profile_files::Profile>,
    mut bindings: ResMut<Bindings>,
    mut files: ResMut<Files>,
) {
    let store = &mut files.0;
    store.retry(Instant::now());
    if store.loaded && store.profile == profile.key() {
        if bindings.is_changed() {
            save(store, &bindings);
        }
        return;
    }
    if store.loaded {
        save(store, &bindings);
    } else {
        store.open(settings.0.settings_directory.as_ref());
    }
    store.profile = profile.key();
    let Some(CharacterProfile { world, character }) = store.profile.clone() else {
        bindings.load(&Pages::default());
        store.loaded_text(String::new());
        return;
    };
    let profile = CharacterProfile { world, character };
    let saved = match store.read_result(&crate::profile_files::exact_name("hotbar", &profile)) {
        Ok(Some(text)) => Some(text),
        Ok(None) => store
            .read(&legacy_file_name(&profile))
            .map(|text| legacy_pages(&text).text()),
        Err(error) => {
            warn!("Could not read the character's hotbar: {error}");
            None
        }
    };
    let hotbar = saved.as_ref().map_or_else(
        || {
            settings
                .0
                .official_settings()
                .and_then(|official| {
                    Pages::official(&official.hotbutton_pages(&profile.character, &profile.world))
                })
                .unwrap_or_default()
        },
        |text| Pages::read(text, Pages::default()),
    );
    bindings.load(&hotbar);
    bindings.2 = scripts::Files::read(saved.as_deref().unwrap_or_default());
    store.loaded_text(bindings.text());
}

/// Writes the hotbar to the profile's file when it changed since last time.
fn save(store: &mut Store, bindings: &Bindings) {
    let Some(profile) = &store.profile else {
        return;
    };
    let name = crate::profile_files::exact_name("hotbar", profile);
    store.save(name, bindings.text(), Instant::now());
}

fn legacy_file_name(profile: &CharacterProfile) -> String {
    crate::profile_files::name("hotbar", "hotbar.txt", Some(profile))
}

/// Preserve older bindings; legacy files cannot prove social/script ownership.
fn legacy_pages(text: &str) -> Pages {
    let mut pages = Pages::read(text, Pages::default());
    for page in &mut pages.0 {
        for slot in &mut page.0 {
            if matches!(slot, Some(Action::Social(_) | Action::Script(_))) {
                *slot = None;
            }
        }
    }
    pages
}

impl Bindings {
    /// Resolves the current gem binding without retaining a previously memorized spell.
    pub(crate) fn gem(&self, slot: usize) -> Option<usize> {
        match self.0.get(slot).copied().flatten()? {
            Action::Gem(gem) => Some(usize::from(gem)),
            Action::Sit
            | Action::Stand
            | Action::Item { .. }
            | Action::Ability(_)
            | Action::KnightAbility(_)
            | Action::Discipline(_)
            | Action::Attack
            | Action::RangedAttack
            | Action::Camp
            | Action::Invite
            | Action::Follow
            | Action::Disband
            | Action::Social(_)
            | Action::Script(_) => None,
        }
    }
}

#[derive(Component)]
pub(crate) struct Slot(pub usize);
#[derive(Component)]
pub(crate) struct Caption(pub usize);
/// A slot's words, centred in its button, for what it holds with no
/// picture: Sit, Stand, Melee Attack, Camp, the group's kinds and the
/// abilities.
#[derive(Component)]
pub(crate) struct Words(pub usize);
/// The size a slot's words are drawn at now, and whether that size fits
/// yet ([`fit_words`]); the words stay hidden until it does.
#[derive(Component, Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct Fit {
    size: Size,
    settled: bool,
}

impl Default for Fit {
    fn default() -> Self {
        Self {
            size: WORDS_LARGEST,
            settled: false,
        }
    }
}

/// The size a slot's words start from, before [`fit_words`] steps them down
/// to fit the button.
const WORDS_LARGEST: Size = Size::Heading;
#[derive(Component)]
pub(crate) struct Hint;

/// Builds ten bound action buttons in the requested five-by-two layout.
pub(super) fn spawn(commands: &mut Commands, root: Entity) {
    let frame = super::panel(commands, root, 244.0);
    crate::windows::titled(commands, frame, crate::windows::WindowId::Actions);
    for (row_index, keys) in [["1", "2", "3", "4", "5"], ["6", "7", "8", "9", "0"]]
        .into_iter()
        .enumerate()
    {
        let row = super::row(commands, frame, 4.0);
        for (column, key) in keys.into_iter().enumerate() {
            let index = row_index * 5 + column;
            let button = super::slot(commands, row, key, 40.0, true);
            commands
                .entity(button)
                .insert((
                    Button,
                    Slot(index),
                    Pickable(Source::Slot(index)),
                    crate::outbox::Needs::Nothing,
                ))
                .with_children(|button| contents(button, index, None));
        }
    }
    page::spawn(commands, frame);
    let hint = super::label(commands, frame, "", Size::Caption, theme::INK);
    commands.entity(hint).insert((
        Hint,
        Node {
            height: px(52),
            overflow: Overflow::clip(),
            ..default()
        },
    ));
}

/// What a slot's button shows of what it holds: the spell's icon or the
/// item's picture, a caption in the corner, or the words of a kind with no
/// picture centred in the button. In the skin's Hot Button window a picture
/// goes where the skin puts the button's own (`place`: its left, top and
/// size); in the client's own window, 30 pixels just inside the button.
pub(crate) fn contents(
    button: &mut ChildSpawnerCommands,
    index: usize,
    place: Option<(f32, f32, f32)>,
) {
    let spell = crate::spell_icons::Source::Action(index);
    if let Some((left, top, size)) = place {
        button.spawn(crate::spell_icons::artwork_at(spell, (left, top), size));
        button.spawn(item_art::artwork(index, (left, top, size)));
    } else {
        button.spawn(crate::spell_icons::artwork(spell, 30.0));
        button.spawn(item_art::artwork(index, (4.0, 4.0, 30.0)));
    }
    button.spawn((
        Caption(index),
        theme::text("", Size::Caption, theme::INK),
        Node {
            position_type: PositionType::Absolute,
            bottom: px(1),
            right: px(2),
            ..default()
        },
        bevy::ui::FocusPolicy::Pass,
    ));
    button
        .spawn((
            Node {
                position_type: PositionType::Absolute,
                left: px(0),
                top: px(0),
                width: percent(100),
                height: percent(100),
                justify_content: JustifyContent::Center,
                align_items: AlignItems::Center,
                ..default()
            },
            bevy::ui::FocusPolicy::Pass,
        ))
        .with_child((
            Words(index),
            Fit::default(),
            Visibility::Hidden,
            theme::text("", WORDS_LARGEST, theme::INK),
            TextLayout::new(Justify::Center, LineBreak::WordBoundary),
            bevy::ui::FocusPolicy::Pass,
        ));
}

/// The first of the ten slots whose action the keys freshly pressed.
fn slot_pressed(keys: &crate::keys::Keys, act: fn(u8) -> crate::keys::Act) -> Option<usize> {
    (0..10u8)
        .find(|slot| keys.pressed(act(*slot)))
        .map(usize::from)
}

/// Resolves a slot's key or a click on its button into a typed action.
pub(crate) fn requested(
    keys: &crate::keys::Keys,
    bindings: &Bindings,
    clicks: &crate::clicks::Clicks<Slot>,
) -> Option<Action> {
    let (slot, _) = requested_slot(keys, clicks)?;
    bindings.0.get(slot).copied().flatten()
}

/// The requested slot and its keyboard action, if it came from a key.
pub(crate) fn requested_slot(
    keys: &crate::keys::Keys,
    clicks: &crate::clicks::Clicks<Slot>,
) -> Option<(usize, Option<crate::keys::Act>)> {
    clicks.iter().next().map(|slot| (slot.0, None)).or_else(|| {
        let slot = slot_pressed(keys, crate::keys::Act::Slot)?;
        let key = crate::keys::Act::Slot(u8::try_from(slot).ok()?);
        Some((slot, Some(key)))
    })
}

/// The slash command a binding runs, as its Actions window button runs it:
/// the one table for both. None for a kind that sends its own request (a
/// gem's spell, an item, an ability, melee attack).
pub(crate) const fn command(action: Action) -> Option<&'static str> {
    match action {
        Action::Sit => Some("/sit"),
        Action::Stand => Some("/stand"),
        Action::RangedAttack => Some("/ranged"),
        Action::KnightAbility(eq_client_core::knights::KnightAbility::HarmTouch) => {
            Some("/harmtouch")
        }
        Action::KnightAbility(eq_client_core::knights::KnightAbility::LayOnHands) => {
            Some("/layonhands")
        }
        Action::Camp => Some("/camp"),
        Action::Invite => Some("/invite"),
        Action::Follow => Some("/follow"),
        Action::Disband => Some("/disband"),
        Action::Gem(_)
        | Action::Item { .. }
        | Action::Ability(_)
        | Action::Discipline(_)
        | Action::Attack
        | Action::Social(_)
        | Action::Script(_) => None,
    }
}

/// Ctrl+number binds what the control under the pointer gives the action
/// bar, as a hold would pick it up ([`Source::binding`]); Ctrl+Shift+number
/// empties the slot.
#[allow(clippy::needless_pass_by_value)]
pub(crate) fn update(
    keys: crate::keys::Keys,
    controls: Query<(&Interaction, &Pickable)>,
    (online, choices): (
        Res<crate::online::OnlineState>,
        Res<crate::abilities::Choices>,
    ),
    mut bindings: ResMut<Bindings>,
) {
    if let Some(index) = slot_pressed(&keys, crate::keys::Act::ClearSlot) {
        bindings.0[index] = None;
    } else if let Some(index) = slot_pressed(&keys, crate::keys::Act::BindSlot)
        && let Some(binding) = controls
            .iter()
            .filter(|(interaction, _)| **interaction != Interaction::None)
            .find_map(|(_, pickable)| pickable.0.binding(online.world(), &bindings, &choices))
    {
        bindings.0[index] = Some(binding);
    }
}

/// A slot's button, as the client draws it or as the skin does: the
/// client's own shows readiness in its fill, the skin's in its disabled
/// look and what it holds in its tooltip.
type SlotButtons<'w, 's> = Query<
    'w,
    's,
    (
        Entity,
        &'static Interaction,
        &'static Slot,
        Option<&'static mut BackgroundColor>,
        (Has<crate::skinned::SkinButton>, Has<crate::skinned::Greyed>),
        Option<&'static mut crate::tooltip::Tooltip>,
    ),
>;

/// The hotbar's texts: a slot's corner caption or centred words, and the
/// window's detail line.
type Labels<'w, 's> = Query<
    'w,
    's,
    (
        &'static mut Text,
        Option<&'static Caption>,
        Option<&'static Words>,
        Option<&'static Hint>,
        Option<&'static page::Number>,
    ),
>;

/// Presents current bindings, spell identity and cooldowns independently of keyboard focus.
#[allow(clippy::needless_pass_by_value)]
pub(crate) fn presentation(
    mut commands: Commands,
    bindings: Res<Bindings>,
    (online, options): (
        Res<crate::online::OnlineState>,
        Res<crate::options::OptionsState>,
    ),
    (names, map): (Res<crate::spellbook::SpellNames>, Res<crate::keys::KeyMap>),
    socials: Option<Res<crate::socials::State>>,
    mut slots: SlotButtons,
    mut labels: Labels,
) {
    let now = std::time::Instant::now();
    let inventory = online.world().inventory();
    let qol = &options.options.qol;
    let hovered = slots
        .iter()
        .find(|(_, interaction, ..)| **interaction != Interaction::None)
        .map(|(_, _, slot, ..)| slot.0);
    for (entity, interaction, slot, color, (skinned, greyed), tooltip) in &mut slots {
        let gem = bindings.gem(slot.0).and_then(|gem| u8::try_from(gem).ok());
        let spell = gem.and_then(|gem| online.world().gem(usize::from(gem)));
        let missing_item = match bindings.0[slot.0] {
            Some(Action::Item { slot, id }) => bound_item(inventory, (slot, id), qol).is_none(),
            _ => false,
        };
        let missing_social = match bindings.0[slot.0] {
            Some(Action::Social(id)) => socials
                .as_deref()
                .and_then(|socials| socials.name(id))
                .is_none(),
            _ => false,
        };
        let empty = missing_item
            || missing_social
            || bindings.0[slot.0].is_none()
            || (bindings.gem(slot.0).is_some() && spell.is_none());
        let ability_waits = match bindings.0[slot.0] {
            Some(Action::Ability(ability)) => online.world().ability_wait(ability, now).is_some(),
            Some(Action::KnightAbility(_)) => online
                .world()
                .casting()
                .knight_wait(now)
                .is_some_and(|wait| !wait.is_zero()),
            Some(Action::Discipline(spell)) => {
                crate::disciplines::waits(online.world(), &names, spell, now)
            }
            _ => false,
        };
        let waiting = ability_waits
            || gem.zip(spell).is_some_and(|(gem, id)| {
                online.world().casting().pending.is_some()
                    || online.world().casting().cast.is_some()
                    || online.world().book_request_pending()
                    || !online
                        .world()
                        .casting()
                        .gem_wait(gem, id, names.linked_timer(id), now)
                        .is_some_and(|wait| wait.is_zero())
            });
        if skinned {
            let detail = (*interaction != Interaction::None).then(|| {
                let world = (online.world(), qol);
                hovered_detail(&bindings, Some(slot.0), world, (&names, &map), now)
            });
            present_skinned(&mut commands, entity, (waiting, greyed), tooltip, detail);
        } else if let Some(mut color) = color {
            color.0 = theme::readiness(*interaction != Interaction::None, empty, waiting);
        }
    }
    for (mut text, caption, words, hint, page) in &mut labels {
        // Written only when they change, so `fit_words` sees a change.
        let wanted = match (caption, words) {
            (Some(caption), _) => Some(faces(bindings.0[caption.0], online.world(), &names).0),
            (_, Some(words)) => {
                let action = bindings.0[words.0];
                if matches!(action, Some(Action::Script(_))) {
                    None // The runner's presentation owns this label, including idle.
                } else {
                    Some(if let Some(Action::Social(id)) = action {
                        socials
                            .as_deref()
                            .and_then(|socials| socials.name(id))
                            .unwrap_or("Social")
                            .to_owned()
                    } else {
                        faces(action, online.world(), &names).1
                    })
                }
            }
            _ => None,
        };
        if let Some(wanted) = wanted
            && text.0 != wanted
        {
            text.0 = wanted;
        }
        if hint.is_some() {
            text.0 = hovered_detail(
                &bindings,
                hovered,
                (online.world(), qol),
                (&names, &map),
                now,
            );
        }
        if page.is_some() {
            text.0 = (bindings.page() + 1).to_string();
        }
    }
}

/// A skinned slot's button: it lights itself under the pointer and shows a
/// running timer in its disabled look. The skin has no detail line, so the
/// hovered button's tooltip says what the client's own window says there,
/// in place of the skin's fixed words, written only when it changes.
fn present_skinned(
    commands: &mut Commands,
    entity: Entity,
    (waiting, greyed): (bool, bool),
    tooltip: Option<Mut<crate::tooltip::Tooltip>>,
    detail: Option<String>,
) {
    if waiting && !greyed {
        commands.entity(entity).insert(crate::skinned::Greyed);
    } else if !waiting && greyed {
        commands.entity(entity).remove::<crate::skinned::Greyed>();
    }
    match (tooltip, detail) {
        (Some(mut tooltip), Some(detail)) if tooltip.0 != detail => tooltip.0 = detail,
        (None, Some(detail)) => {
            commands
                .entity(entity)
                .insert(crate::tooltip::Tooltip(detail));
        }
        _ => {}
    }
}

/// Where a slot's button puts its words: in the corner, over a gem's spell
/// icon or an item's picture, or as the small mark of an empty slot or gem;
/// or centred in the button for a kind with no picture. Centred and sized
/// to fit, as Adam chose (10-20); what the official client draws on such a
/// hotbutton is not checked.
fn faces(
    action: Option<Action>,
    world: &ClientWorld,
    names: &crate::spellbook::SpellNames,
) -> (String, String) {
    let words = caption_text(action, world, names);
    match action {
        Some(Action::Gem(_) | Action::Item { .. }) | None => (words, String::new()),
        Some(
            Action::Sit
            | Action::Stand
            | Action::Ability(_)
            | Action::KnightAbility(_)
            | Action::Discipline(_)
            | Action::Attack
            | Action::RangedAttack
            | Action::Camp
            | Action::Invite
            | Action::Follow
            | Action::Disband
            | Action::Social(_)
            | Action::Script(_),
        ) => (String::new(), words),
    }
}

/// A slot's centred words, with the size they are drawn at, what Bevy
/// measured of them, and the node they are centred in.
type SlotWords<'w, 's> = Query<
    'w,
    's,
    (
        Ref<'static, Text>,
        &'static mut Fit,
        &'static mut TextFont,
        &'static mut Visibility,
        &'static bevy::text::TextLayoutInfo,
        &'static ChildOf,
    ),
    With<Words>,
>;

/// Draws each slot's words as large as fits its button, measured while
/// hidden and shown once at their final size: from [`WORDS_LARGEST`] down the
/// type scale, a step a frame while Bevy's measured text is wider or taller
/// than the button, and hidden again from the largest when the words change.
/// A button not laid out yet (a hidden window) waits until it is.
#[allow(clippy::needless_pass_by_value)] // Bevy system parameters are value wrappers.
pub(crate) fn fit_words(mut words: SlotWords, areas: Query<&ComputedNode>) {
    for (text, mut fit, mut font, mut visibility, measured, parent) in &mut words {
        if text.is_changed() {
            fit.set_if_neq(Fit::default());
        } else if !fit.settled {
            let Ok(area) = areas.get(parent.parent()) else {
                continue;
            };
            let room = area.size * area.inverse_scale_factor();
            if room.x <= 0.0 || room.y <= 0.0 {
                continue;
            }
            let over = measured.size.x > room.x + 0.5 || measured.size.y > room.y + 0.5;
            match fit.size.smaller() {
                Some(smaller) if over => fit.size = smaller,
                _ => fit.settled = true,
            }
        }
        if font.font_size != theme::font(fit.size).font_size {
            *font = theme::font(fit.size);
        }
        visibility.set_if_neq(if fit.settled {
            Visibility::Inherited
        } else {
            Visibility::Hidden
        });
    }
}

/// The words a slot's button shows for what it holds, which a hotkey with
/// no picture shows on the cursor too.
pub(crate) fn caption_text(
    action: Option<Action>,
    world: &ClientWorld,
    names: &crate::spellbook::SpellNames,
) -> String {
    match action {
        Some(Action::Gem(gem)) if world.gem(usize::from(gem)).is_some() => {
            format!("G{}", gem + 1)
        }
        Some(Action::Sit) => "Sit".into(),
        Some(Action::Stand) => "Stand".into(),
        Some(Action::Item { .. }) => "Item".into(),
        Some(Action::Ability(ability)) => ability.name().into(),
        Some(Action::KnightAbility(ability)) => ability.name().into(),
        Some(Action::Discipline(spell)) => crate::disciplines::name(names, spell),
        Some(Action::Attack) => "Attack".into(),
        Some(Action::RangedAttack) => "Ranged".into(),
        Some(Action::Camp) => "Camp".into(),
        Some(Action::Invite) => "Invite".into(),
        Some(Action::Follow) => "Follow".into(),
        Some(Action::Disband) => "Disband".into(),
        Some(Action::Social(_)) => "Social".into(),
        Some(Action::Script(_)) => "Script".into(),
        Some(Action::Gem(_)) | None => "-".into(),
    }
}

/// What the hovered slot holds, for the window's detail line.
fn hovered_detail(
    bindings: &Bindings,
    hovered: Option<usize>,
    (world, qol): (&ClientWorld, &eq_client_core::qol::Settings),
    (names, map): (&crate::spellbook::SpellNames, &crate::keys::KeyMap),
    now: std::time::Instant,
) -> String {
    let inventory = world.inventory();
    match hovered.and_then(|index| bindings.0[index]) {
        Some(Action::Gem(gem)) => match world.gem(usize::from(gem)) {
            Some(spell) => {
                let status = if world.casting().pending.is_some() {
                    "Awaiting cast acknowledgement".into()
                } else if world.casting().cast.is_some() {
                    "Casting".into()
                } else {
                    let remaining =
                        world
                            .casting()
                            .gem_wait(gem, spell, names.linked_timer(spell), now);
                    match remaining {
                        Some(wait) if wait.is_zero() => "Uses current target".into(),
                        Some(wait) => format!("Available in {:.1}s", wait.as_secs_f32()),
                        None => "Awaiting spell timing data".into(),
                    }
                };
                format!("{}\n{}\n{status}", names.label(spell), names.details(spell))
            }
            None => super::empty_gem(gem, map),
        },
        Some(Action::Sit) => "Sit down".into(),
        Some(Action::Stand) => "Stand up".into(),
        Some(Action::Attack) => "Melee attack\nTurns auto attack on or off".into(),
        Some(Action::RangedAttack) => {
            "Ranged attack\nFires or throws once at the current target".into()
        }
        Some(Action::Camp) => "Camp\nSits down and leaves the world".into(),
        Some(Action::Invite) => "Invite\nInvites the target into your group".into(),
        Some(Action::Follow) => "Follow\nFollows your target, a member of your group".into(),
        Some(Action::Disband) => "Disband\nLeaves your group, or declines an invitation".into(),
        Some(Action::KnightAbility(ability)) => match world.casting().knight_wait(now) {
            Some(wait) if !wait.is_zero() => {
                // The server's own long reuse, for display only: the press
                // still goes once the program's local wait is over, and the
                // server decides (R49-29 b). This label is this client's.
                let estimated = match world.casting().knight_reuse_source() {
                    Some(eq_client_core::knights::ReuseSource::LocalEstimate) => " (estimated)",
                    Some(eq_client_core::knights::ReuseSource::Profile) | None => "",
                };
                format!(
                    "{}\nServer reuse {:.0}s{estimated}",
                    ability.name(),
                    wait.as_secs_f32().ceil()
                )
            }
            Some(_) => format!("{}\nUses the selected target", ability.name()),
            None => format!("{}\nRecovery unknown", ability.name()),
        },
        Some(Action::Discipline(spell)) => crate::disciplines::detail(world, names, spell, now),
        Some(Action::Social(_)) => "Social\nRuns the saved command lines".into(),
        Some(Action::Script(id)) => bindings.script_detail(id),
        Some(Action::Ability(ability)) => match world.ability_wait(ability, now) {
            Some(wait) => format!(
                "{}\nAvailable in {:.0}s",
                ability.name(),
                wait.as_secs_f32().ceil()
            ),
            None => format!("{}\nReady", ability.name()),
        },
        Some(Action::Item { slot, id }) => bound_item(inventory, (slot, id), qol).map_or_else(
            || {
                format!(
                    "Bound item unavailable\n{}; rebind after moving it",
                    slot.label()
                )
            },
            |item| {
                format!(
                    "{}\n{}; uses the current target or yourself",
                    item.details.name,
                    slot.label()
                )
            },
        ),
        None if hovered.is_some() => "Unassigned".into(),
        None => String::new(),
    }
}

/// The item a slot binding uses: what its place holds, if that has a click
/// effect, and never a different item later put in that place
/// ([`Fix::HotbarItemGuard`]).
fn bound_item<'a>(
    inventory: &'a eq_client_core::inventory::Inventory,
    (slot, id): (eq_client_core::inventory::InventorySlot, u32),
    qol: &eq_client_core::qol::Settings,
) -> Option<&'a eq_client_core::inventory::InventoryItem> {
    let guards = qol.on(Fix::HotbarItemGuard);
    inventory
        .items()
        .get(&slot)
        .filter(|item| (!guards || item.details.id == id) && item.activation.effect.is_some())
}

/// What a slot needs of the session for what it holds, as the command it
/// sends needs it (`ClientCommand::capability`): sitting and standing are
/// moves, an ability is one the server type lists, a gem's spell or an
/// item's click effect is a cast, melee attack is combat, camping is
/// camping, and inviting, following and disbanding are grouping. An empty
/// slot needs nothing.
pub(crate) fn need(action: Option<Action>) -> crate::outbox::Needs {
    use crate::outbox::Needs;
    use eq_client_core::Capability;
    match action {
        None | Some(Action::Social(_) | Action::Script(_)) => Needs::Nothing,
        Some(Action::Sit | Action::Stand) => Needs::Capability(Capability::Posture),
        Some(Action::Ability(ability)) => Needs::Ability(ability),
        Some(Action::KnightAbility(ability)) => Needs::KnightAbility(ability),
        Some(Action::Discipline(spell)) => Needs::Discipline(spell),
        Some(Action::Gem(_) | Action::Item { .. }) => Needs::Capability(Capability::Casting),
        Some(Action::Attack) => Needs::Capability(Capability::Combat),
        Some(Action::RangedAttack) => Needs::Capability(Capability::RangedCombat),
        Some(Action::Camp) => Needs::Capability(Capability::Camping),
        Some(Action::Invite | Action::Follow | Action::Disband) => {
            Needs::Capability(Capability::Grouping)
        }
    }
}

/// Keeps what each slot needs of the session in step with its binding, in
/// the client's own bar and in the skin's alike ([`need`]).
#[allow(clippy::needless_pass_by_value)] // Bevy system parameters are value wrappers.
pub(crate) fn needs(bindings: Res<Bindings>, mut slots: Query<(&Slot, &mut crate::outbox::Needs)>) {
    for (slot, mut needs) in &mut slots {
        let wanted = need(bindings.0[slot.0]);
        if *needs != wanted {
            *needs = wanted;
        }
    }
}

/// Item shortcuts share inventory validation, request IDs, cursor rules and worker feedback.
#[allow(clippy::needless_pass_by_value, clippy::too_many_arguments)]
pub(crate) fn item_actions(
    keys: crate::keys::Keys,
    bindings: Res<Bindings>,
    clicks: crate::clicks::Clicks<Slot>,
    (online, options): (
        Res<crate::online::OnlineState>,
        Res<crate::options::OptionsState>,
    ),
    sender: Res<crate::outbox::Outbox>,
    mut chat: ResMut<crate::chat::ChatState>,
    mut inventory: ResMut<crate::inventory::InventoryState>,
    (spells, settings): (
        Res<crate::spellbook::SpellNames>,
        Res<crate::ViewerSettings>,
    ),
) {
    if !keys.focused() {
        return;
    }
    let Some(Action::Item { slot, id }) = requested(&keys, &bindings, &clicks) else {
        return;
    };
    // The inventory says its own refusals.
    if bound_item(online.world().inventory(), (slot, id), &options.options.qol).is_none() {
        chat.refuse("Bound item unavailable; rebind after moving it");
    } else {
        inventory.activate_shortcut(
            slot,
            (&online, &spells),
            &sender,
            online.world().target().selected,
            online.world().casting().holds_actions(),
            || {
                crate::invisibility::drop_before_cast(
                    online.world(),
                    &sender,
                    &spells,
                    settings.0.installed_client,
                )
            },
        );
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use eq_client_core::LeaveCommand;
    use eq_client_core::PostureCommand;
    use eq_client_core::combat::CombatCommand;
    use eq_client_core::{group::GroupCommand, stamp::Stamp};
    use eq_client_core::{knights::KnightAnswer, stamp::Admitted};

    #[test]
    fn a_slot_needs_what_its_binding_sends_and_an_empty_one_nothing() {
        use crate::outbox::Needs;
        use eq_client_core::{Capability, ClientCommand, Posture};
        assert_eq!(need(None), Needs::Nothing);
        for action in [Action::Sit, Action::Stand] {
            assert_eq!(need(Some(action)), Needs::Capability(Capability::Posture));
        }
        // Sitting and standing use the independent posture capability.
        let posture = ClientCommand::Posture(Stamp::now(1).on(PostureCommand::Set {
            spawn_id: 1,
            posture: Posture::Sitting,
        }));
        assert_eq!(posture.capability(), Some(Capability::Posture));
        let item = Action::Item {
            slot: eq_client_core::inventory::InventorySlot(22),
            id: 9,
        };
        for action in [Action::Gem(4), item] {
            assert_eq!(need(Some(action)), Needs::Capability(Capability::Casting));
        }
        let bash = eq_client_core::abilities::Ability::Bash;
        assert_eq!(need(Some(Action::Ability(bash))), Needs::Ability(bash));
    }

    #[test]
    fn the_actions_windows_kinds_need_what_their_commands_need() {
        use crate::outbox::Needs;
        use eq_client_core::ClientCommand;
        let created = std::time::Instant::now();
        let sent = [
            (
                Action::Attack,
                ClientCommand::Combat(
                    Stamp {
                        session_id: 1,
                        created,
                    }
                    .on(CombatCommand::AutoAttack { enabled: true }),
                ),
            ),
            (
                Action::Camp,
                ClientCommand::Leave(
                    Stamp {
                        session_id: 1,
                        created,
                    }
                    .on(LeaveCommand::Camp),
                ),
            ),
            (
                Action::Invite,
                ClientCommand::Group(Stamp::now(1).on(GroupCommand::Invite {
                    name: "Example".into(),
                })),
            ),
            (
                Action::Disband,
                ClientCommand::Group(Stamp::now(1).on(GroupCommand::Disband)),
            ),
        ];
        for (action, command) in sent {
            let capability = command.capability().unwrap();
            assert_eq!(
                need(Some(action)),
                Needs::Capability(capability),
                "{action:?}"
            );
        }
        // Following a player sends no request of its own; it needs a group.
        assert_eq!(
            need(Some(Action::Follow)),
            Needs::Capability(eq_client_core::Capability::Grouping)
        );
    }

    /// The viewer's app with a player in the world whose first gem holds a
    /// spell, the default hotbar, and the slots' words presented and fitted.
    fn words_app() -> App {
        let mut app = App::new();
        crate::keys::testing::install(&mut app);
        let mut online = crate::online::OnlineState::new(true);
        crate::online::testing::admit(&mut online, 1, crate::online::testing::player(1));
        crate::online::testing::spell(
            &mut online,
            eq_client_core::SpellUpdate::Slot {
                slot: 0,
                spell_id: 73,
                mode: 1,
            },
        );
        app.init_resource::<Bindings>()
            .init_resource::<crate::options::OptionsState>()
            .init_resource::<crate::spellbook::SpellNames>()
            .insert_resource(online)
            .add_systems(Update, (presentation, fit_words).chain());
        app
    }

    fn text(app: &App, entity: Entity) -> &str {
        &app.world().get::<Text>(entity).unwrap().0
    }

    #[test]
    fn a_kind_without_a_picture_shows_its_words_centred_and_a_picture_its_corner_tag() {
        let mut app = words_app();
        app.world_mut().resource_mut::<Bindings>().0[3] = None;
        let spawn = |app: &mut App, slot| {
            let corner = app.world_mut().spawn((Caption(slot), Text::default())).id();
            let words = app.world_mut().spawn((Words(slot), Text::default())).id();
            (corner, words)
        };
        let gem = spawn(&mut app, 0);
        let sit = spawn(&mut app, 8);
        let empty = spawn(&mut app, 3);
        let spellless = spawn(&mut app, 1);
        app.update();
        // A gem's spell icon keeps its corner tag; Sit's words are centred;
        // an empty slot or gem keeps its small mark in the corner.
        assert_eq!((text(&app, gem.0), text(&app, gem.1)), ("G1", ""));
        assert_eq!((text(&app, sit.0), text(&app, sit.1)), ("", "Sit"));
        assert_eq!((text(&app, empty.0), text(&app, empty.1)), ("-", ""));
        assert_eq!(
            (text(&app, spellless.0), text(&app, spellless.1)),
            ("-", "")
        );
    }

    #[test]
    fn words_are_measured_hidden_and_shown_once_at_the_largest_size_that_fits() {
        let mut app = words_app();
        // A button 40 logical pixels square, at a scale factor of 2.
        let button = app
            .world_mut()
            .spawn(ComputedNode {
                size: Vec2::new(80.0, 80.0),
                inverse_scale_factor: 0.5,
                ..default()
            })
            .id();
        let words = app
            .world_mut()
            .spawn((
                Words(8),
                Fit::default(),
                Visibility::Hidden,
                Text::default(),
                TextFont::default(),
                bevy::text::TextLayoutInfo::default(),
                ChildOf(button),
            ))
            .id();
        let measure = |app: &mut App, width: f32, height: f32| {
            app.world_mut()
                .get_mut::<bevy::text::TextLayoutInfo>(words)
                .unwrap()
                .size = Vec2::new(width, height);
        };
        let shown = |app: &App| {
            let fit = *app.world().get::<Fit>(words).unwrap();
            let font = app.world().get::<TextFont>(words).unwrap().font_size;
            assert_eq!(font, theme::font(fit.size).font_size);
            (
                fit.size,
                *app.world().get::<Visibility>(words).unwrap() == Visibility::Inherited,
            )
        };
        measure(&mut app, 60.0, 15.0);
        app.update();
        assert_eq!(text(&app, words), "Sit");
        assert_eq!(shown(&app), (Size::Heading, false));
        // Too wide: a size smaller, still hidden.
        app.update();
        assert_eq!(shown(&app), (Size::Label, false));
        // It fits: shown at that size, and kept there while the words stay.
        measure(&mut app, 30.0, 14.0);
        app.update();
        assert_eq!(shown(&app), (Size::Label, true));
        app.update();
        assert_eq!(shown(&app), (Size::Label, true));
        // New words start hidden from the largest again.
        app.world_mut().resource_mut::<Bindings>().0[8] = Some(Action::Stand);
        app.update();
        assert_eq!(
            (text(&app, words), shown(&app)),
            ("Stand", (Size::Heading, false))
        );
        app.update();
        assert_eq!(shown(&app), (Size::Heading, true));
        // Words that never fit show at the smallest size.
        app.world_mut().resource_mut::<Bindings>().0[8] = Some(Action::Disband);
        measure(&mut app, 100.0, 15.0);
        for _ in 0..6 {
            app.update();
        }
        assert_eq!(shown(&app), (Size::Caption, true));
        // A button not laid out yet keeps them hidden.
        app.world_mut()
            .get_mut::<ComputedNode>(button)
            .unwrap()
            .size = Vec2::ZERO;
        app.world_mut().resource_mut::<Bindings>().0[8] = Some(Action::Camp);
        for _ in 0..3 {
            app.update();
        }
        assert_eq!(shown(&app), (Size::Heading, false));
    }

    #[test]
    fn a_knights_hover_shows_the_servers_reuse_as_this_clients_label() {
        use eq_client_core::knights::{KnightAbility, ReuseSource};
        use std::time::Duration;
        let mut online = crate::online::OnlineState::new(true);
        crate::online::testing::admit(&mut online, 1, crate::online::testing::player(1));
        let mut bindings = Bindings::default();
        bindings.0[0] = Some(Action::KnightAbility(KnightAbility::LayOnHands));
        let qol = eq_client_core::qol::Settings::default();
        let names = crate::spellbook::SpellNames::default();
        let map = crate::keys::KeyMap::default();
        let hover = |online: &crate::online::OnlineState| {
            hovered_detail(
                &bindings,
                Some(0),
                (online.world(), &qol),
                (&names, &map),
                std::time::Instant::now(),
            )
        };
        assert_eq!(hover(&online), "Lay on Hands\nRecovery unknown");
        for (source, words) in [
            (ReuseSource::LocalEstimate, "Server reuse 4320s (estimated)"),
            (ReuseSource::Profile, "Server reuse 4320s"),
        ] {
            crate::online::testing::news(
                &mut online,
                [eq_client_core::WorldEvent::KnightAnswer(Admitted {
                    session_id: 1,
                    event: KnightAnswer::Reuse {
                        remaining: Duration::from_mins(72),
                        source,
                    },
                })],
            );
            assert_eq!(hover(&online), format!("Lay on Hands\n{words}"));
        }
    }

    #[test]
    fn a_skinned_hot_buttons_tooltip_says_what_it_holds_and_its_wait() {
        use eq_client_core::knights::{KnightAbility, ReuseSource};
        let mut app = App::new();
        crate::keys::testing::install(&mut app);
        let mut online = crate::online::OnlineState::new(true);
        crate::online::testing::admit(&mut online, 1, crate::online::testing::player(1));
        let mut bindings = Bindings::default();
        bindings.0[0] = Some(Action::KnightAbility(KnightAbility::LayOnHands));
        app.insert_resource(bindings)
            .init_resource::<crate::options::OptionsState>()
            .insert_resource(online)
            .init_resource::<crate::spellbook::SpellNames>()
            .add_systems(Update, presentation);
        let button = app
            .world_mut()
            .spawn((
                Slot(0),
                Interaction::None,
                crate::skinned::SkinButton(eq_client_assets::sidl::ButtonLook::default()),
                crate::tooltip::Tooltip("1".into()),
            ))
            .id();
        let tooltip = |app: &App| {
            app.world()
                .get::<crate::tooltip::Tooltip>(button)
                .unwrap()
                .0
                .clone()
        };
        // Away from the pointer it keeps the skin's words.
        app.update();
        assert_eq!(tooltip(&app), "1");
        *app.world_mut().get_mut::<Interaction>(button).unwrap() = Interaction::Hovered;
        app.update();
        assert_eq!(tooltip(&app), "Lay on Hands\nRecovery unknown");
        crate::online::testing::news(
            &mut app.world_mut().resource_mut::<crate::online::OnlineState>(),
            [eq_client_core::WorldEvent::KnightAnswer(Admitted {
                session_id: 1,
                event: KnightAnswer::Reuse {
                    remaining: std::time::Duration::from_mins(72),
                    source: ReuseSource::Profile,
                },
            })],
        );
        app.update();
        assert_eq!(tooltip(&app), "Lay on Hands\nServer reuse 4320s");
        // A button the skin gave no words still gets them: the second
        // starts out on an empty gem.
        let bare = app
            .world_mut()
            .spawn((
                Slot(1),
                Interaction::Hovered,
                crate::skinned::SkinButton(eq_client_assets::sidl::ButtonLook::default()),
            ))
            .id();
        app.update();
        assert!(
            app.world()
                .get::<crate::tooltip::Tooltip>(bare)
                .unwrap()
                .0
                .starts_with("Gem 2 is empty")
        );
    }

    #[test]
    fn hover_follows_current_spell_and_distinguishes_empty_from_unassigned() {
        let mut fields = vec!["0"; 145];
        fields[0] = "73";
        fields[1] = "Synthetic spell";
        let mut app = App::new();
        crate::keys::testing::install(&mut app);
        let mut online = crate::online::OnlineState::new(true);
        crate::online::testing::admit(&mut online, 1, crate::online::testing::player(1));
        app.init_resource::<Bindings>()
            .init_resource::<crate::options::OptionsState>()
            .insert_resource(online)
            .insert_resource(crate::spellbook::SpellNames::parse(&fields.join("^")))
            .add_systems(Update, presentation);
        app.world_mut()
            .spawn((Slot(0), Interaction::Hovered, BackgroundColor::default()));
        let hint = app.world_mut().spawn((Hint, Text::default())).id();
        app.update();
        assert!(
            app.world()
                .get::<Text>(hint)
                .unwrap()
                .0
                .contains("Gem 1 is empty")
        );
        crate::online::testing::spell(
            &mut app.world_mut().resource_mut::<crate::online::OnlineState>(),
            eq_client_core::SpellUpdate::Slot {
                slot: 0,
                spell_id: 73,
                mode: 1,
            },
        );
        app.update();
        assert!(
            app.world()
                .get::<Text>(hint)
                .unwrap()
                .0
                .contains("Synthetic spell")
        );
        crate::online::testing::pending_cast(
            &mut app.world_mut().resource_mut::<crate::online::OnlineState>(),
            Some(73),
        );
        app.update();
        assert!(
            app.world()
                .get::<Text>(hint)
                .unwrap()
                .0
                .contains("Awaiting cast acknowledgement")
        );
        app.world_mut().resource_mut::<Bindings>().0[0] = Some(Action::Gem(1));
        app.update();
        assert_eq!(app.world().resource::<Bindings>().gem(0), Some(1));
        assert!(
            app.world()
                .get::<Text>(hint)
                .unwrap()
                .0
                .contains("Gem 2 is empty")
        );
        app.world_mut().resource_mut::<Bindings>().0[0] = None;
        app.update();
        assert!(
            app.world()
                .get::<Text>(hint)
                .unwrap()
                .0
                .starts_with("Unassigned")
        );
    }
    fn choose_editing_keys(app: &mut App) {
        for (index, key) in [
            (0, KeyCode::Digit1),
            (1, KeyCode::Digit2),
            (2, KeyCode::Digit3),
        ] {
            crate::keys::testing::bind(
                app,
                crate::keys::Act::BindSlot(index),
                crate::keys::Chord::ctrl(key),
            );
            crate::keys::testing::bind(
                app,
                crate::keys::Act::ClearSlot(index),
                crate::keys::Chord::ctrl_shift(key),
            );
        }
    }

    #[test]
    fn binding_and_clearing_requires_focused_non_chat_input() {
        let mut app = App::new();
        crate::keys::testing::install(&mut app);
        choose_editing_keys(&mut app);
        let mut online = crate::online::OnlineState::new(true);
        crate::online::testing::admit(&mut online, 1, crate::online::testing::player(1));
        crate::online::testing::spell(
            &mut online,
            eq_client_core::SpellUpdate::Slot {
                slot: 4,
                spell_id: 73,
                mode: 1,
            },
        );
        app.init_resource::<Bindings>()
            .init_resource::<crate::abilities::Choices>()
            .init_resource::<ButtonInput<KeyCode>>()
            .init_resource::<crate::chat::ChatState>()
            .insert_resource(online)
            .add_systems(Update, update);
        let window = app
            .world_mut()
            .spawn((
                Window {
                    focused: true,
                    ..default()
                },
                bevy::window::PrimaryWindow,
            ))
            .id();
        let gem = app
            .world_mut()
            .spawn((Interaction::Hovered, Pickable(Source::Gem(4))))
            .id();
        {
            let mut keys = app.world_mut().resource_mut::<ButtonInput<KeyCode>>();
            keys.press(KeyCode::ControlLeft);
            keys.press(KeyCode::Digit1);
        }
        app.update();
        assert_eq!(
            app.world().resource::<Bindings>().0[0],
            Some(Action::Gem(4))
        );
        // An Actions window button binds what it does; an empty gem binds
        // nothing, as a hold picks nothing up from it.
        *app.world_mut().get_mut::<Interaction>(gem).unwrap() = Interaction::None;
        let attack = app
            .world_mut()
            .spawn((
                Interaction::Hovered,
                Pickable(Source::Fixed(Action::Attack)),
            ))
            .id();
        // Only the digit pressed last is fresh, with Ctrl still held.
        let press = |app: &mut App, digit| {
            let mut keys = app.world_mut().resource_mut::<ButtonInput<KeyCode>>();
            for key in [KeyCode::Digit1, KeyCode::Digit2, KeyCode::Digit3] {
                keys.release(key);
            }
            keys.clear();
            keys.press(digit);
        };
        press(&mut app, KeyCode::Digit2);
        app.update();
        assert_eq!(
            app.world().resource::<Bindings>().0[1],
            Some(Action::Attack)
        );
        app.world_mut().entity_mut(attack).despawn();
        app.world_mut()
            .spawn((Interaction::Hovered, Pickable(Source::Gem(5))));
        press(&mut app, KeyCode::Digit3);
        app.update();
        assert_eq!(
            app.world().resource::<Bindings>().0[2],
            Some(Action::Gem(2))
        );
        press(&mut app, KeyCode::Digit1);
        app.world_mut()
            .resource_mut::<ButtonInput<KeyCode>>()
            .press(KeyCode::ShiftLeft);
        app.world_mut()
            .resource_mut::<crate::keys::Typing>()
            .composing = true;
        app.update();
        assert_eq!(
            app.world().resource::<Bindings>().0[0],
            Some(Action::Gem(4))
        );
        app.world_mut()
            .resource_mut::<crate::keys::Typing>()
            .composing = false;
        app.world_mut().get_mut::<Window>(window).unwrap().focused = false;
        app.update();
        assert_eq!(
            app.world().resource::<Bindings>().0[0],
            Some(Action::Gem(4))
        );
        app.world_mut().get_mut::<Window>(window).unwrap().focused = true;
        app.update();
        assert_eq!(app.world().resource::<Bindings>().0[0], None);
    }
}

#[cfg(test)]
mod persist_tests {
    use super::*;
    use crate::online::{OnlineState, testing};

    fn enter(app: &mut App, name: &str) {
        let mut online = OnlineState::new(true);
        testing::news(
            &mut online,
            [eq_client_core::WorldEvent::WorldName {
                short_name: "ExampleWorld".into(),
            }],
        );
        let mut player = testing::player(7);
        player.name = name.into();
        testing::admit(&mut online, 1, player);
        app.insert_resource(online);
    }

    #[test]
    fn legacy_files_and_all_page_edits_stay_with_their_profile_before_page_input() {
        let directory = std::env::temp_dir().join(format!(
            "eq-hotbar-pages-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        std::fs::create_dir_all(&directory).unwrap();
        let first_profile = CharacterProfile {
            world: "ExampleWorld".into(),
            character: "First".into(),
        };
        let first_legacy = directory.join(legacy_file_name(&first_profile));
        let first = directory.join(crate::profile_files::exact_name("hotbar", &first_profile));
        let mut old = Hotbar::default();
        old.0[0] = Some(Action::Camp);
        old.0[1] = Some(Action::Social(1));
        std::fs::write(&first_legacy, old.text()).unwrap();
        let mut app = crate::testing::app();
        app.world_mut()
            .resource_mut::<crate::ViewerSettings>()
            .0
            .settings_directory = Some(directory.clone());
        app.add_systems(
            Update,
            (
                crate::profile_files::follow,
                prepare,
                page::input,
                carry::route,
                persist,
            )
                .chain(),
        );
        enter(&mut app, "First");
        app.update();
        assert_eq!(app.world().resource::<Bindings>().0[0], Some(Action::Camp));
        assert_eq!(app.world().resource::<Bindings>().0[1], None);
        {
            let mut bindings = app.world_mut().resource_mut::<Bindings>();
            bindings.select(9);
            bindings.0[0] = Some(Action::Sit);
        }
        app.update();
        assert!(
            std::fs::read_to_string(&first)
                .unwrap()
                .contains("page_10_slot_1 = sit")
        );
        enter(&mut app, "Second");
        {
            let mut keys = app.world_mut().resource_mut::<ButtonInput<KeyCode>>();
            keys.press(KeyCode::ShiftLeft);
            keys.press(KeyCode::Digit2);
        }
        app.update();
        assert_eq!(app.world().resource::<Bindings>().page(), 1);
        assert_eq!(app.world().resource::<Bindings>().0, [None; 10]);
        let second = CharacterProfile {
            character: "Second".into(),
            ..first_profile
        };
        assert!(
            !directory
                .join(crate::profile_files::exact_name("hotbar", &second))
                .exists()
        );
        app.world_mut()
            .resource_mut::<ButtonInput<KeyCode>>()
            .reset_all();
        enter(&mut app, "First");
        app.update();
        assert_eq!(app.world().resource::<Bindings>().page(), 1);
        app.world_mut().resource_mut::<Bindings>().select(0);
        assert_eq!(app.world().resource::<Bindings>().0[0], Some(Action::Camp));
        {
            let mut bindings = app.world_mut().resource_mut::<Bindings>();
            bindings.select(9);
            assert_eq!(bindings.0[0], Some(Action::Sit));
            bindings.0[0] = None;
        }
        app.update();
        let saved = Pages::read(&std::fs::read_to_string(&first).unwrap(), Pages::default());
        assert_eq!(saved.0[0].0[0], Some(Action::Camp));
        assert_eq!(saved.0[9].0[0], None);
        std::fs::remove_dir_all(directory).unwrap();
    }

    #[test]
    fn aliased_legacy_hotbars_cannot_bind_another_profiles_first_social() {
        let profiles = ["Local A", "Local_A", "local_a"].map(|world| CharacterProfile {
            world: world.into(),
            character: "Example".into(),
        });
        assert_eq!(
            legacy_file_name(&profiles[0]),
            legacy_file_name(&profiles[1])
        );
        for prefix in ["socials", "hotbar"] {
            let names = profiles
                .each_ref()
                .map(|profile| crate::profile_files::exact_name(prefix, profile));
            assert_ne!(names[0], names[1]);
            assert!(!names[1].eq_ignore_ascii_case(&names[2]));
        }
        let mut foreign = Hotbar::default();
        foreign.0[0] = Some(Action::Social(1));
        foreign.0[1] = Some(Action::Camp);
        assert_eq!(
            legacy_pages(&foreign.text()).0[0].0[..2],
            [None, Some(Action::Camp)]
        );
    }

    #[test]
    fn each_character_keeps_their_own_hotbar() {
        let directory = std::env::temp_dir().join(format!(
            "eq-client-hotbar-{}-{}",
            std::process::id(),
            line!()
        ));
        let _ = std::fs::remove_dir_all(&directory);
        let mut app = crate::testing::app();
        app.world_mut()
            .resource_mut::<crate::ViewerSettings>()
            .0
            .settings_directory = Some(directory.clone());
        app.init_resource::<Bindings>()
            .add_systems(Update, (crate::profile_files::follow, persist).chain());
        enter(&mut app, "Example");
        app.update();
        // Nothing is written until the player changes something.
        assert!(std::fs::read_dir(&directory).is_err());
        app.world_mut().resource_mut::<Bindings>().0[2] = None;
        app.update();
        let profile = CharacterProfile {
            world: "ExampleWorld".into(),
            character: "Example".into(),
        };
        let file = directory.join(crate::profile_files::exact_name("hotbar", &profile));
        assert!(
            std::fs::read_to_string(&file)
                .unwrap()
                .contains("slot_3 = none")
        );
        // Another character starts from the defaults, and the first comes
        // back as they left it.
        enter(&mut app, "Another");
        app.update();
        assert_eq!(app.world().resource::<Bindings>().0, Hotbar::default().0);
        enter(&mut app, "Example");
        app.update();
        assert_eq!(app.world().resource::<Bindings>().0[2], None);
        let _ = std::fs::remove_dir_all(&directory);
    }
}
