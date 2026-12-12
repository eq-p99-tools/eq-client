//! Installed skin loading and layout continuity, without a game or GPU session.
use super::*;
use bevy::ecs::system::RunSystemOnce;

fn loot_frame(app: &mut App) -> Entity {
    app.world_mut()
        .run_system_once(|mut commands: Commands| {
            frame(
                &mut commands,
                WindowId::Loot,
                Node {
                    display: Display::None,
                    ..default()
                },
            )
        })
        .unwrap()
}

fn rectangle(app: &App, entity: Entity) -> [Val; 4] {
    let node = app.world().get::<Node>(entity).unwrap();
    [node.left, node.top, node.width, node.height]
}

#[test]
#[ignore = "requires EQ_PROBE_INSTALL with the default and Velious Titanium skins"]
fn installed_loot_skins_keep_authored_first_open_and_cached_reopen_positions() {
    let directory = std::path::PathBuf::from(std::env::var_os("EQ_PROBE_INSTALL").unwrap());
    for saved in [false, true] {
        let mut app = crate::testing::app();
        app.world_mut()
            .resource_mut::<crate::ViewerSettings>()
            .0
            .eq_directory = Some(directory.clone());
        app.init_resource::<Moves>()
            .add_systems(Update, crate::skinned::apply)
            .add_systems(
                PostUpdate,
                (
                    layout::remember,
                    scripted_moves,
                    crate::skinned::reflow_layout,
                )
                    .chain(),
            );
        assert!(
            app.world()
                .resource::<crate::options::OptionsState>()
                .options
                .qol
                .on(eq_client_core::qol::Fix::WindowsApart)
        );
        assert!(WindowId::Loot.arranged(|_| Vec2::ZERO).is_none());
        if saved {
            app.world_mut().resource_mut::<Layouts>().0.insert(
                WindowId::Loot,
                layout::Saved {
                    entity: Entity::PLACEHOLDER,
                    edges: [px(211), px(143), Val::Auto, Val::Auto],
                    margin: UiRect::ZERO,
                    position_type: PositionType::Absolute,
                    minimized: false,
                    placed: true,
                    size: None,
                },
            );
        }
        let (left, top) = if saved { (211, 143) } else { (0, 25) };
        // The same frame changes skins; replacements exercise retained layouts
        // and the production screen/art caches after the first open.
        let mut entity = loot_frame(&mut app);
        for (skin, width, height) in [
            ("default", 120, 420),
            ("velious", 346, 230),
            ("default", 120, 420),
        ] {
            app.world_mut().resource_mut::<crate::skin::UiSkin>().0 = skin.into();
            app.update();
            let expected = [px(left), px(top), px(width), px(height)];
            assert_eq!(
                rectangle(&app, entity),
                expected,
                "hidden {skin}, saved={saved}"
            );
            assert!(
                app.world()
                    .resource::<crate::skinned::Skinned>()
                    .has(WindowId::Loot)
            );
            assert_eq!(app.world().get::<Frame>(entity).unwrap().placed(), saved);
            app.world_mut().get_mut::<Node>(entity).unwrap().display = Display::Flex;
            app.update();
            assert_eq!(
                rectangle(&app, entity),
                expected,
                "shown {skin}, saved={saved}"
            );
            app.world_mut().despawn(entity);
            entity = loot_frame(&mut app);
            app.update();
            assert_eq!(
                rectangle(&app, entity),
                expected,
                "reopened {skin}, saved={saved}"
            );
        }
        // A normal scripted move is explicit too, and survives another skin.
        app.world_mut()
            .resource_mut::<Moves>()
            .0
            .push((WindowId::Loot, Vec2::new(97.0, 61.0)));
        app.update();
        app.world_mut().resource_mut::<crate::skin::UiSkin>().0 = "velious".into();
        app.update();
        assert_eq!(rectangle(&app, entity), [px(97), px(61), px(346), px(230)]);
        assert!(app.world().get::<Frame>(entity).unwrap().placed());
    }
}
