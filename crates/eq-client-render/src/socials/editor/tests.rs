use super::*;
use crate::{clicks::testing as click, online::testing, socials::Catalog};
use std::time::Instant;

fn state() -> State {
    let mut state = State::default();
    state.file.profile = Some(CharacterProfile {
        world: "Example".into(),
        character: "Fixture".into(),
    });
    state
}
fn fields(name: &str) -> Fields {
    Fields {
        name: name.into(),
        color: 6,
        lines: [
            "First".into(),
            String::new(),
            "/sit".into(),
            String::new(),
            "/stand".into(),
        ],
    }
}

#[test]
fn social_editor_keeps_sparse_lines_colors_duplicate_names_and_binding_ids_across_restart() {
    let mut state = state();
    let last = state.catalog.edit(119, fields("A Name")).unwrap().unwrap();
    let first = state.catalog.edit(0, fields("A Name")).unwrap().unwrap();
    let mut draft = Draft::open(&state, 119, 3).unwrap();
    draft.fields.name = "New Name".into();
    draft.fields.color = 18;
    draft.accept(&mut state, Instant::now()).unwrap();
    let restored = Catalog::read(&state.catalog.text()).unwrap();
    assert_eq!(restored.at(119), Some((last, "New Name", 18)));
    assert_eq!(restored.at(0), Some((first, "A Name", 6)));
    assert_eq!(restored.fields(119).unwrap().1.lines, fields("").lines);
    assert_eq!(restored.entries[&last].program().unwrap().len(), 3);
    assert_eq!(restored.imported_id(119), None);
}

#[test]
fn clearing_the_social_editor_changes_only_the_draft_until_accepted_and_retires_its_binding() {
    let mut state = state();
    let old = state.catalog.edit(0, fields("First")).unwrap().unwrap();
    let mut draft = Draft::open(&state, 0, 1).unwrap();
    draft.fields.clear();
    assert_eq!(
        draft.fields,
        Fields {
            color: 6,
            ..Fields::default()
        }
    );
    drop(draft);
    assert_eq!(state.catalog.fields(0), Some((old, fields("First"))));
    let mut draft = Draft::open(&state, 0, 1).unwrap();
    draft.fields.name.clear();
    draft.accept(&mut state, Instant::now()).unwrap();
    assert_eq!(state.catalog.at(0), None);
    let next = state.catalog.edit(0, fields("Next")).unwrap().unwrap();
    assert_ne!(old, next);
    let outdated = Draft::open(&state, 0, 1).unwrap();
    state.catalog.edit(0, fields("External")).unwrap();
    assert!(outdated.accept(&mut state, Instant::now()).is_err());
    assert_eq!(state.catalog.at(0), Some((next, "External", 6)));
}

#[test]
fn social_editor_opens_on_matching_right_release_and_its_ordinary_buttons_edit_the_original_slot() {
    let mut app = crate::testing::app();
    let mut online = OnlineState::new(true);
    testing::admit(&mut online, 7, testing::player(11));
    let mut socials = state();
    socials.page = 9;
    socials.catalog.edit(119, fields("Before")).unwrap();
    app.insert_resource(online)
        .insert_resource(socials)
        .init_resource::<Editor>()
        .add_systems(Update, (open, buttons).chain());
    app.world_mut()
        .resource_mut::<Shown>()
        .open(WindowId::ActionsWindow);
    let slot = app
        .world_mut()
        .spawn((Button, page::Control::Slot(11), Interaction::Hovered))
        .id();
    let clear = app.world_mut().spawn((Button, Control::Clear)).id();
    let color = app.world_mut().spawn((Button, Control::Color(17))).id();
    let accept = app.world_mut().spawn((Button, Control::Accept)).id();
    let right = |app: &mut App, down: bool| {
        let mut mouse = app.world_mut().resource_mut::<ButtonInput<MouseButton>>();
        if down {
            mouse.press(MouseButton::Right);
        } else {
            mouse.release(MouseButton::Right);
        }
        app.update();
        app.world_mut()
            .resource_mut::<ButtonInput<MouseButton>>()
            .clear();
    };
    right(&mut app, true);
    app.world_mut().entity_mut(slot).insert(Interaction::None);
    right(&mut app, false);
    assert!(!app.world().resource::<Shown>().is_open(WINDOW));
    app.world_mut()
        .entity_mut(slot)
        .insert(Interaction::Hovered);
    right(&mut app, true);
    right(&mut app, false);
    assert!(app.world().resource::<Shown>().displayed(WINDOW));
    click::click(&mut app, clear);
    assert_eq!(
        app.world().resource::<State>().catalog.at(119).unwrap().1,
        "Before"
    );
    click::click(&mut app, color);
    let mut edit = app.world_mut().resource_mut::<Editor>();
    let draft = edit.0.as_mut().unwrap();
    assert_eq!(draft.fields.color, 17);
    draft.fields.name = "After".into();
    draft.fields.lines[4] = "/sit".into();
    app.world_mut().resource_mut::<State>().page = 0;
    click::click(&mut app, accept);
    let state = app.world().resource::<State>();
    assert_eq!(state.catalog.at(0), None);
    assert_eq!(state.catalog.at(119), Some((1, "After", 17)));
    assert!(!app.world().resource::<Shown>().is_open(WINDOW));
}

#[test]
fn each_social_editor_gesture_has_a_named_script_path() {
    use crate::script::Program;
    use std::path::Path;
    let ok = |source: &str| assert!(Program::parse(source, Path::new(".")).is_ok(), "{source}");
    ok(r#"right_click("button", "actions", "Social_12")"#);
    for id in [
        "SEW_NameInput",
        "SEW_Line0Input",
        "SEW_Line4Input",
        "SEW_TC19Button",
        "SEW_Clear_Button",
        "SEW_Accept_Button",
    ] {
        assert!(Field::of(id).is_some() || Control::of(id).is_some());
        ok(&format!(r#"click("button", "social-edit", "{id}")"#));
    }
    ok(r#"click("close_box", "social-edit")"#);
    assert_eq!(Field::of("SEW_Line5Input"), None);
    assert!(Control::of("SEW_TC20Button").is_none());
}

#[test]
fn typing_in_the_social_editor_uses_the_focused_field_and_keeps_gameplay_keys_out() {
    use bevy::{input::ButtonState, window::PrimaryWindow};
    let mut app = crate::testing::app();
    let mut shown = Shown::default();
    shown.open(WINDOW);
    let draft = Draft::open(&state(), 0, 1).unwrap();
    app.insert_resource(shown)
        .insert_resource(Editor(Some(draft)))
        .add_message::<KeyboardInput>()
        .add_systems(Update, (focus, keyboard).chain());
    app.world_mut()
        .spawn((Button, Field::Name, Interaction::Pressed));
    let window = app
        .world_mut()
        .query_filtered::<Entity, With<PrimaryWindow>>()
        .single(app.world())
        .unwrap();
    app.world_mut()
        .resource_mut::<ButtonInput<MouseButton>>()
        .press(MouseButton::Left);
    app.world_mut().write_message(KeyboardInput {
        key_code: KeyCode::KeyA,
        logical_key: Key::Character("a".into()),
        state: ButtonState::Pressed,
        text: Some("0123456789".into()),
        repeat: false,
        window,
    });
    app.update();
    assert!(!app.world().resource::<Typing>().gameplay_available());
    let draft = app.world().resource::<Editor>().0.as_ref().unwrap();
    assert_eq!(draft.fields.name, "01234567");
    assert_eq!(
        draft.fields.lines,
        std::array::from_fn::<_, 5, _>(|_| String::new())
    );
    assert_eq!(Field::Line(4).limit(), 255);
}

#[test]
fn social_editor_draft_loses_its_owner_on_a_profile_or_admission_change() {
    let mut state = state();
    let mut online = OnlineState::new(true);
    testing::admit(&mut online, 7, testing::player(11));
    let draft = Draft::open(&state, 1, 7).unwrap();
    assert!(draft.current(&state, &online));
    state.file.profile.as_mut().unwrap().world = "Another World".into();
    assert!(!draft.current(&state, &online));
    state.file.profile = Some(draft.profile.clone());
    testing::admit(&mut online, 8, testing::player(11));
    assert!(!draft.current(&state, &online));
}
