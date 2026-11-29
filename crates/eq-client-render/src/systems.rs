//! Presentation resources and explicit frame-order contracts.
//! Keep shared-input and deferred-entity ordering visible at this composition boundary.
use crate::{
    abilities, buffs, character, character_create, character_select, chat, clicks, coins, combat,
    combat_text, confirm, contacts, daylight, doors, entities, escape, exit_after_screenshot, give,
    ground, group, guild, hud, interact, inventory, item_models, items, keys, login, logs, map,
    motion, move_player, names, navigation, navmesh_prebuild, notices, online, options,
    orbit_camera, outbox, outfit, paperdoll, pet, profile_files, projectiles, raid, reading,
    resources, schedule_screenshot, select_preview, sharing, sheets, skills, skin, skinned, sounds,
    speed, spell_effects, spell_icons, spellbook, surname, target, tooltip, tracking, trade,
    tradeskills, training, translocate, update_hud, weather, whereabouts, who, windows, zone_audio,
};
use bevy::prelude::*;
/// Starts the presentation state (HUD, windows, chat, targeting, inventory,
/// trade, combat and motion) empty: every resource the windows keep, in one
/// list that the tests' app starts from too.
pub(super) fn init_presentation(app: &mut App) {
    // Use the selected installation's bindings, or the Titanium fallback offline.
    let keys = app
        .world()
        .get_resource::<crate::ViewerSettings>()
        .map_or_else(keys::KeyMap::default, |settings| {
            keys::KeyMap::for_settings(&settings.0)
        });
    app.insert_resource(keys::bindings::Bindings::with_installed(keys.clone()))
        .insert_resource(keys);
    app.init_resource::<spell_effects::SpellParticles>()
        .init_resource::<spell_effects::ambient::Environment>()
        .init_resource::<spell_effects::actor::HeldEffects>()
        .init_resource::<sounds::Sounds>()
        .init_resource::<zone_audio::ZoneAudio>()
        .init_resource::<crate::marquee::Banners>()
        .init_resource::<doors::Hinges>()
        .init_resource::<doors::LiftReach>()
        .init_resource::<crate::carriers::Scene>()
        .init_resource::<options::OptionsState>()
        .init_resource::<options::MovementSync>()
        .init_resource::<logs::ChatLog>()
        .init_resource::<hud::HudState>()
        .init_resource::<hud::GemPress>()
        .init_resource::<buffs::BuffPress>()
        .init_resource::<hud::action_bar::ActionRequests>()
        .init_resource::<combat::CombatState>()
        .init_resource::<crate::corpses::HiddenCorpses>()
        .init_resource::<combat_text::CombatText>()
        .init_resource::<weather::Field>()
        .init_resource::<crate::breath::State>()
        .init_resource::<trade::TradeState>()
        .init_resource::<crate::report_windows::ReportWindows>()
        .init_resource::<escape::Escape>()
        .init_resource::<windows::pointer::Wheel>()
        .init_resource::<skin::UiSkin>()
        .init_resource::<hud::hotbar::Bindings>()
        .init_resource::<hud::hotbar::Files>()
        .init_resource::<hud::hotbar::scripts::Runs>()
        .init_resource::<crate::script::RunControl>()
        .init_resource::<contacts::Files>()
        .init_resource::<abilities::Choices>()
        .init_resource::<abilities::choices::Files>()
        .init_resource::<abilities::picker::Picker>()
        .init_resource::<guild::Invitations>()
        .init_resource::<guild::management::State>()
        .init_resource::<surname::Pending>()
        .init_resource::<crate::socials::State>()
        .init_resource::<hud::hotbar::carry::Presses>()
        .init_resource::<target::ScenePointer>()
        .init_resource::<clicks::LeftButton>()
        .init_resource::<hud::hotbar::carry::Carry>()
        .init_resource::<spellbook::BookView>()
        .init_resource::<spellbook::BookSelection>()
        .init_resource::<spellbook::BookHand>()
        .init_resource::<spellbook::sets::Sets>()
        .init_resource::<sheets::Sheets>()
        .init_resource::<skinned::Screens>()
        .init_resource::<skinned::CursorLook>()
        .init_resource::<skinned::Skinned>()
        .init_resource::<skinned::Tabs>()
        .init_resource::<skinned::looks::Looks>()
        .init_resource::<skinned::KeyFilter>()
        .init_resource::<skinned::option_lists::Selection>()
        .init_resource::<chat::ChatState>()
        .init_resource::<chat::ChatLook>()
        .init_resource::<profile_files::Profile>()
        .init_resource::<notices::Lines>()
        .init_resource::<items::ItemState>()
        .init_resource::<inventory::InventoryState>()
        .init_resource::<motion::Controls>()
        .init_resource::<crate::camera::MouseLook>()
        .init_resource::<crate::camera::MouseAim>()
        .init_resource::<entities::NearbyEntities>()
        .init_resource::<names::NameTags>()
        .init_resource::<item_models::ItemLibrary>()
        .init_resource::<projectiles::Flights>()
        .init_resource::<outfit::Wardrobe>()
        .init_resource::<select_preview::Preview>()
        .init_resource::<select_preview::History>()
        .init_resource::<windows::DragState>()
        .init_resource::<windows::Layouts>()
        .init_resource::<windows::Shown>()
        .init_resource::<windows::Stack>()
        .init_resource::<windows::menu::Menu>()
        .init_resource::<keys::Typing>()
        .init_resource::<skinned::color_picker::HexEdit>()
        .init_resource::<keys::presses::Presses>()
        .init_resource::<crate::window_mode::Windowed>()
        .init_resource::<character_create::Editor>()
        .init_resource::<crate::purchases::PurchaseState>()
        .init_resource::<confirm::Asked>()
        .init_resource::<map::MapView>()
        .init_resource::<map::Presentation>()
        .init_resource::<map::WatchState>()
        .init_resource::<map::MapMotion>()
        .init_resource::<map::Landmarks>()
        .init_resource::<login::FrontEnd>()
        .init_resource::<login::LoginLook>();
    // A feature that registers itself keeps its own state beside its systems.
    for state in FEATURE_STATE {
        state(app);
    }
}

/// The state of every feature that registers itself as a plugin. The tests
/// of the windows start from this state without the features' systems.
const FEATURE_STATE: [fn(&mut App); 3] = [raid::state, reading::state, training::state];

/// The features that register themselves: each adds its systems to the
/// [`Slot`]s of the frame instead of the listing in [`schedule`].
pub(super) fn features(app: &mut App) {
    app.add_plugins((
        raid::RaidPlugin,
        reading::ReadingPlugin,
        tracking::TrackingPlugin,
        tradeskills::TradeskillsPlugin,
        training::TrainingPlugin,
    ));
}

/// Orders world reduction before scene reconciliation, then text entry before
/// routing and gameplay input, and finally presentation. The chained groups
/// also serialize shared focus/consumption and deferred entity changes. Keep
/// those edges when extracting feature registration; parallelism needs a
/// measured benefit and an explicit audit of input arbitration first.
#[allow(
    clippy::too_many_lines,
    reason = "one declarative listing of every system in its stage"
)]
pub(super) fn schedule(app: &mut App) {
    app.add_systems(
        Update,
        (
            crate::gpu_assets::animate_terrain,
            crate::gpu_assets::animate_objects,
        )
            .chain()
            .in_set(Stage::Present),
    );
    app.add_systems(
        PreUpdate,
        keys::presses::capture
            .after(bevy::input::InputSystems)
            .after(crate::script::drive),
    );
    configure_stages(app);
    app.add_systems(
        Update,
        (
            (
                online::carry_as,
                receive_world(),
                online::leave,
                online::report_bleed_out,
                crate::unconscious::report_hp,
                crate::poison_wait::report,
                login::watch,
                online::tick,
                select_preview::remember,
                daylight::update,
                spell_effects::load,
                sounds::load,
            )
                .chain()
                .in_set(Stage::Receive),
            (
                item_models::poll,
                outfit::poll_materials,
                entities::reconcile,
                entities::interpolate,
                crate::lighting::update,
                crate::rich_light::gather,
                crate::rich_light::swap,
                crate::rich_light::follow_frames,
                crate::rich_light::lamps,
                crate::rich_light::grade,
                character::lie,
                doors::reconcile,
                doors::report_radii,
                crate::carriers::reconcile,
                crate::posture::refresh,
                ground::reconcile,
                projectiles::update,
                hud::spell_visibility,
                select_preview::show,
                select_preview::turn,
            )
                .chain()
                .in_set(Stage::Scene),
            (
                (
                    keys::bindings::persist,
                    keys::bindings::reload,
                    keys::bindings::capture,
                    crate::window_mode::input,
                    crate::window_mode::buttons,
                )
                    .chain(),
                login::claim,
                character_create::claim,
                character_create::input,
                windows::pointer::wheel,
                // A scrollbar's press scrolls its box as the wheel does.
                skinned::scrollbar::scroll,
                (map::search_focus, skinned::color_picker::focus).chain(),
                spellbook::sets::follow,
                spellbook::search::focus,
                spellbook::search::capture,
                chat::drag_tabs,
                chat::input,
                chat::capture,
                spellbook::search::input,
                spellbook::search::refresh,
                navigation::update,
                login::depart,
                skinned::type_amount,
                (
                    skinned::color_picker::manage,
                    skinned::color_picker::edit_hex,
                    map::search_input,
                    crate::report_windows::focus,
                    crate::report_windows::input,
                )
                    .chain(),
            )
                .chain()
                .in_set(Stage::Typing),
            (
                hud::hotbar::prepare,
                crate::socials::prepare,
                hud::hotbar::page::input,
                escape::route,
                hud::hotbar::carry::route,
                map::navigate,
            )
                .chain()
                .in_set(Stage::Route),
        ),
    )
    .add_systems(
        Update,
        (
            options::tell_choices,
            (items::input, chat::links::input).chain(),
            (inventory::input, inventory::destruction::input).chain(),
            (coins::input, coins::change),
            inventory::colors::input,
            interact::input,
            (
                target::input.before(inventory::ground_drop::input),
                target::aim,
            )
                .chain(),
            (
                who::zone_list,
                whereabouts::answers,
                crate::motd::answers,
                crate::reports::say,
                (
                    crate::report_windows::open,
                    crate::report_windows::buttons,
                    crate::report_windows::question,
                    crate::report_windows::show,
                )
                    .chain(),
                crate::fastdrop::answers.before(inventory::ground_drop::input),
                crate::slash::answers,
                crate::slash::assist_named,
                crate::shield::answer,
                crate::corpses::run,
                inventory::auto::run,
                (
                    crate::chat_channels::answers,
                    crate::chat_channels::autojoin,
                    crate::chat_channels::general::reconcile,
                )
                    .chain(),
                (
                    crate::languages::command,
                    crate::languages::speak,
                    crate::languages::away,
                )
                    .chain(),
                (contacts::answers, contacts::persist).chain(),
                abilities::choices::persist,
                (
                    guild::invitations,
                    guild::commands,
                    guild::management::input,
                    sharing::commands,
                    surname::command,
                ),
                pet::window,
                (group::window, group::join),
            )
                .in_set(Slot::Answers),
            (combat::input, combat::idle_swings).chain(),
            (
                trade::loot_range::input,
                trade::input,
                trade::no_drop::confirm,
                trade::no_drop::command,
                crate::emotes::run,
                crate::disciplines::run,
                speed::report,
            )
                .chain(),
            (
                give::buttons,
                give::inspect_theirs,
                // Consume the drop answer in the click's frame, including
                // the last input of an unfocused script.
                (confirm::buttons, inventory::ground_drop::input).chain(),
                (
                    map::buttons,
                    map::presentation_actions,
                    map::inspect,
                    map::control_actions,
                    map::landmark_actions,
                    map::target_input,
                    map::scroll_watches,
                )
                    .chain(),
            )
                .in_set(Slot::Buttons),
            (
                (
                    abilities::picker::right_click,
                    abilities::input,
                    crate::combat_abilities::input,
                    crate::purchases::input,
                    abilities::picker::choose,
                    abilities::picker::window,
                )
                    .chain(),
                skinned::slash,
            ),
            (hud::actions, crate::cast_loot::run).chain(),
            hud::melody::melody.after(hud::actions),
            (
                hud::hotbar::update,
                hud::hotbar::scripts::input,
                crate::socials::update
                    .after(hud::actions)
                    .after(skinned::slash),
                hud::hotbar::persist,
            )
                .chain(),
            hud::hotbar::item_actions,
            (
                // A book the player stands up from closes before it draws.
                spellbook::seat,
                (
                    spellbook::update,
                    spellbook::book_clicks,
                    spellbook::say_book_lines,
                ),
            )
                .chain(),
            (
                // Which login screens show decides which take the presses.
                (
                    login::read_look,
                    (login::form, login::worlds, login::light),
                    navmesh_prebuild::run_batch(),
                )
                    .chain(),
                (
                    character_select::update,
                    character_select::names,
                    login::quit,
                    character_create::present,
                    character_create::scroll,
                )
                    .chain(),
            ),
            (chat::close_groups, windows::input).chain(),
            (
                crate::camera::toggle_free,
                crate::camera::turn,
                move_player,
                options::toggle,
                options::step_filters,
                liquid_and_movement(),
                spellbook::sets::ui::input,
            )
                .chain(),
        )
            .chain()
            .in_set(Stage::Input),
    )
    .add_systems(Update, crate::dialogs::buttons.in_set(Stage::Input))
    .add_systems(
        Update,
        (
            items::raise,
            crate::dialogs::present,
            crate::windows::restack_popups,
            crate::dialogs::inspect_button,
            crate::dialogs::scroll,
        )
            .chain()
            .in_set(Stage::Present),
    )
    .add_systems(
        Update,
        (
            (
                inventory::update,
                inventory::feedback,
                inventory::scroll,
                (skinned::cursor_look, inventory::cursor::update).chain(),
                (chat::follow_options, chat::look).chain(),
                items::update,
                items::scroll,
                target::update,
                combat::target_color,
                trade::present,
                trade::scroll,
                (login::login_screen, login::worlds_screen, login::scroll).chain(),
                skinned::scroll_lists,
                motion::interpolate,
                (crate::camera::fly_camera, crate::camera::look_keys).chain(),
                (select_preview::orbit_input, orbit_camera).chain(),
                weather::update,
                crate::camera::show_player,
                update_hud,
                // Opens the give, quantity and training windows before their
                // frames are drawn.
                (
                    give::window,
                    skinned::quantity,
                    (pet::say_pet_target, crate::targeted::say),
                    (translocate::decline_unasked, confirm::window).chain(),
                    (map::sample_movement, map::load).chain(),
                    (map::persist_watches, map::watch_alert).chain(),
                    map::persist_presentation,
                )
                    .in_set(Slot::Opening),
            )
                .chain(),
            (
                resources::update,
                hud::update,
                (skinned::gem::refresh, hud::spell_details).chain(),
                hud::key_help,
                target::key_help,
                hud::hotbar::item_artwork,
                (
                    hud::hotbar::presentation,
                    hud::hotbar::scripts::presentation,
                    hud::hotbar::fit_words,
                )
                    .chain(),
                spellbook::scribe_presentation,
                buffs::update,
                (
                    buffs::hover,
                    buffs::skinned_details,
                    buffs::short_window,
                    buffs::cancel,
                ),
                (
                    (
                        spell_icons::update,
                        skinned::gem::pieces.after(skinned::gem::refresh),
                    )
                        .chain(),
                    (logs::write, logs::trace_lines).chain(),
                    (options::tell_session, options::corpse_auto_consent).chain(),
                ),
                (outbox::show, inventory::say_refusals),
                (hud::action_bar::cast_window, hud::action_bar::update),
                (
                    skinned::frames,
                    abilities::picker::frame,
                    guild::roster::window,
                    crate::combat_abilities::window,
                    crate::purchases::window,
                )
                    .in_set(Slot::Frames),
                (
                    chat::reconcile,
                    skinned::apply,
                    (chat::sync_tabs, chat::refresh).chain(),
                    map::ensure_window,
                    skinned::place_own,
                    skinned::looks::load,
                    skinned::looks::dress,
                )
                    .chain(),
                (crate::breath::fallback, skinned::show).chain(),
                skinned::buttons.after(hud::hotbar::scripts::presentation),
                (
                    skinned::contents,
                    skinned::theirs,
                    skinned::loot,
                    (
                        trade::fill_wares,
                        trade::picture,
                        items::icon,
                        spellbook::book_frames,
                        spellbook::book_present,
                        spellbook::search::present,
                        spellbook::sets::ui::present,
                    ),
                    (skinned::open_filters, skinned::tabs).chain(),
                    (abilities::present, crate::combat_abilities::present),
                    (
                        (
                            skinned::slide,
                            skinned::color_picker::pick,
                            (
                                skinned::color_picker::present,
                                skinned::color_picker::show_swatches,
                            )
                                .chain(),
                        )
                            .chain(),
                        skinned::drop_downs,
                        skinned::light_choices,
                        skinned::show_sliders,
                        options::show_filters,
                        skinned::show_amount,
                        skinned::show_choices,
                        (skinned::fill_lists, skinned::option_lists::update).chain(),
                        abilities::picker::fill,
                        skills::fill,
                        (
                            guild::roster::fill,
                            guild::management::present,
                            crate::combat_abilities::fill,
                            crate::purchases::fill,
                        ),
                        confirm::show,
                        (
                            map::draw,
                            map::draw_landmarks,
                            map::update_entities,
                            map::update_items,
                            map::draw_movement,
                            map::update_controls,
                            map::show_target,
                            map::present,
                            map::present_landmarks,
                        )
                            .chain(),
                        (skinned::scrollbar::page_layout, skinned::scrollbar::place),
                        skinned::rewind,
                    )
                        .in_set(Slot::Fill),
                ),
                skinned::close,
            )
                .chain(),
            (
                hud::hotbar::needs,
                abilities::needs,
                outbox::veil,
                outbox::grey_out,
                tooltip::end_scripted_presses,
                tooltip::show,
                select_preview::veil,
                outfit::dress,
                character::animate,
                (
                    spell_effects::update,
                    spell_effects::ambient::update,
                    spell_effects::actor::pose_equipment,
                    spell_effects::actor::update,
                )
                    .chain(),
                sounds::update,
                zone_audio::update,
                target::marker::update,
                (names::request, names::update).chain(),
                (combat_text::update, crate::marquee::present),
                (schedule_screenshot, select_preview::next_capture).chain(),
                exit_after_screenshot,
            )
                .chain(),
        )
            .chain()
            .in_set(Stage::Present),
    );
}

/// The order of every frame's work. A system joins the stage for what it
/// does instead of naming the systems it must follow; within a stage, the
/// listing above orders the few that depend on one another.
#[derive(bevy::ecs::schedule::SystemSet, Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub(crate) enum Stage {
    /// The session's news reaches the world, and the world's clocks run.
    Receive,
    /// The world reaches the scene: spawns, doors and items on the ground.
    Scene,
    /// The chat takes the keyboard first, and the wheel goes to one surface.
    Typing,
    /// Escape and the window stack decide what a press belongs to, and so
    /// does a hotkey on the cursor or a hold that picks one up.
    Route,
    /// Keys and clicks become requests and moves.
    Input,
    /// Windows, the HUD, the camera and the models show the world; refusals
    /// show once every input has had its say.
    Present,
}

/// The places in a stage where systems run in no order among themselves. A
/// feature's plugin adds its systems to these, so a new window needs no line
/// in the listing above. A system that must run before or after a named one
/// keeps its place in the listing instead.
#[derive(bevy::ecs::schedule::SystemSet, Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub(crate) enum Slot {
    /// [`Stage::Input`]: typed commands and the session's answers become
    /// requests and open windows, after targeting and before combat.
    Answers,
    /// [`Stage::Input`]: the windows' buttons become requests, after trade
    /// and before the ability picker and the skin's own commands.
    Buttons,
    /// [`Stage::Present`]: windows open or close for what the world says,
    /// after the HUD's state and before any frame is drawn.
    Opening,
    /// [`Stage::Present`]: the windows' frames are built, after the action
    /// bar and before the skin applies its layout.
    Frames,
    /// [`Stage::Present`]: shown windows are filled, after the skin's buttons
    /// are bound and before closed windows are cleared.
    Fill,
}

pub(super) fn configure_stages(app: &mut App) {
    app.configure_sets(
        Update,
        (
            Stage::Receive,
            Stage::Scene,
            Stage::Typing,
            Stage::Route,
            Stage::Input,
            Stage::Present,
        )
            .chain(),
    );
    // Each slot stands where its group stands in the listing, between the
    // same neighbors. Moving a group in the listing moves these edges too.
    app.configure_sets(
        Update,
        (
            Slot::Answers
                .in_set(Stage::Input)
                .after(target::aim)
                .before(combat::input),
            Slot::Buttons
                .in_set(Stage::Input)
                .after(speed::report)
                .before(abilities::picker::right_click)
                .before(skinned::slash),
            Slot::Opening
                .in_set(Stage::Present)
                .after(update_hud)
                .before(resources::update),
            Slot::Frames
                .in_set(Stage::Present)
                .after(hud::action_bar::cast_window)
                .after(hud::action_bar::update)
                .before(chat::reconcile),
            Slot::Fill
                .in_set(Stage::Present)
                .after(skinned::buttons)
                .before(skinned::close),
        ),
    );
}

pub(super) fn receive_world()
-> bevy::ecs::schedule::ScheduleConfigs<bevy::ecs::system::ScheduleSystem> {
    online::receive.in_set(Stage::Receive)
}

/// Sample the worker's observed position before a new move can advance it.
pub(super) fn liquid_and_movement()
-> bevy::ecs::schedule::ScheduleConfigs<bevy::ecs::system::ScheduleSystem> {
    (
        crate::breath::update,
        crate::arrival::place,
        crate::piloting::update,
        crate::script::interrupt_walk.run_if(resource_exists::<crate::script::Script>),
        motion::stop_autorun_after_failed_script,
        motion::input,
        motion::spend_endurance,
    )
        .chain()
        .in_set(Stage::Input)
}

/// Registers the startup work of the overlays and the windows' shared systems.
pub(super) fn install_overlays(app: &mut App) {
    app.init_resource::<chat::TabDrag>()
        .add_systems(Update, chat::paint_drag.in_set(Stage::Present));
    app.add_systems(Startup, tooltip::spawn);
    // Text spans need their shaped-run hit test before the click tracker,
    // just as controls need Bevy's focus and the script's pointer first.
    app.add_systems(
        PreUpdate,
        (items::link_input, clicks::track)
            .chain()
            .after(bevy::ui::UiSystems::Focus),
    );
    app.add_systems(
        PreUpdate,
        crate::mouse::handedness.before(bevy::input::InputSystems),
    );
    // The right button's look takes the mouse before the windows see it.
    app.add_systems(
        PreUpdate,
        (crate::keys::release_on_focus_loss, crate::camera::look)
            .chain()
            .after(bevy::input::InputSystems)
            .before(crate::script::drive)
            .before(bevy::ui::UiSystems::Focus),
    );
    windows::register_layout(app);
    paperdoll::register(app);
    crate::creation_preview::register(app);
    entities::outline::register(app);
    crate::rich_light::register(app);
    crate::water::register(app);
    app.add_systems(
        Update,
        (profile_files::follow, map::follow_landmarks)
            .chain()
            .after(Stage::Receive)
            .before(Stage::Scene),
    );
    app.add_systems(
        Update,
        options::persist
            .after(profile_files::follow)
            .before(Stage::Scene),
    );
    app.add_systems(
        Update,
        crate::dialogs::sync_note
            .after(profile_files::follow)
            .before(Stage::Scene),
    );
    skin::register(app);
    crate::local_settings::register(app);
    skinned::register_border_pixels(app);
    app.add_systems(PostUpdate, chat::scroll.after(bevy::ui::UiSystems::Layout));
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Why the frame's schedule cannot be ordered, if it cannot. As a run
    /// does, this takes the schedule out of the world while it builds.
    fn refusal(app: &mut App) -> Option<String> {
        let mut frame = app
            .world_mut()
            .resource_mut::<Schedules>()
            .remove(Update)
            .expect("the frame's schedule exists");
        frame
            .initialize(app.world_mut())
            .err()
            .map(|error| format!("{error}"))
    }

    /// The listing and the slots make one order: no slot's edge contradicts
    /// the listing, with every feature's plugin added.
    #[test]
    fn the_frame_schedule_builds_with_every_feature_plugin() {
        let mut app = App::new();
        schedule(&mut app);
        features(&mut app);
        assert_eq!(refusal(&mut app), None, "the frame's schedule has no order");
    }

    /// A slot holds its place: an edge that puts it on the other side of a
    /// neighbor is refused when the schedule builds.
    #[test]
    fn a_slot_edge_against_the_listing_is_refused() {
        let mut app = App::new();
        schedule(&mut app);
        features(&mut app);
        app.configure_sets(Update, Slot::Answers.after(combat::input));
        assert!(refusal(&mut app).is_some());
    }
}
