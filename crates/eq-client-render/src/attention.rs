//! Desktop attention for map watches, numbered item list checks and
//! incoming tells ([`Fix::FlashOnTells`]) while the client is in the
//! background. On Windows the client's taskbar button flashes
//! until the client is focused again. The request is taken back once it is,
//! as some window systems keep it until then.
use bevy::{ecs::system::NonSendMarker, prelude::*, window::PrimaryWindow};
use eq_client_core::{
    chat::{ChannelName, ChatTab},
    qol::Fix,
    world::ItemListKind,
};

/// The player's attention, as the client asks for it.
#[derive(Resource, Default)]
pub(crate) struct Attention {
    /// The newest chat line looked at.
    seen: u64,
    /// The newest local map-watch appearance notice looked at.
    map_seen: u64,
    /// Worker, admission and prompt ID. An incomplete answer can leave
    /// no prompt for a frame before the same check comes back.
    list_seen: Option<(u64, u64, u64)>,
    /// Whether the client asked for attention and has not been focused
    /// since.
    asked: bool,
    /// What the window is to do next: ask for attention (true), or take the
    /// request back.
    request: Option<bool>,
}

impl Attention {
    /// Remember a numbered check even when it arrived in the foreground.
    /// Returning to the background should not flash for it later.
    fn new_check(&mut self, online: Option<&crate::online::OnlineState>) -> bool {
        let Some(online) = online.filter(|state| state.world().connected()) else {
            self.list_seen = None;
            return false;
        };
        let world = online.world();
        self.list_seen = self.list_seen.filter(|&(worker, session, _)| {
            worker == online.connection_revision && Some(session) == world.session_id()
        });
        let Some(prompt) = world.item_list_prompt() else {
            return false;
        };
        if !matches!(prompt.kind, ItemListKind::Check { number: Some(_) }) {
            return false;
        }
        let key = (
            online.connection_revision,
            prompt.session_id,
            prompt.prompt_id,
        );
        self.list_seen.replace(key) != Some(key)
    }
}

/// Watch for new alerts and have the window ask for attention.
pub(crate) fn install(app: &mut App) {
    app.init_resource::<Attention>()
        .add_systems(Update, (watch, request).chain().in_set(crate::Stage::Begin));
}

/// Asks for the player's attention when a tell arrives while the client is
/// not the focused window, where the player wants that, and takes the
/// request back once the client is focused again. Only a tell to the player
/// asks, not the echo of one they sent.
pub(crate) fn watch(
    (chat, options): (
        Res<crate::chat::ChatState>,
        Res<crate::options::OptionsState>,
    ),
    windows: Query<&Window, With<PrimaryWindow>>,
    mut attention: ResMut<Attention>,
    map: Option<Res<crate::map::WatchState>>,
    online: Option<Res<crate::online::OnlineState>>,
) {
    let check = attention.new_check(online.as_deref());
    let map_revision = map.as_ref().map_or(0, |state| state.revision);
    let map_alert = map_revision != attention.map_seen;
    attention.map_seen = map_revision;
    let revision = chat.history.revision();
    let told = revision > attention.seen
        && chat
            .history
            .lines(ChatTab::Tell)
            .iter()
            .any(|(id, line)| *id > attention.seen && line.channel == ChannelName::Tell);
    attention.seen = revision;
    // With no window, as in a test without one, there is nothing to ask.
    if windows.single().ok().is_none_or(|window| window.focused) {
        if attention.asked {
            attention.asked = false;
            attention.request = Some(false);
        }
    } else if check || map_alert || (told && options.options.qol.on(Fix::FlashOnTells)) {
        attention.asked = true;
        attention.request = Some(true);
    }
}

/// Has the window ask for the player's attention, or take the request back,
/// as [`watch`] decided. The window system's windows live on the main
/// thread.
fn request(
    mut attention: ResMut<Attention>,
    windows: Query<Entity, With<PrimaryWindow>>,
    _main_thread: NonSendMarker,
) {
    let (Some(asking), Ok(window)) = (attention.request.take(), windows.single()) else {
        return;
    };
    bevy::winit::WINIT_WINDOWS.with_borrow(|winit| {
        if let Some(window) = winit.get_window(window) {
            // winit's default request is its gentler one, Informational: on
            // Windows the taskbar button flashes until the client is
            // focused, where Critical flashes the window too. `bevy::winit`
            // does not re-export its type, hence `Default`.
            window.request_user_attention(asking.then(Default::default));
        }
    });
    #[cfg(windows)]
    if !asking {
        stop_flashing();
    }
}

/// Stops the taskbar button's flashing for good. `winit` does nothing for
/// the window in front, which is the client's whenever a request is taken
/// back, and Windows would then flash the button again each time the player
/// left the client. Called on the window's thread, whose active window is
/// the client's own.
#[cfg(windows)]
fn stop_flashing() {
    if let Some(window) = winsafe::HWND::GetActiveWindow() {
        let mut stop = winsafe::FLASHWINFO::default();
        stop.hwnd = window;
        stop.dwFlags = winsafe::co::FLASHW::STOP;
        winsafe::FlashWindowEx(&stop);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use eq_client_core::chat::{ChatLine, Message, Source};

    fn line(channel: ChannelName) -> ChatLine {
        ChatLine {
            channel,
            message_type: None,
            tongue: None,
            sender: Some("Examplar".into()),
            target: None,
            message: Message {
                message: None,
                message_hex: None,
                text: "Synthetic line".into(),
                item_links: Vec::new(),
            },
            source: Source::Server,
        }
    }

    #[test]
    fn a_tell_asks_for_attention_only_while_the_client_is_not_focused() {
        let mut app = App::new();
        app.init_resource::<crate::chat::ChatState>()
            .init_resource::<eq_client_state::asks::Asks>()
            .init_resource::<crate::options::OptionsState>()
            .init_resource::<Attention>()
            .add_systems(Update, watch);
        let window = app
            .world_mut()
            .spawn((
                Window {
                    focused: false,
                    ..default()
                },
                PrimaryWindow,
            ))
            .id();
        let say = |app: &mut App, channel| {
            app.world_mut()
                .resource_mut::<crate::chat::ChatState>()
                .history
                .push(line(channel));
            app.update();
            app.world_mut().resource_mut::<Attention>().request.take()
        };
        // Another channel, or the echo of a tell the player sent, asks
        // nothing.
        assert_eq!(say(&mut app, ChannelName::Say), None);
        assert_eq!(say(&mut app, ChannelName::TellEcho), None);
        // A tell asks, and the request is taken back once the client is
        // focused.
        assert_eq!(say(&mut app, ChannelName::Tell), Some(true));
        app.world_mut().get_mut::<Window>(window).unwrap().focused = true;
        app.update();
        assert_eq!(
            app.world_mut().resource_mut::<Attention>().request.take(),
            Some(false)
        );
        // Focused, a tell asks nothing.
        assert_eq!(say(&mut app, ChannelName::Tell), None);
        // Nor does leaving again ask for the tells already there.
        app.world_mut().get_mut::<Window>(window).unwrap().focused = false;
        app.update();
        assert_eq!(app.world().resource::<Attention>().request, None);
        // With the setting off, nor does one while the client is not
        // focused.
        app.world_mut().get_mut::<Window>(window).unwrap().focused = false;
        app.world_mut()
            .resource_mut::<crate::options::OptionsState>()
            .options
            .set(
                eq_client_core::options::Toggle::Qol(Fix::FlashOnTells),
                false,
            );
        assert_eq!(say(&mut app, ChannelName::Tell), None);
    }

    #[test]
    fn asking_with_no_window_system_does_nothing() {
        let mut app = App::new();
        app.insert_resource(Attention {
            request: Some(true),
            ..default()
        })
        .add_systems(Update, request);
        app.world_mut().spawn((Window::default(), PrimaryWindow));
        app.update();
        assert_eq!(app.world().resource::<Attention>().request, None);
    }

    #[test]
    fn a_map_watch_alert_requests_attention_without_repeating() {
        let mut app = App::new();
        app.init_resource::<crate::chat::ChatState>()
            .init_resource::<eq_client_state::asks::Asks>()
            .init_resource::<crate::options::OptionsState>()
            .init_resource::<crate::map::WatchState>()
            .init_resource::<Attention>()
            .add_systems(Update, watch);
        app.world_mut().spawn((
            Window {
                focused: false,
                ..default()
            },
            PrimaryWindow,
        ));
        app.world_mut()
            .resource_mut::<crate::map::WatchState>()
            .revision = 1;
        app.update();
        assert_eq!(
            app.world_mut().resource_mut::<Attention>().request.take(),
            Some(true)
        );
        app.update();
        assert_eq!(app.world().resource::<Attention>().request, None);
    }

    use crate::online::{OnlineState, testing};
    use eq_client_core::{WorldEvent, server_rules::Server, stamp::Admitted};
    use eq_network_game::item_list::ItemListEvent;

    fn list_watch() -> (App, Entity) {
        let mut app = App::new();
        let mut online = OnlineState::new(true);
        testing::admit_on(&mut online, Server::Project1999, 9, testing::player(7));
        app.insert_resource(online)
            .init_resource::<crate::chat::ChatState>()
            .init_resource::<eq_client_state::asks::Asks>()
            .init_resource::<crate::options::OptionsState>()
            .init_resource::<Attention>()
            .add_systems(Update, watch);
        let window = app
            .world_mut()
            .spawn((
                Window {
                    focused: false,
                    ..default()
                },
                PrimaryWindow,
            ))
            .id();
        (app, window)
    }

    fn next_request(app: &mut App) -> Option<bool> {
        app.update();
        app.world_mut().resource_mut::<Attention>().request.take()
    }

    fn received(app: &mut App, event: ItemListEvent) -> Option<bool> {
        {
            let mut online = app.world_mut().resource_mut::<OnlineState>();
            let session_id = online.world().session_id().unwrap();
            testing::news(
                &mut online,
                [WorldEvent::ItemList(Admitted { session_id, event })],
            );
        }
        next_request(app)
    }

    fn numbered(prompt_id: u64) -> ItemListEvent {
        ItemListEvent::Check {
            prompt_id,
            number: Some(234),
        }
    }

    #[test]
    fn only_a_new_numbered_item_list_check_in_the_background_asks_for_attention() {
        let (mut app, window) = list_watch();
        assert_eq!(
            received(
                &mut app,
                ItemListEvent::Population {
                    prompt_id: 1,
                    players: 8
                }
            ),
            None
        );
        assert_eq!(
            received(
                &mut app,
                ItemListEvent::Check {
                    prompt_id: 2,
                    number: None
                }
            ),
            None
        );
        assert_eq!(received(&mut app, numbered(3)), Some(true));
        assert_eq!(next_request(&mut app), None);
        app.world_mut().get_mut::<Window>(window).unwrap().focused = true;
        assert_eq!(next_request(&mut app), Some(false));
        assert_eq!(received(&mut app, numbered(4)), None);
        app.world_mut().get_mut::<Window>(window).unwrap().focused = false;
        assert_eq!(next_request(&mut app), None);
        assert_eq!(received(&mut app, numbered(5)), Some(true));
    }

    #[test]
    fn an_item_list_check_only_alerts_once_across_a_submitted_answer_and_reissue() {
        let (mut app, _) = list_watch();
        assert_eq!(received(&mut app, numbered(42)), Some(true));
        let (tx, rx) = std::sync::mpsc::sync_channel(1);
        let outbox = crate::outbox::Outbox::new(Some(tx));
        {
            let mut online = app.world_mut().resource_mut::<OnlineState>();
            let prompt = online.world().item_list_prompt().unwrap();
            online.answer_item_list(prompt, true, &outbox).unwrap();
            assert!(online.world().item_list_prompt().is_none());
        }
        assert!(rx.try_recv().is_ok());
        assert_eq!(next_request(&mut app), None);
        assert_eq!(received(&mut app, numbered(42)), None);
        assert_eq!(
            received(
                &mut app,
                ItemListEvent::Check {
                    prompt_id: 42,
                    number: Some(815)
                }
            ),
            None
        );
        assert_eq!(received(&mut app, numbered(43)), Some(true));
    }

    #[test]
    fn the_same_item_list_check_id_can_alert_on_a_new_admission_or_connection() {
        let (mut app, _) = list_watch();
        assert_eq!(received(&mut app, numbered(7)), Some(true));
        for restart in [false, true] {
            {
                let mut online = app.world_mut().resource_mut::<OnlineState>();
                if restart {
                    online.restart();
                }
                testing::admit_on(&mut online, Server::Project1999, 10, testing::player(7));
            }
            assert_eq!(received(&mut app, numbered(7)), Some(true));
        }
        testing::link(
            &mut app.world_mut().resource_mut::<OnlineState>(),
            eq_client_core::world::Link::Ended,
        );
        assert_eq!(next_request(&mut app), None);
    }
}
