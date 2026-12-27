//! Small CPU copies of the two images already decoded for the GPU.
//! Bound both the sampling cost and the size of the temporary bitmap.
use bevy::prelude::*;

pub(super) struct Art {
    sky: Layer,
    logo: Layer,
}

struct Layer {
    size: UVec2,
    pixels: Vec<[u8; 4]>,
}

impl Layer {
    fn sample(image: &Image) -> Option<Self> {
        let bytes = image.data.as_deref()?;
        let full = image.size();
        if full.min_element() == 0 {
            return None;
        }
        let size = (full.as_vec2() * (900.0 / full.as_vec2().y).min(1.0))
            .round()
            .as_uvec2()
            .max(UVec2::ONE);
        let mut pixels = Vec::with_capacity((size.x * size.y) as usize);
        for y in 0..size.y {
            let row = (y * full.y / size.y) * full.x;
            for x in 0..size.x {
                let index = ((row + x * full.x / size.x) * 4) as usize;
                pixels.push(bytes.get(index..index + 4)?.try_into().ok()?);
            }
        }
        Some(Self { size, pixels })
    }

    fn draw(&self, frame: &mut Frame, extent: Vec2) {
        let size = frame.size;
        let origin = ((size.as_vec2() - extent) * 0.5).round().as_ivec2();
        let scale = self.size.as_vec2() / (size.as_vec2() - origin.as_vec2() * 2.);
        let first = origin.max(IVec2::ZERO).as_uvec2();
        for row in first.y..size.y - first.y {
            for col in first.x..size.x - first.x {
                let centre = UVec2::new(col, row).as_vec2() + 0.5;
                let source = ((centre - origin.as_vec2()) * scale)
                    .as_uvec2()
                    .min(self.size - UVec2::ONE);
                let [red, green, blue, alpha] =
                    self.pixels[(source.y * self.size.x + source.x) as usize];
                let index = ((row * size.x + col) * 4) as usize;
                let target = &mut frame.bytes[index..index + 4];
                match alpha {
                    0 => {}
                    255 => target.copy_from_slice(&[blue, green, red, 255]),
                    _ => {
                        let base = LinearRgba::from(Srgba::rgb_u8(target[0], target[1], target[2]));
                        let ink = LinearRgba::from(Srgba::rgb_u8(blue, green, red));
                        let color = base.mix(&ink, f32::from(alpha) / 255.);
                        target.copy_from_slice(&Srgba::from(color).to_u8_array());
                    }
                }
            }
        }
    }
}

pub(super) struct Frame {
    pub(super) size: UVec2,
    pub(super) bytes: Vec<u8>,
}

impl Art {
    pub(super) fn sample([background, title]: &[Image; 2]) -> Option<Self> {
        Some(Self {
            sky: Layer::sample(background)?,
            logo: Layer::sample(title)?,
        })
    }

    pub(super) fn draw(&self, size: UVec2) -> Frame {
        let (w, h): (f32, f32) = size.as_vec2().into();
        let scale = (1920. / w).min(1080. / h).min(1.);
        let size = (size.as_vec2() * scale).round().as_uvec2().max(UVec2::ONE);
        let mut frame = Frame {
            size,
            bytes: [28, 20, 6, 255u8].repeat((size.x * size.y) as usize),
        };
        let view = size.as_vec2();
        self.sky.draw(
            &mut frame,
            Vec2::new(
                view.y * self.sky.size.as_vec2().x / self.sky.size.as_vec2().y,
                view.y,
            ),
        );
        self.logo.draw(&mut frame, crate::login::opening_logo(view));
        frame
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn the_first_painting_centres_the_logo_and_keeps_the_lakes_wide_edges() {
        let sky = crate::sheets::image(image::RgbaImage::from_pixel(
            16,
            8,
            image::Rgba([30, 60, 90, 255]),
        ));
        let title = crate::sheets::image(image::RgbaImage::from_pixel(
            4,
            2,
            image::Rgba([255, 201, 1, 255]),
        ));
        let art = Art::sample(&[sky, title]).unwrap();
        for size in [
            UVec2::new(1280, 720),
            UVec2::new(800, 600),
            UVec2::new(3200, 800),
        ] {
            let frame = art.draw(size);
            let UVec2 { x: w, y: h } = frame.size;
            let pixel = |x: u32, y: u32| {
                let i = ((y * w + x) * 4) as usize;
                &frame.bytes[i..i + 3]
            };
            assert_eq!(pixel(w / 2, h / 2), [1, 201, 255]);
            assert_eq!(pixel(w / 2, 0), [90, 60, 30]);
            assert_eq!(
                pixel(0, 0),
                if w > 2 * h { [28, 20, 6] } else { [90, 60, 30] }
            );
        }
    }
}
