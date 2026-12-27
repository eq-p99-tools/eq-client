//! Framing shared by inference batches and trajectory files.

use crate::{
    ActionBatch, AgentIntent, AgentObservation, OBS_SCHEMA_VERSION, PROTOCOL_VERSION, TickBatch,
    TrajectoryFrame,
};
use serde::{Serialize, de::DeserializeOwned};
use std::io::Cursor;

/// Maximum payload size, excluding the four-byte big-endian length.
pub const MAX_FRAME_BYTES: usize = 4 * 1024 * 1024;

/// Errors reading or writing one length-prefixed `MessagePack` record.
#[derive(Debug, thiserror::Error)]
pub enum FrameError {
    /// Unrecognized trajectory prefix.
    #[error("expected EQTRJ001 trajectory file")]
    Magic,
    /// The header or advertised payload is incomplete.
    #[error("incomplete frame")]
    Incomplete,
    /// The length exceeds the protocol limit.
    #[error("frame exceeds 4 MiB")]
    TooLarge,
    /// Envelope or nested observation from an incompatible version.
    #[error("expected protocol version {PROTOCOL_VERSION} and schema version {OBS_SCHEMA_VERSION}")]
    Version,
    /// Another value or stray bytes inside the same frame.
    #[error("trailing bytes inside frame")]
    Trailing,
    /// Cannot serialize this record.
    #[error(transparent)]
    Encode(#[from] rmp_serde::encode::Error),
    /// Malformed payload or unexpected shape.
    #[error(transparent)]
    Decode(#[from] rmp_serde::decode::Error),
}

/// A named-map payload carried by the local agent protocol.
pub trait Frame: Serialize + DeserializeOwned {
    /// Check the envelope and any observations it carries.
    fn compatible(&self) -> bool;

    /// Encode a named map with the default privacy settings.
    ///
    /// # Errors
    /// Reports serialization, version and size errors.
    fn encode(&self) -> Result<Vec<u8>, FrameError> {
        pack(self)
    }
}

impl Frame for AgentObservation {
    fn compatible(&self) -> bool {
        self.schema_version == OBS_SCHEMA_VERSION
    }
}

impl Frame for AgentIntent {
    fn compatible(&self) -> bool {
        // Bare intents occur only in fixtures. An ActionBatch versions live replies.
        true
    }
}

impl Frame for TickBatch {
    fn compatible(&self) -> bool {
        self.protocol_version == PROTOCOL_VERSION
            && self.schema_version == OBS_SCHEMA_VERSION
            && self.steps.iter().all(|step| step.obs.compatible())
    }
}

impl Frame for ActionBatch {
    fn compatible(&self) -> bool {
        self.protocol_version == PROTOCOL_VERSION && self.schema_version == OBS_SCHEMA_VERSION
    }
}

impl Frame for TrajectoryFrame {
    fn encode(&self) -> Result<Vec<u8>, FrameError> {
        let mut record = self.clone();
        record.strip_text();
        pack(&record)
    }

    fn compatible(&self) -> bool {
        self.schema_version == OBS_SCHEMA_VERSION && self.obs.compatible()
    }
}

/// Serialize one named map with a big-endian length prefix.
///
/// # Errors
/// Rejects incompatible versions, serialization errors and oversized payloads.
pub fn encode_frame(value: &impl Frame) -> Result<Vec<u8>, FrameError> {
    value.encode()
}

pub(crate) fn pack(value: &impl Frame) -> Result<Vec<u8>, FrameError> {
    if !value.compatible() {
        return Err(FrameError::Version);
    }
    let mut bytes = vec![0; 4];
    rmp_serde::encode::write_named(&mut bytes, value)?;
    let len = bytes.len() - 4;
    if len > MAX_FRAME_BYTES {
        return Err(FrameError::TooLarge);
    }
    bytes[..4].copy_from_slice(
        &u32::try_from(len)
            .map_err(|_| FrameError::TooLarge)?
            .to_be_bytes(),
    );
    Ok(bytes)
}

/// Decode the first complete record and return the unconsumed input.
///
/// # Errors
/// Reports incomplete input separately so a socket reader can wait for more.
/// Rejects oversized, malformed, multi-value or incompatible records.
pub fn decode_frame<T: Frame>(bytes: &[u8]) -> Result<(T, &[u8]), FrameError> {
    let (header, rest) = bytes
        .split_first_chunk::<4>()
        .ok_or(FrameError::Incomplete)?;
    let len = u32::from_be_bytes(*header) as usize;
    if len > MAX_FRAME_BYTES {
        return Err(FrameError::TooLarge);
    }
    let (payload, remaining) = rest.split_at_checked(len).ok_or(FrameError::Incomplete)?;
    let mut reader = Cursor::new(payload);
    let value: T = rmp_serde::from_read(&mut reader)?;
    if reader.position() != len as u64 {
        return Err(FrameError::Trailing);
    }
    if !value.compatible() {
        return Err(FrameError::Version);
    }
    Ok((value, remaining))
}
