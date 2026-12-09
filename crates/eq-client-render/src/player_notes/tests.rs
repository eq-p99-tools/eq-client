use super::*;

#[test]
fn note_alone_opens_and_with_words_adds() {
    assert_eq!(Asked::typed("/note"), Some(Asked::Open));
    assert_eq!(Asked::typed("/NOTE   "), Some(Asked::Open));
    assert_eq!(
        Asked::typed("/note  buy  bone chips "),
        Some(Asked::Add("buy  bone chips".into()))
    );
    assert_eq!(Asked::typed("/notes"), None);
    assert_eq!(Asked::typed("/nothing"), None);
    assert_eq!(Asked::typed("note"), None);
}

#[test]
fn a_note_is_a_stamped_line_and_one_that_would_reach_the_cap_is_refused() {
    let mut notes = Notes::default();
    assert!(notes.add("camp at the gate", "Wed Dec  9 06:40:00 2026"));
    assert_eq!(notes.text(), "[Wed Dec  9 06:40:00 2026]camp at the gate\n");
    notes.text = "x".repeat(LONGEST - 10);
    // "[t]words\n" is 9 characters: 9,999 in all fits.
    assert!(notes.add("words", "t"));
    assert_eq!(notes.text().chars().count(), LONGEST - 1);
    assert!(!notes.add("", ""));
    assert_eq!(notes.text().chars().count(), LONGEST - 1);
}

#[test]
fn a_file_reads_with_text_mode_line_ends_up_to_the_cap() {
    assert_eq!(Notes::read("one\r\ntwo\r\n"), "one\ntwo\n");
    assert_eq!(Notes::read(&"y".repeat(LONGEST + 5)).len(), LONGEST);
}

#[test]
fn only_the_windows_input_box_is_the_notes_box() {
    assert!(is_box(WindowId::PlayerNotes, Some("PlayerNotesInput")));
    assert!(!is_box(WindowId::Note, Some("PlayerNotesInput")));
    assert!(!is_box(WindowId::PlayerNotes, None));
}

#[test]
fn notes_dropped_with_edits_save_them() {
    let directory = std::env::temp_dir().join(format!("eq-notes-{}", std::process::id()));
    std::fs::create_dir_all(&directory).unwrap();
    {
        let mut notes = Notes::default();
        notes.store.open(Some(&directory));
        notes.store.loaded_text(String::new());
        notes.text = "one\ntwo\n".into();
        notes.edited = Some(std::time::Instant::now());
    }
    assert_eq!(
        std::fs::read_to_string(directory.join(FILE)).unwrap(),
        "one\r\ntwo\r\n"
    );
    let _ = std::fs::remove_dir_all(&directory);
}

#[test]
fn an_edit_settles_after_three_seconds_and_a_save_clears_it() {
    let directory = std::env::temp_dir().join(format!("eq-notes-settle-{}", std::process::id()));
    std::fs::create_dir_all(&directory).unwrap();
    let mut notes = Notes::default();
    notes.store.open(Some(&directory));
    notes.store.loaded_text(String::new());
    let edited = std::time::Instant::now();
    assert!(!notes.settled(edited + SETTLE));
    notes.text = "one\n".into();
    notes.edited = Some(edited);
    assert!(!notes.settled(edited + SETTLE - std::time::Duration::from_millis(1)));
    assert!(notes.settled(edited + SETTLE));
    notes.save(edited + SETTLE);
    assert!(!notes.settled(edited + SETTLE * 2));
    assert_eq!(
        std::fs::read_to_string(directory.join(FILE)).unwrap(),
        "one\r\n"
    );
    drop(notes);
    let _ = std::fs::remove_dir_all(&directory);
}
