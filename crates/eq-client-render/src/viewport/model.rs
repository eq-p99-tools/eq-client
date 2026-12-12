//! Local viewport requests and our resolution presets. No renderer or file writes.
use std::{collections::BTreeMap, fmt::Write as _};

type Size = (u32, u32);

/// Physical target pixels; zero extent remains an empty requested view.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) struct ViewRect {
    pub(super) x: u32,
    pub(super) y: u32,
    pub(super) width: u32,
    pub(super) height: u32,
}

impl ViewRect {
    pub(super) const fn full((width, height): Size) -> Self {
        Self {
            x: 0,
            y: 0,
            width,
            height,
        }
    }

    /// Keep the extent first, then move its origin inside the target.
    /// Subtract before comparing so large origins cannot wrap an addition.
    pub(super) fn clamped(self, (width, height): Size) -> Self {
        let target = (width, height);
        let width = self.width.min(target.0);
        let height = self.height.min(target.1);
        Self {
            x: self.x.min(target.0 - width),
            y: self.y.min(target.1 - height),
            width,
            height,
        }
    }

    pub(super) const fn empty(self) -> bool {
        self.width == 0 || self.height == 0
    }
}

/// At the original handler boundary, query and invalid input share one reply.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Request {
    Report,
    Reset,
    Set(ViewRect),
}

pub(super) fn request(words: &str) -> Request {
    let words = words.split('\0').next().unwrap_or_default();
    if words.contains("reset") {
        return Request::Reset;
    }
    let mut rest = words;
    let mut values = [0; 4];
    for value in &mut values {
        let (word, after) = argument(rest);
        rest = after;
        let Some(parsed) = decimal(word) else {
            return Request::Report;
        };
        *value = parsed;
    }
    let [x, y, width, height] = values;
    Request::Set(ViewRect {
        x,
        y,
        width,
        height,
    })
}

/// The established ASCII decimal path: optional sign and wrapping 32-bit atoi.
/// A sign alone converts to zero; negative results fail the handler's range test.
fn decimal(word: &str) -> Option<u32> {
    let first = *word.as_bytes().first()?;
    let digits = if matches!(first, b'+' | b'-') {
        &word.as_bytes()[1..]
    } else {
        word.as_bytes()
    };
    let mut bits = 0_u32;
    for digit in digits {
        if !digit.is_ascii_digit() {
            return None;
        }
        bits = bits.wrapping_mul(10).wrapping_add(u32::from(digit - b'0'));
    }
    if first == b'-' {
        bits = bits.wrapping_neg();
    }
    u32::try_from(i32::from_le_bytes(bits.to_le_bytes())).ok()
}

/// Four bounded, optionally quoted fields. Unconsumed tail is not a fifth check.
fn argument(words: &str) -> (&str, &str) {
    let words = words.trim_start_matches(|ch: char| ch.is_ascii_whitespace());
    let quote = words.chars().next().filter(|ch| matches!(ch, '\'' | '"'));
    let start = usize::from(quote.is_some());
    let mut end = start;
    let mut consumed = start;
    for ch in words[start..].chars() {
        if Some(ch) == quote {
            consumed = end + ch.len_utf8();
            break;
        }
        if ch == '\u{12}' || (quote.is_none() && ch.is_ascii_whitespace()) {
            consumed = end;
            break;
        }
        // The original 64-byte field copier leaves two bytes unused here.
        if end - start + ch.len_utf8() >= 63 {
            break;
        }
        end += ch.len_utf8();
        consumed = end;
    }
    (
        &words[start..end],
        words[consumed..].trim_start_matches(|ch: char| ch.is_ascii_whitespace()),
    )
}

/// Only our own codec, independent of installed EQ configuration files.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub(super) struct Presets(BTreeMap<Size, ViewRect>);

impl Presets {
    pub(super) fn at(&self, size: Size) -> ViewRect {
        self.0
            .get(&size)
            .copied()
            .unwrap_or_else(|| ViewRect::full(size))
            .clamped(size)
    }

    pub(super) fn set(&mut self, size: Size, rect: ViewRect) {
        self.0.insert(size, rect.clamped(size));
    }

    pub(super) fn read(text: &str) -> Self {
        let mut saved = Self::default();
        for line in text.lines() {
            let Some((size, place)) = line.split_once('=') else {
                continue;
            };
            let Some((width, height)) = size.trim().split_once('x') else {
                continue;
            };
            let (Ok(width), Ok(height)) = (width.parse::<u32>(), height.parse::<u32>()) else {
                continue;
            };
            if width == 0 || height == 0 {
                continue;
            }
            let fields: Vec<_> = place.split_whitespace().map(str::parse::<u32>).collect();
            let [Ok(x), Ok(y), Ok(w), Ok(h)] = fields.as_slice() else {
                continue;
            };
            saved.set(
                (width, height),
                ViewRect {
                    x: *x,
                    y: *y,
                    width: *w,
                    height: *h,
                },
            );
        }
        saved
    }

    pub(super) fn text(&self) -> String {
        let mut text = String::from("# eq-client viewport v1\n");
        for ((width, height), rect) in &self.0 {
            writeln!(
                &mut text,
                "{width}x{height} = {} {} {} {}",
                rect.x, rect.y, rect.width, rect.height
            )
            .expect("writing to a String cannot fail");
        }
        text
    }
}

#[cfg(test)]
mod tests;
