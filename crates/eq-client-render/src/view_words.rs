//! `/fontface`, `/viewport` and `/mcicontrol` (eqgame.exe 0x465d55,
//! 0x46c352, 0x46bf63, read 12-08 and 12-09), as far as this client goes
//! with them (Adam's card, 12-09): each says the program's lines where it
//! has them and changes nothing.
//!
//! - `/fontface` alone says 3378 in colour 0xf. With a name the program
//!   writes the font to `eqclient.ini` and applies it, saying nothing; this
//!   client never writes `eqclient.ini`, so a name does nothing here.
//! - `/viewport` alone says the 3D view's place, `x %d y %d w %d h %d`
//!   (the program's own words), then 15008, both in colour 0x111; here the
//!   view is always the whole window. Words that are not `reset` or four
//!   numbers say 15008. `reset` and four numbers shrink the program's 3D
//!   view and echo it; this client draws its windows through the 3D
//!   camera, so it does not shrink it and says nothing (a departure).
//! - `/mcicontrol` hands its words to Windows' MCI and shows the reply;
//!   this client sends nothing there and says nothing.

use crate::chat::{ChatState, Said, system_line};
use crate::reports::ReportLine;
use bevy::{prelude::*, window::PrimaryWindow};

/// `/viewport`'s colour.
const COLOUR: u32 = 0x111;
const FONT_USAGE: ReportLine = ReportLine::new(3378, 0xf, "usage: /fontface <fontname>");
const VIEW_USAGE: ReportLine = ReportLine::new(
    15008,
    COLOUR,
    "Usage: /viewport x y width height or /viewport reset",
);

/// Runs a spelled `/fontface`, `/mcicontrol` or `/viewport`; true when the
/// line was one. `/viewport` waits for [`answer`], which knows the window.
pub(crate) fn run(command: &str, chat: &mut ChatState) -> bool {
    let Some(rest) = command.strip_prefix('/') else {
        return false;
    };
    let (word, words) = rest.split_once(char::is_whitespace).unwrap_or((rest, ""));
    let words = words.trim();
    if word.eq_ignore_ascii_case("fontface") {
        if words.is_empty() {
            chat.report_lines.push(FONT_USAGE);
        }
    } else if word.eq_ignore_ascii_case("viewport") {
        chat.viewport_asked = Some(words.to_owned());
    } else if !word.eq_ignore_ascii_case("mcicontrol") {
        return false;
    }
    true
}

/// What `/viewport`'s words ask.
#[derive(Debug, PartialEq, Eq)]
enum Asked {
    /// Nothing: say where the view is.
    Where,
    /// `reset` or a place: a change this client does not make.
    Change,
    /// Anything else.
    Wrong,
}

fn asked(words: &str) -> Asked {
    let parts: Vec<&str> = words.split_whitespace().collect();
    match parts.as_slice() {
        [] => Asked::Where,
        [word] if word.eq_ignore_ascii_case("reset") => Asked::Change,
        [_, _, _, _] if parts.iter().all(|part| part.parse::<i32>().is_ok()) => Asked::Change,
        _ => Asked::Wrong,
    }
}

/// The lines `/viewport` says for `words`, with the view `width` by `height`.
fn lines(words: &str, width: u32, height: u32) -> (Option<Said>, Option<ReportLine>) {
    match asked(words) {
        Asked::Where => (
            Some(Said::official(format!("x 0 y 0 w {width} h {height}")).typed(COLOUR)),
            Some(VIEW_USAGE),
        ),
        Asked::Change => (None, None),
        Asked::Wrong => (None, Some(VIEW_USAGE)),
    }
}

/// Answers a typed `/viewport`.
#[allow(clippy::needless_pass_by_value)] // Bevy system parameters are value wrappers.
pub(crate) fn answer(mut chat: ResMut<ChatState>, windows: Query<&Window, With<PrimaryWindow>>) {
    let Some(words) = chat.viewport_asked.take() else {
        return;
    };
    let (width, height) = windows.single().map_or((0, 0), |window| {
        (window.physical_width(), window.physical_height())
    });
    let (place, usage) = lines(&words, width, height);
    if let Some(place) = place {
        chat.history.push(system_line(place));
    }
    if let Some(usage) = usage {
        chat.report_lines.push(usage);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn fontface_alone_says_its_usage_and_a_name_or_mcicontrol_nothing() {
        let mut chat = ChatState::default();
        assert!(run("/fontface", &mut chat));
        assert_eq!(chat.report_lines.len(), 1);
        assert!(run("/FontFace Arial", &mut chat));
        assert!(run("/mcicontrol play cdaudio", &mut chat));
        assert_eq!(chat.report_lines.len(), 1);
        assert!(!run("/fontfaces", &mut chat));
        assert!(chat.viewport_asked.is_none());
        assert!(run("/viewport 1 2 3 4", &mut chat));
        assert_eq!(chat.viewport_asked.as_deref(), Some("1 2 3 4"));
    }

    #[test]
    fn viewport_alone_says_the_whole_window_then_its_usage() {
        let (place, usage) = lines("", 1920, 1080);
        let place = place.unwrap();
        assert_eq!(place.words.text, "x 0 y 0 w 1920 h 1080");
        assert_eq!(place.message_type, Some(0x111));
        assert!(usage.is_some());
        for words in ["reset", "RESET", "0 0 800 600", "-5 0 800 600"] {
            assert_eq!(lines(words, 1920, 1080), (None, None), "{words}");
        }
        for words in ["big", "1 2 3", "1 2 3 x", "1 2 3 4 5"] {
            let (place, usage) = lines(words, 1920, 1080);
            assert!(place.is_none() && usage.is_some(), "{words}");
        }
    }
}
