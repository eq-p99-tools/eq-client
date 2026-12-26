//! Leaves out marks that no letter carries from the text on screen.
use bevy::prelude::*;
use unicode_segmentation::UnicodeSegmentation as _;

/// Cleans changed text just before Bevy measures it.
pub(crate) fn install(app: &mut App) {
    app.add_systems(
        PostUpdate,
        remove
            .in_set(bevy::ui::UiSystems::Content)
            .before(bevy::text::detect_text_needs_rerender),
    );
}

fn remove(
    mut texts: Query<&mut Text, Changed<Text>>,
    mut spans: Query<&mut TextSpan, Changed<TextSpan>>,
) {
    for mut text in &mut texts {
        if let Some(clean) = without_loose_marks(&text.0) {
            text.0 = clean;
        }
    }
    for mut span in &mut spans {
        if let Some(clean) = without_loose_marks(&span.0) {
            span.0 = clean;
        }
    }
}

/// The text without the marks that follow white space, a control character or
/// nothing, if it has any.
fn without_loose_marks(text: &str) -> Option<String> {
    if text.is_ascii() {
        return None;
    }
    let clean: String = text
        .graphemes(true)
        .map(|cluster| {
            let first = cluster.chars().next().unwrap_or_default();
            if first.is_whitespace() && cluster != "\r\n" {
                &cluster[..first.len_utf8()]
            } else if joins(first) {
                ""
            } else {
                cluster
            }
        })
        .collect();
    (clean != text).then_some(clean)
}

/// Whether this character belongs to the letter before it.
fn joins(character: char) -> bool {
    format!("a{character}").graphemes(true).count() == 1
}

#[cfg(test)]
mod tests {
    use super::without_loose_marks;

    #[test]
    fn text_without_loose_marks_stays_as_it_is() {
        for kept in [
            "",
            "Hail, Guard Tynkale\r\nand a\tfriend",
            "Çà et là, e\u{301}te\u{301}",
            "שָׁלוֹם עֲלֵיכֶם",
            "हिन्दी ไทยกำ",
            "👩\u{200d}👧 👍🏽 🇩🇪",
        ] {
            assert_eq!(without_loose_marks(kept), None, "{kept:?}");
        }
    }
}
