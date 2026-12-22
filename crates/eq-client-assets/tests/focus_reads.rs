//! Keeps the client from caring whether its window is in front.
//!
//! Switching to another window changes nothing in the client: no dialog
//! closes, no script stops and no movement ends. Only the few places below may
//! read the window's focus. Any other read in production code fails this test,
//! and so does a changed count in a listed file. Input needs no such check: a
//! window behind others is sent no keys, and `keys::release_on_focus_loss` in
//! the renderer lets go of the held ones.

use std::{
    collections::BTreeMap,
    fs,
    path::{Path, PathBuf},
};

/// Files that may read the window's focus, how many times, and why. Look at
/// a new read before raising a number: feature code should not need one.
const ALLOWED: &[(&str, usize, &str)] = &[
    (
        "crates/eq-client-render/src/attention.rs",
        1,
        "flashes the taskbar on a tell only while the window is behind others",
    ),
    (
        "crates/eq-client-render/src/button_trace.rs",
        1,
        "a diagnostic trace, off by default, records it",
    ),
    (
        "crates/eq-client-render/src/inventory/cursor.rs",
        2,
        "draws the pointer and what it carries where it was last seen",
    ),
    (
        "crates/eq-client-render/src/keys.rs",
        2,
        "lets go of held keys and buttons, whose release is never told",
    ),
    (
        "crates/eq-client-render/src/script.rs",
        4,
        "scripts still know a mode that waits for the window; it is to go",
    ),
    (
        "crates/eq-client-render/src/script/input.rs",
        8,
        "tells the player's own input from a script's; the wait for the window is to go",
    ),
    (
        "crates/eq-client-render/src/script/pointer.rs",
        9,
        "draws the pointer where it was last seen",
    ),
    (
        "crates/eq-client-render/src/script_workbench/editor/input.rs",
        1,
        "tells the code editor's own library whether the editor has the keyboard",
    ),
    (
        "crates/eq-client-render/src/windows/latency.rs",
        1,
        "a diagnostic trace, off by default, times only the player's own input",
    ),
];

/// The crates that can see the window.
const SEARCHED: [&str; 4] = [
    "apps/eq-client/src",
    "crates/eq-client-render/src",
    "crates/eq-client-state/src",
    "crates/eq-client-world/src",
];

/// Whether a source file is test-only by where it sits or what it is called.
fn test_only(path: &str) -> bool {
    let name = path.rsplit('/').next().unwrap_or(path);
    name == "tests.rs"
        || name.ends_with("_tests.rs")
        || path.contains("/tests/")
        || path.contains("_tests/")
}

/// The lines of `source` outside its inline test modules.
fn production(source: &str) -> impl Iterator<Item = &str> {
    let mut before = "";
    let mut testing = false;
    source.lines().filter(move |line| {
        testing |=
            before == "#[cfg(test)]" && line.contains("mod ") && line.trim_end().ends_with('{');
        before = *line;
        let counts = !testing;
        testing &= *line != "}";
        counts
    })
}

/// How many times `source` reads the window's focus outside its inline test
/// modules, comments aside: the window's `focused` field, or a message that
/// says it changed.
fn reads(source: &str) -> usize {
    production(source)
        .map(|line| line.split("//").next().unwrap_or(line))
        .map(|line| {
            names(line, "WindowFocused")
                + names(line, "KeyboardFocusLost")
                + line
                    .match_indices(".focused")
                    .filter(|(at, name)| {
                        !line[at + name.len()..]
                            .starts_with(|next: char| next.is_alphanumeric() || "_(".contains(next))
                    })
                    .count()
        })
        .sum()
}

/// How many times `line` holds `name` as a whole word.
fn names(line: &str, name: &str) -> usize {
    let part = |letter: char| letter.is_alphanumeric() || letter == '_';
    line.match_indices(name)
        .filter(|(at, _)| {
            !line[..*at].ends_with(part) && !line[at + name.len()..].starts_with(part)
        })
        .count()
}

fn sources(directory: &Path, into: &mut Vec<PathBuf>) {
    for entry in fs::read_dir(directory).unwrap().flatten() {
        let path = entry.path();
        if path.is_dir() {
            sources(&path, into);
        } else if path.extension().is_some_and(|extension| extension == "rs") {
            into.push(path);
        }
    }
}

#[test]
fn the_scanner_counts_reads_of_the_window_and_nothing_else() {
    assert_eq!(reads("if window.focused { a() }"), 1);
    assert_eq!(reads(".filter(|w| w.focused)"), 1);
    assert_eq!(reads("window\n    .focused\n    .then(a)"), 1);
    assert_eq!(
        reads("focus: MessageReader<bevy::window::WindowFocused>, lost: KeyboardFocusLost"),
        2
    );
    assert_eq!(
        reads("memory.focused() memory.focused_id // window.focused"),
        0
    );
    assert_eq!(reads("MyWindowFocused WindowFocusedAt"), 0);
    assert_eq!(
        reads("#[cfg(test)]\npub(crate) mod tests {\n    w.focused = false;\n}\nw.focused;"),
        1
    );
    assert_eq!(reads("#[cfg(test)]\nmod tests;\nw.focused;"), 1);
}

#[test]
fn only_the_listed_places_read_the_window_focus() {
    let root = Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("../..")
        .canonicalize()
        .unwrap();
    let mut files = Vec::new();
    for directory in SEARCHED {
        sources(&root.join(directory), &mut files);
    }
    assert!(files.len() > 100, "only {} sources found", files.len());
    let found: BTreeMap<String, usize> = files
        .iter()
        .filter_map(|file| {
            let path = file
                .strip_prefix(&root)
                .unwrap()
                .to_string_lossy()
                .replace('\\', "/");
            if test_only(&path) {
                return None;
            }
            let source = fs::read_to_string(file).unwrap().replace("\r\n", "\n");
            let count = reads(&source);
            (count > 0).then_some((path, count))
        })
        .collect();
    let allowed: BTreeMap<String, usize> = ALLOWED
        .iter()
        .map(|(path, count, _)| ((*path).to_owned(), *count))
        .collect();
    let over: Vec<_> = found
        .iter()
        .filter(|(path, count)| allowed.get(*path) != Some(count))
        .collect();
    let gone: Vec<_> = allowed
        .keys()
        .filter(|path| !found.contains_key(*path))
        .collect();
    assert!(
        over.is_empty() && gone.is_empty(),
        "the client does not care whether its window is in front, so new code must not ask.\n\
         reads that differ from the list: {over:#?}\nlisted files with none left: {gone:#?}"
    );
}
