use super::*;

fn english(_: u32, english: &str) -> String {
    english.to_owned()
}

fn typed(line: &str) -> Option<Asked> {
    Asked::typed(line, &english)
}

#[test]
fn each_word_is_read_whole_in_any_case_and_any_other_gives_the_format_line() {
    assert_eq!(typed("/mp3"), Some(Asked::Format));
    assert_eq!(typed("/MP3 PLAY"), Some(Asked::Play(None)));
    assert_eq!(typed("/mp3 play 3"), Some(Asked::Play(Some(3))));
    assert_eq!(typed("/mp3 pla"), Some(Asked::Format));
    assert_eq!(typed("/mp3 clear"), Some(Asked::Clear(None)));
    assert_eq!(typed("/mp3 clear 2"), Some(Asked::Clear(Some(2))));
    assert_eq!(typed("/mp3 ordered"), Some(Asked::Ordered));
    assert_eq!(typed("/mp3 order"), Some(Asked::Format));
    assert_eq!(
        typed("/mp3 add  My Music\\song one.mp3"),
        Some(Asked::Add("My Music\\song one.mp3".into()))
    );
    assert_eq!(typed("/mp3 add"), Some(Asked::Format));
    assert_eq!(typed("/mp3s"), None);
    assert!(is_typed("/Mp3 count"));
    assert!(!is_typed("/mp"));
}

#[test]
fn wildcards_match_as_a_windows_file_search_does() {
    assert!(matches("*.mp3", "Song.MP3"));
    assert!(matches("s?ng*", "sang one.wav"));
    assert!(!matches("*.mp3", "song.wav"));
    assert!(!matches("a?", "a"));
}

#[test]
fn the_list_plays_removes_shuffles_and_returns_to_its_order() {
    let mut list = Playlist::default();
    assert!(!list.play(None));
    let songs = ["a.mp3", "b.mp3", "c.mp3"].map(PathBuf::from);
    assert_eq!(list.add(songs), 3);
    assert!(list.play(Some(2)));
    assert_eq!(list.current(), Some(Path::new("b.mp3")));
    list.pause();
    assert_eq!(list.state(), State::Paused);
    list.pause();
    assert_eq!(list.state(), State::Playing);
    list.next();
    list.next();
    assert_eq!(list.current(), Some(Path::new("a.mp3")));
    // Reverse the order: the current song keeps playing.
    list.shuffle(&mut |below| below - 1);
    assert_eq!(list.current(), Some(Path::new("a.mp3")));
    list.ordered();
    assert_eq!(list.names(), ["a.mp3", "b.mp3", "c.mp3"]);
    assert!(list.remove(1));
    assert!(!list.remove(9));
    assert_eq!(list.names(), ["b.mp3", "c.mp3"]);
    assert_eq!(list.current(), Some(Path::new("b.mp3")));
    list.clear();
    assert_eq!(list.len(), 0);
    assert_eq!(list.state(), State::Stopped);
}

#[test]
fn an_added_path_finds_songs_by_wildcard_and_through_a_list_file() {
    let folder = std::env::temp_dir().join(format!("eq-mp3-{}", std::process::id()));
    let music = folder.join("music");
    std::fs::create_dir_all(&music).unwrap();
    for name in ["one.mp3", "two.MP3", "notes.txt"] {
        std::fs::write(music.join(name), b"x").unwrap();
    }
    std::fs::write(
        music.join("mine.m3u"),
        b"#EXTM3U\r\ntwo.MP3\r\nmissing.mp3\r\n",
    )
    .unwrap();
    let names = |found: Vec<PathBuf>| -> Vec<String> {
        found
            .iter()
            .map(|path| path.file_name().unwrap().to_string_lossy().into_owned())
            .collect()
    };
    assert_eq!(
        names(found(&folder, "music\\*.mp3")),
        ["one.mp3", "two.MP3"]
    );
    assert_eq!(names(found(&folder, "music/mine.m3u")), ["two.MP3"]);
    assert_eq!(found(&folder, "music\\nothing.mp3"), [] as [PathBuf; 0]);
    assert_eq!(found(&folder, "music\\notes.txt"), [] as [PathBuf; 0]);
    let _ = std::fs::remove_dir_all(&folder);
}

#[test]
fn the_windows_buttons_are_read_by_their_screen_ids_and_back_wraps() {
    assert_eq!(Control::of("PlayButton"), Some(Control::Play));
    assert_eq!(Control::of("RandomButton"), Some(Control::Random));
    assert_eq!(Control::of("SongSelector"), None);
    let mut list = Playlist::default();
    list.add(["a.mp3", "b.mp3"].map(PathBuf::from));
    list.play(None);
    list.back();
    assert_eq!(list.current(), Some(Path::new("b.mp3")));
    assert!(list.remove_current());
    assert_eq!(list.names(), ["a.mp3"]);
    assert!(!list.random());
    list.shuffle(&mut |_| 0);
    assert!(list.random());
    list.ordered();
    assert!(!list.random());
}
