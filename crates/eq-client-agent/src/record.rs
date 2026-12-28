//! File prefix and privacy defaults for trajectory data.

use crate::{
    AgentEvent, Frame, FrameError, GoalDirective, OBS_SCHEMA_VERSION, SocialAction,
    TrajectoryFrame, decode_frame, encode_frame, frame,
};
use serde::{Deserialize, Serialize};

/// Eight bytes before the first length-prefixed header.
pub const EQTRAJ_MAGIC: [u8; 8] = *b"EQTRJ001";

/// Convert one simulation step's ending minus starting EQ heading to the
/// shortest signed change in heading units, positive to the right.
///
/// Wrap each step before summing. For a recorded interval, divide the sum
/// by the turn rate times elapsed seconds and clamp to `[-1, 1]`.
#[must_use]
pub fn rightward_heading_delta(heading_change: f32) -> f32 {
    let delta = heading_change % 512.0;
    if delta >= 256.0 {
        512.0 - delta
    } else if delta < -256.0 {
        -512.0 - delta
    } else {
        -delta
    }
}

/// Which host captured the data.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum HostKind {
    /// Graphical client.
    Graphical,
    /// Windowless runner.
    Headless,
}

/// The header itself is always uncompressed.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct TrajectoryFileHeader {
    /// Version of the recorded records.
    pub schema_version: u16,
    /// Capture start time in milliseconds since the Unix epoch.
    pub created_unix_ms: u64,
    /// The stream after the header uses zstd compression.
    pub zstd_compressed: bool,
    /// Explicit local debug opt-in to keeping names and chat.
    pub debug_text_included: bool,
    /// Kind of host writing the file.
    pub host_kind: HostKind,
}

impl Frame for TrajectoryFileHeader {
    fn compatible(&self) -> bool {
        self.schema_version == OBS_SCHEMA_VERSION
    }
}

impl TrajectoryFileHeader {
    /// Start a recording with privacy filtering and no compression.
    pub fn new(host_kind: HostKind, created_unix_ms: u64) -> Self {
        Self {
            schema_version: OBS_SCHEMA_VERSION,
            created_unix_ms,
            zstd_compressed: false,
            debug_text_included: false,
            host_kind,
        }
    }

    /// Return the magic and framed header.
    ///
    /// # Errors
    /// Returns the framing error for an incompatible header.
    pub fn encode_prefix(&self) -> Result<Vec<u8>, FrameError> {
        let mut bytes = EQTRAJ_MAGIC.to_vec();
        bytes.extend(encode_frame(self)?);
        Ok(bytes)
    }

    /// Read the uncompressed prefix and return the remaining stream.
    ///
    /// # Errors
    /// Rejects missing magic, truncated data or an incompatible header.
    pub fn decode_prefix(bytes: &[u8]) -> Result<(Self, &[u8]), FrameError> {
        let (magic, rest) = bytes
            .split_first_chunk::<8>()
            .ok_or(FrameError::Incomplete)?;
        if *magic != EQTRAJ_MAGIC {
            return Err(FrameError::Magic);
        }
        decode_frame(rest)
    }

    /// Encode one interval before optional stream compression.
    ///
    /// # Errors
    /// Rejects oversized frames and incompatible header or record versions.
    pub fn encode_record(&self, mut record: TrajectoryFrame) -> Result<Vec<u8>, FrameError> {
        if !self.compatible() {
            return Err(FrameError::Version);
        }
        if !self.debug_text_included {
            record.strip_text();
        }
        frame::pack(&record)
    }
}

impl TrajectoryFrame {
    pub(crate) fn strip_text(&mut self) {
        let obs = &mut self.obs;
        if let GoalDirective::HoldCamp { filter, .. } = &mut obs.goal {
            filter.allowed_names.clear();
            filter.excluded_names.clear();
        }
        for actor in obs.nearby.iter_mut().chain(&mut obs.target) {
            actor.name.clear();
        }
        for member in &mut obs.group {
            member.name.clear();
        }
        if let Some(invite) = &mut obs.pending_invite {
            invite.inviter.clear();
        }
        obs.events
            .retain(|event| !matches!(event, AgentEvent::Chat { .. }));
        self.intent
            .social
            .retain(|action| !matches!(action, SocialAction::Chat { .. }));
    }
}
