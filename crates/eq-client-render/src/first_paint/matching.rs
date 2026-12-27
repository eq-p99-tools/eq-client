//! The game must have the lake in its own final image before we drop the
//! native picture. Never look at the desktop or keep a captured image.
use super::{Cover, picture::Frame};
use crate::programs::Painting;
use bevy::{
    prelude::*,
    render::view::screenshot::{Screenshot, ScreenshotCaptured},
};
use std::time::{Duration, Instant};

/// Sample inside the painting. Its sides may be cropped or letterboxed.
/// Ignore nearly black pixels so that an empty render can never pass.
pub(super) struct Reference {
    size: UVec2,
    points: Vec<(UVec2, [u8; 3])>,
}

impl Reference {
    pub(super) fn new(frame: &Frame, size: UVec2) -> Self {
        let mut points = Vec::new();
        // The native picture can be drawn at a lower resolution than
        // the game. Compare corresponding points at the two sizes.
        for row in 1..12 {
            for col in 1..20 {
                let point = UVec2::new(col, row);
                let divisions = UVec2::new(20, 12);
                let pixel = frame.size * point / divisions;
                let offset = ((pixel.y * frame.size.x + pixel.x) * 4) as usize;
                let [b, g, r] = frame.bytes[offset..offset + 3].try_into().unwrap_or([0; 3]);
                if r.max(g).max(b) >= 64 {
                    points.push((
                        (size.as_u64vec2() * point.as_u64vec2() / divisions.as_u64vec2())
                            .as_uvec2(),
                        [r, g, b],
                    ));
                }
            }
        }
        Self { size, points }
    }

    fn matches(&self, image: &Image) -> bool {
        if self.size != image.size() || self.points.len() < 12 {
            return false;
        }
        let same = self
            .points
            .iter()
            .filter(|(point, rgb)| {
                image.get_color_at(point.x, point.y).is_ok_and(|color| {
                    let p = color.to_srgba();
                    [p.red, p.green, p.blue]
                        .into_iter()
                        .zip(rgb)
                        .all(|(sample, expected)| {
                            (sample * 255. - f32::from(*expected)).abs() <= 24.
                        })
                })
            })
            .count();
        // Allow filtering and detail differences between the two samplers.
        same * 4 >= self.points.len() * 3
    }
}

/// Only an interactive Windows start attaches this readback to the cover.
/// Keep one request in flight. On a slow device avoid copying every frame.
#[derive(Resource, Default)]
pub(crate) struct FrameCheck {
    pending: Option<Entity>,
    last: Option<Instant>,
    matched: Option<UVec2>,
}

impl FrameCheck {
    pub(super) fn ready(&mut self, commands: &mut Commands, cover: &Cover, size: UVec2) -> bool {
        if self.matched == Some(size) {
            return true;
        }
        self.matched = None;
        if self.pending.is_some()
            || self
                .last
                .is_some_and(|last| last.elapsed() < Duration::from_millis(160))
        {
            return false;
        }
        let Ok(reference) = cover.signal.reference.lock() else {
            return false;
        };
        if reference.as_ref().is_none_or(|r| r.size != size) {
            return false;
        }
        self.pending = Some(
            commands
                .spawn(Screenshot::primary_window())
                .observe(observed)
                .id(),
        );
        self.last = Some(Instant::now());
        false
    }
}

fn observed(
    event: On<ScreenshotCaptured>,
    cover: Option<Res<Cover>>,
    check: Option<ResMut<FrameCheck>>,
    mut paintings: Query<&mut Painting>,
) {
    let (Some(cover), Some(mut check)) = (cover, check) else {
        return;
    };
    if check.pending != Some(event.entity) {
        return;
    }
    check.pending = None;
    if let Ok(reference) = cover.signal.reference.lock()
        && reference.as_ref().is_some_and(|r| r.matches(&event.image))
        && let Ok(mut painting) = paintings.single_mut()
    {
        check.matched = Some(event.image.size());
        // Count the overlap only on normal frames rendered after the match.
        painting.restart();
        if let Some((start, ..)) = cover.signal.launched.get() {
            info!(elapsed=?start.elapsed(),"Opening painting matched in the game window");
        }
    }
}

#[cfg(test)]
impl Cover {
    pub(crate) fn example_frame(&self, size: UVec2) {
        let frame = Frame {
            size: UVec2::new(40, 24),
            bytes: [131, 90, 37, 255].repeat(40 * 24),
        };
        *self.signal.reference.lock().unwrap() = Some(Reference::new(&frame, size));
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_black_or_resized_frame_cannot_release_the_picture() {
        let frame = Frame {
            size: UVec2::new(40, 24),
            bytes: [131, 90, 37, 255].repeat(40 * 24),
        };
        let expected = Reference::new(&frame, UVec2::new(80, 48));
        let image = |width, rgba| {
            crate::sheets::image(image::RgbaImage::from_pixel(width, 48, image::Rgba(rgba)))
        };
        assert!(!expected.matches(&image(80, [0, 0, 0, 255])));
        assert!(!expected.matches(&image(80, [255, 255, 255, 255])));
        assert!(!expected.matches(&image(80, [131, 90, 37, 255])));
        assert!(!expected.matches(&image(90, [37, 90, 131, 255])));
        assert!(expected.matches(&image(80, [40, 87, 130, 255])));
        let dark = Frame {
            size: frame.size,
            bytes: [0, 0, 0, 255].repeat(40 * 24),
        };
        assert!(!Reference::new(&dark, UVec2::new(80, 48)).matches(&image(80, [0, 0, 0, 255])));
    }
}
