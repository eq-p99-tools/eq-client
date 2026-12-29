use super::super::testing::{Fake, Heard, server};
use super::super::{LoginServer, Request, claim, watch};
use super::*;
use crate::texture_cache::{Preference, Toggle};
use bevy::input::keyboard::{Key, KeyboardInput};
use eq_client_core::{
    ClientCommand, WorldEvent,
    servers::{ServerChoice, ServerStatus},
};
use std::{
    fmt::Write as _,
    path::PathBuf,
    sync::{Arc, Mutex},
};

/// Pictures, a template and a backdrop the screens share, each defined
/// outside the screen files, as the installed set defines its own.
const PIECES: &str = r#"<XML>
        <Ui2DAnimation item="A_Plain"><Frames><Texture>pieces.tga</Texture>
            <Location><X>0</X><Y>0</Y></Location><Size><CX>64</CX><CY>16</CY></Size></Frames>
        </Ui2DAnimation>
        <Ui2DAnimation item="A_Dim"><Frames><Texture>pieces.tga</Texture>
            <Location><X>0</X><Y>16</Y></Location><Size><CX>64</CX><CY>16</CY></Size></Frames>
        </Ui2DAnimation>
        <WindowDrawTemplate item="WDT_Box"><Background>box.tga</Background></WindowDrawTemplate>
        <StaticAnimation item="Backdrop">
            <Location><X>0</X><Y>0</Y></Location><Size><CX>640</CX><CY>480</CY></Size>
            <Animation>A_Plain</Animation>
        </StaticAnimation>
    </XML>"#;

/// A button of the test set, in this test's own words.
fn button(item: &str, id: &str, y: u32) -> String {
    format!(
        "<Button item=\"{item}\"><ScreenID>{id}</ScreenID><Text>Skin {item}</Text>\
             <Location><X>40</X><Y>{y}</Y></Location><Size><CX>120</CX><CY>30</CY></Size>\
             <ButtonDrawTemplate><Normal>A_Plain</Normal><Disabled>A_Dim</Disabled>\
             </ButtonDrawTemplate></Button>"
    )
}

/// A label of the test set.
fn label(item: &str, words: &str, y: u32) -> String {
    format!(
        "<Label item=\"{item}\"><Location><X>325</X><Y>{y}</Y></Location>\
             <Size><CX>200</CX><CY>16</CY></Size><Text>{words}</Text>\
             <AlignCenter>true</AlignCenter></Label>"
    )
}

/// A box of text of the test set.
fn edit_box(id: &str, y: u32) -> String {
    format!(
        "<Editbox item=\"{id}Box\"><ScreenID>{id}</ScreenID>\
             <DrawTemplate>WDT_Box</DrawTemplate>\
             <Location><X>325</X><Y>{y}</Y></Location>\
             <Size><CX>200</CX><CY>24</CY></Size></Editbox>"
    )
}

/// The login screen of the test set.
fn connect() -> String {
    let boxes = edit_box("UsernameEdit", 160) + &edit_box("PasswordEdit", 200);
    format!(
        "<XML>{}{}{boxes}{}{}{}{}\
             <Screen item=\"connect\"><Size><CX>640</CX><CY>480</CY></Size>\
             <Pieces>Backdrop</Pieces><Pieces>LOGIN_AccountLabel</Pieces>\
             <Pieces>LOGIN_QuickConnectToLabel</Pieces><Pieces>UsernameEditBox</Pieces>\
             <Pieces>PasswordEditBox</Pieces><Pieces>LOGIN_Connect</Pieces>\
             <Pieces>LOGIN_Quick</Pieces><Pieces>LOGIN_Cancel</Pieces>\
             <Pieces>LOGIN_Chat</Pieces></Screen></XML>",
        label("LOGIN_AccountLabel", "Skin account words", 140),
        label("LOGIN_QuickConnectToLabel", "Sample world", 420),
        button("LOGIN_Connect", "ConnectButton", 240),
        button("LOGIN_Quick", "QuickConnectButton", 280),
        button("LOGIN_Cancel", "CancelButton", 320),
        button("LOGIN_Chat", "ChatButton", 360),
    )
}

/// The list of worlds of the test set.
fn server_select() -> String {
    format!(
        "<XML><Listbox item=\"SERVERSELECT_List\"><ScreenID>ServerList</ScreenID>\
             <DrawTemplate>WDT_Box</DrawTemplate>\
             <Location><X>40</X><Y>60</Y></Location><Size><CX>560</CX><CY>300</CY></Size>\
             <Columns><Width>300</Width><Heading>Skin name heading</Heading></Columns>\
             <Columns><Width>200</Width><Heading>Skin state heading</Heading></Columns>\
             </Listbox>{}{}{}{}{}\
             <Screen item=\"serverselect\"><Size><CX>640</CX><CY>480</CY></Size>\
             <Pieces>Backdrop</Pieces><Pieces>SERVERSELECT_List</Pieces>\
             <Pieces>SERVERSELECT_LastServerLabel</Pieces><Pieces>SERVERSELECT_Play</Pieces>\
             <Pieces>SERVERSELECT_PlayLast</Pieces><Pieces>SERVERSELECT_Exit</Pieces>\
             <Pieces>SERVERSELECT_News</Pieces></Screen></XML>",
        label("SERVERSELECT_LastServerLabel", "Sample last", 380),
        button("SERVERSELECT_Play", "PlayButton", 400),
        button("SERVERSELECT_PlayLast", "PlayLastServerButton", 400),
        button("SERVERSELECT_Exit", "ExitButton", 440),
        button("SERVERSELECT_News", "NewsButton", 440),
    )
}

/// An installation whose default skin has the test login set, or only
/// these of its files.
fn installation(name: &str, files: &[&str]) -> PathBuf {
    let install = std::env::temp_dir().join(format!(
        "eq-client-login-look-{}-{name}",
        std::process::id()
    ));
    let skin = install.join("uifiles").join("default");
    std::fs::create_dir_all(&skin).unwrap();
    let set = [
        ("EQLSUI_Pieces.xml", PIECES.to_owned()),
        (LOGIN.0, connect()),
        (WORLDS.0, server_select()),
    ];
    let mut index = String::from("<XML><Composite>");
    for (file, text) in set.iter().filter(|(file, _)| files.contains(file)) {
        std::fs::write(skin.join(file), text).unwrap();
        write!(index, "<Include>{file}</Include>").unwrap();
    }
    index.push_str("</Composite></XML>");
    std::fs::write(skin.join(LOGIN_SET), index).unwrap();
    install
}

/// Every file of the test set.
const WHOLE: [&str; 3] = ["EQLSUI_Pieces.xml", LOGIN.0, WORLDS.0];

/// An app on this installation, offering these login servers.
fn login_host(install: &Path, servers: Vec<LoginServer>) -> (App, Arc<Mutex<Heard>>) {
    let heard = Arc::new(Mutex::new(Heard::default()));
    let fake = Fake {
        servers,
        heard: heard.clone(),
    };
    let mut app = crate::testing::app();
    app.world_mut()
        .resource_mut::<crate::ViewerSettings>()
        .0
        .eq_directory = Some(install.to_owned());
    app.insert_resource(FrontEnd::new(Box::new(fake)))
        .insert_resource(OnlineState::new(true))
        .insert_resource(crate::online::Updates(std::sync::Mutex::new(None)))
        .init_resource::<Time<Real>>()
        .add_message::<KeyboardInput>()
        .add_message::<AppExit>();
    (app, heard)
}

fn launch(install: &Path, servers: Vec<LoginServer>) -> (App, Arc<Mutex<Heard>>) {
    let (mut app, heard) = login_host(install, servers);
    app.add_systems(
        Update,
        (
            claim,
            read,
            (form::form, worlds::worlds),
            login_screen,
            worlds_screen,
            watch,
        )
            .chain(),
    );
    app.update();
    (app, heard)
}

/// The words the screens show.
fn shown(app: &mut App) -> Vec<String> {
    app.world_mut()
        .query::<&Text>()
        .iter(app.world())
        .map(|text| text.0.clone())
        .collect()
}

fn count<T: Component>(app: &mut App) -> usize {
    app.world_mut()
        .query_filtered::<(), With<T>>()
        .iter(app.world())
        .count()
}

/// Whether the control with this action is greyed, and whether this
/// client has nothing for it yet.
fn control<T: Component + PartialEq>(app: &mut App, action: &T) -> (bool, bool) {
    app.world_mut()
        .query::<(&T, Has<skinned::Greyed>, Has<crate::outbox::Needs>)>()
        .iter(app.world())
        .find(|(each, ..)| *each == action)
        .map(|(_, greyed, missing)| (greyed, missing))
        .expect("the screen shows the control")
}

/// Clicks the control with this action, as the player does.
fn press<T: Component + PartialEq>(app: &mut App, action: &T) {
    let pressed = app
        .world_mut()
        .query::<(Entity, &T)>()
        .iter(app.world())
        .find(|(_, each)| *each == action)
        .map(|(entity, _)| entity)
        .expect("the screen shows the control");
    crate::clicks::testing::click(app, pressed);
}

fn type_text(app: &mut App, text: &str) {
    let window = app
        .world_mut()
        .query_filtered::<Entity, With<Window>>()
        .single(app.world())
        .unwrap();
    for character in text.chars() {
        app.world_mut().write_message(KeyboardInput {
            key_code: KeyCode::KeyA,
            logical_key: Key::Character(character.to_string().into()),
            state: bevy::input::ButtonState::Pressed,
            text: Some(character.to_string().into()),
            repeat: false,
            window,
        });
    }
    app.update();
}

fn world(name: &str, status: ServerStatus, players: Option<u32>) -> ServerChoice {
    ServerChoice {
        name: name.into(),
        status,
        players,
        preferred: false,
    }
}

/// The login server lists three worlds, the first of them down.
fn list(app: &mut App) {
    crate::online::testing::news(
        &mut app.world_mut().resource_mut::<OnlineState>(),
        [WorldEvent::ServerSelection {
            selection_id: 5,
            servers: vec![
                world("Down", ServerStatus::Down, None),
                world("Busy", ServerStatus::Up, Some(40)),
                world("Quiet", ServerStatus::Up, Some(2)),
            ],
        }],
    );
    app.update();
}

/// What the session was asked since last looked.
fn queue(heard: &Arc<Mutex<Heard>>) -> Vec<ClientCommand> {
    let heard = heard.lock().unwrap();
    std::iter::from_fn(|| heard.sessions[0].1.try_recv().ok()).collect()
}

#[test]
fn the_skins_login_screen_shows_in_place_of_the_clients_own_and_logs_in() {
    let install = installation("login", &WHOLE);
    let (mut app, heard) = launch(&install, vec![server("Example", "remembered")]);
    std::fs::remove_dir_all(&install).unwrap();
    assert!(app.world().resource::<LoginLook>().official());
    assert_eq!(count::<LoginRoot>(&mut app), 1);
    assert_eq!(count::<form::Root>(&mut app), 0);
    // The skin's words, the remembered account, and the login server
    // picker, which is ours.
    let words = shown(&mut app);
    for expected in ["Skin account words", "Skin LOGIN_Connect", "remembered"] {
        assert!(words.iter().any(|text| text == expected), "{expected}");
    }
    assert!(words.iter().any(|text| text == "Example"));
    // Words on one line stand in the middle of their box where the skin says so.
    let world = app.world_mut();
    let boxed = world
        .query::<(&Text, &ChildOf)>()
        .iter(world)
        .find_map(|(text, line)| (text.0 == "Skin account words").then_some(line.parent()))
        .unwrap();
    let boxed = world.get::<Node>(boxed).unwrap();
    assert_eq!(boxed.justify_content, JustifyContent::Center);
    // Quick Connect needs a world remembered here; the login chat is
    // this client's to build yet.
    assert_eq!(
        control(&mut app, &form::Action::QuickConnect),
        (true, false)
    );
    assert_eq!(control(&mut app, &form::Action::Connect), (false, false));
    let chat = app
        .world_mut()
        .query_filtered::<Has<skinned::Greyed>, With<crate::outbox::Needs>>()
        .iter(app.world())
        .collect::<Vec<_>>();
    assert_eq!(chat, [true]);
    // The password shows as stars, never as typed.
    type_text(&mut app, "secret");
    let words = shown(&mut app);
    assert!(words.iter().any(|text| text == "******_"));
    assert!(!words.iter().any(|text| text.contains("secret")));
    press(&mut app, &form::Action::Connect);
    assert_eq!(
        heard.lock().unwrap().connects,
        [(0, "remembered".to_owned(), "secret".to_owned())]
    );
    // Under way, Connect is greyed and Cancel stops the login.
    assert_eq!(control(&mut app, &form::Action::Connect), (true, false));
    press(&mut app, &form::Action::Cancel);
    assert!(!app.world().resource::<FrontEnd>().running());
    assert!(super::super::Worker::finished(
        &heard.lock().unwrap().sessions[0].2
    ));
    assert_eq!(app.world().resource::<Messages<AppExit>>().len(), 0);
    // With none under way, Cancel leaves the game.
    press(&mut app, &form::Action::Cancel);
    assert_ne!(app.world().resource::<Messages<AppExit>>().len(), 0);
}

#[test]
fn the_skins_list_of_worlds_plays_the_highlighted_or_the_last_world() {
    let install = installation("worlds", &WHOLE);
    let mut remembered = server("Example", "someone");
    remembered.world = Some("Busy".into());
    let (mut app, heard) = launch(&install, vec![remembered]);
    std::fs::remove_dir_all(&install).unwrap();
    // The login screen names the world Quick Connect plays on.
    assert!(shown(&mut app).iter().any(|text| text == "Busy"));
    assert_eq!(
        control(&mut app, &form::Action::QuickConnect),
        (false, false)
    );
    app.world_mut().resource_mut::<FrontEnd>().request = Some(Request::Connect);
    app.update();
    list(&mut app);
    assert_eq!(count::<WorldsRoot>(&mut app), 1);
    assert_eq!(count::<LoginRoot>(&mut app), 0);
    assert_eq!(count::<worlds::Root>(&mut app), 0);
    let words = shown(&mut app);
    for expected in ["Skin name heading", "40 players", "Down", "2 players"] {
        assert!(words.iter().any(|text| text == expected), "{expected}");
    }
    // The last world's label names the world, never the skin's sample.
    assert_eq!(words.iter().filter(|text| *text == "Busy").count(), 2);
    assert!(!words.iter().any(|text| text == "Sample last"));
    // News is this client's to build yet.
    assert_eq!(count::<crate::outbox::Needs>(&mut app), 1);
    // A click highlights a world, and the list drawn again keeps its
    // place.
    app.world_mut()
        .query_filtered::<&mut ScrollPosition, With<worlds::Rows>>()
        .single_mut(app.world_mut())
        .unwrap()
        .y = 30.0;
    press(&mut app, &worlds::Action::World(2));
    assert_eq!(app.world().resource::<FrontEnd>().highlighted, Some(2));
    let offset = app
        .world_mut()
        .query_filtered::<&ScrollPosition, With<worlds::Rows>>()
        .single(app.world())
        .unwrap()
        .y;
    assert!((offset - 30.0).abs() < 0.01);
    // Play Last Server plays the remembered world, not the highlighted.
    press(&mut app, &worlds::Action::PlayLast);
    assert_eq!(
        queue(&heard),
        [ClientCommand::SelectServer {
            selection_id: 5,
            index: 1
        }]
    );
    // Asked, Play waits for the answer; Exit goes back to logging in.
    assert_eq!(control(&mut app, &worlds::Action::Play), (true, false));
    press(&mut app, &worlds::Action::Back);
    assert!(!app.world().resource::<FrontEnd>().running());
    assert_eq!(count::<WorldsRoot>(&mut app), 0);
    assert_eq!(count::<LoginRoot>(&mut app), 1);
}

#[test]
fn file_progress_draws_on_both_login_screens_and_clears_when_the_session_stops() {
    let install = installation("file-progress", &WHOLE);
    let (mut app, heard) = launch(&install, vec![server("Example", "remembered")]);
    std::fs::remove_dir_all(&install).unwrap();
    app.world_mut().resource_mut::<FrontEnd>().request = Some(Request::Connect);
    app.update();
    app.world_mut().resource_mut::<OnlineState>().checking_files = Some((1, 3, 123));
    app.update();
    app.update();
    assert!(
        shown(&mut app)
            .iter()
            .any(|text| { text == "Checking client files: 1/3 | 123 bytes read | Escape: stop" })
    );
    // The installed world list uses the same progress and can still go back.
    list(&mut app);
    // Let the highlighted row settle before a press/release pair; a
    // redrawn control correctly cancels a click begun on its old entity.
    app.update();
    assert!(
        shown(&mut app)
            .iter()
            .any(|text| { text == "Checking client files: 1/3 | 123 bytes read | Escape: back" })
    );
    press(&mut app, &worlds::Action::Back);
    app.update();
    assert!(!app.world().resource::<FrontEnd>().running());
    assert!(super::super::Worker::finished(
        &heard.lock().unwrap().sessions[0].2
    ));
    assert!(
        !shown(&mut app)
            .iter()
            .any(|text| text.contains("Checking client files"))
    );
    // New login resets the attached producer's progress, even if its old
    // value remained when the previous worker was cancelled.
    app.world_mut().resource_mut::<FrontEnd>().request = Some(Request::Connect);
    app.update();
    app.update();
    assert!(app.world().resource::<FrontEnd>().running());
    assert_eq!(app.world().resource::<OnlineState>().checking_files, None);
    assert!(
        !shown(&mut app)
            .iter()
            .any(|text| text.contains("Checking client files"))
    );
    // Completion clears progress without ending an otherwise active login.
    app.world_mut().resource_mut::<OnlineState>().checking_files = Some((2, 3, 456));
    app.update();
    app.update();
    app.world_mut().resource_mut::<OnlineState>().checking_files = None;
    app.update();
    app.update();
    assert!(
        shown(&mut app)
            .iter()
            .any(|text| text == "Logging in... | Escape: stop")
    );
    assert!(app.world().resource::<FrontEnd>().running());
    assert_eq!(
        app.world()
            .resource::<FrontEnd>()
            .screen(app.world().resource::<OnlineState>()),
        Showing::Login
    );
}

#[test]
fn quick_connect_plays_on_the_remembered_world_once_the_list_shows_it() {
    let install = installation("quick", &WHOLE);
    let mut remembered = server("Example", "someone");
    remembered.world = Some("Busy".into());
    let (mut app, heard) = launch(&install, vec![remembered]);
    std::fs::remove_dir_all(&install).unwrap();
    type_text(&mut app, "secret");
    press(&mut app, &form::Action::QuickConnect);
    assert_eq!(heard.lock().unwrap().connects.len(), 1);
    list(&mut app);
    app.update();
    assert_eq!(
        queue(&heard),
        [ClientCommand::SelectServer {
            selection_id: 5,
            index: 1
        }]
    );
    // A plain Connect leaves the choice to the player.
    let mut again = server("Example", "someone");
    again.world = Some("Busy".into());
    let install = installation("plain", &WHOLE);
    let (mut app, heard) = launch(&install, vec![again]);
    std::fs::remove_dir_all(&install).unwrap();
    type_text(&mut app, "secret");
    press(&mut app, &form::Action::Connect);
    list(&mut app);
    app.update();
    assert_eq!(queue(&heard), []);
    assert_eq!(app.world().resource::<FrontEnd>().highlighted, Some(1));
}

#[test]
fn without_both_of_the_skins_screens_the_clients_own_windows_show() {
    for (name, files) in [
        ("none", &[][..]),
        ("half", &["EQLSUI_Pieces.xml", LOGIN.0][..]),
    ] {
        let install = installation(name, files);
        let (mut app, _) = launch(&install, vec![server("Example", "remembered")]);
        std::fs::remove_dir_all(&install).unwrap();
        assert!(!app.world().resource::<LoginLook>().official(), "{name}");
        assert_eq!(count::<LoginRoot>(&mut app), 0, "{name}");
        assert_eq!(count::<form::Root>(&mut app), 1, "{name}");
        assert_no_login_art(&mut app);
        assert_eq!(behind::<form::Root>(&mut app), theme::COVER);
    }
}

#[test]
fn the_picker_sits_above_the_screen_where_the_window_has_room_for_it() {
    let above = Area { y: -37.0, ..PICKER };
    // A 1080-row window leaves 300 rows above a 480-row screen.
    assert_eq!(picker_place(Some(1080.0), 480.0), above);
    // Its name, itself and the gap take 55 rows.
    assert_eq!(picker_place(Some(590.0), 480.0), above);
    assert_eq!(picker_place(Some(589.0), 480.0), PICKER);
    assert_eq!(picker_place(Some(480.0), 480.0), PICKER);
    // With no window to measure, it stays inside.
    assert_eq!(picker_place(None, 480.0), PICKER);
}

#[test]
fn the_picker_moves_inside_the_screen_in_a_window_too_short_for_it_above() {
    let install = installation("picker", &WHOLE);
    let (mut app, _) = launch(&install, vec![server("Example", "remembered")]);
    std::fs::remove_dir_all(&install).unwrap();
    // Where the picker's top is, from the screen's top left.
    let top = |app: &mut App| {
        let mut pickers = app.world_mut().query::<(&form::Action, &Node)>();
        let tops = pickers
            .iter(app.world())
            .filter(|(action, _)| **action == form::Action::NextServer)
            .map(|(_, node)| node.top)
            .collect::<Vec<_>>();
        assert_eq!(tops.len(), 1, "one picker");
        tops[0]
    };
    let resize = |app: &mut App, height: f32| {
        let mut windows = app.world_mut().query::<&mut Window>();
        let mut window = windows.single_mut(app.world_mut()).unwrap();
        window.resolution.set(1280.0, height);
        app.update();
    };
    // The tests' window, 720 rows tall, has room above the screen.
    assert_eq!(top(&mut app), px(-37.0));
    assert!(shown(&mut app).iter().any(|text| text == "Login server"));
    // A short window draws the screen again with the picker inside, and
    // a tall one draws it above again.
    resize(&mut app, 480.0);
    assert_eq!(top(&mut app), px(100.0));
    assert_eq!(count::<LoginRoot>(&mut app), 1);
    resize(&mut app, 1080.0);
    assert_eq!(top(&mut app), px(-37.0));
    assert_eq!(count::<LoginRoot>(&mut app), 1);
}

/// The test set, with its login screen on a made-up picture laid out as the
/// original's, cut in six as the original's is, and a line of words on the
/// half the form is not on.
fn pictured(name: &str) -> PathBuf {
    let install = installation(name, &WHOLE);
    let skin = install.join("uifiles").join("default");
    let mut pieces = PIECES.replace("</XML>", "");
    let mut names = String::new();
    for (number, ([x, y, width, height], tile)) in panel::testing::tiles(&panel::testing::picture())
        .into_iter()
        .enumerate()
    {
        tile.save(skin.join(format!("tile{number}.tga"))).unwrap();
        write!(
            pieces,
            "<Ui2DAnimation item=\"A_Tile{number}\"><Frames><Texture>tile{number}.tga</Texture>\
             <Location><X>0</X><Y>0</Y></Location><Size><CX>{width}</CX><CY>{height}</CY></Size>\
             </Frames></Ui2DAnimation><StaticAnimation item=\"Tile{number}\">\
             <Location><X>{x}</X><Y>{y}</Y></Location><Size><CX>{width}</CX><CY>{height}</CY>\
             </Size><Animation>A_Tile{number}</Animation></StaticAnimation>"
        )
        .unwrap();
        write!(names, "<Pieces>Tile{number}</Pieces>").unwrap();
    }
    pieces.push_str(
        "<Label item=\"Mark\"><Location><X>25</X><Y>400</Y></Location>\
         <Size><CX>200</CX><CY>32</CY></Size><Text>Skin trademark words</Text></Label></XML>",
    );
    let backdrop = "<Pieces>Backdrop</Pieces>";
    let login = connect()
        .replace("<X>40</X>", "<X>325</X>")
        .replace(backdrop, &format!("{names}<Pieces>Mark</Pieces>"));
    let list = server_select().replace(backdrop, &names);
    for (file, text) in [
        ("EQLSUI_Pieces.xml", pieces),
        (LOGIN.0, login),
        (WORLDS.0, list),
    ] {
        std::fs::write(skin.join(file), text).unwrap();
    }
    install
}

fn show_scene(app: &mut App, shown: bool) {
    app.insert_resource(LoginScene::for_tests(shown));
    app.update();
}

fn assert_login_art(app: &mut App) {
    let mut nodes = app.world_mut().query::<(&Name, &ImageNode, Has<Button>)>();
    for layer in ["Login loading background", "Marginal Advantage logo"] {
        let drawn = nodes
            .iter(app.world())
            .filter(|(name, _, _)| name.as_str() == layer)
            .map(|(_, image, button)| (image.color.alpha(), button))
            .collect::<Vec<_>>();
        assert_eq!(drawn, [(1.0, false)], "{layer}");
    }
}

#[test]
fn the_live_login_opens_on_the_client_title_without_a_centred_picture_or_form() {
    let install = pictured("opening");
    let (mut app, _) = login_host(&install, vec![server("Example", "remembered")]);
    app.insert_resource(LoginScene::opening_for_tests())
        .add_systems(Update, (claim, read, form::form, login_screen).chain());
    app.update();
    std::fs::remove_dir_all(&install).unwrap();
    assert_login_art(&mut app);
    assert_eq!(pictures(&mut app, 256.0, 256.0), 0);
    assert_eq!(count::<LoginRoot>(&mut app), 0);
    assert_eq!(count::<form::Root>(&mut app), 0);
    type_text(&mut app, "abc");
    show_scene(&mut app, true);
    assert!(shown(&mut app).iter().any(|word| word == "***_"));
    assert_eq!(behind::<LoginRoot>(&mut app), Color::NONE);
    assert_eq!(pictures(&mut app, 256.0, 256.0), 0);
}

#[test]
fn a_scripted_request_and_cancel_work_during_the_login_cover() {
    let install = pictured("scripted-cover");
    let (mut app, heard) = login_host(&install, vec![server("Example", "remembered")]);
    app.insert_resource(LoginScene::opening_for_tests())
        .init_resource::<crate::select_preview::Preview>()
        .add_systems(
            Update,
            (
                claim,
                read,
                form::form,
                login_screen,
                crate::select_preview::veil,
            )
                .chain(),
        );
    let hud = app.world_mut().spawn(Node::default()).id();
    app.world_mut()
        .resource_mut::<crate::ViewerSettings>()
        .0
        .script = Some(crate::script::Program::parse("login()\n", Path::new(".")).unwrap());
    app.update();
    std::fs::remove_dir_all(&install).unwrap();
    assert_eq!(control(&mut app, &form::Action::Connect), (false, false));
    // The script's login step fills the ordinary request and the ordinary
    // form consumes it, before the scene is shown or even read.
    {
        let mut front = app.world_mut().resource_mut::<FrontEnd>();
        front.type_scripted().unwrap();
        front.request = Some(Request::Connect);
    }
    app.update();
    assert_eq!(
        heard.lock().unwrap().connects,
        [(0, "scripted".into(), "secret".into())]
    );
    assert!(app.world().resource::<FrontEnd>().running());
    app.world_mut()
        .resource_mut::<crate::ViewerSettings>()
        .0
        .script = None;
    app.update();
    assert_eq!(control(&mut app, &form::Action::Cancel), (false, false));
    assert_eq!(
        app.world().get::<Visibility>(hud),
        Some(&Visibility::Hidden)
    );
    assert!(
        shown(&mut app)
            .iter()
            .any(|text| text == "Logging in... | Escape: stop")
    );
    let mut roots = app
        .world_mut()
        .query_filtered::<&Visibility, Or<(With<LoginRoot>, With<OpeningCover>)>>();
    let visible = roots
        .iter(app.world())
        .filter(|v| **v != Visibility::Hidden)
        .count();
    assert_eq!(visible, 2);
    press(&mut app, &form::Action::Cancel);
    assert!(!app.world().resource::<FrontEnd>().running());
    assert_eq!(heard.lock().unwrap().connects.len(), 1);
}

#[test]
fn the_loading_pictures_fit_the_window_and_do_not_intercept_input() {
    let install = pictured("loading-fit");
    let (mut app, _) = login_host(&install, vec![server("Example", "remembered")]);
    app.insert_resource(LoginScene::opening_for_tests())
        .add_systems(Update, (claim, read, form::form, login_screen).chain());
    for (wide, high) in [
        (800.0, 600.0),
        (1280.0, 720.0),
        (3840.0, 1080.0),
        (4400.0, 1080.0),
        (3840.0, 2160.0),
    ] {
        let mut windows = app.world_mut().query::<&mut Window>();
        windows
            .single_mut(app.world_mut())
            .unwrap()
            .resolution
            .set(wide, high);
        app.update();
        assert_login_art(&mut app);
        let mut nodes = app.world_mut().query::<(
            &Name,
            &Node,
            &bevy::ui::FocusPolicy,
            &bevy::picking::Pickable,
        )>();
        let scale = (0.9 * wide / 1240.0).min(0.54 * high / 760.0);
        for (name, w, h) in [
            ("Login loading background", high * (32.0 / 9.0), high),
            ("Marginal Advantage logo", 1320.0 * scale, 840.0 * scale),
        ] {
            let (_, node, focus, pick) = nodes
                .iter(app.world())
                .find(|(id, ..)| id.as_str() == name)
                .unwrap();
            assert_eq!(*focus, bevy::ui::FocusPolicy::Pass);
            assert!(!pick.is_hoverable && !pick.should_block_lower);
            for (val, expected) in [
                (node.left, (wide - w) * 0.5),
                (node.top, (high - h) * 0.5),
                (node.width, w),
                (node.height, h),
            ] {
                let Val::Px(actual) = val else {
                    panic!("expected pixel placement")
                };
                assert!(
                    (actual - expected).abs() < 0.01,
                    "{name} at {wide}x{high}: {actual}, expected {expected}"
                );
            }
        }
    }
    std::fs::remove_dir_all(&install).unwrap();
}

fn blank_tiles(install: &Path, pixel: image::Rgba<u8>) {
    for number in 0..6 {
        image::RgbaImage::from_pixel(256, 256, pixel)
            .save(install.join(format!("uifiles/default/tile{number}.tga")))
            .unwrap();
    }
}

#[test]
fn a_blank_login_picture_uses_one_whole_backup_in_installation_order() {
    let install = pictured("whole-backup");
    for (skin, colour) in [
        ("default_old", [42_u8, 132, 191, 255]),
        ("velious", [198, 51, 68, 255]),
    ] {
        let folder = install.join("uifiles").join(skin);
        std::fs::create_dir_all(&folder).unwrap();
        let mut picture = panel::testing::picture();
        picture.put_pixel(20, 20, image::Rgba(colour));
        for (number, (_, tile)) in panel::testing::tiles(&picture).into_iter().enumerate() {
            tile.save(folder.join(format!("tile{number}.tga"))).unwrap();
        }
    }
    blank_tiles(&install, image::Rgba([255, 255, 255, 0]));
    for (skin, colour) in [
        ("default_old", [42_u8, 132, 191, 255]),
        ("velious", [198, 51, 68, 255]),
    ] {
        let (mut app, _) = launch(&install, vec![server("Example", "remembered")]);
        assert_eq!(pictures(&mut app, 640.0, 480.0), 1, "{skin}");
        assert_eq!(pictures(&mut app, 256.0, 256.0), 0);
        let mut nodes = app.world_mut().query::<(&Node, &ImageNode)>();
        let (_, picture) = nodes
            .iter(app.world())
            .find(|(node, _)| node.width == px(640))
            .unwrap();
        let image = app
            .world()
            .resource::<Assets<Image>>()
            .get(&picture.image)
            .unwrap();
        let pixels = image.data.as_deref().unwrap();
        let at = 4 * (20 * 640 + 20);
        assert_eq!(&pixels[at..at + 4], &colour);
        let at = 4 * (100 * 640 + 500);
        assert_eq!(&pixels[at..at + 4], &panel::testing::GOLD.0);
        assert!(
            shown(&mut app)
                .iter()
                .any(|word| word == "Skin LOGIN_Connect")
        );
        std::fs::remove_dir_all(install.join("uifiles").join(skin)).unwrap();
    }
    std::fs::remove_dir_all(&install).unwrap();
}

fn with_live_scene(app: &mut App) {
    app.init_resource::<Assets<Mesh>>()
        .init_resource::<Assets<StandardMaterial>>()
        .init_resource::<Assets<bevy::mesh::skinning::SkinnedMeshInverseBindposes>>()
        .add_systems(
            Update,
            (
                crate::login_scene::watch,
                crate::login_scene::run,
                claim,
                read,
                form::form,
                login_screen,
            )
                .chain(),
        );
}

fn advance_login(app: &mut App, millis: u64) {
    app.world_mut()
        .resource_mut::<Time<Real>>()
        .advance_by(std::time::Duration::from_millis(millis));
    app.update();
}

fn opening_key(app: &mut App, key: KeyCode) {
    app.world_mut()
        .resource_mut::<ButtonInput<KeyCode>>()
        .press(key);
    app.update();
    app.world_mut()
        .resource_mut::<ButtonInput<KeyCode>>()
        .reset_all();
}

#[derive(Clone, Copy, Debug)]
enum LoginStart {
    Typed,
    Saved,
    Script,
}

fn start_under_painting(app: &mut App, start: LoginStart) -> (&'static str, &'static str) {
    if matches!(start, LoginStart::Script) {
        let mut front = app.world_mut().resource_mut::<FrontEnd>();
        front.type_scripted().unwrap();
        front.request = Some(Request::Connect);
        app.update();
        return ("scripted", "secret");
    }
    let account = if matches!(start, LoginStart::Typed) {
        type_text(app, "typed");
        opening_key(app, KeyCode::Tab);
        "typed"
    } else {
        "remembered"
    };
    type_text(app, "abc");
    opening_key(app, KeyCode::Enter);
    (account, "abc")
}

fn assert_centred(app: &mut App) {
    assert_login_art(app);
    assert!(matches!(
        app.world_mut().query::<&OpeningCover>().single(app.world()),
        Ok(OpeningCover::Centre)
    ));
    assert!(activity_alpha(app).is_some_and(|a| (a - 1.0).abs() < f32::EPSILON));
}

#[derive(Clone, Copy, Debug)]
enum Outcome {
    Pending,
    Refused,
    Cancelled,
}

/// A client whose launch began the login, as `--online` does, after its
/// first frames.
fn launched(files: &[&str], prepare: impl FnOnce(&mut App)) -> (App, Arc<Mutex<Heard>>, PathBuf) {
    use crate::login::{Connection, Logins};
    static RUN: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(0);
    let run = RUN.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
    let install = installation(&format!("automatic-{run}"), files);
    let servers = vec![server("Example", "remembered")];
    let (mut app, heard) = login_host(&install, servers.clone());
    let mut launcher = Fake {
        servers,
        heard: heard.clone(),
    };
    let Connection::Session(session) = launcher.connect(0, "example", "test").unwrap() else {
        panic!("expected a session");
    };
    let (front, updates, _) = FrontEnd::launched(Box::new(launcher), Some(session));
    app.insert_resource(front)
        .insert_resource(crate::online::Updates(Mutex::new(updates)));
    with_live_scene(&mut app);
    app.add_systems(
        Update,
        (
            (crate::online::receive, watch)
                .chain()
                .before(crate::login_scene::watch),
            worlds_screen.after(login_screen),
        ),
    )
    .add_systems(
        PreUpdate,
        crate::escape_route::route.after(crate::clicks::track),
    );
    prepare(&mut app);
    app.update();
    app.update();
    (app, heard, install)
}

fn login_forms(app: &mut App) -> usize {
    count::<LoginRoot>(app) + count::<form::Root>(app)
}

/// The skin's screen offers its Cancel, and the client's own the words.
fn assert_says_it_logs_in(app: &mut App, files: &[&str]) {
    assert_eq!(login_forms(app), 1);
    if files.is_empty() {
        let words = shown(app);
        assert!(words.iter().any(|text| text.starts_with("Logging in...")));
    } else {
        assert_eq!(control(app, &form::Action::Cancel), (false, false));
    }
}

#[test]
fn an_automatic_login_shows_the_painting_until_fifteen_seconds_then_what_it_does() {
    for off in [false, true] {
        for files in [WHOLE.as_slice(), &[]] {
            let (mut app, heard, install) = launched(files, |app| {
                if off {
                    turn_off_scene(app);
                }
                #[cfg(windows)]
                {
                    app.init_resource::<crate::first_paint::Cover>();
                    crate::first_paint::install(app);
                }
            });
            // The scene fails to load early on. The painting still stays.
            if !off {
                LoginScene::fail_read_for_launch_tests(&mut app);
            }
            for millis in [3000, 9000] {
                assert_centred(&mut app);
                assert_eq!(login_forms(&mut app), 0);
                // The first picture waits for the game's own painting.
                #[cfg(windows)]
                assert!(
                    !app.world()
                        .resource::<crate::first_paint::Cover>()
                        .stopped()
                );
                advance_login(&mut app, millis);
            }
            assert_centred(&mut app);
            assert_eq!(login_forms(&mut app), 0);
            advance_login(&mut app, 3000);
            assert!(app.world().resource::<LoginScene>().lake());
            assert_says_it_logs_in(&mut app, files);
            advance_login(&mut app, 30000);
            assert_eq!(login_forms(&mut app), 1);
            assert!(app.world().resource::<FrontEnd>().running());
            assert_eq!(heard.lock().unwrap().connects.len(), 1);
            std::fs::remove_dir_all(install).unwrap();
        }
    }
}

#[test]
fn an_automatic_login_that_ends_opens_the_form_without_a_flash_and_can_be_tried_again() {
    use eq_client_core::{WorldUpdate, world::Link};
    for (refused, files) in [
        (true, WHOLE.as_slice()),
        (true, &[]),
        (false, WHOLE.as_slice()),
        (false, &[]),
    ] {
        let (mut app, heard, install) = launched(files, |_| {});
        let finish = LoginScene::late_for_tests(&mut app);
        advance_login(&mut app, 3000);
        assert_centred(&mut app);
        if refused {
            let (updates, _, worker) = &heard.lock().unwrap().sessions[0];
            *worker.reason.lock().unwrap() = Some("Login refused".into());
            for state in [Link::LoggingIn, Link::Ended] {
                updates.send(WorldUpdate::Connection(state)).unwrap();
            }
        }
        if refused {
            app.update();
        } else {
            opening_key(&mut app, KeyCode::Escape);
        }
        // The scene is still being read: the same painting stays up.
        for _ in 0..3 {
            assert!(!app.world().resource::<FrontEnd>().running());
            assert_centred(&mut app);
            app.update();
        }
        let stopped = &heard.lock().unwrap().sessions[0].2.stopped.clone();
        assert!(stopped.load(std::sync::atomic::Ordering::SeqCst));
        advance_login(&mut app, 12000);
        finish(&mut app);
        assert_eq!(login_forms(&mut app), 1);
        assert_eq!(control(&mut app, &form::Action::Connect), (false, false));
        let words = shown(&mut app);
        assert_eq!(words.iter().any(|text| text == "Login refused"), refused);
        // A second try is the player's own and shows its progress.
        type_text(&mut app, "abc");
        opening_key(&mut app, KeyCode::Enter);
        app.update();
        assert!(app.world().resource::<FrontEnd>().running());
        assert_eq!(heard.lock().unwrap().connects.len(), 2);
        assert_says_it_logs_in(&mut app, files);
        std::fs::remove_dir_all(install).unwrap();
    }
}

#[test]
fn an_automatic_login_gives_way_to_the_list_of_worlds() {
    let (mut app, heard, install) = launched(&WHOLE, |_| {});
    let _reading = LoginScene::late_for_tests(&mut app);
    advance_login(&mut app, 3000);
    assert_centred(&mut app);
    list(&mut app);
    assert_eq!(count::<WorldsRoot>(&mut app), 1);
    assert_eq!(login_forms(&mut app), 0);
    // Past its two seconds the logo goes to the corner, behind the list.
    let mut covers = app.world_mut().query::<&OpeningCover>();
    assert!(matches!(covers.single(app.world()), Ok(OpeningCover::Lake)));
    assert_eq!(heard.lock().unwrap().connects.len(), 1);
    std::fs::remove_dir_all(install).unwrap();
}

#[test]
fn an_automatic_login_keeps_the_form_where_the_painting_cannot_stand_in() {
    let screenshot = |app: &mut App| {
        let mut settings = app.world_mut().resource_mut::<crate::ViewerSettings>();
        settings.0.screenshot = Some("login.png".into());
    };
    for files in [WHOLE.as_slice(), &[]] {
        for unavailable in [false, true] {
            let (mut app, _, install) = launched(files, |app| {
                if unavailable {
                    app.insert_resource(crate::login_scene::CoverUnavailable);
                } else {
                    screenshot(app);
                }
            });
            assert_says_it_logs_in(&mut app, files);
            assert_eq!(count::<OpeningCover>(&mut app), 0);
            std::fs::remove_dir_all(install).unwrap();
        }
    }
}

fn slow_opening(start: LoginStart, end: Outcome) {
    use eq_client_core::{WorldUpdate, world::Link};
    let install = pictured(&format!("under-cover-{start:?}-{end:?}"));
    let saved = if matches!(start, LoginStart::Typed) {
        ""
    } else {
        "remembered"
    };
    let (mut app, heard) = login_host(&install, vec![server("Example", saved)]);
    with_live_scene(&mut app);
    app.add_systems(
        Update,
        (crate::online::receive, watch)
            .chain()
            .before(crate::login_scene::watch),
    );
    if matches!(start, LoginStart::Script) {
        let mut settings = app.world_mut().resource_mut::<crate::ViewerSettings>();
        settings.0.script =
            Some(crate::script::Program::parse("login()\n", Path::new(".")).unwrap());
        settings.0.login_scene = Some(1);
    }
    let finish = LoginScene::late_for_tests(&mut app);
    app.update();
    app.update();
    advance_login(&mut app, 3000);
    let (account, password) = start_under_painting(&mut app, start);
    assert_eq!(
        heard.lock().unwrap().connects,
        [(0, account.into(), password.into())]
    );
    assert!(app.world().resource::<FrontEnd>().running());
    if !matches!(end, Outcome::Pending) {
        let refused = matches!(end, Outcome::Refused);
        if refused {
            let (updates, _, worker) = &heard.lock().unwrap().sessions[0];
            *worker.reason.lock().unwrap() = Some("Login refused".into());
            for state in [Link::LoggingIn, Link::Ended] {
                updates.send(WorldUpdate::Connection(state)).unwrap();
            }
        } else {
            press(&mut app, &form::Action::Cancel);
        }
        app.update();
        let front = app.world().resource::<FrontEnd>();
        assert!(!front.running());
        if refused {
            assert_eq!(front.status, "Login refused");
        }
    }
    assert_centred(&mut app);
    advance_login(&mut app, 11999);
    assert_centred(&mut app);
    advance_login(&mut app, 1);
    assert!(app.world().resource::<LoginScene>().lake());
    finish(&mut app);
    advance_login(&mut app, 1000);
    assert!(app.world().resource::<LoginScene>().lake());
    assert_eq!(count::<LoginRoot>(&mut app), 1);
    if matches!(end, Outcome::Pending) {
        assert!(app.world().resource::<FrontEnd>().running());
    } else {
        assert_eq!(control(&mut app, &form::Action::Connect), (false, false));
        assert!(shown(&mut app).iter().any(|text| text.contains(account)));
    }
    assert_eq!(heard.lock().unwrap().connects.len(), 1);
    std::fs::remove_dir_all(install).unwrap();
}

#[test]
fn typed_saved_and_script_logins_keep_the_painting_and_its_original_deadline() {
    for start in [LoginStart::Typed, LoginStart::Saved, LoginStart::Script] {
        slow_opening(start, Outcome::Pending);
    }
}

#[test]
fn a_refused_login_returns_to_the_form_without_restarting_the_painting() {
    slow_opening(LoginStart::Saved, Outcome::Refused);
}

#[test]
fn cancelling_under_the_painting_keeps_the_original_deadline() {
    slow_opening(LoginStart::Typed, Outcome::Cancelled);
}

fn activity_alpha(app: &mut App) -> Option<f32> {
    let mut nodes = app.world_mut().query::<(&Name, &Children)>();
    let (_, dots) = nodes
        .iter(app.world())
        .find(|(name, _)| name.as_str() == "Login activity")?;
    assert_eq!(dots.len(), 12);
    Some(app.world().get::<BackgroundColor>(*dots.last()?)?.0.alpha())
}

#[test]
fn after_fifteen_seconds_the_lake_stays_even_if_the_read_finishes() {
    let install = pictured("pending-login");
    let (mut app, heard) = login_host(&install, vec![server("Example", "remembered")]);
    with_live_scene(&mut app);
    let finish = LoginScene::late_for_tests(&mut app);
    // Startup and preparing the first frame don't count.
    advance_login(&mut app, 8000);
    advance_login(&mut app, 7000);
    advance_login(&mut app, 9000);
    assert_eq!(count::<LoginRoot>(&mut app), 0);
    advance_login(&mut app, 5999);
    assert_login_art(&mut app);
    assert_eq!(count::<LoginRoot>(&mut app), 0);
    advance_login(&mut app, 1);
    assert_eq!(count::<LoginRoot>(&mut app), 1);
    finish(&mut app);
    for delay in [10, 1000, 30000] {
        assert!(app.world().resource::<LoginScene>().lake());
        advance_login(&mut app, delay);
        assert_login_art(&mut app);
        assert_eq!(count::<OpeningCover>(&mut app), 1);
        assert!(matches!(
            app.world_mut().query::<&OpeningCover>().single(app.world()),
            Ok(OpeningCover::Lake)
        ));
        assert_eq!(control(&mut app, &form::Action::Connect), (false, false));
    }
    type_text(&mut app, "abc");
    press(&mut app, &form::Action::Connect);
    assert_eq!(
        heard.lock().unwrap().connects,
        [(0, "remembered".into(), "abc".into())]
    );
    press(&mut app, &form::Action::Cancel);
    assert!(!app.world().resource::<FrontEnd>().running());
    assert_eq!(count::<LoginRoot>(&mut app), 1);
    assert_login_art(&mut app);
    assert_eq!(count::<LoginRoot>(&mut app), 1);
    app.insert_resource(super::super::testing::past_login());
    app.update();
    app.insert_resource(FrontEnd::new(Box::new(Fake {
        servers: vec![server("Example", "remembered")],
        heard,
    })));
    app.update();
    assert_login_art(&mut app);
    assert_eq!(count::<LoginRoot>(&mut app), 0);
    std::fs::remove_dir_all(&install).unwrap();
}

#[test]
fn the_plain_login_form_also_centres_over_the_lake_after_timeout() {
    let install = installation("pending-no-skin", &[]);
    let (mut app, _) = login_host(&install, vec![server("Example", "remembered")]);
    with_live_scene(&mut app);
    advance_login(&mut app, 10);
    advance_login(&mut app, 10);
    assert_eq!(count::<form::Root>(&mut app), 0);
    // Even the first few frames can take a long time on a busy computer.
    advance_login(&mut app, 15000);
    assert_login_art(&mut app);
    let mut roots = app.world_mut().query_filtered::<&Node, With<form::Root>>();
    assert_eq!(
        roots.single(app.world()).unwrap().justify_content,
        JustifyContent::Center
    );
    assert_eq!(control(&mut app, &form::Action::Connect), (false, false));
    std::fs::remove_dir_all(&install).unwrap();
}

fn turn_off_scene(app: &mut App) {
    let mut options = eq_client_core::options::Options::default();
    options
        .qol
        .set(eq_client_core::qol::Fix::LiveLoginScene, false);
    app.insert_resource(crate::options::OptionsState::new(&options));
}

/// Scene runs before input. Character select can quit after that check but
/// before the official login screen draws, all in the same update.
fn quit_to_login(
    install: &Path,
    off: bool,
    comparison: bool,
    before_connect: impl FnOnce(&mut App),
) -> App {
    use crate::clicks::testing::{press, release};
    let (mut app, heard) = login_host(install, vec![server("Example", "remembered")]);
    if off {
        turn_off_scene(&mut app);
    }
    if comparison {
        app.world_mut()
            .resource_mut::<crate::ViewerSettings>()
            .0
            .screenshot = Some("login.png".into());
    }
    with_live_scene(&mut app);
    app.add_systems(
        Update,
        (
            watch.before(crate::login_scene::watch),
            super::super::quit.after(form::form).before(login_screen),
        ),
    );
    app.update();
    before_connect(&mut app);
    app.world_mut()
        .resource_mut::<FrontEnd>()
        .type_scripted()
        .unwrap();
    app.world_mut().resource_mut::<FrontEnd>().request = Some(Request::Connect);
    app.update();
    assert!(app.world().resource::<FrontEnd>().running());
    app.world_mut().resource_mut::<OnlineState>().selection =
        Some(crate::character_select::Selection::new(7, Vec::new()));
    let button = app
        .world_mut()
        .spawn((
            crate::controls_base::Interaction::None,
            crate::character_select::Action::Quit,
        ))
        .id();
    press(&mut app, Some(button));
    assert_eq!(count::<LoginRoot>(&mut app), 0);
    assert_no_login_art(&mut app);
    assert!(app.world().resource::<FrontEnd>().running());
    release(&mut app, Some(button));
    assert!(!app.world().resource::<FrontEnd>().running());
    assert!(app.world().resource::<OnlineState>().selection.is_none());
    assert_eq!(heard.lock().unwrap().connects.len(), 1);
    app
}

#[test]
fn character_select_quit_draws_the_painting_on_the_release_frame() {
    let install = pictured("quit-to-painting");
    let mut app = quit_to_login(&install, false, false, |_| {});
    for _ in 0..2 {
        assert_login_art(&mut app);
        assert_eq!(pictures(&mut app, 256.0, 256.0), 0);
        assert_eq!(count::<LoginRoot>(&mut app), 0);
        assert!(app.world().resource::<LoginScene>().opening());
        app.update();
    }
    std::fs::remove_dir_all(&install).unwrap();
}

#[test]
fn character_select_quit_respects_the_lake_and_comparison_on_the_release_frame() {
    let install = pictured("quit-to-still");
    for comparison in [true, false] {
        let mut app = quit_to_login(&install, true, comparison, |_| {});
        assert_eq!(count::<LoginRoot>(&mut app), 1);
        assert_eq!(control(&mut app, &form::Action::Connect), (false, false));
        if comparison {
            assert_no_login_art(&mut app);
            assert_eq!(pictures(&mut app, 256.0, 256.0), 2);
        } else {
            assert_login_art(&mut app);
            assert_eq!(pictures(&mut app, 256.0, 256.0), 0);
            assert!(app.world().resource::<LoginScene>().lake());
        }
    }
    std::fs::remove_dir_all(&install).unwrap();
}

#[test]
fn character_select_quit_after_a_failed_scene_restores_the_lake_unless_the_art_failed() {
    let install = pictured("quit-failed-scene");
    for broken in [false, true] {
        let mut app = quit_to_login(&install, false, false, |app| {
            LoginScene::fail_read_for_tests(app);
            if broken {
                // The next visit must decode the painting again.
                app.world_mut().resource_mut::<LoginLook>().loading.logo = b"broken";
            }
        });
        if broken {
            app.update();
            assert!(
                app.world()
                    .contains_resource::<crate::login_scene::CoverUnavailable>()
            );
            assert_no_login_art(&mut app);
            assert_eq!(pictures(&mut app, 256.0, 256.0), 2);
        } else {
            assert_login_art(&mut app);
            assert_eq!(pictures(&mut app, 256.0, 256.0), 0);
            assert!(app.world().resource::<LoginScene>().lake());
        }
        assert_eq!(control(&mut app, &form::Action::Connect), (false, false));
    }
    std::fs::remove_dir_all(&install).unwrap();
}

#[test]
fn a_failed_scene_centres_the_working_form_over_the_lake() {
    let install = pictured("failed-scene");
    let (mut app, heard) = login_host(&install, vec![server("Example", "remembered")]);
    with_live_scene(&mut app);
    app.update();
    assert_eq!(count::<LoginRoot>(&mut app), 0);
    LoginScene::fail_read_for_tests(&mut app);
    assert_login_art(&mut app);
    assert_eq!(pictures(&mut app, 256.0, 256.0), 0);
    assert_eq!(behind::<LoginRoot>(&mut app), Color::NONE);
    assert!(app.world().resource::<LoginScene>().lake());
    type_text(&mut app, "abc");
    press(&mut app, &form::Action::Connect);
    assert_eq!(
        heard.lock().unwrap().connects,
        [(0, "remembered".into(), "abc".into())]
    );
    std::fs::remove_dir_all(&install).unwrap();
}

#[test]
fn live_scene_off_shows_the_lake_and_working_form_on_the_first_frame_and_every_return() {
    let install = pictured("login-off");
    let (mut app, heard) = login_host(&install, vec![server("Example", "remembered")]);
    turn_off_scene(&mut app);
    with_live_scene(&mut app);
    for _ in 0..2 {
        app.update();
        assert_login_art(&mut app);
        assert_eq!(pictures(&mut app, 256.0, 256.0), 0);
        assert_eq!(behind::<LoginRoot>(&mut app), Color::NONE);
        assert!(app.world().resource::<LoginScene>().settled());
        assert_eq!(control(&mut app, &form::Action::Connect), (false, false));
        type_text(&mut app, "abc");
        assert!(shown(&mut app).iter().any(|word| word == "***_"));
        app.insert_resource(super::super::testing::past_login());
        app.update();
        assert_no_login_art(&mut app);
        app.insert_resource(FrontEnd::new(Box::new(Fake {
            servers: vec![server("Example", "remembered")],
            heard: heard.clone(),
        })));
    }
    std::fs::remove_dir_all(&install).unwrap();
}

fn lake_layers(app: &mut App) -> [AssetId<Image>; 2] {
    assert_login_art(app);
    let mut pictures = app.world_mut().query::<(&Name, &ImageNode)>();
    ["Login loading background", "Marginal Advantage logo"].map(|layer| {
        pictures
            .iter(app.world())
            .find(|(name, _)| name.as_str() == layer)
            .unwrap()
            .1
            .image
            .id()
    })
}

fn open_list_on_lake(app: &mut App, layers: [AssetId<Image>; 2], skin: bool) {
    app.world_mut()
        .resource_mut::<FrontEnd>()
        .type_scripted()
        .unwrap();
    app.world_mut().resource_mut::<FrontEnd>().request = Some(Request::Connect);
    app.update();
    list(app);
    assert!(
        shown(app)
            .iter()
            .any(|word| word == "Busy" || word.starts_with("Busy  |  "))
    );
    assert_eq!(lake_layers(app), layers);
    if skin {
        assert_eq!(behind::<WorldsRoot>(app), Color::NONE);
        assert_eq!(pictures(app, 640.0, 480.0), 1);
        assert_eq!(pictures(app, 256.0, 256.0), 0);
    } else {
        assert_eq!(behind::<worlds::Root>(app), Color::NONE);
        let mut roots = app
            .world_mut()
            .query_filtered::<&Node, With<worlds::Root>>();
        assert_eq!(
            roots.single(app.world()).unwrap().justify_content,
            JustifyContent::Center
        );
    }
}

fn lake_through_server_list(install: PathBuf, skin: bool, failure: bool) {
    let (mut app, _heard) = login_host(&install, vec![server("Example", "remembered")]);
    if !failure {
        turn_off_scene(&mut app);
    }
    with_live_scene(&mut app);
    app.add_systems(
        PreUpdate,
        crate::escape_route::route.after(crate::clicks::track),
    );
    app.add_systems(
        Update,
        (
            watch.before(crate::login_scene::watch),
            worlds::worlds.after(form::form).before(login_screen),
            worlds_screen.after(login_screen),
        ),
    );
    app.update();
    if failure {
        LoginScene::fail_read_for_tests(&mut app);
    }
    let layers = lake_layers(&mut app);
    open_list_on_lake(&mut app, layers, skin);
    app.world_mut()
        .resource_mut::<ButtonInput<KeyCode>>()
        .press(KeyCode::Escape);
    app.update();
    app.world_mut()
        .resource_mut::<ButtonInput<KeyCode>>()
        .reset_all();
    app.update();
    assert!(!app.world().resource::<FrontEnd>().running());
    assert_eq!(
        count::<WorldsRoot>(&mut app) + count::<worlds::Root>(&mut app),
        0
    );
    assert_eq!(
        count::<LoginRoot>(&mut app) + count::<form::Root>(&mut app),
        1
    );
    assert_eq!(lake_layers(&mut app), layers);

    open_list_on_lake(&mut app, layers, skin);
    app.world_mut().resource_mut::<OnlineState>().selection =
        Some(crate::character_select::Selection::new(7, Vec::new()));
    app.update();
    assert_no_login_art(&mut app);
    assert_eq!(
        count::<WorldsRoot>(&mut app) + count::<worlds::Root>(&mut app),
        0
    );
    std::fs::remove_dir_all(install).unwrap();
}

#[test]
fn the_skin_world_list_keeps_the_lake_with_the_scene_off() {
    lake_through_server_list(pictured("lake-list-off"), true, false);
}

#[test]
fn the_skin_world_list_keeps_the_lake_after_a_scene_failure() {
    lake_through_server_list(pictured("lake-list-failed"), true, true);
}

#[test]
fn the_plain_world_list_keeps_the_lake_with_the_scene_off() {
    lake_through_server_list(installation("lake-plain-off", &[]), false, false);
}

#[test]
fn the_plain_world_list_keeps_the_lake_after_a_scene_failure() {
    lake_through_server_list(installation("lake-plain-failed", &[]), false, true);
}

#[test]
fn lake_login_centres_the_authored_controls_and_keeps_a_small_corner_logo() {
    let install = pictured("login-lake");
    let (mut app, heard) = login_host(&install, vec![server("Example", "remembered")]);
    turn_off_scene(&mut app);
    with_live_scene(&mut app);
    app.update();
    offer_batch(&mut app, &install);
    offer_cache(&mut app);
    let screens = app.world().resource::<LoginLook>().current.clone().unwrap();
    let (_, eq_logo) = screens.logo.as_ref().unwrap();
    let mut first = None;
    for (width, height) in [
        (1280.0, 720.0),
        (640.0, 480.0),
        (800.0, 600.0),
        (3440.0, 1440.0),
    ] {
        cache_place(&mut app, width, height);
        advance_login(&mut app, 6000);
        assert_login_art(&mut app);
        assert_eq!(behind::<LoginRoot>(&mut app), Color::NONE);
        assert_eq!(pictures(&mut app, eq_logo.width, eq_logo.height), 0);
        assert_eq!(count::<navmesh_prebuild::Toggle>(&mut app), 1);
        let words = shown(&mut app);
        for expected in [
            "Login server",
            "Example",
            "Skin account words",
            "Skin trademark words",
        ] {
            assert_eq!(words.iter().filter(|word| *word == expected).count(), 1);
        }
        let mut actions = app.world_mut().query::<(&form::Action, &Node)>();
        let (_, picker) = actions
            .iter(app.world())
            .find(|(a, _)| **a == form::Action::NextServer)
            .unwrap();
        assert_eq!(picker.left, px((width - PICKER.width) * 0.5));
        // The test skin's edit boxes run from 325 to 525 on the 640px stage.
        let mut nodes = app.world_mut().query::<&Node>();
        assert!(nodes.iter(app.world()).any(|node| node.width == px(640)
            && node.height == px(480)
            && node.left == px(width * 0.5 - 425.0)));
        let mut layers = app.world_mut().query::<(&Name, &Node, &ImageNode)>();
        let (_, logo, image) = layers
            .iter(app.world())
            .find(|(name, ..)| name.as_str() == "Marginal Advantage logo")
            .unwrap();
        assert_eq!(*first.get_or_insert(image.image.id()), image.image.id());
        let (Val::Px(x), Val::Px(y), Val::Px(w), Val::Px(h)) =
            (logo.left, logo.top, logo.width, logo.height)
        else {
            panic!("expected pixel placement")
        };
        assert!(x > 0.0 && y > 0.0 && y + h < height * 0.25);
        assert!(w > 0.0 && x + w < width * 0.5 - 189.0);
        assert!((w / h - 1320.0 / 840.0).abs() < 0.001);
    }
    type_text(&mut app, "abc");
    press(&mut app, &form::Action::Connect);
    assert_eq!(
        heard.lock().unwrap().connects,
        [(0, "remembered".into(), "abc".into())]
    );
    std::fs::remove_dir_all(&install).unwrap();
}

#[test]
fn without_a_skin_the_plain_form_is_centred_on_the_lake() {
    let install = installation("plain-lake", &[]);
    let (mut app, _) = login_host(&install, vec![server("Example", "remembered")]);
    turn_off_scene(&mut app);
    with_live_scene(&mut app);
    app.update();
    assert_login_art(&mut app);
    assert_eq!(behind::<form::Root>(&mut app), Color::NONE);
    let mut roots = app.world_mut().query_filtered::<&Node, With<form::Root>>();
    assert_eq!(
        roots.single(app.world()).unwrap().justify_content,
        JustifyContent::Center
    );
    assert_eq!(control(&mut app, &form::Action::Connect), (false, false));
    std::fs::remove_dir_all(&install).unwrap();
}

#[test]
fn either_unreadable_cover_layer_returns_to_the_installed_login_and_its_controls() {
    let install = pictured("unreadable-cover");
    for (background, off) in [(true, false), (false, false), (true, true), (false, true)] {
        let (mut app, heard) = login_host(&install, vec![server("Example", "remembered")]);
        if off {
            turn_off_scene(&mut app);
        }
        {
            let mut look = app.world_mut().resource_mut::<LoginLook>();
            if background {
                look.loading.background = b"broken landscape";
            } else {
                look.loading.logo = b"broken logo";
            }
        }
        with_live_scene(&mut app);
        for _ in 0..3 {
            app.update();
        }
        assert!(app.world().resource::<LoginScene>().settled());
        assert_no_login_art(&mut app);
        assert_eq!(pictures(&mut app, 256.0, 256.0), 2);
        assert_eq!(count::<LoginRoot>(&mut app), 1);
        type_text(&mut app, "abc");
        press(&mut app, &form::Action::Connect);
        assert_eq!(
            heard.lock().unwrap().connects,
            [(0, "remembered".into(), "abc".into())]
        );
    }
    std::fs::remove_dir_all(&install).unwrap();
}

#[test]
fn comparison_runs_without_a_scene_keep_the_original_tiles_even_when_blank() {
    let install = pictured("comparison");
    blank_tiles(&install, image::Rgba([255, 255, 255, 0]));
    let folder = install.join("uifiles/default_old");
    std::fs::create_dir_all(&folder).unwrap();
    for (number, (_, tile)) in panel::testing::tiles(&panel::testing::picture())
        .into_iter()
        .enumerate()
    {
        tile.save(folder.join(format!("tile{number}.tga"))).unwrap();
    }
    for script in [true, false] {
        let (mut app, _) = login_host(&install, vec![server("Example", "remembered")]);
        {
            let mut settings = app.world_mut().resource_mut::<crate::ViewerSettings>();
            if script {
                settings.0.script =
                    Some(crate::script::Program::parse("login()\n", Path::new(".")).unwrap());
            } else {
                settings.0.screenshot = Some("comparison.png".into());
            }
        }
        app.add_systems(
            Update,
            (
                crate::login_scene::watch,
                claim,
                read,
                form::form,
                login_screen,
            )
                .chain(),
        );
        app.update();
        assert_eq!(pictures(&mut app, 256.0, 256.0), 2);
        assert_eq!(pictures(&mut app, 640.0, 480.0), 0);
        assert_eq!(behind::<LoginRoot>(&mut app), Color::BLACK);
        assert_no_login_art(&mut app);
    }
    std::fs::remove_dir_all(&install).unwrap();
}

fn assert_no_login_art(app: &mut App) {
    let mut names = app.world_mut().query_filtered::<&Name, With<ImageNode>>();
    assert!(!names.iter(app.world()).any(|name| matches!(
        name.as_str(),
        "Login loading background" | "Marginal Advantage logo"
    )));
}

#[test]
fn without_a_usable_login_picture_working_controls_stand_on_the_plain_theme() {
    let install = pictured("last-resort");
    for blank in [[0, 0, 0, 255], [255, 255, 255, 0]] {
        blank_tiles(&install, image::Rgba(blank));
        let (mut app, heard) = launch(&install, vec![server("Example", "remembered")]);
        assert_no_login_art(&mut app);
        assert_eq!(pictures(&mut app, 256.0, 256.0), 0);
        assert_eq!(behind::<LoginRoot>(&mut app), theme::COVER);
        type_text(&mut app, "abc");
        press(&mut app, &form::Action::Connect);
        assert_eq!(
            heard.lock().unwrap().connects,
            [(0, "remembered".to_owned(), "abc".to_owned())]
        );
    }
    std::fs::remove_dir_all(&install).unwrap();
}

/// The colour behind the screen with this root.
fn behind<T: Component>(app: &mut App) -> Color {
    app.world_mut()
        .query_filtered::<&BackgroundColor, With<T>>()
        .single(app.world())
        .unwrap()
        .0
}

/// How many pictures are drawn at this size.
fn pictures(app: &mut App, width: f32, height: f32) -> usize {
    app.world_mut()
        .query_filtered::<&Node, With<ImageNode>>()
        .iter(app.world())
        .filter(|node| (node.width, node.height) == (px(width), px(height)))
        .count()
}

#[test]
fn over_the_scene_the_soft_form_keeps_what_is_typed_and_every_control() {
    let install = pictured("scene");
    let (mut app, heard) = launch(&install, vec![server("Example", "remembered")]);
    std::fs::remove_dir_all(&install).unwrap();
    assert_eq!(behind::<LoginRoot>(&mut app), Color::BLACK);
    assert_eq!(pictures(&mut app, 256.0, 256.0), 2);
    type_text(&mut app, "sec");
    show_scene(&mut app, true);
    // The logo with its shadow stands for the skin's six pictures.
    assert_eq!(count::<LoginRoot>(&mut app), 1);
    assert_eq!(behind::<LoginRoot>(&mut app), Color::NONE);
    assert_eq!(pictures(&mut app, 256.0, 256.0), 0);
    let screens = app.world().resource::<LoginLook>().current.clone();
    let (_, logo) = screens.as_ref().unwrap().logo.as_ref().unwrap();
    let (wide, high) = (logo.width, logo.height);
    assert_eq!(pictures(&mut app, wide, high), 1);
    type_text(&mut app, "ret");
    let words = shown(&mut app);
    for expected in [
        "Skin account words",
        "Skin trademark words",
        "Skin LOGIN_Connect",
        "Login server",
        "Example",
        "remembered",
        "******_",
    ] {
        let times = words.iter().filter(|text| *text == expected).count();
        assert_eq!(times, 1, "{expected}");
    }
    // The scene goes and comes back without a word lost.
    show_scene(&mut app, false);
    assert_eq!(behind::<LoginRoot>(&mut app), Color::BLACK);
    assert!(shown(&mut app).iter().any(|text| text == "******_"));
    show_scene(&mut app, true);
    press(&mut app, &form::Action::Connect);
    assert_eq!(
        heard.lock().unwrap().connects,
        [(0, "remembered".to_owned(), "secret".to_owned())]
    );
    // The list of worlds draws in the middle, with the scene round it.
    list(&mut app);
    assert_eq!(behind::<WorldsRoot>(&mut app), Color::NONE);
    assert_eq!(pictures(&mut app, 640.0, 480.0), 1);
    show_scene(&mut app, false);
    assert_eq!(behind::<WorldsRoot>(&mut app), Color::BLACK);
    assert_eq!(pictures(&mut app, 640.0, 480.0), 0);
}

#[test]
fn a_skin_with_no_logo_takes_another_skins_or_stands_without_one() {
    // The skin's own pictures are blank, as some installations' are.
    let install = pictured("blank");
    let skins = install.join("uifiles");
    let other = skins.join("velious");
    std::fs::create_dir_all(&other).unwrap();
    for number in 0..6 {
        let file = format!("tile{number}.tga");
        std::fs::copy(skins.join("default").join(&file), other.join(&file)).unwrap();
        let blank = image::RgbaImage::new(256, 256);
        blank.save(skins.join("default").join(&file)).unwrap();
    }
    let logo = |install: &Path| {
        let screens = load(install, "default", &mut Assets::default()).unwrap();
        screens.logo.as_ref().map(|(_, area)| *area)
    };
    let area = logo(&install).unwrap();
    assert_eq!((area.x, area.y), (270.0, 10.0));
    std::fs::remove_dir_all(&other).unwrap();
    assert_eq!(logo(&install), None);
    let (mut app, _) = launch(&install, vec![server("Example", "remembered")]);
    std::fs::remove_dir_all(&install).unwrap();
    show_scene(&mut app, true);
    assert_eq!(behind::<LoginRoot>(&mut app), Color::NONE);
    assert!(
        shown(&mut app)
            .iter()
            .any(|text| text == "Skin LOGIN_Connect")
    );
}

#[test]
fn a_login_server_not_set_up_says_so_in_words_that_fit() {
    let install = pictured("unset");
    let mut unset = server("Example", "remembered");
    let reason = "Names no login server yet: set its host in a very long folder's file";
    unset.availability = Availability::Unavailable(reason.to_owned());
    let (mut app, _) = launch(&install, vec![unset]);
    std::fs::remove_dir_all(&install).unwrap();
    for scene in [false, true] {
        show_scene(&mut app, scene);
        let words = shown(&mut app);
        assert!(
            words
                .iter()
                .any(|text| text.starts_with("This login server isn't set up"))
        );
        assert!(!words.iter().any(|text| text == reason));
    }
}

#[test]
fn the_clients_own_login_window_stands_at_the_right_over_the_scene() {
    let install = installation("own", &[]);
    let (mut app, _) = launch(&install, vec![server("Example", "remembered")]);
    std::fs::remove_dir_all(&install).unwrap();
    let side = |app: &mut App| {
        let mut roots = app.world_mut().query_filtered::<&Node, With<form::Root>>();
        roots.single(app.world()).unwrap().justify_content
    };
    assert_eq!(side(&mut app), JustifyContent::Center);
    show_scene(&mut app, true);
    assert_eq!(side(&mut app), JustifyContent::FlexEnd);
    assert_eq!(behind::<form::Root>(&mut app), Color::NONE);
}

/// Both layouts use a single, shared press target for the box and its words.
fn cache_button(app: &mut App, enabled: bool) -> Entity {
    assert_eq!(app.world().resource::<Preference>().enabled(), enabled);
    let words = shown(app);
    for expected in ["Cache zone textures", "0 MiB used"] {
        assert_eq!(words.iter().filter(|word| *word == expected).count(), 1);
    }
    assert_eq!(words.iter().any(|word| word == "X"), enabled);
    let button = app
        .world_mut()
        .query_filtered::<Entity, (With<Toggle>, With<Button>)>()
        .single(app.world())
        .unwrap();
    assert!(app.world().get::<crate::clicks::OnPress>(button).is_none());
    button
}

fn offer_cache(app: &mut App) {
    assert_eq!(count::<Toggle>(app), 0);
    app.insert_resource(Preference::for_test(false))
        .add_systems(Update, crate::texture_cache::press.before(form::form));
    app.update();
}

fn offer_batch(app: &mut App, install: &Path) {
    app.insert_resource(NavmeshPrebuild::installed(
        install.to_owned(),
        install.to_owned(),
        eq_client_assets::ui::InstalledClient::Titanium,
    ));
    app.update();
}

#[test]
fn cache_zone_textures_toggles_only_on_release_with_or_without_the_batch() {
    use crate::clicks::testing::{click, press, release};
    for (name, files) in [("cache-own", &[][..]), ("cache-skin", &WHOLE[..])] {
        let install = installation(name, files);
        let (mut app, heard) = launch(&install, vec![server("Example", "remembered")]);
        offer_cache(&mut app);
        assert_eq!(count::<navmesh_prebuild::Toggle>(&mut app), 0);
        let button = cache_button(&mut app, false);
        press(&mut app, Some(button));
        assert_eq!(cache_button(&mut app, false), button);
        release(&mut app, None);
        assert_eq!(cache_button(&mut app, false), button);
        click(&mut app, button);
        cache_button(&mut app, true);
        offer_batch(&mut app, &install);
        show_scene(&mut app, true);
        assert_eq!(count::<navmesh_prebuild::Toggle>(&mut app), 1);
        let checked = cache_button(&mut app, true);
        click(&mut app, checked);
        cache_button(&mut app, false);
        assert_eq!(heard.lock().unwrap().connects.len(), 0);
        std::fs::remove_dir_all(&install).unwrap();
    }
}

fn cache_place(app: &mut App, width: f32, height: f32) -> Node {
    let mut windows = app.world_mut().query::<&mut Window>();
    windows
        .single_mut(app.world_mut())
        .unwrap()
        .resolution
        .set(width, height);
    app.update();
    let button = cache_button(app, false);
    app.world().get::<Node>(button).unwrap().clone()
}

#[test]
fn cache_zone_textures_moves_with_the_footer_even_when_the_picker_does_not() {
    let install = pictured("cache-position");
    let (mut app, _) = launch(&install, vec![server("Example", "remembered")]);
    offer_batch(&mut app, &install);
    offer_cache(&mut app);
    let slot = |app: &mut App| {
        let mut nav = app
            .world_mut()
            .query_filtered::<&Node, With<navmesh_prebuild::Toggle>>();
        let button = nav.single(app.world()).unwrap();
        (button.left, button.top)
    };
    // The picker stays outside from 590 rows up. The footer needs 70 rows
    // below the art, so it must move independently between 619 and 620.
    for (width, height) in [
        (640.0, 480.0),
        (800.0, 619.0),
        (800.0, 620.0),
        (800.0, 600.0),
    ] {
        let cache = cache_place(&mut app, width, height);
        let (left, top) = if height < 620.0 {
            (20.0, 330.0)
        } else {
            (0.0, 486.0)
        };
        assert_eq!(slot(&mut app), (px(left), px(top)));
        assert_eq!((cache.left, cache.top), (px(left), px(top + 44.0)));
        assert_eq!((cache.width, cache.height), (px(300), px(20)));
        assert!(left + 300.0 < LOGIN_STATUS.x);
        assert!(top + 64.0 < 400.0 || top + 64.0 <= height.midpoint(SIZE.1));
    }
    show_scene(&mut app, true);
    let side = cache_place(&mut app, 800.0, 600.0);
    assert_eq!(side.justify_content, JustifyContent::Center);
    assert_eq!(side.left, px(382));
    let Val::Px(top) = side.top else {
        panic!("expected a positioned row")
    };
    assert!(top > 500.0 && top + CACHE_HEIGHT <= 600.0);
    app.world_mut().remove_resource::<NavmeshPrebuild>();
    let alone = cache_place(&mut app, 800.0, 600.0);
    assert_eq!(alone.top, px(top - 10.0));
    // A second skin's own login set can replace the first without losing
    // the option or picking up a second copy of it.
    let skins = install.join("uifiles");
    let other = skins.join("velious");
    std::fs::create_dir_all(&other).unwrap();
    for file in [LOGIN_SET, LOGIN.0, WORLDS.0, "EQLSUI_Pieces.xml"] {
        let content = std::fs::read_to_string(skins.join("default").join(file)).unwrap();
        std::fs::write(
            other.join(file),
            content.replace("Skin account words", "Other account"),
        )
        .unwrap();
    }
    app.world_mut().resource_mut::<crate::skin::UiSkin>().0 = "velious".into();
    let small = cache_place(&mut app, 640.0, 480.0);
    assert_eq!((small.left, small.top), (px(20), px(330)));
    assert!(shown(&mut app).iter().any(|word| word == "Other account"));
    std::fs::remove_dir_all(&install).unwrap();
}

#[test]
fn a_close_during_login_or_entry_shows_the_worker_reason_without_reconnecting() {
    use eq_client_core::{WorldUpdate, world::Link};

    for (label, phase, reason) in [
        (
            "early",
            Link::LoggingIn,
            "Server closed during login. Try again shortly.",
        ),
        (
            "entry",
            Link::Entering,
            "Server closed on entry. You may still be in game. Try again soon.",
        ),
    ] {
        for (skin, files) in [("full", &WHOLE[..]), ("partial", &WHOLE[..2])] {
            let install = installation(&format!("{skin}-{label}"), files);
            let (mut app, heard) = login_host(&install, vec![server("Example", "remembered")]);
            app.init_resource::<Assets<Mesh>>()
                .init_resource::<Assets<StandardMaterial>>()
                .init_resource::<Assets<bevy::mesh::skinning::SkinnedMeshInverseBindposes>>()
                .add_systems(
                    Update,
                    (
                        crate::online::receive,
                        watch,
                        claim,
                        super::super::depart,
                        read,
                        (form::form, worlds::worlds),
                        login_screen,
                        worlds_screen,
                    )
                        .chain(),
                );
            app.update();
            app.world_mut().resource_mut::<FrontEnd>().request = Some(Request::Connect);
            app.update();
            {
                let heard = heard.lock().unwrap();
                let (updates, _, worker) = heard.sessions.last().unwrap();
                *worker.reason.lock().unwrap() = Some(reason.into());
                *worker.diagnostic.lock().unwrap() =
                    Some(format!("{phase:?}: server closed session"));
                worker
                    .closed
                    .store(true, std::sync::atomic::Ordering::Release);
                for link in [Link::LoggingIn, phase, Link::Ended, Link::Ended] {
                    updates.send(WorldUpdate::Connection(link)).unwrap();
                }
            }
            // Automatic login can finish before the viewer opens its log.
            // Install the subscriber only after all updates have arrived.
            app.edit_schedule(Update, |schedule| {
                schedule.set_executor(bevy::ecs::schedule::SingleThreadedExecutor::new());
            });
            let log = install.join("late.log");
            let capture = bevy::log::tracing_subscriber::fmt()
                .with_ansi(false)
                .with_writer(std::fs::File::create(&log).unwrap())
                .finish();
            let guard = bevy::log::tracing::subscriber::set_default(capture);
            for _ in 0..2 {
                app.update();
                assert!(!app.world().resource::<FrontEnd>().running());
                assert_eq!(count::<LoginRoot>(&mut app), usize::from(skin == "full"));
                assert_eq!(
                    count::<form::Root>(&mut app),
                    usize::from(skin == "partial")
                );
                assert_eq!(
                    shown(&mut app)
                        .iter()
                        .filter(|t| t.as_str() == reason)
                        .count(),
                    1
                );
                assert_eq!(heard.lock().unwrap().connects.len(), 1);
            }
            drop(guard);
            let logged = std::fs::read_to_string(log).unwrap();
            assert_eq!(
                logged
                    .matches(&format!("{phase:?}: server closed session"))
                    .count(),
                1
            );
            assert!(!logged.contains(reason));
            std::fs::remove_dir_all(install).unwrap();
        }
    }
}

#[test]
fn wrapped_notices_stay_above_the_bottom_edge_without_overprinting() {
    let install = pictured("lake-notices");
    let skin = install.join("uifiles/default");
    let pieces = skin.join("EQLSUI_Pieces.xml");
    let login = skin.join(LOGIN.0);
    let words = "Sample notice from the login skin containing enough words to wrap twice";
    let second = format!(
        r#"<Label item="Second"><Location><X>25</X><Y>420</Y></Location>
        <Size><CX>200</CX><CY>32</CY></Size><Text>Second {words}</Text></Label></XML>"#,
    );
    let labels = std::fs::read_to_string(&pieces)
        .unwrap()
        .replace("Skin trademark words", &format!("First {words}"))
        .replace("</XML>", &second);
    std::fs::write(pieces, labels).unwrap();
    let screen = std::fs::read_to_string(&login).unwrap().replace(
        "<Pieces>Mark</Pieces>",
        "<Pieces>Mark</Pieces><Pieces>Second</Pieces>",
    );
    std::fs::write(login, screen).unwrap();

    let (mut app, _) = login_host(&install, vec![server("Example", "remembered")]);
    let size = UVec2::new(640, 480);
    crate::testing::label_layout(&mut app, 1.0, size);
    turn_off_scene(&mut app);
    with_live_scene(&mut app);
    app.update();
    offer_cache(&mut app);
    cache_place(&mut app, 640.0, 480.0);
    app.update();
    let mut notices = app.world_mut().query::<(
        &Text,
        &ComputedNode,
        &UiGlobalTransform,
        &bevy::text::TextLayoutInfo,
    )>();
    let mut boxes: Vec<_> = notices
        .iter(app.world())
        .filter(|(text, ..)| text.0.ends_with(words))
        .map(|(_, node, transform, layout)| {
            let rect = crate::windows::logical_rect(node, transform);
            assert!(layout.size.y > 20.0 && !layout.glyphs.is_empty());
            assert!(
                rect.height() + 1.0 >= layout.size.y,
                "{rect:?} for {:?}",
                layout.size
            );
            rect
        })
        .collect();
    boxes.sort_by(|a, b| a.min.y.total_cmp(&b.min.y));
    assert_eq!(boxes.len(), 2);
    assert!(
        boxes[0].max.y <= boxes[1].min.y && boxes[1].max.y <= 480.0,
        "{boxes:?}"
    );
    assert!(
        boxes
            .iter()
            .all(|rect| rect.min.y >= 0.0 && rect.max.x < 131.0)
    );
    std::fs::remove_dir_all(&install).unwrap();
}

fn with_live_list(app: &mut App) {
    with_live_scene(app);
    app.add_systems(
        Update,
        (
            watch.before(crate::login_scene::watch),
            worlds::worlds.after(form::form).before(login_screen),
            worlds_screen.after(login_screen),
        ),
    );
}

/// Real scene read held across the server reply. Let the job finish only
/// after the player can see and use the list.
fn server_list_before_scene(install: PathBuf, skin: bool) {
    let (mut app, _heard) = login_host(&install, vec![server("Example", "remembered")]);
    with_live_list(&mut app);
    let finish = LoginScene::pending_for_tests(&mut app);
    for millis in [1, 1, 9000] {
        advance_login(&mut app, millis);
    }
    assert!(app.world().resource::<LoginScene>().opening());
    let layers = lake_layers(&mut app);
    open_list_on_lake(&mut app, layers, skin);
    assert!(app.world().resource::<LoginScene>().opening());
    finish(&mut app);
    assert_eq!(lake_layers(&mut app), layers);
    for _ in 0..22 {
        advance_login(&mut app, 50);
    }
    assert_no_login_art(&mut app);
    assert!(app.world().resource::<LoginScene>().shown());
    assert_eq!(
        count::<WorldsRoot>(&mut app) + count::<worlds::Root>(&mut app),
        1
    );
    std::fs::remove_dir_all(install).unwrap();
}

#[test]
fn a_skin_server_list_keeps_the_lake_until_the_live_scene_can_show() {
    server_list_before_scene(pictured("pending-list"), true);
}

#[test]
fn a_plain_server_list_keeps_the_lake_until_the_live_scene_can_show() {
    server_list_before_scene(installation("pending-plain-list", &[]), false);
}

fn character_screen(name: &str, skin: bool, measured: bool) -> App {
    use crate::character_select::{self, Selection};
    let install = pictured(name);
    if skin {
        let directory = install.join("uifiles/default");
        for file in ["EQUI_Animations.xml", "EQUI_Templates.xml"] {
            std::fs::write(directory.join(file), "<XML/>").unwrap();
        }
        let xml = format!(
            r#"<XML>{}
            <Screen item="CharacterSelectWindow"><Size><CX>228</CX><CY>480</CY></Size>
            <Pieces>Quit</Pieces></Screen></XML>"#,
            button("Quit", "Quit_Button", 425)
        );
        std::fs::write(directory.join("EQUI_CharacterSelect.xml"), xml).unwrap();
    }
    let (mut app, _heard) = login_host(&install, vec![server("Example", "remembered")]);
    app.world_mut().resource_mut::<crate::skin::UiSkin>().0 = "default".into();
    turn_off_scene(&mut app);
    with_live_scene(&mut app);
    if measured {
        crate::testing::label_layout(&mut app, 1.0, UVec2::new(800, 600));
        app.init_resource::<crate::loading::Loading>();
        crate::device_pixels::install(&mut app);
    }
    app.init_resource::<crate::navigation::NavigationKeys>()
        .init_resource::<crate::loading::Screen>()
        .add_systems(
            Update,
            (
                watch.before(crate::login_scene::watch),
                (
                    super::super::quit,
                    character_select::update,
                    crate::item_slots::frames,
                    crate::skinned::apply,
                    character_select::present,
                    character_select::names,
                )
                    .chain()
                    .after(form::form)
                    .before(login_screen),
            ),
        );
    app.update();
    app.world_mut()
        .resource_mut::<FrontEnd>()
        .type_scripted()
        .unwrap();
    app.world_mut().resource_mut::<FrontEnd>().request = Some(Request::Connect);
    app.update();
    assert!(app.world().resource::<FrontEnd>().running());
    app.world_mut().resource_mut::<OnlineState>().selection = Some(Selection::new(7, Vec::new()));
    app.update();
    assert_no_login_art(&mut app);
    assert_eq!(
        app.world()
            .resource::<crate::skinned::Skinned>()
            .has(crate::windows::WindowId::CharacterSelect),
        skin
    );
    std::fs::remove_dir_all(install).unwrap();
    app
}

#[test]
fn a_skinned_character_list_never_draws_the_plain_panel_on_entry() {
    let mut app = character_screen("skin-entry", true, false);
    for _ in 0..2 {
        assert!(
            !shown(&mut app)
                .iter()
                .any(|word| word == "CHARACTER SELECT")
        );
        assert_eq!(count::<crate::character_select::Action>(&mut app), 1);
        app.update();
    }
}

fn quit_character_screen(name: &str, skin: bool) {
    use crate::character_select::{Action, Root};
    use crate::clicks::testing::{press, release};
    let mut app = character_screen(name, skin, false);
    app.update();
    let mut actions = app.world_mut().query::<(Entity, &Action)>();
    let button = actions
        .iter(app.world())
        .find(|(_, action)| matches!(action, Action::Quit))
        .unwrap()
        .0;
    press(&mut app, Some(button));
    assert!(app.world().resource::<FrontEnd>().running());
    assert_eq!(count::<Root>(&mut app), 1);
    release(&mut app, Some(button));
    assert!(!app.world().resource::<FrontEnd>().running());
    assert_login_art(&mut app);
    assert_eq!(count::<LoginRoot>(&mut app), 1);
    assert_eq!(count::<Root>(&mut app), 0);
    assert_eq!(count::<Action>(&mut app), 0);
}

#[test]
fn the_skin_character_list_leaves_on_the_quit_release() {
    quit_character_screen("skin-exit", true);
}

#[test]
fn the_plain_character_list_leaves_on_the_quit_release() {
    quit_character_screen("plain-exit", false);
}

fn logo_width(app: &mut App) -> f32 {
    let mut nodes = app.world_mut().query::<(&Name, &Node)>();
    let (_, logo) = nodes
        .iter(app.world())
        .find(|(name, _)| name.as_str() == "Marginal Advantage logo")
        .unwrap();
    let Val::Px(w) = logo.width else {
        panic!("pixel logo")
    };
    w
}

#[test]
fn the_opening_logo_moves_to_the_corner_without_a_jump_if_the_scene_fails() {
    let install = pictured("opening-to-corner");
    let (mut app, _) = login_host(&install, vec![server("Example", "remembered")]);
    with_live_scene(&mut app);
    app.world_mut()
        .query::<&mut Window>()
        .single_mut(app.world_mut())
        .unwrap()
        .resolution
        .set(1280.0, 720.0);
    app.update();
    let layers = lake_layers(&mut app);
    let start = logo_width(&mut app);
    assert!(start > 500.0);
    LoginScene::fail_read_for_tests(&mut app);
    assert_eq!(count::<LoginRoot>(&mut app), 1);
    let first = logo_width(&mut app);
    assert!(first > start * 0.95, "opening {start}, failure {first}");
    for _ in 0..3 {
        advance_login(&mut app, 40);
    }
    let alpha = activity_alpha(&mut app).expect("the spinner fades with the painting");
    assert!(0.0 < alpha && alpha < 1.0);
    let during = logo_width(&mut app);
    for _ in 0..25 {
        advance_login(&mut app, 40);
    }
    assert_eq!(activity_alpha(&mut app), None);
    let end = logo_width(&mut app);
    assert!(
        first > during && during > end && end > 0.0 && end < 230.0,
        "{first} {during} {end}"
    );
    assert_eq!(lake_layers(&mut app), layers);
    std::fs::remove_dir_all(install).unwrap();
}

#[test]
fn a_wide_lake_keeps_a_trademark_line_together_below_the_last_control() {
    let install = pictured("lake-wide-notice");
    let pieces = install.join("uifiles/default/EQLSUI_Pieces.xml");
    let words = "Names and emblems used here are registered trademarks of Example Studios Inc.";
    let xml = std::fs::read_to_string(&pieces)
        .unwrap()
        .replace("Skin trademark words", words);
    std::fs::write(pieces, xml).unwrap();
    let (mut app, _) = login_host(&install, vec![server("Example", "remembered")]);
    crate::testing::label_layout(&mut app, 1.0, UVec2::new(1280, 720));
    turn_off_scene(&mut app);
    with_live_scene(&mut app);
    app.update();
    offer_batch(&mut app, &install);
    offer_cache(&mut app);
    let last = cache_place(&mut app, 1280.0, 720.0);
    app.update();
    let mut notices = app.world_mut().query::<(
        &Text,
        &ComputedNode,
        &UiGlobalTransform,
        &bevy::text::TextLayoutInfo,
    )>();
    let (_, node, at, layout) = notices
        .iter(app.world())
        .find(|(text, ..)| text.0 == words)
        .unwrap();
    let area = crate::windows::logical_rect(node, at);
    let (Val::Px(y), Val::Px(h)) = (last.top, last.height) else {
        panic!("pixel footer")
    };
    assert!(
        area.min.y >= y + h && area.max.y <= 720.0 && area.max.x <= 1280.0,
        "{area:?}"
    );
    assert!(
        !layout.glyphs.is_empty() && layout.size.y <= 20.0,
        "{:?}",
        layout.size
    );
    std::fs::remove_dir_all(install).unwrap();
}

#[test]
fn character_selection_fits_the_bottom_button_without_changing_the_saved_scale() {
    use eq_client_core::options::Level;
    let mut app = character_screen("large-list", true, true);
    app.world_mut()
        .resource_mut::<crate::options::OptionsState>()
        .options
        .set_level(Level::UiScale, 200);
    for (width, height, scale) in [(800., 600., 1.), (1600., 1200., 2.), (800., 600., 1.)] {
        app.world_mut()
            .query::<&mut Window>()
            .single_mut(app.world_mut())
            .unwrap()
            .resolution
            .set(width, height);
        app.update();
        assert_eq!(app.world().resource::<UiScale>().0, scale);
        // Only the small window matches the fixture camera's render target.
        if width <= 800.0 {
            let mut buttons = app.world_mut().query_filtered::<
                (&ComputedNode, &UiGlobalTransform), With<crate::character_select::Action>
            >();
            let (button, at) = buttons.single(app.world()).unwrap();
            let bounds = crate::windows::logical_rect(button, at);
            assert!(
                bounds.height() > 0.0 && bounds.min.y >= 0.0 && bounds.max.y <= height,
                "{bounds:?}"
            );
        }
    }
    assert_eq!(
        app.world()
            .resource::<crate::options::OptionsState>()
            .options
            .level(Level::UiScale),
        200
    );
    app.world_mut().resource_mut::<OnlineState>().selection = None;
    app.insert_resource(super::super::testing::past_login());
    app.update();
    assert_eq!(app.world().resource::<UiScale>().0, 2.0);
}

fn early_list(install: PathBuf, skin: bool) {
    let (mut app, _) = login_host(&install, vec![server("Example", "remembered")]);
    with_live_list(&mut app);
    let finish = LoginScene::late_for_tests(&mut app);
    for millis in [1, 1, 200] {
        advance_login(&mut app, millis);
    }
    let layers = lake_layers(&mut app);
    let initial = logo_width(&mut app);
    open_list_on_lake(&mut app, layers, skin);
    assert_centred(&mut app);
    advance_login(&mut app, 799);
    assert_centred(&mut app);
    advance_login(&mut app, 1000);
    assert_centred(&mut app);
    advance_login(&mut app, 1);
    assert!((logo_width(&mut app) - initial).abs() < 0.01);
    for _ in 0..10 {
        advance_login(&mut app, 40);
    }
    let midway = logo_width(&mut app);
    assert!(activity_alpha(&mut app).is_some_and(|alpha| alpha > 0.0 && alpha < 1.0));
    for _ in 0..16 {
        advance_login(&mut app, 40);
    }
    assert!(logo_width(&mut app) < midway && midway < initial);
    assert_eq!(activity_alpha(&mut app), None);
    assert_eq!(lake_layers(&mut app), layers);
    assert!(app.world().resource::<LoginScene>().opening());
    advance_login(&mut app, 11959);
    assert!(app.world().resource::<LoginScene>().opening());
    advance_login(&mut app, 1);
    assert!(app.world().resource::<LoginScene>().lake());
    assert_eq!(lake_layers(&mut app), layers);
    finish(&mut app);
    std::fs::remove_dir_all(install).unwrap();
}

#[test]
fn an_early_server_list_waits_two_seconds_for_the_slide_without_moving_the_deadline() {
    early_list(pictured("early-list"), true);
    early_list(installation("early-plain-list", &[]), false);
}

#[test]
fn a_server_reply_during_the_live_fade_never_brings_the_painting_back() {
    let install = pictured("list-mid-fade");
    let (mut app, _) = login_host(&install, vec![server("Example", "remembered")]);
    with_live_list(&mut app);
    let finish = LoginScene::pending_for_tests(&mut app);
    for millis in [1, 1, 1200] {
        advance_login(&mut app, millis);
    }
    finish(&mut app);
    for _ in 0..10 {
        advance_login(&mut app, 40);
    }
    let before = activity_alpha(&mut app).unwrap();
    assert!(before > 0.0 && before < 1.0);
    start_under_painting(&mut app, LoginStart::Script);
    list(&mut app);
    assert_eq!(count::<WorldsRoot>(&mut app), 1);
    assert!(activity_alpha(&mut app).is_some_and(|alpha| alpha < before));
    assert!(matches!(
        app.world_mut().query::<&OpeningCover>().single(app.world()),
        Ok(OpeningCover::Centre)
    ));
    for _ in 0..18 {
        advance_login(&mut app, 40);
    }
    assert_no_login_art(&mut app);
    std::fs::remove_dir_all(install).unwrap();
}
