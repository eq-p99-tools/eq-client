//! Local recording and one-shot departure for the graphical agent.
use crate::{
    chat::{ChatState, system_line},
    outbox::Outbox,
};
use bevy::prelude::error;
use eq_client_agent::{
    HostKind, LocalAgentOptions, RecordingError, RecordingReport, TrajectoryFileHeader,
    TrajectoryFrame, TrajectoryWriter,
};
use eq_client_core::{ClientCommand, LeaveCommand, Posture, PostureCommand, world::ClientWorld};
use std::{
    sync::mpsc,
    thread::{self, JoinHandle},
    time::{SystemTime, UNIX_EPOCH},
};

#[derive(Default)]
pub(super) enum Recording {
    #[default]
    Off,
    Open(TrajectoryWriter),
    Stopped {
        notice: Option<RecordingError>,
        drain: Result<JoinHandle<RecordingReport>, Box<TrajectoryWriter>>,
    },
}

impl Recording {
    pub(super) fn start(options: &LocalAgentOptions) -> Result<Self, String> {
        let Some(path) = &options.record_trajectories else {
            return Ok(Self::Off);
        };
        let ms = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map_err(|e| e.to_string())?
            .as_millis();
        let mut header = TrajectoryFileHeader::new(
            HostKind::Graphical,
            u64::try_from(ms).map_err(|e| e.to_string())?,
        );
        header.debug_text_included = options.record_debug_text;
        TrajectoryWriter::create(path, header, u64::MAX)
            .map(Self::Open)
            .map_err(|e| e.to_string())
    }

    pub(super) fn submit(&mut self, frame: Option<TrajectoryFrame>) {
        if let (Self::Open(writer), Some(frame)) = (&mut *self, frame)
            && let Err(reason) = writer.submit(frame)
            && !matches!(reason, RecordingError::Full)
        {
            error!("Trajectory recording stopped: {reason}");
            if let Self::Open(writer) = std::mem::take(self) {
                *self = Self::Stopped {
                    notice: Some(reason),
                    drain: Self::drain(writer),
                };
            }
        }
    }

    // Submissions can fail in the receive path as well as on a decision.
    // Deliver once on the next graphical update, even in manual capture.
    pub(super) fn announce_stop(&mut self, chat: &mut ChatState) {
        if let Self::Stopped { notice, .. } = self
            && let Some(reason) = notice.take()
        {
            chat.history.push(system_line(format!(
                "Trajectory recording stopped: {reason}"
            )));
        }
    }

    // Never wait for a disk flush on the frame that encountered pressure.
    // Transfer ownership only after spawning so even a failed thread start
    // leaves a stopped writer whose report can be collected at shutdown.
    fn drain(
        mut writer: TrajectoryWriter,
    ) -> Result<JoinHandle<RecordingReport>, Box<TrajectoryWriter>> {
        writer.stop();
        let (tx, rx) = mpsc::sync_channel::<TrajectoryWriter>(1);
        let thread = thread::Builder::new()
            .name("trajectory-drain".into())
            .spawn(move || rx.recv().expect("one writer").finish());
        match thread {
            Ok(worker) => tx
                .send(writer)
                .map(|()| worker)
                .map_err(|error| Box::new(error.0)),
            Err(_) => Err(Box::new(writer)),
        }
    }

    fn join(&mut self) -> Option<RecordingReport> {
        match std::mem::take(self) {
            Self::Off => None,
            Self::Open(writer) => Some(writer.finish()),
            Self::Stopped {
                drain: Err(writer), ..
            } => Some(writer.finish()),
            Self::Stopped {
                drain: Ok(worker), ..
            } => Some(worker.join().unwrap_or_else(|_| RecordingReport {
                error: Some(RecordingError::Worker),
                ..RecordingReport::default()
            })),
        }
    }

    /// The session owner collects the report exactly once during shutdown.
    pub(super) fn finish(&mut self) {
        if let Some(report) = self.join()
            && (report.lost > 0 || report.error.is_some())
        {
            let reason = report.error.unwrap_or(RecordingError::Full);
            error!(
                "Trajectory recording lost {} intervals: {reason}",
                report.lost
            );
        }
    }
}

/// The caller verifies continued policy ownership immediately before calling.
/// Only a queued sit followed by a queued, ordinary countdown counts as success.
/// Never replay a failed pair, since the first command may have been accepted.
#[must_use]
pub(super) fn camp(world: &ClientWorld, sender: &Outbox) -> bool {
    if !sender.current(world) || world.camp().is_some() {
        return false;
    }
    let (Some(stamp), Some(player)) = (sender.peek(world), world.player()) else {
        return false;
    };
    let sit = ClientCommand::Posture(stamp.on(PostureCommand::Set {
        spawn_id: player.spawn_id,
        posture: Posture::Sitting,
    }));
    let leave = ClientCommand::Leave(stamp.on(LeaveCommand::Camp));
    // A fresh facade makes sent_sit specific to this attempt. In particular,
    // posture collision may suppress a command without reporting an error.
    let attempt = sender.without_observer();
    attempt.check_command(world, &sit).is_ok()
        && attempt.check_command(world, &leave).is_ok()
        && attempt.send(world, sit).is_ok()
        && attempt.sent_sit()
        && attempt.send(world, leave).is_ok()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::outbox::PostureCheck;
    use eq_client_state::testing;

    fn admitted() -> ClientWorld {
        let mut world = ClientWorld::default();
        testing::enter(&mut world, 4, testing::player(7));
        world
    }

    #[test]
    fn camp_sits_before_countdown_and_reports_partial_submission() {
        let world = admitted();
        for capacity in 0..=2 {
            let (tx, rx) = mpsc::sync_channel(capacity);
            let sender = Outbox::new(Some(tx));
            assert_eq!(camp(&world, &sender), capacity == 2);
            if capacity > 0 {
                let ClientCommand::Posture(sit) = rx.try_recv().unwrap() else {
                    panic!("expected sit");
                };
                assert_eq!(sit.stamp.session_id, 4);
                assert_eq!(
                    sit.command,
                    PostureCommand::Set {
                        spawn_id: 7,
                        posture: Posture::Sitting,
                    }
                );
                if capacity == 2 {
                    assert_eq!(
                        rx.try_recv().unwrap(),
                        ClientCommand::Leave(sit.stamp.on(LeaveCommand::Camp))
                    );
                }
            }
            assert!(rx.try_recv().is_err());
        }
    }

    struct Block;
    impl PostureCheck for Block {
        fn allows(&self, _: &ClientWorld, _: Posture) -> bool {
            false
        }
    }

    #[test]
    fn missing_departure_capability_does_not_even_sit() {
        use eq_client_core::{
            Capability, WorldEvent, WorldUpdate,
            world::{Link, NoSpells},
        };
        use std::time::Instant;
        let mut world = ClientWorld::default();
        let entry = WorldEvent::Entered {
            capabilities: vec![Capability::Posture],
            choices: vec![],
            session_id: 4,
            zone: "qeytoqrg".into(),
            player: Box::new(testing::player(7)),
            far_clip: None,
            server: eq_client_core::stand_in_server(world.generation()),
            zone_id: 0,
        };
        for update in [
            WorldUpdate::Game(entry),
            WorldUpdate::Connection(Link::Connected),
        ] {
            world.apply(&update, Instant::now(), &NoSpells);
        }
        let (tx, rx) = mpsc::sync_channel(2);
        let sender = Outbox::new(Some(tx));
        assert!(sender.peek(&world).is_some() && world.can(Capability::Posture));
        assert!(!camp(&world, &sender));
        assert!(rx.try_recv().is_err());
    }

    #[test]
    fn stale_admission_and_silent_posture_block_never_send_leave() {
        let world = admitted();
        let (tx, rx) = mpsc::sync_channel(2);
        let sender = Outbox::new(Some(tx));
        assert!(!camp(&world, &sender.for_script(Some(3))));
        sender.set_posture_check(Block);
        assert!(!camp(&world, &sender));
        assert!(rx.try_recv().is_err());
    }

    #[test]
    fn queue_pressure_keeps_the_graphical_writer_open() {
        let mut fixture: serde_json::Value = serde_json::from_str(include_str!(
            "../../../eq-client-agent/fixtures/v1/trajectory_human_takeover.json"
        ))
        .unwrap();
        let frame: TrajectoryFrame = serde_json::from_value(fixture["frames"][0].take()).unwrap();
        let path =
            std::env::temp_dir().join(format!("eq-render-gap-{}.eqtraj", std::process::id()));
        let header = TrajectoryFileHeader::new(HostKind::Graphical, 0);
        let mut recording =
            Recording::Open(TrajectoryWriter::create(&path, header, u64::MAX).unwrap());
        // Reserve without touching pages so the byte budget, not disk timing,
        // determines which interval is rejected.
        let mut large = frame.clone();
        large.obs.zone.reserve(128 * 1024 * 1024);
        recording.submit(Some(large));
        assert!(matches!(recording, Recording::Open(_)));
        recording.submit(Some(frame));
        let report = recording.join().unwrap();
        std::fs::remove_file(path.with_added_extension("report.json")).unwrap();
        std::fs::remove_file(path).unwrap();
        assert!(report.error.is_none());
        assert_eq!((report.frames, report.lost), (1, 1));
        assert_eq!(report.gaps[0].after_frames, 0);
    }

    #[test]
    fn stopped_writer_drains_its_prefix_and_reports_the_rejected_frame_once() {
        let mut fixture: serde_json::Value = serde_json::from_str(include_str!(
            "../../../eq-client-agent/fixtures/v1/trajectory_human_takeover.json"
        ))
        .unwrap();
        let frame: TrajectoryFrame = serde_json::from_value(fixture["frames"][0].take()).unwrap();
        let path =
            std::env::temp_dir().join(format!("eq-render-drain-{}.eqtraj", std::process::id()));
        let header = TrajectoryFileHeader::new(HostKind::Graphical, 0);
        let mut writer = TrajectoryWriter::create(&path, header, u64::MAX).unwrap();
        writer.submit(frame.clone()).unwrap();
        // Deterministic submission failure independent of disk speed.
        writer.stop();
        let mut recording = Recording::Open(writer);
        recording.submit(Some(frame.clone()));
        assert!(matches!(recording, Recording::Stopped { drain: Ok(_), .. }));
        let mut chat = ChatState::default();
        recording.announce_stop(&mut chat);
        recording.submit(Some(frame));
        recording.announce_stop(&mut chat);
        let lines = chat.history.lines(eq_client_core::chat::ChatTab::All);
        assert_eq!(lines.len(), 1);
        assert!(
            lines[0]
                .1
                .message
                .text
                .contains("Trajectory recording stopped")
        );
        let report = recording.join().unwrap();
        std::fs::remove_file(path.with_added_extension("report.json")).unwrap();
        std::fs::remove_file(path).unwrap();
        assert_eq!((report.frames, report.lost), (1, 1));
        assert!(recording.join().is_none());
    }
}
