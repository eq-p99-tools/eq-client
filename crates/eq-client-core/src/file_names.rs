//! Paths and file names shared by the client front ends.
use std::{ffi::OsString, path::PathBuf};

/// The per-user settings directory shared by both clients, including the
/// navigation cache. Returns no path when the platform supplies no base.
#[must_use]
pub fn default_settings_directory() -> Option<PathBuf> {
    settings_directory(|name| std::env::var_os(name))
}

fn settings_directory(read: impl Fn(&str) -> Option<OsString>) -> Option<PathBuf> {
    let variable = |name| {
        read(name)
            .filter(|value| !value.is_empty())
            .map(PathBuf::from)
    };
    let base = if cfg!(windows) {
        variable("APPDATA")
    } else if cfg!(target_os = "macos") {
        variable("HOME").map(|home| home.join("Library").join("Application Support"))
    } else {
        variable("XDG_CONFIG_HOME").or_else(|| variable("HOME").map(|home| home.join(".config")))
    };
    base.map(|base| base.join("eq-client"))
}

/// A default file name as one bare file name: each character Windows
/// refuses in a name (path separators, a drive's colon, `*?"<>|` and
/// control characters) becomes `_`, and a name that is only dots or blank
/// becomes `_`. This client's own guard: a guild, character or world name
/// from the server can't place a file outside the folder it is written in.
#[must_use]
pub fn bare_name(name: &str) -> String {
    let bare: String = name
        .chars()
        .map(|c| {
            if c.is_control() || matches!(c, '\\' | '/' | ':' | '*' | '?' | '"' | '<' | '>' | '|') {
                '_'
            } else {
                c
            }
        })
        .collect();
    if bare
        .trim_matches(|c: char| c == '.' || c.is_whitespace())
        .is_empty()
    {
        "_".to_owned()
    } else {
        bare
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn both_clients_use_the_platform_settings_root_and_ignore_empty_values() {
        let root = if cfg!(windows) {
            PathBuf::from("APPDATA")
        } else if cfg!(target_os = "macos") {
            PathBuf::from("HOME")
                .join("Library")
                .join("Application Support")
        } else {
            PathBuf::from("XDG_CONFIG_HOME")
        };
        assert_eq!(
            settings_directory(|name| Some(name.into())),
            Some(root.join("eq-client"))
        );
        assert_eq!(settings_directory(|_| Some(OsString::new())), None);
        assert_eq!(settings_directory(|_| None), None);
        #[cfg(not(any(windows, target_os = "macos")))]
        assert_eq!(
            settings_directory(|name| Some(if name == "HOME" { "user" } else { "" }.into())),
            Some(PathBuf::from("user").join(".config").join("eq-client"))
        );
    }

    #[test]
    fn a_name_from_the_server_is_one_file_name() {
        for hostile in [
            "..\\..\\Windows\\evil-20261209-010203.txt",
            "../../etc/evil.txt",
            "C:\\evil.txt",
            "a*b?c\"d<e>f|g\u{1}.txt",
        ] {
            let name = bare_name(hostile);
            assert!(
                !name.contains(['\\', '/', ':', '*', '?', '"', '<', '>', '|', '\u{1}']),
                "{name}"
            );
        }
        for dots in ["", ".", "..", "...", " . "] {
            assert_eq!(bare_name(dots), "_", "{dots:?}");
        }
        assert_eq!(bare_name("Guild of Note-x.txt"), "Guild of Note-x.txt");
    }
}
