use super::*;

#[test]
fn position_lock_rejects_new_drags_and_cancels_active_drags() {
    let mut app = crate::testing::app();
    app.add_systems(Update, input);
    let root = app
        .world_mut()
        .spawn((
            Node {
                left: px(100),
                top: px(100),
                ..default()
            },
            Frame::default(),
            ComputedNode {
                size: Vec2::splat(200.0),
                inverse_scale_factor: 1.0,
                ..default()
            },
            UiGlobalTransform::default(),
            PositionLocked,
        ))
        .id();
    app.world_mut()
        .spawn((DragHandle(root), Interaction::Pressed));
    app.world_mut()
        .query::<&mut Window>()
        .single_mut(app.world_mut())
        .unwrap()
        .set_cursor_position(Some(Vec2::splat(150.0)));
    app.world_mut()
        .resource_mut::<ButtonInput<MouseButton>>()
        .press(MouseButton::Left);
    app.update();
    assert!(app.world().resource::<DragState>().active.is_none());
    app.world_mut().resource_mut::<DragState>().active = Some(ActiveDrag {
        frame: root,
        cursor: Vec2::ZERO,
        origin: Vec2::ZERO,
        inverse_scale: 1.0,
        inverse: bevy::math::Affine2::IDENTITY,
        cursor_physical: Vec2::ZERO,
        basis: Mat2::IDENTITY,
        size: Vec2::splat(200.0),
        edges: None,
        layout_revision: 0,
        resize_scope: None,
        minimized: false,
    });
    app.update();
    assert!(app.world().resource::<DragState>().active.is_none());
    assert_eq!(app.world().get::<Node>(root).unwrap().left, px(100));
}

#[test]
fn a_skinned_window_minimizes_to_its_title_bar_and_back() {
    let mut node = Node {
        height: px(200),
        ..default()
    };
    let mut frame = Frame::default();
    frame.drawn_from_skin(&mut node, Some(18.0));
    frame.minimized = true;
    collapse_skinned(&mut node, &mut frame);
    assert_eq!((node.height, node.overflow), (px(18), Overflow::clip()));
    frame.minimized = false;
    collapse_skinned(&mut node, &mut frame);
    assert_eq!((node.height, node.overflow), (px(200), Overflow::visible()));
    // Drawn again while minimized, it stays minimized.
    frame.minimized = true;
    frame.drawn_from_skin(&mut node, Some(18.0));
    assert_eq!(node.height, px(18));
}

#[test]
fn a_scripted_move_places_a_window_and_its_place_is_kept() {
    let mut app = App::new();
    app.init_resource::<Moves>()
        .init_resource::<Layouts>()
        .add_systems(Update, (layout::remember, scripted_moves).chain());
    app.world_mut().spawn((
        Window {
            resolution: bevy::window::WindowResolution::new(800, 600),
            ..default()
        },
        PrimaryWindow,
    ));
    // A move of a window not open yet waits for it.
    app.world_mut()
        .resource_mut::<Moves>()
        .0
        .push((WindowId::Chat, Vec2::new(900.0, 40.0)));
    app.update();
    assert_eq!(app.world().resource::<Moves>().0.len(), 1);
    let frame = app
        .world_mut()
        .spawn((
            Node::default(),
            ComputedNode {
                size: Vec2::new(100.0, 50.0),
                inverse_scale_factor: 1.0,
                ..default()
            },
            Frame::default(),
            WindowId::Chat,
        ))
        .id();
    // A window drawn from the skin is dragged by its body, which keys
    // its placement as a title bar does.
    drag_anywhere(&mut app.world_mut().commands(), frame, WindowId::Chat);
    app.world_mut().flush();
    app.update();
    // It lands once the window opens, kept on screen, as a drag keeps it.
    assert_eq!(app.world().resource::<Moves>().0, []);
    let node = app.world().get::<Node>(frame).unwrap();
    assert_eq!((node.left, node.top), (px(700.0), px(40.0)));
    assert!(app.world().get::<Frame>(frame).unwrap().placed);
    // Its place is kept from the next frame on.
    app.update();
    let saved = app.world().resource::<Layouts>().0[&WindowId::Chat];
    assert!(saved.placed);
    assert_eq!(saved.edges[..2], [px(700.0), px(40.0)]);
}

#[test]
fn a_waiting_move_wins_over_a_rebuilt_windows_old_place() {
    let mut app = App::new();
    app.init_resource::<Moves>()
        .init_resource::<Layouts>()
        .add_systems(Update, (layout::remember, scripted_moves).chain());
    app.world_mut().spawn((
        Window {
            resolution: bevy::window::WindowResolution::new(800, 600),
            ..default()
        },
        PrimaryWindow,
    ));
    // The chat's frame from before zoning, which the player had placed.
    let old = app.world_mut().spawn_empty().id();
    app.world_mut().resource_mut::<Layouts>().0.insert(
        WindowId::Chat,
        layout::Saved {
            size: None,
            entity: old,
            edges: [px(10.0), px(20.0), Val::Auto, Val::Auto],
            margin: UiRect::default(),
            position_type: PositionType::Absolute,
            minimized: false,
            placed: true,
        },
    );
    // A move queued while the HUD is rebuilt waits for the new frame.
    app.world_mut()
        .resource_mut::<Moves>()
        .0
        .push((WindowId::Chat, Vec2::new(300.0, 200.0)));
    app.update();
    let frame = app
        .world_mut()
        .spawn((
            Node::default(),
            ComputedNode {
                size: Vec2::new(100.0, 50.0),
                inverse_scale_factor: 1.0,
                ..default()
            },
            Frame::default(),
            WindowId::Chat,
        ))
        .id();
    drag_anywhere(&mut app.world_mut().commands(), frame, WindowId::Chat);
    app.world_mut().flush();
    app.update();
    // The new frame takes back the old place, then the move lands on it.
    let node = app.world().get::<Node>(frame).unwrap();
    assert_eq!((node.left, node.top), (px(300.0), px(200.0)));
    app.update();
    let saved = app.world().resource::<Layouts>().0[&WindowId::Chat];
    assert_eq!(
        (saved.entity, saved.edges[..2].to_vec()),
        (frame, vec![px(300.0), px(200.0)])
    );
}

#[test]
fn scaled_drag_preserves_offset_clamps_to_viewport_and_cancels_on_focus_loss() {
    let mut app = App::new();
    app.init_resource::<ButtonInput<MouseButton>>()
        .init_resource::<DragState>()
        .add_systems(Update, input);
    let mut window = Window {
        focused: true,
        resolution: bevy::window::WindowResolution::new(800, 600).with_scale_factor_override(2.0),
        ..default()
    };
    window.set_physical_cursor_position(Some(bevy::math::DVec2::new(200.0, 150.0)));
    let window = app.world_mut().spawn((window, PrimaryWindow)).id();
    let frame = app
        .world_mut()
        .spawn((
            Node::default(),
            ComputedNode {
                size: Vec2::new(200.0, 100.0),
                inverse_scale_factor: 0.5,
                ..default()
            },
            UiGlobalTransform::from(bevy::math::Affine2::from_translation(Vec2::new(
                200.0, 150.0,
            ))),
            Frame::default(),
        ))
        .id();
    app.world_mut()
        .spawn((Interaction::Pressed, DragHandle(frame)));
    app.world_mut()
        .resource_mut::<ButtonInput<MouseButton>>()
        .press(MouseButton::Left);
    app.update();
    let node = app.world().get::<Node>(frame).unwrap();
    assert_eq!((node.left, node.top), (px(50.0), px(50.0)));
    app.world_mut()
        .resource_mut::<ButtonInput<MouseButton>>()
        .clear();
    app.world_mut()
        .get_mut::<Window>(window)
        .unwrap()
        .set_physical_cursor_position(Some(bevy::math::DVec2::new(240.0, 170.0)));
    app.update();
    let node = app.world().get::<Node>(frame).unwrap();
    assert_eq!((node.left, node.top), (px(70.0), px(60.0)));
    app.world_mut()
        .get_mut::<Window>(window)
        .unwrap()
        .set_physical_cursor_position(Some(bevy::math::DVec2::new(790.0, 590.0)));
    app.update();
    let node = app.world().get::<Node>(frame).unwrap();
    assert_eq!((node.left, node.top), (px(300.0), px(250.0)));
    app.world_mut().get_mut::<Window>(window).unwrap().focused = false;
    app.update();
    assert!(app.world().resource::<DragState>().active.is_none());
    {
        let mut window = app.world_mut().get_mut::<Window>(window).unwrap();
        window.focused = true;
        window.set_physical_cursor_position(Some(bevy::math::DVec2::new(100.0, 100.0)));
    }
    app.update();
    let node = app.world().get::<Node>(frame).unwrap();
    assert_eq!((node.left, node.top), (px(300.0), px(250.0)));
}

#[test]
fn interactive_window_minimizes_and_restores_only_its_body() {
    let mut app = App::new();
    app.init_resource::<ButtonInput<MouseButton>>()
        .init_resource::<DragState>()
        .add_systems(Update, input);
    crate::clicks::testing::install(&mut app);
    app.world_mut().spawn((Window::default(), PrimaryWindow));
    let frame = app
        .world_mut()
        .spawn((
            Node {
                height: px(202),
                min_height: px(120),
                ..default()
            },
            ComputedNode::default(),
            UiGlobalTransform::default(),
            Frame::default(),
        ))
        .id();
    let title = app.world_mut().spawn((Node::default(), TitleBar)).id();
    let body = app
        .world_mut()
        .spawn(Node {
            display: Display::Grid,
            ..default()
        })
        .id();
    let hidden = app
        .world_mut()
        .spawn(Node {
            display: Display::None,
            ..default()
        })
        .id();
    let button = app
        .world_mut()
        .spawn((Interaction::None, Minimize(frame)))
        .id();
    app.world_mut()
        .entity_mut(frame)
        .add_children(&[title, body, hidden]);

    crate::clicks::testing::click(&mut app, button);
    assert_eq!(
        app.world().get::<Node>(body).unwrap().display,
        Display::None
    );
    assert!(app.world().get::<Frame>(frame).unwrap().minimized);
    let node = app.world().get::<Node>(frame).unwrap();
    assert_eq!((node.height, node.min_height), (Val::Auto, Val::Auto));

    crate::clicks::testing::click(&mut app, button);
    assert_eq!(
        app.world().get::<Node>(body).unwrap().display,
        Display::Grid
    );
    assert_eq!(
        app.world().get::<Node>(hidden).unwrap().display,
        Display::None
    );
    assert_eq!(
        app.world().get::<Node>(title).unwrap().display,
        Display::Flex
    );
    assert_eq!(
        app.world().get::<Frame>(frame).unwrap().restored_display,
        []
    );
    assert!(!app.world().get::<Frame>(frame).unwrap().minimized);
    let node = app.world().get::<Node>(frame).unwrap();
    assert_eq!((node.height, node.min_height), (px(202), px(120)));
    assert!(
        app.world()
            .get::<Frame>(frame)
            .unwrap()
            .restored_height
            .is_none()
    );
}

#[test]
fn scrolling_stops_at_the_end_of_the_content() {
    let node = ComputedNode {
        size: Vec2::new(100.0, 200.0),
        content_size: Vec2::new(100.0, 500.0),
        inverse_scale_factor: 1.0,
        ..default()
    };
    let mut position = ScrollPosition::default();
    scroll_by(&mut position, &node, -1000.0);
    assert!((position.y - 300.0).abs() < 0.001);
    scroll_by(&mut position, &node, 30.0);
    assert!((position.y - 270.0).abs() < 0.001);
    scroll_by(&mut position, &node, 1000.0);
    assert!(position.y.abs() < 0.001);
}

#[test]
fn frames_and_late_buttons_block_clicks_to_what_lies_beneath() {
    let mut app = App::new();
    app.add_systems(Update, block_clicks);
    let frame = app
        .world_mut()
        .spawn((Node::default(), Frame::default()))
        .id();
    let button = app.world_mut().spawn(Node::default()).id();
    app.world_mut().entity_mut(button).insert(Button);
    let text = app.world_mut().spawn(Node::default()).id();
    app.update();
    let policy = |entity| *app.world().get::<FocusPolicy>(entity).unwrap();
    assert_eq!(policy(frame), FocusPolicy::Block);
    assert_eq!(policy(button), FocusPolicy::Block);
    assert_eq!(policy(text), FocusPolicy::Pass);
}
