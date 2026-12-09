//! The Titanium program's music player playlist and its `/mp3` command
//! (audit G25, eq-0c4; static read 12-09, handler 0x471b27).
//!
//! - `/mp3` alone, or with a word it does not know, prints the format line
//!   (eqstr 7531).
//! - Each word is matched whole, in any case, against the installation's
//!   own words: count, play, pause, stop, list, clear, add, shuffle and
//!   ordered (eqstr 7532-7538, 7547, 7548).
//! - `add <path>`: the rest of the line is the path, spaces kept, relative
//!   to the game folder, with `*` and `?` in its file name as Windows' file
//!   search reads them. An `.m3u` adds the songs it lists. It says eqstr
//!   7540 with the count, or 7541 when nothing matched.
//! - `play [#]` starts the list, or song #, and says 7543. `pause` pauses
//!   or resumes (7544), `stop` stops (7542), `count` and `list` say 7539.
//! - `clear #` removes song # (7545), and `clear` empties the list (7546).
//! - `shuffle` and `ordered` reorder it (7550, 7549).
//!
//! The list plays `.mp3` and `.wav` files through this client's audio.
//! While it plays, the zone's music regions are held silent, as the
//! program's Play stops the other music stream (0x4c705f); combat music is
//! its own setting. Not built yet:
//! - the Music Player window and its key, Alt+K;
//! - `.xmi` songs, which this client's music player skips;
//! - the per-character `LastM3U`, `Playing` and `Random` keys, and saving
//!   a list as `.m3u`.
//!
//! The program's `list` lines after 7539 and what it does at the list's
//! end are unread: here each song is listed as `N: name`, and the list
//! starts over \[I\].
use crate::windows::{Shown, Stack, WindowId};
use bevy::{
    audio::{AudioSink, AudioSinkPlayback, PlaybackMode, Volume},
    prelude::*,
};
use std::path::{Path, PathBuf};

const FORMAT: u32 = 7531;
const FORMAT_WORDS: &str = "FORMAT: /mp3 { add <filename.mp3 or .m3u> | play [#] | pause | count | list | clear [#] | shuffle | order";
const COUNT: u32 = 7539;
const COUNT_WORDS: &str = "Current MP3 Play List (count=%1)";
const ADDED: u32 = 7540;
const ADDED_WORDS: &str = "%1 song(s) have been added to the play-list";
const NOT_FOUND: u32 = 7541;
const NOT_FOUND_WORDS: &str = "Could not find file %1 to add to the play-list.";
const STOPPED: u32 = 7542;
const STOPPED_WORDS: &str = "Play-list has been stopped";
const STARTING: u32 = 7543;
const STARTING_WORDS: &str = "Starting play-list";
const PAUSED: u32 = 7544;
const PAUSED_WORDS: &str = "Play-list has been paused/restarted";
const DELETED: u32 = 7545;
const DELETED_WORDS: &str = "Specified song has been deleted from play-list";
const CLEARED: u32 = 7546;
const CLEARED_WORDS: &str = "All songs have been removed from the play-list";
const ORDERED: u32 = 7549;
const ORDERED_WORDS: &str = "Play-list has been sorted back to its original order.";
const SHUFFLED: u32 = 7550;
const SHUFFLED_WORDS: &str = "Play-list has been randomly shuffled";

/// The sub-words, by their string ids, with English for an installation
/// without them.
const WORDS: [(u32, &str); 9] = [
    (7532, "count"),
    (7533, "play"),
    (7534, "pause"),
    (7535, "stop"),
    (7536, "list"),
    (7537, "clear"),
    (7538, "add"),
    (7547, "shuffle"),
    (7548, "ordered"),
];

/// The most songs a list keeps: this client's own bound.
const LONGEST: usize = 4096;

/// What a typed `/mp3` asks.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum Asked {
    /// No word, or one it does not know: the format line.
    Format,
    Count,
    List,
    /// The list from its start, or song # (from 1).
    Play(Option<usize>),
    Pause,
    Stop,
    /// Song # (from 1), or every song.
    Clear(Option<usize>),
    /// The rest of the line.
    Add(String),
    Shuffle,
    Ordered,
}

/// Whether a typed line, spelled out, is `/mp3`.
pub(crate) fn is_typed(input: &str) -> bool {
    input
        .strip_prefix('/')
        .and_then(|rest| rest.split_whitespace().next())
        .is_some_and(|name| name.eq_ignore_ascii_case("mp3"))
}

impl Asked {
    /// The words after `/mp3` in a typed line, spelled out, if it is one;
    /// `word` gives the installation's word for a string id.
    pub(crate) fn typed(input: &str, word: &dyn Fn(u32, &str) -> String) -> Option<Self> {
        let rest = input.strip_prefix('/')?;
        let (name, rest) = rest
            .split_once(char::is_whitespace)
            .map_or((rest, ""), |(name, rest)| (name, rest.trim_start()));
        if !name.eq_ignore_ascii_case("mp3") {
            return None;
        }
        let (first, after) = rest
            .split_once(char::is_whitespace)
            .map_or((rest, ""), |(first, after)| (first, after.trim()));
        let Some(index) = WORDS
            .iter()
            .position(|&(id, english)| word(id, english).eq_ignore_ascii_case(first))
        else {
            return Some(Self::Format);
        };
        let number = || after.split_whitespace().next()?.parse::<usize>().ok();
        Some(match index {
            0 => Self::Count,
            1 => Self::Play(number()),
            2 => Self::Pause,
            3 => Self::Stop,
            4 => Self::List,
            5 => Self::Clear(number()),
            6 if !after.is_empty() => Self::Add(after.to_owned()),
            6 => Self::Format,
            7 => Self::Shuffle,
            _ => Self::Ordered,
        })
    }
}

/// Whether the list plays.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) enum State {
    #[default]
    Stopped,
    Playing,
    Paused,
}

/// The playlist: its songs in the order added, the order they play in, and
/// the one playing.
#[derive(Resource, Debug, Default)]
pub(crate) struct Playlist {
    songs: Vec<PathBuf>,
    /// Indices into `songs`, in playing order.
    order: Vec<usize>,
    /// The place in `order` of the current song.
    at: usize,
    state: State,
    /// Bumped whenever a different song should start.
    started: u64,
    /// Whether the order is shuffled: the window's Random box.
    random: bool,
}

impl Playlist {
    pub(crate) fn len(&self) -> usize {
        self.songs.len()
    }

    pub(crate) const fn state(&self) -> State {
        self.state
    }

    /// Whether the list plays in a shuffled order.
    pub(crate) const fn random(&self) -> bool {
        self.random
    }

    /// Moves to the previous song, the last from the first.
    pub(crate) fn back(&mut self) {
        if !self.order.is_empty() {
            self.at = (self.at + self.order.len() - 1) % self.order.len();
            self.started += 1;
        }
    }

    /// Removes the current song.
    pub(crate) fn remove_current(&mut self) -> bool {
        !self.order.is_empty() && self.remove(self.at + 1)
    }

    /// The current song, if the list has one.
    pub(crate) fn current(&self) -> Option<&Path> {
        self.order
            .get(self.at)
            .and_then(|&index| self.songs.get(index))
            .map(PathBuf::as_path)
    }

    /// The songs' file names in playing order.
    pub(crate) fn names(&self) -> Vec<String> {
        self.order
            .iter()
            .filter_map(|&index| self.songs.get(index))
            .map(|path| {
                path.file_name()
                    .map_or_else(String::new, |name| name.to_string_lossy().into_owned())
            })
            .collect()
    }

    /// Adds songs at the end, in playing order too; how many it took.
    pub(crate) fn add(&mut self, songs: impl IntoIterator<Item = PathBuf>) -> usize {
        let before = self.songs.len();
        for song in songs {
            if self.songs.len() >= LONGEST {
                break;
            }
            self.order.push(self.songs.len());
            self.songs.push(song);
        }
        self.songs.len() - before
    }

    /// Starts the list where it is, or at song `number` (from 1, in
    /// playing order); false when there is nothing to play.
    pub(crate) fn play(&mut self, number: Option<usize>) -> bool {
        if let Some(number) = number.filter(|n| (1..=self.order.len()).contains(n)) {
            self.at = number - 1;
        }
        if self.order.is_empty() {
            return false;
        }
        self.at = self.at.min(self.order.len() - 1);
        self.state = State::Playing;
        self.started += 1;
        true
    }

    /// Pauses a playing list, or resumes a paused one.
    pub(crate) fn pause(&mut self) {
        self.state = match self.state {
            State::Playing => State::Paused,
            State::Paused => State::Playing,
            State::Stopped => State::Stopped,
        };
    }

    pub(crate) fn stop(&mut self) {
        self.state = State::Stopped;
    }

    /// Moves to the next song, starting over after the last \[I\].
    pub(crate) fn next(&mut self) {
        if self.order.is_empty() {
            self.state = State::Stopped;
            return;
        }
        self.at = (self.at + 1) % self.order.len();
        self.started += 1;
    }

    /// Removes song `number` (from 1, in playing order); false for none.
    pub(crate) fn remove(&mut self, number: usize) -> bool {
        if !(1..=self.order.len()).contains(&number) {
            return false;
        }
        let place = number - 1;
        let song = self.order.remove(place);
        self.songs.remove(song);
        for index in &mut self.order {
            if *index > song {
                *index -= 1;
            }
        }
        if place == self.at {
            if self.order.is_empty() {
                self.state = State::Stopped;
            } else {
                self.at %= self.order.len();
                self.started += 1;
            }
        } else if place < self.at {
            self.at -= 1;
        }
        true
    }

    /// Stops and empties the list.
    pub(crate) fn clear(&mut self) {
        *self = Self {
            started: self.started + 1,
            ..Self::default()
        };
    }

    /// Plays the songs in a random order, `roll` choosing each.
    pub(crate) fn shuffle(&mut self, roll: &mut dyn FnMut(usize) -> usize) {
        self.random = true;
        let current = self.order.get(self.at).copied();
        for last in (1..self.order.len()).rev() {
            let other = roll(last + 1) % (last + 1);
            self.order.swap(last, other);
        }
        self.keep_place(current);
    }

    /// Plays the songs in the order added.
    pub(crate) fn ordered(&mut self) {
        self.random = false;
        let current = self.order.get(self.at).copied();
        self.order = (0..self.songs.len()).collect();
        self.keep_place(current);
    }

    fn keep_place(&mut self, current: Option<usize>) {
        if let Some(current) = current {
            self.at = self
                .order
                .iter()
                .position(|&index| index == current)
                .unwrap_or(0);
        }
    }
}

/// Whether the list holds the zone's music silent: while a song plays or
/// waits paused.
#[derive(Resource, Debug, Default, Clone, Copy, PartialEq, Eq)]
pub(crate) struct HoldsZoneMusic(pub(crate) bool);

/// Whether a file name matches a Windows file search pattern: `*` any
/// run, `?` any one character, letter case aside.
fn matches(pattern: &str, name: &str) -> bool {
    fn go(pattern: &[char], name: &[char]) -> bool {
        match pattern.split_first() {
            None => name.is_empty(),
            Some(('*', rest)) => (0..=name.len()).any(|skip| go(rest, &name[skip..])),
            Some(('?', rest)) => name.split_first().is_some_and(|(_, tail)| go(rest, tail)),
            Some((letter, rest)) => name.split_first().is_some_and(|(first, tail)| {
                first.to_lowercase().eq(letter.to_lowercase()) && go(rest, tail)
            }),
        }
    }
    let pattern: Vec<char> = pattern.chars().collect();
    let name: Vec<char> = name.chars().collect();
    go(&pattern, &name)
}

/// Whether a file is a song this player plays.
fn playable(path: &Path) -> bool {
    path.extension()
        .and_then(|extension| extension.to_str())
        .is_some_and(|extension| {
            extension.eq_ignore_ascii_case("mp3") || extension.eq_ignore_ascii_case("wav")
        })
}

fn is_m3u(path: &Path) -> bool {
    path.extension()
        .and_then(|extension| extension.to_str())
        .is_some_and(|extension| extension.eq_ignore_ascii_case("m3u"))
}

/// The files a typed path names, relative to `folder` where it is not
/// absolute, with any wildcards in its file name, in name order; a list
/// file adds the songs it names, relative to its own folder.
pub(crate) fn found(folder: &Path, typed: &str) -> Vec<PathBuf> {
    let typed = typed.trim().trim_matches('"');
    let path = folder.join(typed.replace('\\', std::path::MAIN_SEPARATOR_STR));
    let (Some(parent), Some(pattern)) = (path.parent(), path.file_name()) else {
        return Vec::new();
    };
    let pattern = pattern.to_string_lossy();
    let mut files: Vec<PathBuf> = if pattern.contains(['*', '?']) {
        std::fs::read_dir(parent)
            .into_iter()
            .flatten()
            .flatten()
            .map(|entry| entry.path())
            .filter(|file| {
                file.is_file()
                    && file
                        .file_name()
                        .is_some_and(|name| matches(&pattern, &name.to_string_lossy()))
            })
            .collect()
    } else if path.is_file() {
        vec![path.clone()]
    } else {
        Vec::new()
    };
    files.sort();
    files
        .into_iter()
        .flat_map(|file| {
            if is_m3u(&file) {
                listed(&file)
            } else {
                vec![file]
            }
        })
        .filter(|file| playable(file))
        .collect()
}

/// The songs a `.m3u` names: one a line, `#` lines skipped.
fn listed(file: &Path) -> Vec<PathBuf> {
    let Ok(bytes) = std::fs::read(file) else {
        return Vec::new();
    };
    let text: String = bytes.iter().copied().map(char::from).collect();
    let folder = file.parent().unwrap_or(Path::new(""));
    text.lines()
        .map(str::trim)
        .filter(|line| !line.is_empty() && !line.starts_with('#'))
        .map(|line| folder.join(line.replace('\\', std::path::MAIN_SEPARATOR_STR)))
        .filter(|song| song.is_file())
        .collect()
}

/// The voice playing the current song.
#[derive(Component)]
struct Voice {
    started: u64,
}

/// Shuffles the list with a seed from the clock.
fn shuffle(list: &mut Playlist) {
    let mut seed = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(1, |since| {
            u64::from(since.subsec_nanos()) ^ since.as_secs() | 1
        });
    list.shuffle(&mut |below| {
        seed ^= seed << 13;
        seed ^= seed >> 7;
        seed ^= seed << 17;
        usize::try_from(seed % below as u64).unwrap_or(0)
    });
}

const WINDOW: WindowId = WindowId::MusicPlayer;

/// A button of the skin's Music Player window, by its screen ID.
#[derive(Component, Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Control {
    Play,
    /// Pauses or resumes.
    Pause,
    Stop,
    /// The previous song.
    Back,
    /// The next song.
    Next,
    /// The Random box: shuffles, or returns to the order added, then plays.
    Random,
    /// Removes the current song.
    Delete,
    /// The program opens its file window; this client writes `/mp3 add `
    /// in the chat line instead, the file window not built.
    Add,
    /// Stops and empties the list.
    Clear,
    /// The program saves the list as `.m3u` through its file window: not
    /// built.
    Save,
}

impl Control {
    pub(crate) fn of(id: &str) -> Option<Self> {
        Some(match id {
            "PlayButton" => Self::Play,
            "PauseButton" => Self::Pause,
            "StopButton" => Self::Stop,
            "BackButton" => Self::Back,
            "NextButton" => Self::Next,
            "RandomButton" => Self::Random,
            "DeleteButton" => Self::Delete,
            "AddButton" => Self::Add,
            "ClearButton" => Self::Clear,
            "SaveButton" => Self::Save,
            _ => return None,
        })
    }
}

/// The window's buttons, which say nothing in the chat (only `/mp3` does).
#[allow(clippy::needless_pass_by_value)] // Bevy system parameters are value wrappers.
fn buttons(
    clicks: crate::clicks::Clicks<Control>,
    mut list: ResMut<Playlist>,
    mut chat: ResMut<crate::chat::ChatState>,
) {
    for control in clicks.iter() {
        match control {
            Control::Play => {
                list.play(None);
            }
            Control::Pause => list.pause(),
            Control::Stop => list.stop(),
            Control::Back => list.back(),
            Control::Next => list.next(),
            Control::Random => {
                if list.random() {
                    list.ordered();
                } else {
                    shuffle(&mut list);
                }
                list.play(None);
            }
            Control::Delete => {
                list.remove_current();
            }
            Control::Add => chat.prefill = Some("/mp3 add ".into()),
            Control::Clear => list.clear(),
            Control::Save => info!("Music Player Save: the file window is not built (audit G25)"),
        }
    }
}

/// Answers a typed `/mp3`.
#[allow(clippy::needless_pass_by_value)] // Bevy system parameters are value wrappers.
fn answers(
    mut chat: ResMut<crate::chat::ChatState>,
    mut list: ResMut<Playlist>,
    settings: Res<crate::ViewerSettings>,
    messages: Option<Res<crate::hud::messages::Messages>>,
    (mut shown, mut stack): (ResMut<Shown>, ResMut<Stack>),
) {
    let Some(line) = chat.mp3_asked.take() else {
        return;
    };
    let messages = messages.as_deref();
    let word = |id: u32, english: &str| {
        messages
            .and_then(|messages| messages.formatted(id, &[]))
            .unwrap_or_else(|| english.to_owned())
    };
    let Some(asked) = Asked::typed(&line, &word) else {
        return;
    };
    let said = |id: u32, arguments: &[String], words: &str| {
        let fallback = arguments
            .iter()
            .enumerate()
            .fold(words.to_owned(), |text, (index, argument)| {
                text.replace(&format!("%{}", index + 1), argument)
            });
        messages.map_or_else(
            || crate::chat::Said::own(fallback.clone()),
            |messages| messages.said_or(id, arguments, &fallback),
        )
    };
    let mut lines = Vec::new();
    match asked {
        Asked::Format => {
            lines.push(said(FORMAT, &[], FORMAT_WORDS));
            // `/mp3` alone shows the window too.
            if line.trim().eq_ignore_ascii_case("/mp3") {
                shown.open(WINDOW);
                stack.raise(WINDOW);
            }
        }
        Asked::Count => lines.push(said(COUNT, &[list.len().to_string()], COUNT_WORDS)),
        Asked::List => {
            lines.push(said(COUNT, &[list.len().to_string()], COUNT_WORDS));
            for (index, name) in list.names().into_iter().enumerate() {
                lines.push(crate::chat::Said::own(format!("{}: {name}", index + 1)));
            }
        }
        Asked::Play(number) => {
            if list.play(number) {
                lines.push(said(STARTING, &[], STARTING_WORDS));
            }
        }
        Asked::Pause => {
            list.pause();
            lines.push(said(PAUSED, &[], PAUSED_WORDS));
        }
        Asked::Stop => {
            list.stop();
            lines.push(said(STOPPED, &[], STOPPED_WORDS));
        }
        Asked::Clear(Some(number)) => {
            if list.remove(number) {
                lines.push(said(DELETED, &[], DELETED_WORDS));
            }
        }
        Asked::Clear(None) => {
            list.clear();
            lines.push(said(CLEARED, &[], CLEARED_WORDS));
        }
        Asked::Add(typed) => {
            let folder = settings.0.eq_directory.clone().unwrap_or_default();
            let added = list.add(found(&folder, &typed));
            lines.push(if added == 0 {
                said(NOT_FOUND, &[typed], NOT_FOUND_WORDS)
            } else {
                said(ADDED, &[added.to_string()], ADDED_WORDS)
            });
        }
        Asked::Shuffle => {
            let mut seed = std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .map_or(1, |since| {
                    u64::from(since.subsec_nanos()) ^ since.as_secs() | 1
                });
            list.shuffle(&mut |below| {
                seed ^= seed << 13;
                seed ^= seed >> 7;
                seed ^= seed << 17;
                usize::try_from(seed % below as u64).unwrap_or(0)
            });
            lines.push(said(SHUFFLED, &[], SHUFFLED_WORDS));
        }
        Asked::Ordered => {
            list.ordered();
            lines.push(said(ORDERED, &[], ORDERED_WORDS));
        }
    }
    for line in lines {
        chat.history.push(crate::chat::system_line(line));
    }
}

/// Plays the current song: starts its voice when a different song should
/// play, pauses and resumes it, and moves on when it ends. A file that
/// cannot be read or decoded is skipped.
#[allow(clippy::needless_pass_by_value)] // Bevy system parameters are value wrappers.
fn play(
    mut commands: Commands,
    mut list: ResMut<Playlist>,
    mut holds: ResMut<HoldsZoneMusic>,
    sources: Option<ResMut<Assets<AudioSource>>>,
    (options, settings): (
        Res<crate::options::OptionsState>,
        Res<crate::ViewerSettings>,
    ),
    mut voices: Query<(Entity, &Voice, Option<&mut AudioSink>)>,
    mut failed: Local<u32>,
) {
    let volume = if settings.0.no_sound {
        0.0
    } else {
        options.options.music_volume()
    };
    let mut live = None;
    for (entity, voice, sink) in &mut voices {
        if list.state() == State::Stopped || voice.started != list.started {
            commands.entity(entity).despawn();
            continue;
        }
        live = Some(entity);
        if let Some(mut sink) = sink {
            sink.set_volume(Volume::Linear(volume));
            match (list.state(), sink.is_paused()) {
                (State::Paused, false) => sink.pause(),
                (State::Playing, true) => sink.play(),
                _ => {}
            }
            if sink.empty() {
                commands.entity(entity).despawn();
                list.next();
                live = None;
            }
        }
    }
    holds.0 = list.state() != State::Stopped;
    if live.is_some() || list.state() != State::Playing {
        return;
    }
    let Some(path) = list.current().map(Path::to_path_buf) else {
        list.stop();
        return;
    };
    let Some(mut sources) = sources else {
        return;
    };
    if let Some(source) = crate::sounds::playable_file(&path) {
        *failed = 0;
        commands.spawn((
            Voice {
                started: list.started,
            },
            AudioPlayer(sources.add(source)),
            PlaybackSettings {
                mode: PlaybackMode::Once,
                volume: Volume::Linear(volume),
                ..PlaybackSettings::ONCE
            },
        ));
    } else {
        warn!("/mp3: {} cannot be played; skipped", path.display());
        *failed += 1;
        if *failed as usize >= list.len() {
            *failed = 0;
            list.stop();
        } else {
            list.next();
        }
    }
}

/// Registers the playlist.
pub(crate) fn install(app: &mut App) {
    app.init_resource::<Playlist>()
        .init_resource::<HoldsZoneMusic>()
        .add_systems(Update, (answers, play).chain().in_set(crate::Slot::Answers))
        .add_systems(Update, buttons.in_set(crate::Slot::Buttons));
}

#[cfg(test)]
mod tests;
