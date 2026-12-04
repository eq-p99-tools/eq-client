//! Fixed-file exchanges, performed off the frame thread after initial setup.
use std::{
    fs::{self, File, OpenOptions},
    io::{self, Read, Write},
    path::{Path, PathBuf},
    sync::{Arc, Mutex},
    time::Duration,
};

use super::protocol::MAX_REQUEST_BYTES;

/// The full producer checklist (64 KiB) plus its 64 bounded script marks.
pub const MAX_EXPORT_BYTES: usize = 72 * 1024;
/// The largest status file published.
pub const MAX_STATUS_BYTES: usize = 128 * 1024 + MAX_EXPORT_BYTES;
/// The file a harness's export request writes.
pub const RUNBOOK_EXPORT: &str = "runbook-export.json";
/// The file the checklist window's export button writes.
pub const RUNBOOK_UI_EXPORT: &str = "runbook-ui-export.json";

/// Who asked for a checklist export.
#[derive(Clone, Copy)]
pub enum RunbookExport {
    /// The harness, by this request.
    Harness(u64),
    /// The player, with the window's button.
    Window,
}

impl RunbookExport {
    /// The request that asked, when one did.
    #[must_use]
    pub const fn request_id(self) -> Option<u64> {
        match self {
            Self::Harness(id) => Some(id),
            Self::Window => None,
        }
    }

    /// The file the export is written to.
    #[must_use]
    pub const fn path(self) -> &'static str {
        match self {
            Self::Harness(_) => RUNBOOK_EXPORT,
            Self::Window => RUNBOOK_UI_EXPORT,
        }
    }
}

/// Serializes the last background exchange with final shutdown publication.
#[derive(Clone)]
pub struct Writer {
    root: PathBuf,
    closed: Arc<Mutex<bool>>,
}

impl Writer {
    /// A writer for the exchange folder `root`.
    #[must_use]
    pub fn new(root: &Path) -> Self {
        Self {
            root: root.to_owned(),
            closed: Arc::new(Mutex::new(false)),
        }
    }

    /// Publishes `status` and takes the waiting request, if one is.
    ///
    /// # Errors
    /// The writer is closed, or the status could not be published or the
    /// request read.
    pub fn exchange(&self, status: &[u8]) -> Result<Option<Vec<u8>>, String> {
        let closed = eq_client_core::locks::lock(&self.closed);
        if *closed {
            return Err("Control writer is closed".into());
        }
        exchange(&self.root, status)
    }

    /// Writes a checklist export to the target's file.
    ///
    /// # Errors
    /// The writer is closed or the file could not be written.
    pub fn export_runbook(&self, target: RunbookExport, bytes: &[u8]) -> Result<(), String> {
        let closed = eq_client_core::locks::lock(&self.closed);
        if *closed {
            return Err("Control writer is closed".into());
        }
        let path = target.path();
        publish_file(
            &self.root,
            path,
            &format!("{path}.tmp"),
            bytes,
            MAX_EXPORT_BYTES,
        )
        .map_err(|error| format!("Cannot export runbook: {error}"))
    }

    /// Called as the app is destroyed, after frame execution has stopped.
    ///
    /// # Errors
    /// The final status could not be published.
    pub fn close(&self, status: &[u8]) -> Result<(), String> {
        let mut closed = eq_client_core::locks::lock(&self.closed);
        *closed = true;
        publish(&self.root, status)
            .map_err(|error| format!("Cannot publish final control status: {error}"))
    }

    /// One off-frame attempt; app shutdown never joins a stuck file worker.
    /// `spawn` runs the write somewhere that is not the calling thread and
    /// is never joined.
    ///
    /// # Errors
    /// The write's own error, or that it did not finish within `limit`.
    pub fn finish(
        &self,
        status: Vec<u8>,
        limit: Duration,
        spawn: impl FnOnce(Box<dyn FnOnce() + Send>),
    ) -> Result<(), String> {
        let writer = self.clone();
        let (sender, receiver) = std::sync::mpsc::sync_channel(1);
        spawn(Box::new(move || {
            let _ = sender.send(writer.close(&status));
        }));
        receiver
            .recv_timeout(limit)
            .map_err(|_| "Final control status unavailable within shutdown deadline".to_owned())?
    }
}

/// Exclusive directory creation also prevents replay from a previous process.
///
/// # Errors
/// The folder exists already or cannot be made.
pub fn prepare(root: &Path) -> io::Result<()> {
    fs::create_dir(root)
}

fn ordinary(metadata: &fs::Metadata) -> bool {
    if !metadata.is_file() || metadata.file_type().is_symlink() {
        return false;
    }
    #[cfg(windows)]
    {
        use std::os::windows::fs::MetadataExt;
        if metadata.file_attributes() & 0x400 != 0 {
            return false;
        }
    }
    true
}

fn read(root: &Path) -> io::Result<Option<Vec<u8>>> {
    let path = root.join("request.json");
    match fs::symlink_metadata(&path) {
        Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(None),
        Err(error) => return Err(error),
        Ok(metadata) if ordinary(&metadata) => (),
        Ok(_) => {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                "Request must be an ordinary file",
            ));
        }
    }
    let mut bytes = Vec::new();
    File::open(path)?
        .take(MAX_REQUEST_BYTES as u64 + 1)
        .read_to_end(&mut bytes)?;
    if bytes.len() > MAX_REQUEST_BYTES {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            "Request exceeds the 256 KiB limit",
        ));
    }
    Ok(Some(bytes))
}

fn publish(root: &Path, status: &[u8]) -> io::Result<()> {
    publish_file(
        root,
        "status.json",
        "status.json.tmp",
        status,
        MAX_STATUS_BYTES,
    )
}

fn publish_file(
    root: &Path,
    name: &str,
    temporary_name: &str,
    bytes: &[u8],
    limit: usize,
) -> io::Result<()> {
    if bytes.len() > limit {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            "Control output exceeds its size limit",
        ));
    }
    let temporary = root.join(temporary_name);
    let mut file = OpenOptions::new()
        .write(true)
        .create_new(true)
        .open(&temporary)?;
    let result = (|| {
        file.write_all(bytes)?;
        file.sync_all()?;
        drop(file);
        fs::rename(&temporary, root.join(name))
    })();
    if result.is_err() {
        let _ = fs::remove_file(temporary);
    }
    result
}

/// Publishing failure prevents accepting another request through this exchange.
///
/// # Errors
/// The status could not be published or the request could not be read.
pub fn exchange(root: &Path, status: &[u8]) -> Result<Option<Vec<u8>>, String> {
    publish(root, status).map_err(|error| format!("Cannot publish control status: {error}"))?;
    read(root).map_err(|error| format!("Cannot read control request: {error}"))
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A folder of this test's own. The module's tests run side by side in
    /// one process and can read the clock in the same tick, so the count
    /// is what keeps their folders apart.
    fn directory() -> std::path::PathBuf {
        static NEXT: std::sync::atomic::AtomicU32 = std::sync::atomic::AtomicU32::new(0);
        std::env::temp_dir().join(format!(
            "eq-control-test-{}-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos(),
            NEXT.fetch_add(1, std::sync::atomic::Ordering::Relaxed)
        ))
    }

    #[test]
    fn ownership_is_exclusive_and_each_exchange_publishes_a_complete_snapshot() {
        let root = directory();
        prepare(&root).unwrap();
        assert_eq!(
            prepare(&root).unwrap_err().kind(),
            io::ErrorKind::AlreadyExists
        );
        assert_eq!(exchange(&root, b"{\"revision\":1}").unwrap(), None);
        fs::write(root.join("request.pending"), b"request").unwrap();
        fs::rename(root.join("request.pending"), root.join("request.json")).unwrap();
        assert_eq!(
            exchange(&root, b"{\"revision\":2}").unwrap(),
            Some(b"request".to_vec())
        );
        assert_eq!(
            fs::read(root.join("status.json")).unwrap(),
            b"{\"revision\":2}"
        );
        assert!(!root.join("status.json.tmp").exists());
        fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn oversized_or_non_file_inboxes_never_dispatch_and_preserve_status() {
        let root = directory();
        prepare(&root).unwrap();
        fs::write(root.join("request.json"), vec![b' '; MAX_REQUEST_BYTES + 1]).unwrap();
        assert!(exchange(&root, b"{}").unwrap_err().contains("256 KiB"));
        assert_eq!(fs::read(root.join("status.json")).unwrap(), b"{}");
        fs::remove_file(root.join("request.json")).unwrap();
        fs::create_dir(root.join("request.json")).unwrap();
        assert!(
            exchange(&root, b"{}")
                .unwrap_err()
                .contains("ordinary file")
        );
        fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn a_late_background_job_cannot_overwrite_the_closed_snapshot() {
        let root = directory();
        prepare(&root).unwrap();
        let writer = Writer::new(&root);
        let delayed = writer.clone();
        writer.close(b"{\"client_state\":\"closed\"}").unwrap();
        assert!(delayed.exchange(b"{\"client_state\":\"open\"}").is_err());
        assert_eq!(
            fs::read(root.join("status.json")).unwrap(),
            b"{\"client_state\":\"closed\"}"
        );
        fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn shutdown_has_a_deadline_instead_of_joining_a_blocked_exchange() {
        let root = directory();
        prepare(&root).unwrap();
        let writer = Writer::new(&root);
        let held = writer.closed.lock().unwrap();
        let began = std::time::Instant::now();
        assert!(
            writer
                .finish(
                    b"{\"client_state\":\"closed\"}".to_vec(),
                    Duration::from_millis(20),
                    |work| drop(std::thread::spawn(work)),
                )
                .is_err()
        );
        assert!(began.elapsed() < Duration::from_secs(2));
        drop(held);
        let deadline = std::time::Instant::now() + Duration::from_secs(5);
        while !root.join("status.json").exists() {
            assert!(std::time::Instant::now() < deadline);
            std::thread::yield_now();
        }
        assert!(writer.exchange(b"old").is_err());
        assert_eq!(
            fs::read(root.join("status.json")).unwrap(),
            b"{\"client_state\":\"closed\"}"
        );
        fs::remove_dir_all(root).unwrap();
    }
}
