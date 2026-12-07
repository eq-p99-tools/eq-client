//! Character-owned Titanium socials from the character INI.
use std::{collections::HashMap, path::Path};

/// One named entry in the ten pages of twelve socials.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct CharacterSocial {
    /// Zero-based table index, also used by a native social hotbutton.
    pub slot: u8,
    /// Button caption as saved in the INI.
    pub name: String,
    /// Saved palette index; absent if the INI did not supply a color.
    pub color: Option<u8>,
    /// Native line positions, including unfilled lines.
    pub lines: [String; 5],
}

pub(super) fn read(directory: &Path, character: &str, world: &str) -> Vec<CharacterSocial> {
    if !super::plain_name(character) || !super::plain_name(world) {
        return Vec::new();
    }
    let Ok(bytes) = std::fs::read(directory.join(format!("{character}_{world}.ini"))) else {
        return Vec::new();
    };
    let text = std::str::from_utf8(&bytes).map_or_else(
        |_| {
            encoding_rs::WINDOWS_1252
                .decode_without_bom_handling(&bytes)
                .0
        },
        std::borrow::Cow::Borrowed,
    );
    let mut fields = HashMap::new();
    let mut in_socials = false;
    for line in text.lines().map(str::trim) {
        if let Some(section) = line.strip_prefix('[').and_then(|s| s.strip_suffix(']')) {
            in_socials = section.trim().eq_ignore_ascii_case("Socials");
        } else if in_socials && let Some((key, value)) = line.split_once('=') {
            fields
                .entry(key.trim().to_ascii_lowercase())
                .or_insert(value.trim());
        }
    }
    (0_u8..120)
        .filter_map(|slot| {
            let prefix = format!("page{}button{}", slot / 12 + 1, slot % 12 + 1);
            let name = *fields.get(&format!("{prefix}name"))?;
            if name.is_empty() || name.starts_with('*') {
                return None;
            }
            Some(CharacterSocial {
                slot,
                name: name.to_owned(),
                color: fields
                    .get(&format!("{prefix}color"))
                    .and_then(|s| s.parse::<i32>().ok())
                    .map(|index| index.to_le_bytes()[0]),
                lines: std::array::from_fn(|i| {
                    fields
                        .get(&format!("{prefix}line{}", i + 1))
                        .copied()
                        .filter(|line| !line.starts_with('*'))
                        .unwrap_or_default()
                        .to_owned()
                }),
            })
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::super::InstalledClient;

    #[test]
    fn native_socials_read_the_scoped_ansi_file_and_keep_five_line_positions() {
        let dir = std::env::temp_dir().join(format!("eq-social-input-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let ini = b"[Socials]\r\nPage1Button1Name=First\r\npage2button1name=Caf\xe9!\r\nPage2Button1Line1=/say ready\r\nPage2Button1Line4=/say \x93yes\x94\r\nPage2Button1Color=7\r\nPage10Button12Name=Last\r\nPage10Button12Color=-1\r\nPage11Button1Name=Outside\r\nPage1Button13Name=Outside\r\nPage1Button3Line1=/stop\r\nPage1Button4Name=*\r\n[Different]\r\nPage1Button2Name=Other\r\n";
        std::fs::write(dir.join("Tester_One.ini"), ini).unwrap();
        std::fs::write(dir.join("UI_Tester_Two.ini"), ini).unwrap();
        let settings = InstalledClient::Titanium.settings(&dir);
        let records = settings.character_socials("Tester", "One");
        assert_eq!(
            records.iter().map(|s| s.slot).collect::<Vec<_>>(),
            [0, 12, 119]
        );
        assert_eq!(records[1].name, "Caf\u{e9}!");
        assert_eq!(records[1].color, Some(7));
        assert_eq!(records[2].color, Some(255));
        assert_eq!(
            records[1].lines,
            ["/say ready", "", "", "/say \u{201c}yes\u{201d}", ""]
        );
        for (name, world) in [("Tester", "Two"), ("Other", "One"), ("../Tester", "One")] {
            assert_eq!(settings.character_socials(name, world), []);
        }
        assert_eq!(std::fs::read(dir.join("Tester_One.ini")).unwrap(), ini);
        std::fs::remove_dir_all(&dir).unwrap();
    }
}
