//! Installed MP3 targets for the negative music IDs in Titanium EFF regions.

use std::{collections::HashMap, fs::File, io::Read, path::Path};

use bevy::audio::AudioSource;
use eq_client_assets::zone_sounds::Emitter;

use super::combat::load_mp3;

const MAX_INDEX_BYTES: u64 = 8 * 1024;
const MAX_NAMES: usize = 100;

pub(super) fn read(directory: &Path, emitters: &[Emitter]) -> HashMap<i32, AudioSource> {
    let Some(index) = index(directory) else {
        return HashMap::new();
    };
    let mut sources = HashMap::new();
    for emitter in emitters {
        for (side, id) in emitter.ids.into_iter().enumerate() {
            if !emitter.kind_of(side).is_music() || id >= 0 || sources.contains_key(&id) {
                continue;
            }
            let Some(name) = name(&index, id) else {
                continue;
            };
            if let Some(source) = load_mp3(&directory.join(name)) {
                sources.insert(id, source);
            }
        }
    }
    sources
}

fn index(directory: &Path) -> Option<String> {
    let mut text = String::new();
    File::open(directory.join("mp3index.txt"))
        .ok()?
        .take(MAX_INDEX_BYTES + 1)
        .read_to_string(&mut text)
        .ok()?;
    (text.len() as u64 <= MAX_INDEX_BYTES).then_some(text)
}

fn name(index: &str, id: i32) -> Option<&str> {
    // Native 0x44b502 decrements -id before indexing its array.
    let offset = usize::try_from(id.checked_neg()?.checked_sub(1)?).ok()?;
    if offset >= MAX_NAMES {
        return None;
    }
    let file = index.lines().nth(offset)?.trim();
    let (stem, extension) = file.rsplit_once('.')?;
    (!stem.is_empty()
        && stem
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || b"_-".contains(&byte))
        && extension.eq_ignore_ascii_case("mp3"))
    .then_some(file)
}

#[cfg(test)]
mod tests {
    use super::*;
    use bevy::audio::Decodable;
    use eq_client_assets::zone_sounds::ZoneSounds;

    #[test]
    fn zone_mp3_numbers_are_one_based_and_cannot_leave_the_installation() {
        let index = "first.mp3\r\n../secret.mp3\r\nlast.MP3\r\n";
        assert_eq!(name(index, -1), Some("first.mp3"));
        assert_eq!(name(index, -2), None);
        assert_eq!(name(index, -3), Some("last.MP3"));
        assert_eq!(name(index, -4), None);
        assert_eq!(name(index, i32::MIN), None);
        assert_eq!(name(index, 0), None);
    }

    #[test]
    #[ignore = "requires EQ_TITANIUM_AUDIO_DIR with installed MP3 music regions"]
    fn installed_eff_mp3_regions_decode_at_their_native_indices() {
        let directory =
            std::path::PathBuf::from(std::env::var_os("EQ_TITANIUM_AUDIO_DIR").unwrap());
        for (zone, expected) in [("bothunder", -1), ("codecay", -2), ("poknowledge", -14)] {
            let sounds = ZoneSounds::read(&directory, zone).unwrap();
            let sources = read(&directory, &sounds.emitters);
            let mut decoder = sources[&expected].decoder();
            assert!(
                decoder
                    .by_ref()
                    .take(300_000)
                    .any(|sample| sample.abs() > 0.01),
                "{zone}"
            );
        }
    }
}
