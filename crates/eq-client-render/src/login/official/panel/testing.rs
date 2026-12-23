//! A made-up login picture laid out as the original's, in this test's own
//! plain shapes.
use super::*;

pub(in crate::login::official) const GOLD: Rgba<u8> = Rgba([200, 160, 110, 255]);
pub(in crate::login::official) const MOON: Rgba<u8> = Rgba([230, 235, 240, 255]);
const NIGHT: Rgba<u8> = Rgba([20, 24, 40, 255]);
const DARK: Rgba<u8> = Rgba([5, 6, 8, 255]);
const GLOWING: Rgba<u8> = Rgba([60, 62, 64, 255]);

/// The letter nearest the moon, and the trademark sign beyond the last.
pub(in crate::login::official) const LETTER: [u32; 4] = [302, 60, 312, 140];
const SIGN: [u32; 4] = [611, 98, 616, 104];

/// The whole picture, the moon on its left.
pub(in crate::login::official) fn picture() -> RgbaImage {
    let mut picture = RgbaImage::from_fn(SIZE.0, SIZE.1, |x, y| {
        if !(10..637).contains(&x) || !(11..474).contains(&y) {
            return Rgba([0, 0, 0, 255]);
        }
        if x < 13 || y < 14 || x >= 634 || y >= 471 {
            return GOLD;
        }
        let side = shade(as_f32(y));
        let (column, twin) = (as_f32(x), as_f32(AXIS * 2 - x));
        if column < side {
            MOON
        } else if twin < side {
            NIGHT
        } else if column < side + 8.0 {
            GLOWING
        } else {
            DARK
        }
    });
    let mut fill = |[left, top, right, bottom]: [u32; 4]| {
        for y in top..bottom {
            for x in left..right {
                picture.put_pixel(x, y, GOLD);
            }
        }
    };
    // The ornate corners, a crest above the frame, and the logo.
    for (top, bottom) in [(14, 50), (434, 471)] {
        fill([286, top, 296, bottom]);
        fill([603, top, 613, bottom]);
    }
    fill([440, 4, 459, 14]);
    fill(LETTER);
    fill([596, 80, 606, 130]);
    fill(SIGN);
    picture
}

/// The six tiles the original cuts its picture into: each one's place on the
/// screen, and its picture, 256 pixels square.
pub(in crate::login::official) fn tiles(picture: &RgbaImage) -> Vec<([u32; 4], RgbaImage)> {
    let mut tiles = Vec::new();
    for top in [0, 256] {
        for left in [0, 256, 512] {
            let (width, height) = ((SIZE.0 - left).min(256), (SIZE.1 - top).min(256));
            let tile = RgbaImage::from_fn(256, 256, |x, y| {
                picture
                    .get_pixel_checked(left + x, top + y)
                    .copied()
                    .unwrap_or(Rgba([0, 0, 0, 255]))
            });
            tiles.push(([left, top, width, height], tile));
        }
    }
    tiles
}
