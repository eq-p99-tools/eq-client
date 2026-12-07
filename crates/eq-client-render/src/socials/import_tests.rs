use super::*;
use crate::online::testing;
use std::path::Path;

const INI: &str = "[Socials]\nPage1Button1Name=A Name\nPage1Button1Line1=/say first\nPage1Button1Line5=/stand\nPage10Button12Name=A Name\nPage10Button12Line3=/exit\n[HotButtons]\nPage1Button1=E0\nPage1Button2=E119\nPage1Button3=E1\nPage1Button4=E120\nPage1Button5=H0\n";

fn app(dir: &Path) -> App {
    let mut app = App::new();
    let mut online = OnlineState::new(true);
    testing::news(
        &mut online,
        [eq_client_core::WorldEvent::WorldName {
            short_name: "One".into(),
        }],
    );
    testing::admit(&mut online, 1, testing::player(7));
    app.insert_resource(online)
        .insert_resource(crate::ViewerSettings(crate::ViewerConfig {
            installed_client: eq_client_assets::ui::InstalledClient::Titanium,
            eq_directory: Some(dir.to_owned()),
            settings_directory: Some(dir.join("settings")),
            ..Default::default()
        }))
        .init_resource::<Profile>()
        .init_resource::<State>()
        .init_resource::<Bindings>()
        .init_resource::<hotbar::Files>()
        .add_systems(
            Update,
            (profile_files::follow, prepare, hotbar::prepare).chain(),
        );
    app.update();
    app
}

#[test]
fn native_socials_import_once_resolve_only_their_own_hotbuttons_and_survive_restart() {
    let dir = std::env::temp_dir().join(format!("eq-social-snapshot-{}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    let ini = dir.join("Example_One.ini");
    std::fs::write(&ini, INI).unwrap();
    let mut first = app(&dir);
    let now = Instant::now();
    let slots = first.world().resource::<Bindings>().0;
    assert_eq!(
        &slots[..5],
        &[
            Some(Action::Social(1)),
            Some(Action::Social(120)),
            None,
            None,
            Some(Action::Gem(0))
        ]
    );
    let mut state = first.world_mut().resource_mut::<State>();
    state.start(1, 1, now, None).unwrap();
    let commands: Vec<_> = state
        .run
        .as_ref()
        .unwrap()
        .lines
        .iter()
        .map(|line| line.command.as_deref())
        .collect();
    assert_eq!(commands, [Some("/say first"), Some("/stand")]);
    state.reset();
    assert!(state.start(120, 1, now, None).is_err());
    assert_eq!(state.catalog.entries[&120].lines, ["", "", "/exit", "", ""]);
    assert_eq!(std::fs::read_to_string(&ini).unwrap(), INI);
    std::fs::write(&ini, INI.replace("/say first", "/say external")).unwrap();
    let mut second = app(&dir);
    let mut state = second.world_mut().resource_mut::<State>();
    assert_eq!(state.catalog.entries[&1].lines[0], "/say first");
    state.catalog.entries.remove(&1);
    state.save(now);
    let third = app(&dir);
    assert_eq!(third.world().resource::<Bindings>().0[0], None);
    assert_eq!(
        third.world().resource::<Bindings>().0[1],
        Some(Action::Social(120))
    );
    std::fs::remove_dir_all(dir).unwrap();
}

#[test]
fn native_socials_leave_existing_and_unreadable_profiles_untouched() {
    let dir = std::env::temp_dir().join(format!("eq-social-existing-{}", std::process::id()));
    let settings = dir.join("settings");
    std::fs::create_dir_all(&settings).unwrap();
    std::fs::write(dir.join("Example_One.ini"), INI).unwrap();
    let profile = profile_files::CharacterProfile {
        character: "Example".into(),
        world: "One".into(),
    };
    let saved = settings.join(profile_files::exact_name("socials", &profile));
    for contents in [
        "# eq-client socials v1\nserial 1\n1\tOwn\t/sit\n",
        "invalid format\n",
        "# eq-client socials v1\nserial 0\n",
    ] {
        std::fs::write(&saved, contents).unwrap();
        let loaded = app(&dir);
        let state = loaded.world().resource::<State>();
        assert_eq!(state.catalog.named("A Name"), None);
        assert_eq!(state.load_error.is_some(), contents.starts_with("invalid"));
        assert_eq!(
            state.catalog.named("Own"),
            contents.contains("Own").then_some(1)
        );
        assert_eq!(loaded.world().resource::<Bindings>().0[0], None);
        assert_eq!(std::fs::read_to_string(&saved).unwrap(), contents);
    }
    std::fs::remove_dir_all(dir).unwrap();
}

#[test]
fn native_socials_concurrent_first_import_keeps_the_first_complete_file() {
    let dir = std::env::temp_dir().join(format!("eq-social-seed-{}", std::process::id()));
    let mut store = Store::default();
    store.open(Some(&dir));
    assert_eq!(store.seed("socials.txt", "first").unwrap(), None);
    assert_eq!(
        store.seed("socials.txt", "second").unwrap().as_deref(),
        Some("first")
    );
    std::fs::remove_dir_all(dir).unwrap();
}
