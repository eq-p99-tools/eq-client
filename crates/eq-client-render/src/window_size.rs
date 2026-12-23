//! The window's size from the command line (`--window-size`), in physical
//! pixels, as a recording or screenshot of the window is measured. Bevy opens
//! a window at its size in the desktop's scaled pixels, so on a scaled
//! desktop (125%, 150%) the window is set to the asked size again once it
//! exists and knows its scale. The player may resize it after that.
use bevy::{
    prelude::*,
    window::{PrimaryWindow, WindowCreated, WindowResolution},
};

mod guard;
pub(crate) use guard::Bounds;

/// Windows surface admission also covers launches without an asked size.
pub(crate) fn protect(app: &mut App) {
    guard::install(app);
}

/// The window's drawing area the command line asked for, in physical pixels.
#[derive(Resource)]
struct Asked(UVec2);

/// What the window opens at for an asked size.
pub(crate) fn resolution((width, height): (u32, u32)) -> WindowResolution {
    WindowResolution::new(width, height)
}

pub(crate) fn launch(app: &mut App) {
    if let Some(size) = app
        .world()
        .resource::<crate::ViewerSettings>()
        .0
        .window_size
    {
        install(app, size);
    }
}

/// Keeps the asked size once the window knows the desktop's scale.
pub(crate) fn install(app: &mut App, (width, height): (u32, u32)) {
    protect(app);
    app.insert_resource(Asked(UVec2::new(width, height)))
        .add_systems(Update, settle);
}

/// Sets the drawing area to the asked size as the window is created, where
/// the desktop's scale made it another.
fn settle(
    mut created: MessageReader<WindowCreated>,
    asked: Res<Asked>,
    mut windows: Query<&mut Window, With<PrimaryWindow>>,
    mut bounds: Bounds,
) {
    for created in created.read() {
        if let Ok(mut window) = windows.get_mut(created.window) {
            bounds.set(created.window, &mut window, asked.0);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    pub(super) mod guard;

    /// A window as Bevy creates it on a desktop at `scale`: the asked size
    /// taken as scaled pixels.
    fn created(app: &mut App, scale: f32) -> Entity {
        let mut resolution = resolution((1920, 1080));
        resolution.set_scale_factor_and_apply_to_physical_size(scale);
        let window = app
            .world_mut()
            .spawn((
                Window {
                    resolution,
                    ..default()
                },
                PrimaryWindow,
            ))
            .id();
        app.world_mut().write_message(WindowCreated { window });
        app.update();
        window
    }

    fn physical(app: &App, window: Entity) -> UVec2 {
        app.world()
            .get::<Window>(window)
            .unwrap()
            .resolution
            .physical_size()
    }

    #[test]
    fn the_window_draws_the_asked_pixels_on_a_scaled_desktop_too() {
        let mut app = App::new();
        app.add_message::<WindowCreated>();
        install(&mut app, (1920, 1080));
        let unscaled = created(&mut app, 1.0);
        assert_eq!(physical(&app, unscaled), UVec2::new(1920, 1080));
        // At 150%, Bevy made it 2880x1620, so it's set back to the asked size.
        let scaled = created(&mut app, 1.5);
        assert_eq!(physical(&app, scaled), UVec2::new(1920, 1080));
        // Once created, the player's own size stays.
        app.world_mut()
            .get_mut::<Window>(scaled)
            .unwrap()
            .resolution
            .set_physical_resolution(1280, 720);
        app.update();
        assert_eq!(physical(&app, scaled), UVec2::new(1280, 720));
    }

    struct Folder(crate::profile_files::Scratch);
    impl Folder {
        fn start(&self, scale: f32, second: bool, cli: Option<(u32, u32)>) -> (App, Entity) {
            let mut app = App::new();
            app.add_message::<WindowCreated>();
            app.insert_resource(crate::ViewerSettings(crate::ViewerConfig {
                settings_directory: Some(self.0.0.clone()),
                window_size: cli,
                ..default()
            }));
            for x in [0, -1920].into_iter().take(if second { 2 } else { 1 }) {
                app.world_mut().spawn(bevy::window::Monitor {
                    physical_position: IVec2::new(x, 0),
                    physical_width: 1920,
                    physical_height: 1080,
                    scale_factor: f64::from(scale),
                    name: None,
                    refresh_rate_millihertz: None,
                    video_modes: Vec::new(),
                });
            }
            launch(&mut app);
            let mut window = crate::primary_window(true, true, None, cli, true);
            window
                .resolution
                .set_scale_factor_and_apply_to_physical_size(scale);
            let entity = app.world_mut().spawn((window, PrimaryWindow)).id();
            app.world_mut()
                .write_message(WindowCreated { window: entity });
            app.update();
            (app, entity)
        }

        fn save(&self) {
            let (mut app, entity) = self.start(1.0, true, None);
            let mut window = app.world_mut().get_mut::<Window>(entity).unwrap();
            window.resolution.set_physical_resolution(1111, 777);
            window.position = bevy::window::WindowPosition::At(IVec2::new(-1720, 42));
            app.update();

            // Neither a minimized window nor the following fullscreen size
            // belongs in the windowed placement.
            let mut window = app.world_mut().get_mut::<Window>(entity).unwrap();
            window.resolution.set_physical_resolution(0, 0);
            window.position = bevy::window::WindowPosition::At(IVec2::splat(-32000));
            app.update();
            let mut window = app.world_mut().get_mut::<Window>(entity).unwrap();
            window.mode = bevy::window::WindowMode::BorderlessFullscreen(
                bevy::window::MonitorSelection::Current,
            );
            window.resolution.set_physical_resolution(1920, 1080);
            app.update();
        }
    }

    #[test]
    fn a_restart_restores_windowed_pixels_and_position_after_fullscreen_and_a_cli_run() {
        let folder = Folder(crate::profile_files::Scratch::new());
        folder.save();
        let (app, id) = folder.start(1.5, true, Some((1280, 720)));
        assert_eq!(physical(&app, id), UVec2::new(1280, 720));
        drop(app);
        let (app, id) = folder.start(1.5, true, None);
        assert_eq!(physical(&app, id), UVec2::new(1111, 777));
        assert_eq!(
            app.world().get::<Window>(id).unwrap().position,
            bevy::window::WindowPosition::At(IVec2::new(-1720, 42))
        );
    }

    #[test]
    fn removing_a_monitor_leaves_the_window_reachable_at_its_remembered_size() {
        let folder = Folder(crate::profile_files::Scratch::new());
        folder.save();
        let (app, id) = folder.start(1.0, false, None);
        assert_eq!(
            app.world().get::<Window>(id).unwrap().position,
            bevy::window::WindowPosition::Automatic
        );
        assert_eq!(physical(&app, id), UVec2::new(1111, 777));
    }
}
