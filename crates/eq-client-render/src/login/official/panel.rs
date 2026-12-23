//! The login form cut out of the skin's login picture, to stand over the live
//! scene: the right half of the picture, with its logo and ornate corners, in
//! a frame closed all round. The picture's left half, a moon and a beast,
//! gives way to the scene.
//!
//! Everything is made at run time from the installation's own pictures. The
//! places below are the original picture's, in the login screen's 640 by 480
//! units, measured on a screenshot of it (12-22). The original draws one
//! frame round the whole picture and a second pair of ornate corners round
//! the form, evenly about [`AXIS`]; so the frame's right side, mirrored about
//! that axis, closes the form's left.
use eq_client_assets::sidl::Element;
use image::{Rgba, RgbaImage};

/// The size of the picture this knows how to cut.
const SIZE: (u32, u32) = (640, 480);

/// The columns the form fills, the frame's outer edges included.
pub(super) const LEFT: u32 = 260;
pub(super) const RIGHT: u32 = 638;

/// The rows the form fills, the ornaments included.
pub(super) const TOP: u32 = 2;
pub(super) const BOTTOM: u32 = 478;

/// The column midway between the form's ornate corners.
pub(super) const AXIS: u32 = 449;

/// Where the shade behind the form begins on the left, by row: the original
/// draws it with a curved side, over the moon.
const SHADE: [(f32, f32); 14] = [
    (12.0, 290.0),
    (54.0, 290.5),
    (78.0, 293.5),
    (102.0, 296.0),
    (126.0, 297.5),
    (150.0, 299.0),
    (200.0, 300.5),
    (270.0, 300.5),
    (306.0, 299.5),
    (342.0, 298.0),
    (366.0, 296.0),
    (402.0, 293.5),
    (414.0, 292.5),
    (478.0, 290.0),
];

/// The rows between the top and bottom ornate corners, and the column their
/// left halves end before.
const BETWEEN: std::ops::Range<u32> = 57..428;
const CORNER: u32 = 300;

/// Where the logo's trademark sign and its last letter reach the right
/// strip, whose mirror image must not show them.
const LOGO: (std::ops::Range<u32>, std::ops::Range<u32>) = (598..634, 58..200);

/// How far right of the shade's side the moon still shines through it.
const GLOW: f32 = 18.0;

/// Darker than this, a pixel outside the frame is the black round it.
const BLACK: u8 = 24;

/// As bright as this, a pixel of the frame's rim is all frame.
const RIM: f32 = 150.0;

/// The form, cut out.
pub(super) struct Form {
    /// The columns [`LEFT`] to [`RIGHT`] of the screen, over its whole
    /// height, clear outside the frame.
    pub(super) image: RgbaImage,
    /// The frame's colour.
    pub(super) edge: [u8; 3],
}

/// A picture flattened on black, with the pixels it has to each unit.
pub(super) struct Picture {
    pixels: RgbaImage,
    scale: u32,
}

impl Picture {
    /// The still pictures of a screen of this size, in drawing order, each
    /// texture read by its file name; None with one missing, or of another
    /// size than this knows.
    pub(super) fn of(
        pieces: &[(String, Element)],
        (width, height): (f32, f32),
        mut read: impl FnMut(&str) -> Option<RgbaImage>,
    ) -> Option<Self> {
        let known = |given: f32, known: u32| (given - as_f32(known)).abs() < 0.5;
        if !known(width, SIZE.0) || !known(height, SIZE.1) {
            return None;
        }
        let drawn = || {
            pieces.iter().filter_map(|(_, element)| match element {
                Element::Image {
                    area,
                    piece: Some(piece),
                    ..
                } if area.width > 0.0 && area.height > 0.0 => Some((area, piece)),
                _ => None,
            })
        };
        // A pack's pictures may be finer than the original's; twice is enough.
        let scale = drawn()
            .map(|(area, piece)| {
                if as_f32(piece.width) >= area.width * 1.5 {
                    2
                } else {
                    1
                }
            })
            .max()?;
        let mut pixels =
            RgbaImage::from_pixel(SIZE.0 * scale, SIZE.1 * scale, Rgba([0, 0, 0, u8::MAX]));
        for (area, piece) in drawn() {
            let texture = read(&piece.texture)?;
            let [left, top, width, height] =
                [area.x, area.y, area.width, area.height].map(|side| side * as_f32(scale));
            for y in span(top, height, pixels.height()) {
                for x in span(left, width, pixels.width()) {
                    let from = |at: u32, start: f32, length: f32, first: u32, count: u32| {
                        let along = (as_f32(at) + 0.5 - start) / length * as_f32(count);
                        first + floor(along).min(count.saturating_sub(1))
                    };
                    let u = from(x, left, width, piece.x, piece.width);
                    let v = from(y, top, height, piece.y, piece.height);
                    let over = texture.get_pixel_checked(u, v)?;
                    let under = pixels.get_pixel_mut(x, y);
                    let share = f32::from(over[3]) / 255.0;
                    for channel in 0..3 {
                        under[channel] = byte(
                            f32::from(over[channel]) * share
                                + f32::from(under[channel]) * (1.0 - share),
                        );
                    }
                }
            }
        }
        Some(Self { pixels, scale })
    }

    /// The whole picture, clear outside its frame. None where the picture
    /// has no frame that closes round its middle.
    pub(super) fn framed(self) -> Option<RgbaImage> {
        let (width, height) = self.pixels.dimensions();
        let outside = outside(&self.pixels);
        let middle = (width / 2, height / 2);
        if outside[index(width, middle)] {
            return None;
        }
        Some(clear(self.pixels, &outside))
    }

    /// The form, cut out. None for a picture that is not laid out as the
    /// original's: without the frame's right side or the form's two pairs of
    /// ornate corners where the original has them.
    pub(super) fn form(self) -> Option<Form> {
        let edge = self.edge()?;
        self.has_corners().then_some(())?;
        let Self { pixels, scale } = self;
        let closed = close(&pixels, scale);
        let (left, right) = (LEFT * scale, RIGHT * scale);
        let form = image::imageops::crop_imm(&closed, left, 0, right - left, closed.height());
        let form = form.to_image();
        let outside = outside(&form);
        // The black outside must not have found a way in.
        let inside =
            |x: u32, y: u32| !outside[index(form.width(), ((x - LEFT) * scale, y * scale))];
        let whole = (BETWEEN.start..BETWEEN.end)
            .step_by(8)
            .all(|y| (LEFT + 8..RIGHT - 8).step_by(8).all(|x| inside(x, y)));
        whole.then(|| Form {
            image: clear(form, &outside),
            edge,
        })
    }

    /// The colour of the frame's right side, where a straight line of gold
    /// runs down the picture just inside its edge.
    fn edge(&self) -> Option<[u8; 3]> {
        let s = self.scale;
        let rows: Vec<u32> = (80..400).step_by(8).collect();
        let peaks: Vec<Rgba<u8>> = rows
            .iter()
            .filter_map(|y| {
                let peak = (632 * s..638 * s)
                    .map(|x| *self.pixels.get_pixel(x, y * s))
                    .max_by_key(|pixel| light(*pixel))?;
                let beyond = light(*self.pixels.get_pixel(639 * s, y * s));
                (light(peak) > 110 && warmth(peak) > 0 && beyond < BLACK).then_some(peak)
            })
            .collect();
        (peaks.len() * 10 >= rows.len() * 9).then(|| {
            let mut middle = peaks[peaks.len() / 2];
            middle[3] = u8::MAX;
            [middle[0], middle[1], middle[2]]
        })
    }

    /// Whether the form's ornate corners are where the original has them,
    /// alike on both sides of its axis.
    fn has_corners(&self) -> bool {
        let s = self.scale;
        let bright = |columns: std::ops::Range<u32>, rows: std::ops::Range<u32>| {
            rows.flat_map(|y| columns.clone().map(move |x| (x, y)))
                .filter(|(x, y)| {
                    let pixel = self.pixels.get_pixel(x * s, y * s);
                    light(*pixel) > 100 && warmth(*pixel) > 0
                })
                .count()
        };
        [16..50, 434..470].into_iter().all(|rows| {
            let right = bright(590..613, rows.clone());
            let left = bright(286..309, rows);
            right >= 40 && left >= 40
        })
    }
}

/// Closes the form's left side with the mirror image of its right: the frame
/// and the night sky beyond the shade's side take the moon's place, and what
/// the moon lit through the shade goes dark.
fn close(pixels: &RgbaImage, scale: u32) -> RgbaImage {
    let width = pixels.width();
    let strip = without_logo(pixels, scale);
    let twin = |x: u32| ((AXIS * 2 + 1) * scale - 1 - x).min(width - 1);
    let units = |pixel: u32| as_f32(pixel) / as_f32(scale);
    let mut closed = pixels.clone();
    for y in 0..pixels.height() {
        let row = units(y);
        let side = shade(row);
        let between = (BETWEEN.start * scale..BETWEEN.end * scale).contains(&y);
        for x in (LEFT - 4) * scale..(CORNER + 20) * scale {
            let column = units(x);
            let own = *pixels.get_pixel(x, y);
            let mirrored = *strip.get_pixel(twin(x), y);
            let warm = warmth(own) > 18;
            let share = if !between {
                f32::from(u8::from(column < as_f32(CORNER)))
            } else if column <= side + 1.0 {
                1.0
            } else if column <= side + 2.0 && !warm {
                0.5
            } else {
                0.0
            };
            let mut mixed = mix(own, mirrored, share);
            let from = if between { side } else { as_f32(CORNER) };
            let past = (column - from).max(0.0);
            // The logo is gold; the moon and its glow are grey. The ornate
            // corners have bright greys of their own, so they are left be.
            let below = (46 * scale..BETWEEN.end * scale).contains(&y)
                || ((30 * scale..46 * scale).contains(&y) && light(mixed) < 64);
            if below && share < 1.0 && past < GLOW && warmth(mixed) <= 14 {
                let shaded = strip.get_pixel(twin(floor((side + 3.0) * as_f32(scale)).min(x)), y);
                let most = f32::from(light(*shaded)) + 2.0 + 0.8 * past;
                let lit = f32::from(light(mixed));
                // The last few columns let the glow back in.
                let most = most + (lit - most).max(0.0) * ((past - 10.0) / (GLOW - 10.0)).max(0.0);
                if lit > most {
                    mixed = mix(Rgba([0, 0, 0, u8::MAX]), mixed, most / lit);
                }
            }
            closed.put_pixel(x, y, mixed);
        }
    }
    closed
}

/// The picture with the end of the logo painted over in its right strip, each
/// column carried on from above it to below it.
fn without_logo(pixels: &RgbaImage, scale: u32) -> RgbaImage {
    let (columns, rows) = LOGO;
    let columns = columns.start * scale..columns.end * scale;
    let rows = rows.start * scale..rows.end * scale;
    let reach = 2 * scale;
    let logo = |x: u32, y: u32| {
        let warm = |x: u32, y: u32| rows.contains(&y) && warmth(*pixels.get_pixel(x, y)) > 8;
        (x.saturating_sub(reach)..=x + reach)
            .filter(|x| *x < pixels.width())
            .any(|x| (y.saturating_sub(reach)..=y + reach).any(|y| warm(x, y)))
    };
    let mut painted = pixels.clone();
    for x in columns {
        let mut y = rows.start;
        while y < rows.end {
            if !logo(x, y) {
                y += 1;
                continue;
            }
            let end = (y..rows.end).find(|y| !logo(x, *y)).unwrap_or(rows.end);
            let (above, below) = (*painted.get_pixel(x, y - 1), *pixels.get_pixel(x, end));
            for at in y..end {
                let share = as_f32(at - y + 1) / as_f32(end - y + 1);
                painted.put_pixel(x, at, mix(above, below, share));
            }
            y = end;
        }
    }
    painted
}

/// The shade's left side at this row.
fn shade(row: f32) -> f32 {
    let after = SHADE.partition_point(|(at, _)| *at <= row);
    let (Some(low), Some(high)) = (SHADE.get(after.wrapping_sub(1)), SHADE.get(after)) else {
        return if after == 0 {
            SHADE[0].1
        } else {
            SHADE[SHADE.len() - 1].1
        };
    };
    low.1 + (high.1 - low.1) * (row - low.0) / (high.0 - low.0)
}

/// Which pixels lie in the black outside a picture's frame: those joined to
/// the picture's sides by black alone.
fn outside(pixels: &RgbaImage) -> Vec<bool> {
    let (width, height) = pixels.dimensions();
    let mut found = vec![false; pixels.pixels().len()];
    let mut next: Vec<(u32, u32)> = (0..width)
        .flat_map(|x| [(x, 0), (x, height - 1)])
        .chain((0..height).flat_map(|y| [(0, y), (width - 1, y)]))
        .collect();
    while let Some((x, y)) = next.pop() {
        let at = index(width, (x, y));
        if found[at] || light(*pixels.get_pixel(x, y)) >= BLACK {
            continue;
        }
        found[at] = true;
        next.extend((x > 0).then(|| (x - 1, y)));
        next.extend((y > 0).then(|| (x, y - 1)));
        next.extend((x + 1 < width).then_some((x + 1, y)));
        next.extend((y + 1 < height).then_some((x, y + 1)));
    }
    found
}

/// Clears what lies outside. The frame's rim was painted into the black; it
/// becomes as clear as it was dark, so no black fringe shows over the scene.
fn clear(mut pixels: RgbaImage, outside: &[bool]) -> RgbaImage {
    let (width, height) = pixels.dimensions();
    let reach = 2_u32;
    for y in 0..height {
        for x in 0..width {
            if outside[index(width, (x, y))] {
                pixels.put_pixel(x, y, Rgba([0; 4]));
                continue;
            }
            let beside = |x: u32, y: u32| outside[index(width, (x, y))];
            let rim = (1..=reach).any(|by| {
                (x >= by && beside(x - by, y))
                    || (y >= by && beside(x, y - by))
                    || (x + by < width && beside(x + by, y))
                    || (y + by < height && beside(x, y + by))
            });
            if !rim {
                continue;
            }
            let pixel = pixels.get_pixel_mut(x, y);
            let share = (f32::from(light(*pixel)) / RIM).min(1.0);
            for channel in 0..3 {
                pixel[channel] = byte(f32::from(pixel[channel]) / share.max(0.01));
            }
            pixel[3] = byte(share * 255.0);
        }
    }
    pixels
}

/// A pixel's strongest channel.
fn light(pixel: Rgba<u8>) -> u8 {
    pixel[0].max(pixel[1]).max(pixel[2])
}

/// How much redder than blue a pixel is, as gold is and moonlight is not.
fn warmth(pixel: Rgba<u8>) -> i16 {
    i16::from(pixel[0]) - i16::from(pixel[2])
}

/// `share` of the way from one pixel to another.
fn mix(from: Rgba<u8>, to: Rgba<u8>, share: f32) -> Rgba<u8> {
    let [red, green, blue] = [0, 1, 2].map(|channel: usize| {
        byte(f32::from(from[channel]) * (1.0 - share) + f32::from(to[channel]) * share)
    });
    Rgba([red, green, blue, u8::MAX])
}

/// The whole pixels a stretch starting here covers, within a picture this
/// long.
fn span(start: f32, length: f32, limit: u32) -> std::ops::Range<u32> {
    let at = |place: f32| floor(place.max(0.0).round()).min(limit);
    at(start)..at(start + length)
}

/// A pixel's place in a list of a picture's pixels, row by row.
const fn index(width: u32, (x, y): (u32, u32)) -> usize {
    y as usize * width as usize + x as usize
}

#[allow(clippy::cast_precision_loss, reason = "picture sizes are small")]
const fn as_f32(value: u32) -> f32 {
    value as f32
}

#[allow(
    clippy::cast_possible_truncation,
    clippy::cast_sign_loss,
    reason = "kept from 0 to 255"
)]
fn byte(value: f32) -> u8 {
    value.round().clamp(0.0, 255.0) as u8
}

#[allow(
    clippy::cast_possible_truncation,
    clippy::cast_sign_loss,
    reason = "never below 0, and picture sizes are small"
)]
fn floor(value: f32) -> u32 {
    value.max(0.0) as u32
}

#[cfg(test)]
pub(super) mod testing;

#[cfg(test)]
mod tests;
