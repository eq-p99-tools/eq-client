//! The song named by Titanium's combat music node, from the user's installation.
use std::{
    fs::File,
    hash::{BuildHasher, RandomState},
    io::{self, Read},
    path::Path,
    sync::Arc,
};

use bevy::prelude::*;
use rustysynth::MidiFile;

use crate::{background::Background, sounds::mp3_seconds};

const THEMES: [&str; 2] = ["combattheme1.mp3", "combattheme2.mp3"];
const MAX_THEME_BYTES: u64 = 16 * 1024 * 1024;

pub(super) enum LoadedTheme {
    Mp3(AudioSource),
    Midi(Arc<MidiFile>),
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub(super) enum ThemeKind {
    Mp3,
    Midi,
}

#[derive(Default)]
pub(super) enum CombatTheme {
    #[default]
    Unasked,
    /// The file being read, by name, and its job.
    Loading(Background<Option<LoadedTheme>>, &'static str),
    Mp3(Handle<AudioSource>, &'static str),
    Midi(Arc<MidiFile>, &'static str),
    Absent,
}

impl CombatTheme {
    pub(super) fn update(
        &mut self,
        directory: Option<&Path>,
        assets: Option<&mut Assets<AudioSource>>,
    ) {
        let (Some(directory), Some(assets)) = (directory, assets) else {
            return;
        };
        match self {
            Self::Unasked => {
                // Titanium chooses one of the two streams at audio setup
                // (0x44b805). Reuse the choice across all fights and zones.
                let first = usize::from(RandomState::new().hash_one(()) & 1 != 0);
                let directory = directory.to_owned();
                let mut job = Background::default();
                job.start(0, move || load(&directory, THEMES[first]));
                *self = Self::Loading(job, THEMES[first]);
            }
            Self::Loading(job, name) => {
                let name = *name;
                if let Some(theme) = job.poll(Some(0)) {
                    *self = match theme {
                        Some(LoadedTheme::Mp3(source)) => Self::Mp3(assets.add(source), name),
                        Some(LoadedTheme::Midi(midi)) => Self::Midi(midi, name),
                        None => Self::Absent,
                    };
                }
            }
            _ => {}
        }
    }

    pub(super) const fn kind(&self) -> Option<ThemeKind> {
        match self {
            Self::Mp3(..) => Some(ThemeKind::Mp3),
            Self::Midi(..) => Some(ThemeKind::Midi),
            _ => None,
        }
    }

    /// The file the theme was read from, once read.
    pub(super) const fn file(&self) -> Option<&'static str> {
        match self {
            Self::Mp3(_, name) | Self::Midi(_, name) => Some(*name),
            _ => None,
        }
    }

    pub(super) fn mp3(&self) -> Option<Handle<AudioSource>> {
        if let Self::Mp3(handle, _) = self {
            Some(handle.clone())
        } else {
            None
        }
    }

    pub(super) fn midi(&self) -> Option<Arc<MidiFile>> {
        if let Self::Midi(midi, _) = self {
            Some(Arc::clone(midi))
        } else {
            None
        }
    }
}

fn read(path: &Path) -> io::Result<Vec<u8>> {
    let mut bytes = Vec::new();
    File::open(path)?
        .take(MAX_THEME_BYTES + 1)
        .read_to_end(&mut bytes)?;
    if bytes.len() as u64 > MAX_THEME_BYTES {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            "combat music file is too large",
        ));
    }
    Ok(bytes)
}

fn load(directory: &Path, name: &str) -> Option<LoadedTheme> {
    if let Some(source) = load_mp3(&directory.join(name)) {
        return Some(LoadedTheme::Mp3(source));
    }

    // Node 2 falls back to gl.xmi sequence 0 (0x44b8c5).
    let midi = read(&directory.join("gl.xmi"))
        .ok()
        .and_then(|bytes| eq_client_assets::xmi::to_midi(&bytes).ok())
        .and_then(|files| MidiFile::new(&mut files.first()?.as_slice()).ok());
    if midi.is_none() {
        warn!(
            name,
            "Combat music is off: the theme and gl.xmi sequence are unavailable"
        );
    }
    midi.map(|midi| LoadedTheme::Midi(Arc::new(midi)))
}

pub(super) fn load_mp3(path: &Path) -> Option<AudioSource> {
    let source = AudioSource {
        bytes: read(path).ok()?.into(),
    };
    mp3_seconds(&source).is_ok().then_some(source)
}

#[cfg(test)]
mod tests {
    use super::*;
    use bevy::audio::Decodable;

    /// Uses the real decoder and a user-owned installation, without opening its
    /// game or sending input.
    #[test]
    #[ignore = "requires EQ_TITANIUM_AUDIO_DIR with both installed combat tracks"]
    fn installed_combat_themes_decode_to_non_silent_audio() {
        let directory =
            std::path::PathBuf::from(std::env::var_os("EQ_TITANIUM_AUDIO_DIR").unwrap());
        for name in THEMES {
            let Some(LoadedTheme::Mp3(source)) = load(&directory, name) else {
                panic!("failed to load {name} as MP3");
            };
            assert!(
                source
                    .decoder()
                    .take(441_000)
                    .any(|sample| sample.abs() > 0.01),
                "{name}"
            );
        }
        assert!(matches!(
            load(&directory, "missing.mp3"),
            Some(LoadedTheme::Midi(_))
        ));
    }
}
