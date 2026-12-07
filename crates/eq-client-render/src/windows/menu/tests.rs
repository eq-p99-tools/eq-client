use super::*;

#[test]
fn launcher_stays_translucent_below_movable_windows() {
    for layer in [
        super::super::Layer::Hud,
        super::super::Layer::Floating,
        super::super::Layer::Tool,
    ] {
        assert!(launcher_layer(true) < layer.base());
    }
    assert!(launcher_layer(false) < super::super::Layer::Tool.base());
    for state in [
        Interaction::None,
        Interaction::Hovered,
        Interaction::Pressed,
    ] {
        assert!(opacity(state) > 0.0 && opacity(state) < 1.0);
    }
}

#[test]
fn scripts_start_closed_and_remain_available_before_login() {
    let shown = Shown::default();
    assert!(!shown.displayed(WindowId::Scripts));
    assert!(available(WindowId::Scripts, false, &shown));
    assert!(!available(WindowId::Map, false, &shown));
    assert!(available(WindowId::Map, true, &shown));
    // The pet window is listed with no pet; one something else opens
    // is listed only while it is open.
    assert!(available(WindowId::PetInfo, true, &shown));
    assert!(!available(WindowId::ShortEffects, true, &shown));
}

/// Minimal laid-out controls using the real driver, release click rule,
/// menu handler, shared window toggle and presentation in production order.
fn scripted_menu() -> (App, Entity, Entity) {
    use crate::script::{ClickTarget, Script, Step};
    let mut app = crate::testing::app();
    app.insert_resource(Time::<Real>::new(std::time::Instant::now()))
        .init_resource::<crate::windows::Moves>()
        .init_resource::<crate::script::RunStatus>()
        .init_resource::<crate::script::RunControl>()
        .add_message::<bevy::input::keyboard::KeyboardInput>()
        .add_message::<bevy::window::WindowFocused>()
        .add_message::<AppExit>()
        .insert_resource(Script::new(vec![Step::Click(ClickTarget::Toggle(
            "inventory",
        ))]))
        .add_systems(PreUpdate, crate::script::drive.before(crate::clicks::track))
        .add_systems(
            Update,
            (
                super::super::stack::toggle,
                input,
                present,
                crate::script::observe,
            )
                .chain(),
        );
    {
        let mut state = app.world_mut().resource_mut::<crate::online::OnlineState>();
        state.enabled = true;
        crate::online::testing::admit(&mut state, 1, crate::online::testing::player(7));
    }
    let geometry = |at: Vec2, side: f32, stack| {
        (
            InheritedVisibility::VISIBLE,
            ComputedNode {
                size: Vec2::splat(side),
                ..default()
            },
            UiGlobalTransform::from_xy(at.x, at.y),
            bevy::ui::ComputedStackIndex(stack),
        )
    };
    let launcher = app
        .world_mut()
        .spawn((
            Button,
            Launcher,
            GlobalZIndex(0),
            crate::skinned::SkinId {
                window: WindowId::Selector,
                id: "EQButton".into(),
            },
            geometry(Vec2::new(1200.0, 680.0), 40.0, 1),
        ))
        .id();
    let panel = app
        .world_mut()
        .spawn((
            Panel,
            Node {
                display: Display::None,
                ..default()
            },
            geometry(Vec2::new(400.0, 300.0), 200.0, 10),
        ))
        .id();
    for (id, at) in [
        (WindowId::Inventory, Vec2::new(400.0, 300.0)),
        (WindowId::Spellbook, Vec2::new(450.0, 300.0)),
        (WindowId::Options, Vec2::new(400.0, 350.0)),
    ] {
        app.world_mut().spawn((
            Button,
            Entry(id),
            super::super::SelectorButton(id),
            ChildOf(panel),
            geometry(at, 40.0, 11),
        ));
    }
    let window = app
        .world_mut()
        .query_filtered::<Entity, With<bevy::window::PrimaryWindow>>()
        .single(app.world())
        .unwrap();
    app.world_mut()
        .get_mut::<Window>(window)
        .unwrap()
        .set_physical_cursor_position(Some(bevy::math::DVec2::new(100.0, 100.0)));
    (app, window, launcher)
}

fn menu_frame(app: &mut App, ms: u64) {
    // The input plugin clears edge flags before each frame in the real app.
    app.world_mut()
        .resource_mut::<ButtonInput<MouseButton>>()
        .clear();
    let mut time = app.world_mut().resource_mut::<Time<Real>>();
    let startup = time.startup();
    time.update_with_instant(startup + std::time::Duration::from_millis(ms));
    app.update();
}

fn hand_off_pointer(app: &mut App, window: Entity) {
    menu_frame(app, 0);
    // A focused Window flag alone is not an attended focus report.
    // Let the actual driver observe the matching backend event next frame.
    assert_eq!(
        app.world().resource::<crate::script::RunStatus>().phase(),
        crate::script::Phase::WaitingForFocus
    );
    assert!(
        app.world_mut()
            .write_message(bevy::window::WindowFocused {
                window,
                focused: true,
            })
            .is_some()
    );
    menu_frame(app, 1);
    menu_frame(app, 42_000);
    assert_eq!(
        app.world().resource::<crate::script::RunStatus>().phase(),
        crate::script::Phase::WaitingForPointer
    );
    assert!(!app.world().resource::<Menu>().open);
    assert!(
        !app.world()
            .resource::<ButtonInput<MouseButton>>()
            .pressed(MouseButton::Left)
    );
    app.world_mut()
        .get_mut::<Window>(window)
        .unwrap()
        .set_physical_cursor_position(None);
    for ms in [42_001, 42_251, 42_252] {
        menu_frame(app, ms);
    }
}

#[test]
fn titanium_selector_shortcut_toggles_the_live_corner_menu() {
    let mut app = crate::testing::app();
    app.add_systems(Update, input);
    for expected in [true, false] {
        let mut keys = app.world_mut().resource_mut::<ButtonInput<KeyCode>>();
        keys.reset_all();
        keys.press(KeyCode::AltLeft);
        keys.press(KeyCode::KeyW);
        app.update();
        assert_eq!(app.world().resource::<Menu>().open, expected);
    }
}

#[test]
fn consecutive_scripted_window_clicks_reopen_the_menu_after_the_previous_release() {
    for source in [
        "click(\"window\", \"spellbook\")\nclick(\"window\", \"options\")\n",
        "hold_click(1, \"window\", \"spellbook\")\nclick(\"window\", \"options\")\n",
    ] {
        let (mut app, window, _) = scripted_menu();
        let program = crate::script::Program::parse(source, std::path::Path::new(".")).unwrap();
        app.insert_resource(crate::script::Script::from_program(program));
        app.world_mut()
            .resource_mut::<Shown>()
            .open(WindowId::Spellbook);
        hand_off_pointer(&mut app, window);
        for ms in (42_253..=44_253).step_by(16) {
            menu_frame(&mut app, ms);
        }
        let status = app.world().resource::<crate::script::RunStatus>();
        assert_eq!(
            status.phase(),
            crate::script::Phase::Completed,
            "{source}: {:?}",
            status.events().back()
        );
        let shown = app.world().resource::<Shown>();
        assert!(!shown.displayed(WindowId::Spellbook));
        assert!(shown.displayed(WindowId::Options));
        assert!(!app.world().resource::<Menu>().open);
        assert!(
            !app.world()
                .resource::<ButtonInput<MouseButton>>()
                .pressed(MouseButton::Left)
        );
    }
}

#[test]
fn the_combat_abilities_script_key_toggles_the_real_window_without_the_menu() {
    let (mut app, primary, _) = scripted_menu();
    app.add_systems(
        Update,
        crate::combat_abilities::window
            .after(super::super::stack::toggle)
            .before(present),
    );
    let program = crate::script::Program::parse(
        "press(\"combat-abilities\")\nwait(500)\npress(\"combat-abilities\")",
        std::path::Path::new("."),
    )
    .unwrap();
    app.insert_resource(crate::script::Script::from_program(program));
    app.world_mut().write_message(bevy::window::WindowFocused {
        window: primary,
        focused: true,
    });

    for ms in (0..200).step_by(16) {
        menu_frame(&mut app, ms);
    }
    let window = WindowId::CombatAbilities;
    assert!(app.world().resource::<Shown>().displayed(window));
    assert!(!app.world().resource::<Menu>().open);
    assert_eq!(
        app.world_mut()
            .query_filtered::<Entity, With<crate::combat_abilities::AbilitiesFrame>>()
            .iter(app.world())
            .count(),
        1
    );

    for ms in (200..=800).step_by(16) {
        menu_frame(&mut app, ms);
    }
    assert_eq!(
        app.world().resource::<crate::script::RunStatus>().phase(),
        crate::script::Phase::Completed
    );
    assert!(!app.world().resource::<Shown>().displayed(window));
    assert!(!app.world().resource::<Menu>().open);
    assert_eq!(
        app.world_mut()
            .query_filtered::<Entity, With<crate::combat_abilities::AbilitiesFrame>>()
            .iter(app.world())
            .count(),
        0
    );
}

#[test]
fn a_scripted_menu_entry_survives_pointer_wait_and_observes_release_before_delivery() {
    let (mut app, window, _) = scripted_menu();
    hand_off_pointer(&mut app, window);
    // The real handler opens it in Update, after the driver's PreUpdate
    // release. The old queued timestamp failed the run earlier that frame
    // even though this menu is now visible.
    assert!(app.world().resource::<Menu>().open);
    assert!(
        app.world()
            .resource::<crate::script::RunStatus>()
            .phase()
            .active()
    );
    assert!(
        !app.world()
            .resource::<Shown>()
            .displayed(WindowId::Inventory)
    );
    for ms in [42_253, 42_254, 42_504, 42_505] {
        menu_frame(&mut app, ms);
    }
    // Visibility alone does not establish the requested action: the
    // actual shared toggle must receive the entry's own release.
    assert!(
        app.world()
            .resource::<Shown>()
            .displayed(WindowId::Inventory)
    );
    assert!(!app.world().resource::<Menu>().open);
    assert_ne!(
        app.world().resource::<crate::script::RunStatus>().phase(),
        crate::script::Phase::Failed
    );
}

#[test]
fn an_unhandled_menu_opener_still_fails_one_second_after_its_release() {
    let (mut app, window, launcher) = scripted_menu();
    // It remains a reachable matching button, but no menu handler owns
    // it. Releasing input must not count as opening the menu.
    app.world_mut().entity_mut(launcher).remove::<Launcher>();
    hand_off_pointer(&mut app, window);
    for ms in [42_253, 43_251] {
        menu_frame(&mut app, ms);
        assert!(
            app.world()
                .resource::<crate::script::RunStatus>()
                .phase()
                .active()
        );
        assert!(!app.world().resource::<Menu>().open);
    }
    menu_frame(&mut app, 43_252);
    let status = app.world().resource::<crate::script::RunStatus>();
    assert_eq!(status.phase(), crate::script::Phase::Failed);
    assert_eq!(
        status.events().back().unwrap().message,
        "the EQ menu did not open for the click"
    );
    assert!(
        !app.world()
            .resource::<Shown>()
            .displayed(WindowId::Inventory)
    );
    assert!(
        !app.world()
            .resource::<ButtonInput<MouseButton>>()
            .pressed(MouseButton::Left)
    );
}

#[test]
fn a_covered_menu_opener_still_refuses_the_scripted_click() {
    let (mut app, window, _) = scripted_menu();
    app.world_mut().spawn((
        Node::default(),
        bevy::ui::FocusPolicy::Block,
        InheritedVisibility::VISIBLE,
        ComputedNode {
            size: Vec2::splat(60.0),
            ..default()
        },
        UiGlobalTransform::from_xy(1200.0, 680.0),
        bevy::ui::ComputedStackIndex(20),
    ));
    hand_off_pointer(&mut app, window);
    let status = app.world().resource::<crate::script::RunStatus>();
    assert_eq!(status.phase(), crate::script::Phase::Failed);
    assert_eq!(
        status.events().back().unwrap().message,
        "the click target is covered"
    );
    assert!(!app.world().resource::<Menu>().open);
    assert!(
        !app.world()
            .resource::<Shown>()
            .displayed(WindowId::Inventory)
    );
}

#[test]
fn menu_opens_scripts_through_the_shared_toggle_and_dismisses() {
    let mut app = crate::testing::app();
    app.add_systems(Startup, spawn)
        .add_systems(Update, (super::super::stack::toggle, input).chain());
    app.update();
    let launcher = app
        .world_mut()
        .query_filtered::<Entity, With<Launcher>>()
        .single(app.world())
        .unwrap();
    let entry = app
        .world_mut()
        .query::<(Entity, &Entry)>()
        .iter(app.world())
        .find_map(|(entity, Entry(id))| (*id == WindowId::Scripts).then_some(entity))
        .unwrap();
    crate::clicks::testing::click(&mut app, launcher);
    assert!(app.world().resource::<Menu>().open);
    crate::clicks::testing::click(&mut app, entry);
    assert!(!app.world().resource::<Menu>().open);
    assert!(app.world().resource::<Shown>().displayed(WindowId::Scripts));
    crate::clicks::testing::click(&mut app, launcher);
    *app.world_mut().resource_mut::<crate::escape::Escape>() =
        crate::escape::Escape::Close(WindowId::Selector);
    app.update();
    assert!(!app.world().resource::<Menu>().open);
    assert!(app.world().resource::<Shown>().displayed(WindowId::Scripts));
    *app.world_mut().resource_mut::<crate::escape::Escape>() = crate::escape::Escape::Unused;
    crate::clicks::testing::click(&mut app, launcher);
    let outside = app
        .world_mut()
        .query_filtered::<Entity, With<Dismiss>>()
        .single(app.world())
        .unwrap();
    crate::clicks::testing::click(&mut app, outside);
    assert!(!app.world().resource::<Menu>().open);
    assert!(app.world().resource::<Shown>().displayed(WindowId::Scripts));
}

/// The shipped corner menu exposes the same selector identities as the skin.
#[test]
fn selector_guild_and_combat_controls_follow_received_state_at_release() {
    use crate::{
        clicks::testing::{click, press, release},
        online::{
            OnlineState,
            testing::{admit, news, player},
        },
        skinned::SkinId,
    };
    use eq_client_core::{WorldEvent, rules::Expansions};
    let mut app = crate::testing::app();
    app.add_systems(Startup, spawn).add_systems(
        Update,
        (super::super::stack::toggle, input, present).chain(),
    );
    let mut online = OnlineState::new(true);
    crate::online::testing::generation(&mut online, eq_client_core::GameDialect::Titanium);
    admit(&mut online, 11, player(7));
    app.insert_resource(online);
    app.update();
    let control = |app: &mut App, id: &str| {
        let world = app.world_mut();
        world
            .query::<(Entity, &SkinId)>()
            .iter(world)
            .find_map(|(entity, skin)| {
                (skin.window == WindowId::Selector && skin.id == id).then_some(entity)
            })
            .unwrap()
    };
    let guild = control(&mut app, "SELW_GuildToggleButton");
    let combat = control(&mut app, "SELW_CombatSkillsToggleButton");
    app.world_mut().resource_mut::<Menu>().open = true;
    click(&mut app, guild);
    assert!(!app.world().resource::<Shown>().displayed(WindowId::Guild));
    assert!(app.world().resource::<Menu>().open);
    let mask = |app: &mut App, bits| {
        news(
            &mut app.world_mut().resource_mut::<OnlineState>(),
            [WorldEvent::Expansions(Expansions(bits))],
        );
    };
    mask(&mut app, 16);
    press(&mut app, Some(guild));
    mask(&mut app, 0);
    release(&mut app, Some(guild));
    assert!(!app.world().resource::<Shown>().displayed(WindowId::Guild));
    assert!(app.world().resource::<Menu>().open);
    mask(&mut app, 16);
    click(&mut app, guild);
    assert!(app.world().resource::<Shown>().displayed(WindowId::Guild));
    assert!(!app.world().resource::<Menu>().open);
    for expected in [true, false] {
        app.world_mut().resource_mut::<Menu>().open = true;
        click(&mut app, combat);
        assert_eq!(
            app.world()
                .resource::<Shown>()
                .displayed(WindowId::CombatAbilities),
            expected
        );
    }
}
