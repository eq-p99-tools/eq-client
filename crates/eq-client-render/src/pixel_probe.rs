//! Offscreen pixel reads shared by the display and material tests.
use bevy::{
    app::PluginsState,
    prelude::*,
    render::view::screenshot::{Screenshot, ScreenshotCaptured},
};
use std::time::{Duration, Instant};

pub(crate) fn finish_plugins(app: &mut App) {
    let deadline = Instant::now() + Duration::from_secs(12);
    while app.plugins_state() == PluginsState::Adding {
        assert!(Instant::now() < deadline, "GPU plugin did not initialize");
        std::thread::sleep(Duration::from_millis(2));
    }
    app.finish();
    app.cleanup();
}

#[derive(Default, Resource)]
pub(crate) struct Captured(Option<[u8; 4]>);

pub(crate) fn warm(app: &mut App) {
    for _ in 0..12 {
        app.update();
    }
}

pub(crate) fn pixel(app: &mut App, image: &Handle<Image>) -> [u8; 4] {
    warm(app);
    read_pixel(app, image)
}

pub(crate) fn read_pixel(app: &mut App, image: &Handle<Image>) -> [u8; 4] {
    app.world_mut()
        .spawn(Screenshot::image(image.clone()))
        .observe(
            |event: On<ScreenshotCaptured>, mut pixels: ResMut<Captured>| {
                let width: usize = event.image.width().try_into().unwrap();
                let height: usize = event.image.height().try_into().unwrap();
                let middle = (width * (height / 2) + width / 2) * 4;
                let bytes = event.image.data.as_ref().expect("pixel data");
                pixels.0 = Some(bytes[middle..middle + 4].try_into().unwrap());
            },
        );
    let deadline = Instant::now() + Duration::from_secs(12);
    loop {
        app.update();
        if let Some(value) = app.world_mut().resource_mut::<Captured>().0.take() {
            return value;
        }
        assert!(Instant::now() < deadline, "GPU screenshot did not arrive");
        std::thread::sleep(Duration::from_millis(2));
    }
}
