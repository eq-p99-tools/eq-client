//! The files this client keeps in the user's settings directory. As the
//! official client keeps its settings per character, each character on each
//! world has its own file; a shared one covers the screens before a
//! character enters and seeds characters that have none yet.
use bevy::prelude::*;
use std::{
    collections::BTreeMap,
    io::{self, Read as _},
    path::{Path, PathBuf},
    time::{Duration, Instant},
};

/// Named identity shared by character-specific settings stores.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct CharacterProfile {
    pub(crate) world: String,
    pub(crate) character: String,
}

/// The character playing and their world, by name: whose settings files are
/// read. It changes only when either does, so a reader of the official
/// client's settings for the character reads them again on that change
/// alone.
#[derive(Resource, Default, Debug, PartialEq, Eq)]
pub(crate) struct Profile(Option<CharacterProfile>);

impl Profile {
    /// The character's and the world's names, once a character plays.
    pub(crate) fn names(&self) -> Option<(&str, &str)> {
        self.0
            .as_ref()
            .map(|profile| (profile.character.as_str(), profile.world.as_str()))
    }

    /// The named identity used by this client's settings files.
    pub(crate) fn key(&self) -> Option<CharacterProfile> {
        self.key_ref().cloned()
    }

    /// Borrows the profile for followers that only copy on a switch.
    pub(crate) fn key_ref(&self) -> Option<&CharacterProfile> {
        self.0.as_ref()
    }
}

/// Keeps [`Profile`] on the character playing and their world, changing it
/// only when either changes.
#[allow(clippy::needless_pass_by_value)] // Bevy system parameters are value wrappers.
pub(crate) fn follow(online: Res<crate::online::OnlineState>, mut profile: ResMut<Profile>) {
    let current = names(online.world());
    if profile.names() != current {
        profile.0 = current.map(|(character, world)| CharacterProfile {
            world: world.to_owned(),
            character: character.to_owned(),
        });
    }
}

/// The character playing and their world, by name, as [`follow`] will keep
/// them.
fn names(world: &eq_client_core::world::ClientWorld) -> Option<(&str, &str)> {
    world
        .player()
        .map(|player| player.name.as_str())
        .zip(world.world_name())
}

/// The profile of the character playing, as [`follow`] will make it: for a
/// reader that runs before it in the frame an admission comes in.
pub(crate) fn playing(world: &eq_client_core::world::ClientWorld) -> Option<CharacterProfile> {
    names(world).map(|(character, world)| CharacterProfile {
        world: world.to_owned(),
        character: character.to_owned(),
    })
}

/// The shared file's name, or `<prefix>-<world>-<character>.txt` with
/// anything but letters, digits, `-` and `_` replaced.
pub(crate) fn name(prefix: &str, shared: &str, profile: Option<&CharacterProfile>) -> String {
    let clean = |text: &str| -> String {
        text.chars()
            .map(|c| {
                if c.is_ascii_alphanumeric() || matches!(c, '-' | '_') {
                    c
                } else {
                    '_'
                }
            })
            .collect()
    };
    profile.map_or_else(
        || shared.to_owned(),
        |profile| {
            format!(
                "{prefix}-{}-{}.txt",
                clean(&profile.world),
                clean(&profile.character)
            )
        },
    )
}

/// Collision-free profile names for files containing profile-scoped identities.
/// A dot separates this namespace from the older sanitizer's filenames.
pub(crate) fn exact_name(prefix: &str, profile: &CharacterProfile) -> String {
    use std::fmt::Write as _;

    fn append_hex(out: &mut String, text: &str) {
        for byte in text.bytes() {
            let _ = write!(out, "{byte:02x}");
        }
    }

    let mut name = format!("{prefix}.v2-");
    append_hex(&mut name, &profile.world);
    name.push('-');
    append_hex(&mut name, &profile.character);
    name.push_str(".txt");
    name
}

/// Retains dirty writes across profile switches and retries transient failures.
/// The observed text is only an input snapshot: pending entries remain dirty
/// until their atomic write succeeds.
#[derive(Default)]
pub(crate) struct Store {
    pub(crate) loaded: bool,
    pub(crate) directory: Option<PathBuf>,
    pub(crate) profile: Option<CharacterProfile>,
    observed: String,
    pending: BTreeMap<String, Pending>,
    existing_file_limit: Option<u64>,
}

struct Pending {
    text: String,
    /// When the next write may be tried.
    retry: Instant,
    /// The wait after the last failed write; None before one fails.
    delay: Option<Duration>,
}

/// The wait after a file's first failed write, doubling with each further
/// failure up to [`MAX_RETRY`].
const RETRY: Duration = Duration::from_secs(1);
const MAX_RETRY: Duration = Duration::from_secs(60);
/// How old a staging file must be before it counts as left by a crash rather
/// than one another running client is still writing.
const STALE_STAGING: Duration = Duration::from_secs(60);
/// How long a refused read waits before its one second try. Another running
/// client replaces a settings file in far less.
const READ_RETRY: Duration = Duration::from_millis(10);

impl Store {
    /// Takes the settings directory once, the first time the store loads,
    /// and removes the staging files a crash left there.
    pub(crate) fn open(&mut self, directory: Option<&PathBuf>) {
        self.directory = directory.cloned();
        self.loaded = true;
        if let Some(directory) = &self.directory {
            remove_stale_staging(directory, std::time::SystemTime::now());
        }
    }

    /// Refuse to replace an oversized destination on any write attempt.
    pub(crate) fn protect_existing_size(&mut self, max_bytes: usize) {
        self.existing_file_limit = Some(max_bytes as u64);
    }

    /// Reads unsaved state before disk, including after returning to a profile.
    pub(crate) fn read(&self, name: &str) -> Option<String> {
        self.read_result(name).ok().flatten()
    }

    /// Distinguishes a missing profile file from one that could not be read.
    pub(crate) fn read_result(&self, name: &str) -> io::Result<Option<String>> {
        self.read_with(name, |path| std::fs::read_to_string(path))
    }

    /// Treat an oversized disk file as unreadable so callers can protect it
    /// from replacement. In-memory pending edits still take precedence.
    pub(crate) fn read_bounded(&self, name: &str, max_bytes: usize) -> io::Result<Option<String>> {
        self.read_with(name, |path| {
            // Match the replacement check: a link is never followed, so a file
            // the store would refuse to replace is not loaded as editable.
            if !path.symlink_metadata()?.is_file() {
                return Err(io::Error::new(
                    io::ErrorKind::InvalidInput,
                    "Profile settings must be a regular file",
                ));
            }
            let mut text = String::new();
            std::fs::File::open(path)?
                .take((max_bytes as u64).saturating_add(1))
                .read_to_string(&mut text)?;
            if text.len() > max_bytes {
                return Err(io::Error::new(
                    io::ErrorKind::InvalidData,
                    "Profile settings exceed the size limit",
                ));
            }
            Ok(text)
        })
    }

    fn read_with(
        &self,
        name: &str,
        read: impl Fn(&Path) -> io::Result<String>,
    ) -> io::Result<Option<String>> {
        if let Some(pending) = self.pending.get(name) {
            return Ok(Some(pending.text.clone()));
        }
        let Some(directory) = &self.directory else {
            return Ok(None);
        };
        let path = directory.join(name);
        match again_if_refused(|| read(&path), READ_RETRY) {
            Ok(text) => Ok(Some(text)),
            Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(None),
            Err(error) => Err(error),
        }
    }

    /// Whether the latest changes still need to reach disk.
    pub(crate) fn pending(&self, name: &str) -> bool {
        self.pending.contains_key(name)
    }

    /// Records the loaded codec's canonical form without scheduling a write.
    pub(crate) fn loaded_text(&mut self, text: String) {
        self.observed = text;
    }

    /// Queues a changed serialization and attempts its first write immediately.
    pub(crate) fn save(&mut self, name: String, text: String, now: Instant) {
        if self.directory.is_none() || self.observed == text {
            return;
        }
        self.observed.clone_from(&text);
        // Editing a dirty file keeps its backoff instead of retrying every frame.
        let (retry, delay) = self
            .pending
            .get(&name)
            .map_or((now, None), |pending| (pending.retry, pending.delay));
        self.pending.insert(name, Pending { text, retry, delay });
        self.retry(now);
    }

    /// Retries each dirty file once its wait is over. The wait starts at a
    /// second and doubles with each failure, up to a minute; a run of
    /// failures warns once as it starts and says so once it ends.
    pub(crate) fn retry(&mut self, now: Instant) {
        let Some(directory) = &self.directory else {
            return;
        };
        self.pending.retain(|name, pending| {
            if now < pending.retry {
                return true;
            }
            let path = directory.join(name);
            match write(directory, &path, &pending.text, self.existing_file_limit) {
                Ok(()) => {
                    if pending.delay.is_some() {
                        info!("Saved settings to {} after failing", path.display());
                    }
                    false
                }
                Err(error) => {
                    let delay = match pending.delay {
                        None => {
                            warn!(
                                "Could not save settings to {}, retrying: {error}",
                                path.display()
                            );
                            RETRY
                        }
                        Some(delay) => (delay * 2).min(MAX_RETRY),
                    };
                    pending.delay = Some(delay);
                    pending.retry = now + delay;
                    true
                }
            }
        });
    }
}

/// Reads once more after `pause` when the first read is refused. Windows can
/// refuse to open a file at the moment another running client replaces it;
/// that refusal says nothing about the file, and a caller that took it for a
/// missing or unreadable one would load defaults and later save them over
/// the character's settings. Whatever the second read says stands.
fn again_if_refused<T>(read: impl Fn() -> io::Result<T>, pause: Duration) -> io::Result<T> {
    match read() {
        Err(error) if error.kind() == io::ErrorKind::PermissionDenied => {
            std::thread::sleep(pause);
            read()
        }
        result => result,
    }
}

/// Removes the staging files [`write`] names `<stem>.<digits>.<digits>.tmp`
/// that are older than [`STALE_STAGING`]: a crash between creating one and
/// renaming it leaves it behind. Younger ones may be another running
/// client's, so they stay; other files are never touched.
fn remove_stale_staging(directory: &Path, now: std::time::SystemTime) {
    let Ok(entries) = std::fs::read_dir(directory) else {
        return;
    };
    for entry in entries.flatten() {
        let name = entry.file_name();
        let Some(name) = name.to_str() else {
            continue;
        };
        if !is_staging(name) {
            continue;
        }
        let old = entry
            .metadata()
            .and_then(|metadata| metadata.modified())
            .ok()
            .and_then(|modified| now.duration_since(modified).ok())
            .is_some_and(|age| age > STALE_STAGING);
        if old && let Err(error) = std::fs::remove_file(entry.path()) {
            warn!("Could not remove {}: {error}", entry.path().display());
        }
    }
}

/// Whether `name` is a staging file's, `<stem>.<digits>.<digits>.tmp`.
fn is_staging(name: &str) -> bool {
    let mut parts = name.rsplitn(4, '.');
    let digits = |part: Option<&str>| {
        part.is_some_and(|part| !part.is_empty() && part.bytes().all(|b| b.is_ascii_digit()))
    };
    parts.next() == Some("tmp")
        && digits(parts.next())
        && digits(parts.next())
        && parts.next().is_some_and(|stem| !stem.is_empty())
}

/// Atomically replaces a file using an exclusively created staging file, so
/// simultaneous client instances never share a temporary file.
fn write(
    directory: &Path,
    path: &Path,
    text: &str,
    existing_file_limit: Option<u64>,
) -> io::Result<()> {
    use std::{
        fs::OpenOptions,
        io::Write,
        sync::atomic::{AtomicU64, Ordering},
    };
    static NEXT: AtomicU64 = AtomicU64::new(0);
    std::fs::create_dir_all(directory)?;
    let (partial, mut file) = loop {
        let number = NEXT.fetch_add(1, Ordering::Relaxed);
        let partial = path.with_extension(format!("{}.{}.tmp", std::process::id(), number));
        match OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(&partial)
        {
            Ok(file) => break (partial, file),
            Err(error) if error.kind() == std::io::ErrorKind::AlreadyExists => (),
            Err(error) => return Err(error),
        }
    };
    let result = (|| {
        file.write_all(text.as_bytes())?;
        file.sync_all()?;
        drop(file);
        if let Some(limit) = existing_file_limit {
            match path.symlink_metadata() {
                Ok(metadata) if !metadata.is_file() || metadata.len() > limit => {
                    return Err(io::Error::new(
                        io::ErrorKind::InvalidData,
                        "Existing profile settings exceed the size limit or are not a regular file",
                    ));
                }
                Err(error) if error.kind() != io::ErrorKind::NotFound => return Err(error),
                _ => (),
            }
        }
        std::fs::rename(&partial, path)
    })();
    if result.is_err() {
        let _ = std::fs::remove_file(partial);
    }
    result
}

#[cfg(test)]
mod tests {
    use super::*;

    fn folder() -> PathBuf {
        use std::sync::atomic::{AtomicU64, Ordering};
        static NEXT: AtomicU64 = AtomicU64::new(0);
        let path = std::env::temp_dir().join(format!(
            "eq-client-profile-{}-{}",
            std::process::id(),
            NEXT.fetch_add(1, Ordering::Relaxed)
        ));
        std::fs::create_dir_all(&path).unwrap();
        path
    }

    #[test]
    fn failed_writes_recover_without_edits_and_survive_profile_changes() {
        let root = folder();
        let directory = root.join("settings");
        std::fs::write(&directory, "blocks directory creation").unwrap();
        let mut store = Store {
            directory: Some(directory.clone()),
            ..Default::default()
        };
        let now = Instant::now();
        store.save("first.txt".into(), "first changes".into(), now);
        store.loaded_text("second defaults".into());
        store.save("second.txt".into(), "second changes".into(), now);
        assert_eq!(store.pending.len(), 2);
        assert_eq!(store.read("first.txt").as_deref(), Some("first changes"));
        std::fs::remove_file(&directory).unwrap();
        std::fs::create_dir_all(&directory).unwrap();
        store.retry(now + RETRY / 2);
        assert!(
            !directory.join("first.txt").exists(),
            "backoff must still apply"
        );
        store.retry(now + RETRY);
        assert!(store.pending.is_empty());
        assert_eq!(
            std::fs::read_to_string(directory.join("first.txt")).unwrap(),
            "first changes"
        );
        assert_eq!(
            std::fs::read_to_string(directory.join("second.txt")).unwrap(),
            "second changes"
        );
        std::fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn further_edits_replace_dirty_text_without_resetting_its_backoff() {
        let root = folder();
        let directory = root.join("settings");
        std::fs::write(&directory, "blocked").unwrap();
        let mut store = Store {
            directory: Some(directory.clone()),
            ..Default::default()
        };
        let now = Instant::now();
        store.save("options.txt".into(), "old".into(), now);
        store.save("options.txt".into(), "latest".into(), now + RETRY / 2);
        assert_eq!(store.pending["options.txt"].retry, now + RETRY);
        std::fs::remove_file(&directory).unwrap();
        store.retry(now + RETRY);
        assert_eq!(
            std::fs::read_to_string(directory.join("options.txt")).unwrap(),
            "latest"
        );
        std::fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn a_failing_file_waits_twice_as_long_each_time_up_to_a_minute() {
        let root = folder();
        let directory = root.join("settings");
        std::fs::write(&directory, "blocked").unwrap();
        let mut store = Store {
            directory: Some(directory.clone()),
            ..Default::default()
        };
        let start = Instant::now();
        store.save("options.txt".into(), "text".into(), start);
        let mut now = start;
        let mut waits = Vec::new();
        for _ in 0..8 {
            let retry = store.pending["options.txt"].retry;
            let wait = retry.duration_since(now);
            waits.push(wait);
            // Nothing is tried before the wait is over.
            store.retry(now + wait / 2);
            now = retry;
            assert_eq!(store.pending["options.txt"].retry, now);
            store.retry(now);
        }
        assert_eq!(waits, [1, 2, 4, 8, 16, 32, 60, 60].map(Duration::from_secs));
        std::fs::remove_file(&directory).unwrap();
        store.retry(store.pending["options.txt"].retry);
        assert!(store.pending.is_empty());
        assert_eq!(
            std::fs::read_to_string(directory.join("options.txt")).unwrap(),
            "text"
        );
        std::fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn opening_removes_only_old_staging_files() {
        let directory = folder();
        let old = std::time::SystemTime::now() - STALE_STAGING * 2;
        let planted = |name: &str, modified: std::time::SystemTime| {
            let path = directory.join(name);
            std::fs::write(&path, "x").unwrap();
            std::fs::File::options()
                .write(true)
                .open(&path)
                .unwrap()
                .set_modified(modified)
                .unwrap();
            path
        };
        let crashed = planted("options-W-C.4242.7.tmp", old);
        let running = planted("options-W-C.4243.0.tmp", std::time::SystemTime::now());
        let settings = planted("options-W-C.txt", old);
        let other = planted("notes.1.tmp", old);
        let mut store = Store::default();
        store.open(Some(&directory));
        assert!(store.loaded);
        assert!(!crashed.exists());
        assert!(running.exists());
        assert!(settings.exists());
        assert!(other.exists());
        std::fs::remove_dir_all(directory).unwrap();
    }

    #[test]
    fn staging_names_are_a_stem_two_numbers_and_tmp() {
        assert!(is_staging("options-W-C.4242.7.tmp"));
        // As write names them.
        let staged = Path::new("windows.txt").with_extension("12.3.tmp");
        assert!(is_staging(staged.to_str().unwrap()));
        for name in [
            "options.tmp",
            "a.1.tmp",
            ".1.2.tmp",
            "a.1.x.tmp",
            "a.1.2.txt",
            "a..2.tmp",
        ] {
            assert!(!is_staging(name), "{name}");
        }
    }

    #[test]
    fn concurrent_writers_publish_only_complete_files() {
        const SIZE: usize = 32_768;
        const NAME: &str = "options.txt";

        let directory = folder();
        let path = directory.join(NAME);
        write(&directory, &path, &"0".repeat(SIZE), None).unwrap();
        let complete = |text: &[u8]| {
            assert_eq!(text.len(), SIZE);
            assert!(text.iter().all(|byte| *byte == text[0]));
        };
        std::thread::scope(|scope| {
            let handles: Vec<_> = (0..4_u8)
                .map(|writer| {
                    let directory = &directory;
                    scope.spawn(move || {
                        let mut store = Store::default();
                        store.open(Some(directory));
                        let mut now = Instant::now();
                        for round in 0..8 {
                            let text = char::from(b'A' + writer * 8 + round)
                                .to_string()
                                .repeat(SIZE);
                            store.save(NAME.to_owned(), text, now);
                            // Advance the Store's clock through its normal backoff.
                            // While another thread owns the file, a failed attempt
                            // leaves this complete serialization dirty.
                            for _ in 0..128 {
                                if !store.pending(NAME) {
                                    break;
                                }
                                std::thread::yield_now();
                                now += MAX_RETRY;
                                store.retry(now);
                            }
                            assert!(
                                !store.pending(NAME),
                                "writer {writer} did not publish round {round}"
                            );
                        }
                    })
                })
                .collect();
            while handles.iter().any(|handle| !handle.is_finished()) {
                match std::fs::read(&path) {
                    Ok(text) => complete(&text),
                    // Windows can refuse to open a file at the moment a
                    // writer replaces it. A refusal shows no file at all, so
                    // the reader looks again; a file it does read is whole.
                    Err(error)
                        if cfg!(windows) && error.kind() == io::ErrorKind::PermissionDenied => {}
                    Err(error) => panic!("reading the published file: {error}"),
                }
                std::thread::yield_now();
            }
            for handle in handles {
                handle.join().unwrap();
            }
        });
        let final_text = std::fs::read(&path).unwrap();
        complete(&final_text);
        assert!(b"HPX`".contains(&final_text[0]));
        assert_eq!(std::fs::read_dir(&directory).unwrap().count(), 1);
        std::fs::remove_dir_all(directory).unwrap();
    }

    #[test]
    fn a_refused_read_is_tried_once_more_and_no_other_failure_is() {
        use std::cell::Cell;
        let refused = || io::Error::from(io::ErrorKind::PermissionDenied);

        let tries = Cell::new(0);
        let read = again_if_refused(
            || {
                tries.set(tries.get() + 1);
                if tries.get() == 1 {
                    Err(refused())
                } else {
                    Ok("whole")
                }
            },
            Duration::ZERO,
        );
        assert_eq!((read.unwrap(), tries.get()), ("whole", 2));

        let tries = Cell::new(0);
        let read: io::Result<()> = again_if_refused(
            || {
                tries.set(tries.get() + 1);
                Err(refused())
            },
            Duration::ZERO,
        );
        assert_eq!(
            (read.unwrap_err().kind(), tries.get()),
            (io::ErrorKind::PermissionDenied, 2)
        );

        let tries = Cell::new(0);
        let read: io::Result<()> = again_if_refused(
            || {
                tries.set(tries.get() + 1);
                Err(io::Error::from(io::ErrorKind::NotFound))
            },
            Duration::ZERO,
        );
        assert_eq!(
            (read.unwrap_err().kind(), tries.get()),
            (io::ErrorKind::NotFound, 1)
        );
    }

    #[test]
    fn a_settings_read_refused_once_still_loads_the_file() {
        use std::cell::Cell;
        let directory = folder();
        std::fs::write(directory.join("options.txt"), "kept").unwrap();
        let mut store = Store::default();
        store.open(Some(&directory));
        let tries = Cell::new(0);
        let read = store.read_with("options.txt", |path| {
            tries.set(tries.get() + 1);
            if tries.get() == 1 {
                return Err(io::Error::from(io::ErrorKind::PermissionDenied));
            }
            std::fs::read_to_string(path)
        });
        assert_eq!(read.unwrap().as_deref(), Some("kept"));
        assert_eq!(tries.get(), 2);
        std::fs::remove_dir_all(directory).unwrap();
    }

    #[cfg(windows)]
    #[test]
    fn windows_profile_retries_after_a_reader_releases_its_handle() {
        use std::os::windows::fs::OpenOptionsExt;

        const NAME: &str = "options.txt";
        const SHARE_READ: u32 = 0x01;
        const ACCESS_DENIED: i32 = 5;
        const SHARING_VIOLATION: i32 = 32;

        let directory = folder();
        let path = directory.join(NAME);
        write(&directory, &path, "original", Some(16)).unwrap();
        // Windows can refuse renames when an open handle omits delete sharing.
        let reader = std::fs::OpenOptions::new()
            .read(true)
            .share_mode(SHARE_READ)
            .open(&path)
            .unwrap();
        let first = write(&directory, &path, "replacement", Some(16)).unwrap_err();
        assert!(
            matches!(
                first.raw_os_error(),
                Some(ACCESS_DENIED | SHARING_VIOLATION)
            ),
            "{first}"
        );
        assert_eq!(std::fs::read_to_string(&path).unwrap(), "original");
        assert_eq!(std::fs::read_dir(&directory).unwrap().count(), 1);

        let mut store = Store {
            existing_file_limit: Some(16),
            ..Store::default()
        };
        store.open(Some(&directory));
        let now = Instant::now();
        store.save(NAME.to_owned(), "replacement".to_owned(), now);
        assert!(store.pending(NAME));
        assert_eq!(store.read(NAME).as_deref(), Some("replacement"));
        assert_eq!(std::fs::read_to_string(&path).unwrap(), "original");
        assert_eq!(std::fs::read_dir(&directory).unwrap().count(), 1);

        drop(reader);
        store.retry(now + RETRY / 2);
        assert!(store.pending(NAME));
        store.retry(now + RETRY);
        assert!(!store.pending(NAME));
        assert_eq!(std::fs::read_to_string(&path).unwrap(), "replacement");
        assert_eq!(std::fs::read_dir(&directory).unwrap().count(), 1);
        std::fs::remove_dir_all(directory).unwrap();
    }

    #[cfg(unix)]
    #[test]
    fn a_bounded_read_refuses_a_link_the_bounded_write_would_refuse() {
        let directory = folder();
        std::fs::write(directory.join("target.txt"), "kept").unwrap();
        std::os::unix::fs::symlink(directory.join("target.txt"), directory.join("linked.txt"))
            .unwrap();
        let mut store = Store {
            directory: Some(directory.clone()),
            ..Default::default()
        };
        store.protect_existing_size(64);
        let error = store.read_bounded("linked.txt", 64).unwrap_err();
        assert_eq!(error.kind(), io::ErrorKind::InvalidInput);
        assert_eq!(
            store.read_bounded("target.txt", 64).unwrap().as_deref(),
            Some("kept")
        );
        std::fs::remove_dir_all(directory).unwrap();
    }

    #[test]
    fn each_character_on_each_world_has_a_file_of_its_own() {
        assert_eq!(name("windows", "windows.txt", None), "windows.txt");
        let profile = CharacterProfile {
            world: "P1999Green".into(),
            character: "Example".into(),
        };
        assert_eq!(
            name("options", "options.txt", Some(&profile)),
            "options-P1999Green-Example.txt"
        );
        let odd = CharacterProfile {
            world: "a/b".into(),
            character: "..".into(),
        };
        assert_eq!(
            name("options", "options.txt", Some(&odd)),
            "options-a_b-__.txt"
        );
    }
}

#[cfg(test)]
mod profile_tests {
    use super::*;
    use crate::online::{OnlineState, testing};

    #[test]
    fn the_profile_changes_only_when_the_character_or_world_does() {
        let mut app = App::new();
        app.init_resource::<Profile>()
            .insert_resource(OnlineState::new(true))
            .add_systems(Update, follow);
        app.update();
        assert_eq!(app.world().resource::<Profile>().names(), None);
        // The world names itself, and a character enters it.
        {
            let mut online = app.world_mut().resource_mut::<OnlineState>();
            testing::news(
                &mut online,
                [eq_client_core::WorldEvent::WorldName {
                    short_name: "testworld".into(),
                }],
            );
            testing::admit(&mut online, 1, testing::player(7));
        }
        app.update();
        let entered = app
            .world()
            .resource::<Profile>()
            .names()
            .map(|(_, world)| world);
        assert_eq!(entered, Some("testworld"));
        // Another frame with the same character changes nothing.
        let tick = app.world().resource_ref::<Profile>().last_changed();
        app.update();
        assert_eq!(app.world().resource_ref::<Profile>().last_changed(), tick);
    }
}
