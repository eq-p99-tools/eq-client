//! Bounded, uncompressed trajectory output. Open and join on a management
//! thread. The simulation only hands off owned frames with a nonblocking send.

use crate::{FrameError, TrajectoryFileHeader, TrajectoryFrame};
use std::{
    fs::{File, OpenOptions},
    io::{self, Write},
    path::{Path, PathBuf},
    sync::mpsc::{Receiver, SyncSender, TrySendError, sync_channel},
    thread::{self, JoinHandle},
};

const QUEUE_FRAMES: usize = 32;

/// A recording cannot continue after losing a decision interval.
#[derive(Debug, thiserror::Error)]
pub enum RecordingError {
    /// This writer produces an uncompressed stream.
    #[error("compressed recording is unsupported")]
    Compression,
    /// A whole prefix or record would exceed the file budget.
    #[error("trajectory byte limit reached")]
    Limit,
    /// The worker could not accept the next decision without waiting.
    #[error("trajectory queue full")]
    Full,
    /// The writer has already stopped accepting frames.
    #[error("trajectory writer closed")]
    Closed,
    /// The recording thread terminated unexpectedly.
    #[error("trajectory worker failed")]
    Worker,
    /// Invalid or oversized header or observation.
    #[error(transparent)]
    Frame(#[from] FrameError),
    /// File creation, worker startup, writing or synchronization failed.
    #[error(transparent)]
    Io(#[from] io::Error),
}

/// Final accounting after the worker exits.
#[derive(Debug, Default)]
#[must_use]
pub struct RecordingReport {
    /// Complete frames written before shutdown.
    pub frames: u64,
    /// Assist requests in complete frames, including additional manual presses.
    pub assists_requested: u64,
    /// Bytes in the header and complete frames.
    pub bytes: u64,
    /// Submitted frames without a confirmed complete write, including rejects.
    pub lost: u64,
    /// Why capture ended early, if known.
    pub error: Option<RecordingError>,
}

impl RecordingReport {
    fn publish(&self, path: &Path, time_limit_slots: &[u32], spoken: bool) -> io::Result<()> {
        // Do not copy paths or encoder diagnostics into a portable report.
        let error = self.error.as_ref().map(|error| match error {
            RecordingError::Compression => "compression",
            RecordingError::Limit => "limit",
            RecordingError::Full => "full",
            RecordingError::Closed => "closed",
            RecordingError::Worker => "worker",
            RecordingError::Frame(_) => "frame",
            RecordingError::Io(_) => "io",
        });
        let mut data = serde_json::json!({
            "observation_revision": crate::observe::OBSERVATION_REVISION,
            "target_tie_rule_version": crate::heuristic::TARGET_TIE_RULE_VERSION,
            "assists_requested": self.assists_requested,
            "group_lines_spoken": spoken,
            "frames": self.frames, "bytes": self.bytes, "lost": self.lost, "error": error
        });
        if !time_limit_slots.is_empty() {
            data["time_limit_slots"] = serde_json::json!(time_limit_slots);
        }
        let directory = path.parent().ok_or(io::ErrorKind::InvalidInput)?;
        let mut temp = tempfile::NamedTempFile::new_in(directory)?;
        serde_json::to_writer(&mut temp, &data)?;
        temp.as_file().sync_all()?;
        temp.into_temp_path()
            .persist_noclobber(path)
            .map_err(|failure| failure.error)
    }
}

/// One writer for a new recording. Call [`Self::finish`] off the simulation
/// thread to wait for the last writes and observe errors.
#[must_use]
pub struct TrajectoryWriter {
    report_path: PathBuf,
    queue: Option<SyncSender<TrajectoryFrame>>,
    worker: JoinHandle<RecordingReport>,
    submitted: u64,
    full: bool,
}

impl TrajectoryWriter {
    /// Create a fresh file and write its prefix before accepting any frames.
    /// The caller's byte limit includes the magic, header and length fields.
    ///
    /// # Errors
    /// Refuses compression, invalid headers, an insufficient budget and existing
    /// files, including an existing report. Reports file and thread creation failures.
    pub fn create(
        path: impl AsRef<Path>,
        header: TrajectoryFileHeader,
        max_bytes: u64,
    ) -> Result<Self, RecordingError> {
        if header.zstd_compressed {
            return Err(RecordingError::Compression);
        }
        let prefix = header.encode_prefix()?;
        let bytes = prefix.len() as u64;
        if bytes > max_bytes {
            return Err(RecordingError::Limit);
        }
        let path = std::path::absolute(path)?;
        let report_path = path.with_added_extension("report.json");
        // An orphan report could make an interrupted new run look complete.
        match report_path.symlink_metadata() {
            Ok(_) => return Err(io::Error::from(io::ErrorKind::AlreadyExists).into()),
            Err(e) if e.kind() == io::ErrorKind::NotFound => {}
            Err(e) => return Err(e.into()),
        }
        let mut options = OpenOptions::new();
        options.write(true).create_new(true);
        #[cfg(unix)]
        {
            use std::os::unix::fs::OpenOptionsExt;
            options.mode(0o600);
        }
        let mut file = options.open(path)?;
        file.write_all(&prefix)?;
        Self::spawn(report_path, move |queue| {
            write_records(file, &header, queue, bytes, max_bytes)
        })
    }

    fn spawn(
        report_path: PathBuf,
        run: impl FnOnce(Receiver<TrajectoryFrame>) -> RecordingReport + Send + 'static,
    ) -> Result<Self, RecordingError> {
        let (tx, rx) = sync_channel(QUEUE_FRAMES);
        let worker = thread::Builder::new()
            .name("trajectory".into())
            .spawn(move || run(rx))?;
        Ok(Self {
            report_path,
            queue: Some(tx),
            worker,
            submitted: 0,
            full: false,
        })
    }

    /// Queue a completed interval without encoding, writing or waiting.
    ///
    /// # Errors
    /// A full queue ends capture after its accepted prefix. Later submissions
    /// return [`RecordingError::Closed`]. Never retry an interval across a gap.
    pub fn submit(&mut self, frame: TrajectoryFrame) -> Result<(), RecordingError> {
        self.submitted += 1;
        let queue = self.queue.as_ref().ok_or(RecordingError::Closed)?;
        match queue.try_send(frame) {
            Ok(()) => Ok(()),
            Err(TrySendError::Full(_)) => {
                self.full = true;
                self.stop();
                Err(RecordingError::Full)
            }
            Err(TrySendError::Disconnected(_)) => {
                self.stop();
                Err(RecordingError::Closed)
            }
        }
    }

    /// Stop accepting frames without waiting for the queue to drain.
    pub fn stop(&mut self) {
        self.queue = None;
    }

    /// Drain accepted frames, synchronize the file and join the worker.
    /// Publish the final counts beside the recording as `.report.json`.
    /// A recording error takes precedence over a failure to publish the report.
    pub fn finish(self) -> RecordingReport {
        self.finish_with_time_limits(&[])
    }

    /// Finish a shared recording and identify the slots truncated by their
    /// run clock. This is sidecar metadata, independent of the v1 frames.
    pub fn finish_with_time_limits(self, slots: &[u32]) -> RecordingReport {
        self.finish_group(slots, false)
    }

    /// Report whether a managed group sent rule-driven lines, without saving chat.
    pub fn finish_group(mut self, slots: &[u32], spoken: bool) -> RecordingReport {
        self.stop();
        let mut report = self.worker.join().unwrap_or_else(|_| RecordingReport {
            error: Some(RecordingError::Worker),
            ..RecordingReport::default()
        });
        report.lost = self.submitted - report.frames;
        if self.full && report.error.is_none() {
            report.error = Some(RecordingError::Full);
        }
        if let Err(error) = report.publish(&self.report_path, slots, spoken) {
            report.error.get_or_insert(RecordingError::Io(error));
        }
        report
    }
}

fn write_records(
    mut file: File,
    header: &TrajectoryFileHeader,
    queue: Receiver<TrajectoryFrame>,
    bytes: u64,
    max_bytes: u64,
) -> RecordingReport {
    let mut report = RecordingReport {
        bytes,
        ..RecordingReport::default()
    };
    let write = || -> Result<(), RecordingError> {
        for frame in queue {
            // Capture removes the retained manual press from the overflow.
            // Count attempts, regardless of a later answer or target change.
            let assists = u64::from(matches!(
                frame.intent.combat.target,
                Some(crate::TargetAction::Assist { .. })
            )) + frame
                .extra_human_actions
                .iter()
                .filter(|action| {
                    matches!(
                        action,
                        crate::CombatOverflowAction::Target(crate::TargetAction::Assist { .. })
                    )
                })
                .count() as u64;
            let encoded = header.encode_record(frame)?;
            let size = encoded.len() as u64;
            if size > max_bytes - report.bytes {
                return Err(RecordingError::Limit);
            }
            if let Err(error) = file.write_all(&encoded) {
                // Discard a partial final record when the filesystem permits it.
                file.set_len(report.bytes)?;
                return Err(error.into());
            }
            report.frames += 1;
            report.assists_requested += assists;
            report.bytes += size;
        }
        Ok(())
    };
    report.error = write().err();
    if let Err(error) = file.sync_all() {
        report.error = Some(error.into());
    }
    report
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{ChatChannel, HostKind, SocialAction, decode_frame};
    use std::{
        fs,
        path::PathBuf,
        sync::{
            atomic::{AtomicUsize, Ordering},
            mpsc,
        },
    };

    struct Output(PathBuf);
    impl Output {
        fn new() -> Self {
            static NEXT: AtomicUsize = AtomicUsize::new(0);
            let dir = std::env::temp_dir().join(format!(
                "eq-agent-test-{}-{}",
                std::process::id(),
                NEXT.fetch_add(1, Ordering::Relaxed)
            ));
            #[cfg(unix)]
            {
                use std::os::unix::fs::DirBuilderExt;
                fs::DirBuilder::new().mode(0o700).create(&dir).unwrap();
            }
            #[cfg(not(unix))]
            fs::create_dir(&dir).unwrap();
            Self(dir.join("capture.eqtraj"))
        }

        fn sidecar(&self) -> PathBuf {
            self.0.with_file_name("capture.eqtraj.report.json")
        }

        fn report(&self) -> serde_json::Value {
            serde_json::from_slice(&fs::read(self.sidecar()).unwrap()).unwrap()
        }
    }
    impl Drop for Output {
        fn drop(&mut self) {
            let _ = fs::remove_file(&self.0);
            let _ = fs::remove_file(self.sidecar());
            let _ = fs::remove_dir(self.0.parent().unwrap());
        }
    }

    fn frame() -> TrajectoryFrame {
        let mut fixture: serde_json::Value = serde_json::from_str(include_str!(
            "../fixtures/v1/trajectory_human_takeover.json"
        ))
        .unwrap();
        serde_json::from_value(fixture["frames"][0].take()).unwrap()
    }

    #[test]
    fn only_finish_publishes_the_final_counts() {
        let path = Output::new();
        let header = TrajectoryFileHeader::new(HostKind::Headless, 0);
        let mut writer = TrajectoryWriter::create(&path.0, header, 100_000).unwrap();
        writer.submit(frame()).unwrap();
        writer.stop();
        assert!(!path.sidecar().exists());
        assert!(writer.finish().error.is_none());
        assert_eq!(
            path.report(),
            serde_json::json!({
                "observation_revision": 5, "target_tie_rule_version": 1, "assists_requested": 1, "group_lines_spoken": false, "frames": 1, "bytes": fs::metadata(&path.0).unwrap().len(),
                "lost": 0, "error": null
            })
        );
        assert_eq!(fs::read_dir(path.0.parent().unwrap()).unwrap().count(), 2);
    }

    #[test]
    fn count_requested_assists_including_manual_overflow_but_not_other_target_actions() {
        use crate::{CombatOverflowAction as Extra, TargetAction};
        let path = Output::new();
        let header = TrajectoryFileHeader::new(HostKind::Graphical, 0);
        let mut writer = TrajectoryWriter::create(&path.0, header, 100_000).unwrap();
        let mut sample = frame();
        sample.source = crate::TrajectorySource::Human;
        let assist = sample.intent.combat.target.take().unwrap();
        sample.intent.combat.target = Some(TargetAction::Clear);
        writer.submit(sample.clone()).unwrap();
        sample.tick_id += 1;
        sample.extra_human_actions = vec![
            Extra::Target(assist),
            Extra::Target(TargetAction::Clear),
            Extra::Target(assist),
        ];
        writer.submit(sample).unwrap();
        let report = writer.finish();
        assert!(report.error.is_none());
        assert_eq!(report.assists_requested, 2);
        assert_eq!(path.report()["assists_requested"], 2);
    }

    #[test]
    fn a_time_limit_marks_the_slot_without_a_terminal_frame() {
        let path = Output::new();
        let header = TrajectoryFileHeader::new(HostKind::Headless, 0);
        let mut writer = TrajectoryWriter::create(&path.0, header, 100_000).unwrap();
        let sample = frame();
        let slot = sample.agent_id;
        writer.submit(sample).unwrap();
        let report = writer.finish_with_time_limits(&[slot]);
        assert_eq!(report.frames, 1);
        assert_eq!(path.report()["time_limit_slots"], serde_json::json!([slot]));
    }

    #[test]
    fn an_orphan_report_cannot_certify_a_new_recording() {
        let path = Output::new();
        fs::write(path.sidecar(), b"existing").unwrap();
        let header = TrajectoryFileHeader::new(HostKind::Graphical, 0);
        assert!(matches!(
            TrajectoryWriter::create(&path.0, header, 100_000),
            Err(RecordingError::Io(e)) if e.kind() == io::ErrorKind::AlreadyExists
        ));
        assert!(!path.0.exists());
        assert_eq!(fs::read(path.sidecar()).unwrap(), b"existing");
    }

    #[test]
    fn a_collision_at_finish_preserves_the_other_file_and_reports_failure() {
        let path = Output::new();
        let header = TrajectoryFileHeader::new(HostKind::Graphical, 0);
        let writer = TrajectoryWriter::create(&path.0, header, 100_000).unwrap();
        fs::write(path.sidecar(), b"existing").unwrap();
        assert!(matches!(writer.finish().error, Some(RecordingError::Io(_))));
        assert_eq!(fs::read(path.sidecar()).unwrap(), b"existing");
        assert_eq!(fs::read_dir(path.0.parent().unwrap()).unwrap().count(), 2);
    }

    #[test]
    fn a_publish_failure_does_not_hide_the_recording_failure() {
        let path = Output::new();
        let header = TrajectoryFileHeader::new(HostKind::Headless, 0);
        let cap = header.encode_prefix().unwrap().len() as u64;
        let mut writer = TrajectoryWriter::create(&path.0, header, cap).unwrap();
        writer.submit(frame()).unwrap();
        fs::write(path.sidecar(), b"existing").unwrap();
        let report = writer.finish();
        assert!(matches!(report.error, Some(RecordingError::Limit)));
        assert_eq!((report.frames, report.bytes, report.lost), (0, cap, 1));
        assert_eq!(fs::read(path.sidecar()).unwrap(), b"existing");
    }

    #[test]
    fn recording_drains_in_order_and_preserves_the_headers_privacy() {
        for debug in [false, true] {
            let path = Output::new();
            let mut header = TrajectoryFileHeader::new(HostKind::Graphical, 42);
            header.debug_text_included = debug;
            let mut writer = TrajectoryWriter::create(&path.0, header.clone(), 100_000).unwrap();
            let mut sample = frame();
            sample.intent.social.push(SocialAction::Chat {
                channel: ChatChannel::Tell,
                target: Some("Fixture".into()),
                text: "synthetic line".into(),
            });
            writer.submit(sample.clone()).unwrap();
            sample.tick_id += 1;
            writer.submit(sample.clone()).unwrap();
            writer.stop();
            assert!(matches!(writer.submit(sample), Err(RecordingError::Closed)));
            let report = writer.finish();
            assert!(report.error.is_none());
            assert_eq!((report.frames, report.lost), (2, 1));
            let bytes = fs::read(&path.0).unwrap();
            assert_eq!(report.bytes, bytes.len() as u64);
            assert_eq!(
                path.report(),
                serde_json::json!({
                    "observation_revision": 5, "target_tie_rule_version": 1, "assists_requested": 2, "group_lines_spoken": false, "frames": 2, "bytes": report.bytes, "lost": 1, "error": null
                })
            );
            let (recorded, rest) = TrajectoryFileHeader::decode_prefix(&bytes).unwrap();
            assert_eq!(recorded, header);
            let (first, rest) = decode_frame::<TrajectoryFrame>(rest).unwrap();
            let (second, rest) = decode_frame::<TrajectoryFrame>(rest).unwrap();
            assert_eq!(rest, b"");
            assert_eq!(first.tick_id + 1, second.tick_id);
            assert_eq!(first.intent.social.len(), usize::from(debug));
            assert_eq!(second.intent.social, first.intent.social);
            assert_eq!(bytes.windows(14).any(|w| w == b"synthetic line"), debug);
        }
    }

    #[test]
    fn the_cap_includes_the_prefix_and_never_splits_a_record() {
        let path = Output::new();
        let mut header = TrajectoryFileHeader::new(HostKind::Headless, 0);
        let prefix = header.encode_prefix().unwrap();
        let mut expected = prefix.clone();
        expected.extend(header.encode_record(frame()).unwrap());
        let cap = expected.len() as u64;
        assert!(matches!(
            TrajectoryWriter::create(&path.0, header.clone(), prefix.len() as u64 - 1),
            Err(RecordingError::Limit)
        ));
        header.zstd_compressed = true;
        assert!(matches!(
            TrajectoryWriter::create(&path.0, header.clone(), cap),
            Err(RecordingError::Compression)
        ));
        assert!(!path.0.exists());
        header.zstd_compressed = false;
        let mut writer = TrajectoryWriter::create(&path.0, header.clone(), cap).unwrap();
        // Both frames request an assist. Only the written prefix counts.
        let sample = frame();
        writer.submit(sample.clone()).unwrap();
        writer.submit(sample).unwrap();
        let report = writer.finish();
        assert!(matches!(report.error, Some(RecordingError::Limit)));
        assert_eq!((report.frames, report.lost, report.bytes), (1, 1, cap));
        assert_eq!(
            path.report(),
            serde_json::json!({
                "observation_revision": 5, "target_tie_rule_version": 1, "assists_requested": 1, "group_lines_spoken": false, "frames": 1, "bytes": cap, "lost": 1, "error": "limit"
            })
        );
        assert!(
            matches!(TrajectoryWriter::create(&path.0,header,cap),Err(RecordingError::Io(e)) if e.kind()==io::ErrorKind::AlreadyExists)
        );
        assert_eq!(fs::read(&path.0).unwrap(), expected);
    }

    #[test]
    fn an_invalid_frame_is_reported_at_join_and_leaves_only_the_header() {
        let path = Output::new();
        let header = TrajectoryFileHeader::new(HostKind::Graphical, 0);
        let mut writer = TrajectoryWriter::create(&path.0, header.clone(), 100_000).unwrap();
        let mut bad = frame();
        bad.obs.schema_version += 1;
        writer.submit(bad).unwrap();
        let report = writer.finish();
        assert!(matches!(
            report.error,
            Some(RecordingError::Frame(FrameError::Version))
        ));
        assert_eq!((report.frames, report.lost), (0, 1));
        assert_eq!(path.report()["error"], "frame");
        assert_eq!(fs::read(&path.0).unwrap(), header.encode_prefix().unwrap());
    }

    #[test]
    fn a_worker_panic_does_not_claim_any_written_frames() {
        let path = Output::new();
        let mut file = File::create(&path.0).unwrap();
        let header = TrajectoryFileHeader::new(HostKind::Headless, 0);
        let mut writer = TrajectoryWriter::spawn(path.sidecar(), move |queue| {
            file.write_all(&header.encode_prefix().unwrap()).unwrap();
            let record = header.encode_record(queue.recv().unwrap()).unwrap();
            file.write_all(&record).unwrap();
            panic!("synthetic failure after writing a frame");
        })
        .unwrap();
        writer.submit(frame()).unwrap();
        assert!(matches!(
            writer.finish().error,
            Some(RecordingError::Worker)
        ));
        assert!(fs::metadata(&path.0).unwrap().len() > 0);
        assert_eq!(
            path.report(),
            serde_json::json!({"observation_revision": 5, "target_tie_rule_version": 1, "assists_requested": 0, "group_lines_spoken": false, "frames": 0, "bytes": 0, "lost": 1, "error": "worker"})
        );
    }

    #[test]
    fn a_file_error_is_reported_and_no_unwritten_records_are_counted() {
        let path = Output::new();
        let header = TrajectoryFileHeader::new(HostKind::Graphical, 0);
        let prefix = header.encode_prefix().unwrap();
        // Leave a partial tail that the read-only handle cannot truncate.
        let mut partial = prefix.clone();
        partial.extend_from_slice(&header.encode_record(frame()).unwrap()[..5]);
        fs::write(&path.0, &partial).unwrap();
        let read_only = File::open(&path.0).unwrap();
        let bytes = prefix.len() as u64;
        let mut writer = TrajectoryWriter::spawn(path.sidecar(), move |queue| {
            write_records(read_only, &header, queue, bytes, 100_000)
        })
        .unwrap();
        writer.submit(frame()).unwrap();
        let report = writer.finish();
        assert!(matches!(report.error, Some(RecordingError::Io(_))));
        assert_eq!((report.frames, report.lost, report.bytes), (0, 1, bytes));
        assert_eq!(
            path.report(),
            serde_json::json!({"observation_revision": 5, "target_tie_rule_version": 1, "assists_requested": 0, "group_lines_spoken": false, "frames": 0, "bytes": bytes, "lost": 1, "error": "io"})
        );
        assert_eq!(fs::read(&path.0).unwrap(), partial);
    }

    #[test]
    fn a_full_queue_stops_capture_without_waiting_for_the_worker() {
        let (release, wait) = mpsc::channel();
        let path = Output::new();
        let mut writer = TrajectoryWriter::spawn(path.sidecar(), move |queue| {
            wait.recv().unwrap();
            RecordingReport {
                frames: queue.into_iter().count() as u64,
                ..RecordingReport::default()
            }
        })
        .unwrap();
        let sample = frame();
        for _ in 0..QUEUE_FRAMES {
            writer.submit(sample.clone()).unwrap();
        }
        assert!(matches!(
            writer.submit(sample.clone()),
            Err(RecordingError::Full)
        ));
        assert!(matches!(writer.submit(sample), Err(RecordingError::Closed)));
        release.send(()).unwrap();
        let report = writer.finish();
        assert!(matches!(report.error, Some(RecordingError::Full)));
        assert_eq!((report.frames, report.lost), (QUEUE_FRAMES as u64, 2));
        assert_eq!(path.report()["error"], "full");
        assert_eq!(path.report()["lost"], 2);
    }
}
