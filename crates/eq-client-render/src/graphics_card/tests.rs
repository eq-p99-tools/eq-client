use super::*;
use crate::online::testing;
use eq_client_core::options::Options;
use wgpu::{Backend, DeviceType};

fn app(device: u32) -> App {
    let mut info = AdapterInfo::new(DeviceType::DiscreteGpu, Backend::Vulkan);
    info.vendor = 0x10de;
    info.device = device;
    info.driver = "NVIDIA".to_owned();
    let mut app = App::new();
    app.insert_resource(RenderAdapterInfo::new(info))
        .insert_resource(OptionsState::new(&Options::default()))
        .insert_resource(OnlineState::new(true))
        .init_resource::<crate::chat::ChatState>();
    install(&mut app);
    app
}

fn said(app: &App) -> usize {
    let history = &app.world().resource::<crate::chat::ChatState>().history;
    history
        .lines(eq_client_core::chat::ChatTab::All)
        .iter()
        .filter(|(_, line)| line.message.text == WORDS)
        .count()
}

fn enter(app: &mut App, session_id: u64) {
    let mut online = OnlineState::new(true);
    testing::admit(&mut online, session_id, testing::player(7));
    app.insert_resource(online);
}

#[cfg(target_os = "linux")]
#[test]
fn a_pascal_card_holds_both_settings_and_says_so_once_in_each_world_entered() {
    let mut app = app(0x1b81);
    app.update();
    let state = app.world().resource::<OptionsState>();
    for fix in [Fix::BetterWater, Fix::RichLighting] {
        assert!(state.held(fix) && !state.options.qol.on(fix), "{fix:?}");
    }
    assert_eq!(said(&app), 0, "nobody is in a world yet");
    enter(&mut app, 1);
    app.update();
    app.update();
    assert_eq!(said(&app), 1);
    app.insert_resource(OnlineState::new(true));
    app.update();
    enter(&mut app, 2);
    app.update();
    assert_eq!(said(&app), 2);
}

#[test]
fn a_newer_card_keeps_both_settings_and_hears_nothing() {
    let mut app = app(0x1e84);
    enter(&mut app, 1);
    app.update();
    let state = app.world().resource::<OptionsState>();
    assert!(!state.held(Fix::BetterWater));
    assert!(state.options.qol.on(Fix::BetterWater));
    assert_eq!(said(&app), 0);
}
