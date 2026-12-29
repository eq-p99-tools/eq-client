//! Bounded, nonblocking exchange with one local model worker.
//!
//! The host polls on its own schedule. Opening a connection runs off-thread.
//! The socket retains only a partial request and a bounded response buffer.
//! The host handles reconnection by replacing the whole connection, so old
//! requests cannot cross into a new session.

mod timing;
use crate::{ActionBatch, FrameError, MAX_FRAME_BYTES, TickBatch, decode_frame, encode_frame};
use std::{
    io::{self, ErrorKind, Read, Write},
    net::{SocketAddr, TcpStream},
    sync::mpsc::{self, Receiver, TryRecvError},
    thread,
    time::{Duration, Instant},
};
pub(crate) use timing::IpcTimings;

/// Failures requiring a new transport and a fresh episode.
#[derive(Debug, thiserror::Error)]
pub enum IpcError {
    /// Only numeric loopback endpoints with an explicit port are accepted.
    #[error("inference requires a loopback address and nonzero port")]
    Endpoint,
    /// Two steps would use the same recurrent state on this connection.
    #[error("duplicate agent number {0} in inference batch")]
    DuplicateAgent(u32),
    /// A prior frame is still partially written. Drop this tick.
    #[error("inference send buffer is busy")]
    Busy,
    /// The server closed its connection.
    #[error("inference stream closed")]
    Closed,
    /// Socket error.
    #[error(transparent)]
    Io(#[from] io::Error),
    /// A corrupt or incompatible frame ends this connection.
    #[error(transparent)]
    Frame(#[from] FrameError),
}

/// One asynchronous connection attempt. Dropping it discards its result.
pub struct Connecting(Receiver<io::Result<TcpStream>>);

impl Connecting {
    /// Start a connection without blocking the simulation.
    ///
    /// # Errors
    /// Rejects non-loopback endpoints or inability to launch the worker.
    pub fn start(address: SocketAddr) -> Result<Self, IpcError> {
        if !address.ip().is_loopback() || address.port() == 0 {
            return Err(IpcError::Endpoint);
        }
        let (tx, rx) = mpsc::sync_channel(1);
        thread::Builder::new()
            .name("agent-connect".into())
            .spawn(move || {
                let result = TcpStream::connect_timeout(&address, Duration::from_secs(2));
                let _ = tx.send(result);
            })?;
        Ok(Self(rx))
    }

    /// Returns the connected transport once. Pending attempts return none.
    ///
    /// # Errors
    /// Reports connection errors or a closed worker channel.
    pub fn poll(&self) -> Result<Option<PolicySocket>, IpcError> {
        match self.0.try_recv() {
            Ok(result) => {
                let stream = result?;
                stream.set_nonblocking(true)?;
                stream.set_nodelay(true)?;
                Ok(Some(PolicySocket {
                    stream,
                    buffers: Buffers::default(),
                }))
            }
            Err(TryRecvError::Empty) => Ok(None),
            Err(TryRecvError::Disconnected) => Err(IpcError::Closed),
        }
    }
}

/// An established local connection. Discard the socket after any error
/// except a busy send buffer.
pub struct PolicySocket {
    stream: TcpStream,
    buffers: Buffers,
}

impl PolicySocket {
    pub(crate) fn timings(&mut self) -> &mut Option<Box<IpcTimings>> {
        &mut self.buffers.timings
    }

    /// Start one batched request. Poll even when no agent has a new request.
    ///
    /// # Errors
    /// Reports a busy stream, a framing error or a failed write.
    pub fn send(&mut self, batch: &TickBatch) -> Result<(), IpcError> {
        self.buffers.start(batch)?;
        self.buffers.flush(&mut self.stream)
    }

    /// Advance partial writes and receive at most one complete batch.
    /// Call again to drain additional replies, with a per-frame work limit.
    ///
    /// # Errors
    /// A disconnected or malformed stream must be replaced.
    pub fn poll(&mut self) -> Result<Option<ActionBatch>, IpcError> {
        self.buffers.flush(&mut self.stream)?;
        self.buffers.receive(&mut self.stream)
    }
}

#[derive(Default)]
struct Buffers {
    timings: Option<Box<IpcTimings>>,
    sending: Vec<u8>,
    written: usize,
    incoming: Vec<u8>,
}

impl Buffers {
    fn start(&mut self, batch: &TickBatch) -> Result<(), IpcError> {
        if self.written < self.sending.len() {
            return Err(IpcError::Busy);
        }
        let start = self.timings.as_ref().map(|_| Instant::now());
        self.sending = encode_frame(batch)?;
        if let (Some(log), Some(start)) = (&mut self.timings, start) {
            log.encoded(batch, start);
        }
        self.written = 0;
        Ok(())
    }

    fn flush(&mut self, socket: &mut impl Write) -> Result<(), IpcError> {
        if self.written < self.sending.len() {
            match socket.write(&self.sending[self.written..]) {
                Ok(0) => return Err(IpcError::Closed),
                Ok(n) => {
                    self.written += n;
                    if self.written == self.sending.len()
                        && let Some(log) = &mut self.timings
                    {
                        log.sent();
                    }
                }
                Err(e) if pending(&e) => {}
                Err(e) => return Err(e.into()),
            }
        }
        Ok(())
    }

    fn take(&mut self) -> Result<Option<ActionBatch>, IpcError> {
        let start = self
            .timings
            .as_ref()
            .filter(|_| !self.incoming.is_empty())
            .map(|_| Instant::now());
        match decode_frame::<ActionBatch>(&self.incoming) {
            Ok((batch, rest)) => {
                if let (Some(log), Some(start)) = (&mut self.timings, start) {
                    log.decoded(&batch, start);
                }
                self.incoming.drain(..self.incoming.len() - rest.len());
                Ok(Some(batch))
            }
            Err(FrameError::Incomplete) => Ok(None),
            Err(e) => Err(e.into()),
        }
    }

    fn receive(&mut self, socket: &mut impl Read) -> Result<Option<ActionBatch>, IpcError> {
        if let Some(batch) = self.take()? {
            return Ok(Some(batch));
        }
        // Drain already available chunks in one simulation frame. A single
        // 16 KiB read at 20 Hz can otherwise miss the 80 ms reply deadline.
        // Bound the number of reads even if a peer dribbles single bytes.
        let mut buf = [0; 16_384];
        for _ in 0..16 {
            let limit = buf.len().min(MAX_FRAME_BYTES + 4 - self.incoming.len());
            match socket.read(&mut buf[..limit]) {
                Ok(0) => return Err(IpcError::Closed),
                Ok(n) => {
                    if let Some(log) = &mut self.timings {
                        log.received();
                    }
                    self.incoming.extend_from_slice(&buf[..n]);
                    if let Some(batch) = self.take()? {
                        return Ok(Some(batch));
                    }
                }
                Err(e) if e.kind() == ErrorKind::WouldBlock => break,
                Err(e) if e.kind() == ErrorKind::Interrupted => {}
                Err(e) => return Err(e.into()),
            }
        }
        Ok(None)
    }
}

fn pending(error: &io::Error) -> bool {
    matches!(error.kind(), ErrorKind::WouldBlock | ErrorKind::Interrupted)
}
#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn refuses_nonlocal_and_unspecified_ports_without_connecting() {
        for addr in ["192.0.2.1:2500", "[2001:db8::1]:6000", "127.0.0.1:0"] {
            assert!(matches!(
                Connecting::start(addr.parse().unwrap()),
                Err(IpcError::Endpoint)
            ));
        }
    }

    #[test]
    fn partial_write_cannot_be_overwritten_by_a_new_sample() {
        let request: TickBatch =
            serde_json::from_str(include_str!("../fixtures/v1/ipc_tick_batch.json")).unwrap();
        let expected = encode_frame(&request).unwrap();
        let mut state = Buffers::default();
        let mut bytes = vec![0; expected.len()];
        state.start(&request).unwrap();
        let (mut first, mut rest) = bytes.split_at_mut(3);
        state.flush(&mut first).unwrap();
        assert!(matches!(state.start(&request), Err(IpcError::Busy)));
        state.flush(&mut rest).unwrap();
        assert_eq!(bytes, expected);
        state.start(&request).unwrap();
    }

    // An exhausted slice is EOF. On a still-open nonblocking connection
    // the gap between fragments produces WouldBlock instead.
    struct Fragment<'a>(&'a [u8]);
    impl Read for Fragment<'_> {
        fn read(&mut self, out: &mut [u8]) -> io::Result<usize> {
            if self.0.is_empty() {
                return Err(ErrorKind::WouldBlock.into());
            }
            self.0.read(out)
        }
    }

    #[test]
    fn timing_waits_for_complete_writes_and_retains_coalesced_arrivals() {
        let mut request: TickBatch =
            serde_json::from_str(include_str!("../fixtures/v1/ipc_tick_batch.json")).unwrap();
        let reply: ActionBatch =
            serde_json::from_str(include_str!("../fixtures/v1/ipc_action_batch.json")).unwrap();
        let mut state = Buffers {
            timings: Some(Box::default()),
            ..Buffers::default()
        };
        state.timings.as_mut().unwrap().connected();
        state.start(&request).unwrap();
        let mut prefix = &mut [0; 2][..];
        state.flush(&mut prefix).unwrap();
        request.batch_tick_id += 1;
        assert!(matches!(state.start(&request), Err(IpcError::Busy)));
        let mut pending = Vec::new();
        state
            .timings
            .as_ref()
            .unwrap()
            .write_csv(&mut pending)
            .unwrap();
        assert_eq!(String::from_utf8(pending).unwrap().lines().count(), 1);
        state.flush(&mut io::sink()).unwrap();
        state.flush(&mut io::sink()).unwrap();

        let wire = encode_frame(&reply).unwrap().repeat(2);
        assert!(state.receive(&mut Fragment(&wire[..3])).unwrap().is_none());
        let mut rest = Fragment(&wire[3..]);
        for _ in 0..2 {
            assert_eq!(state.receive(&mut rest).unwrap().as_ref(), Some(&reply));
        }
        let mut bytes = Vec::new();
        state.timings.unwrap().write_csv(&mut bytes).unwrap();
        let csv = String::from_utf8(bytes).unwrap();
        let rows: Vec<_> = csv.lines().skip(1).collect();
        assert_eq!(rows.len(), 3);
        let mut arrival = None;
        for (row, event) in rows.iter().zip(["send", "receive", "receive"]) {
            let fields: Vec<_> = row.split(',').collect();
            assert_eq!(&fields[..3], ["1", "905", event]);
            assert_eq!(fields[6], "4294967301");
            let [a, b, c]: [u128; 3] = fields[3..6]
                .iter()
                .map(|s| s.parse().unwrap())
                .collect::<Vec<_>>()
                .try_into()
                .unwrap();
            assert!(a <= b && b <= c);
            if event == "receive" {
                assert_eq!(*arrival.get_or_insert(a), a);
            }
        }
    }

    #[test]
    fn multi_chunk_reply_drains_in_one_poll_but_a_trickle_is_bounded() {
        struct Trickle<'a>(&'a [u8]);
        impl Read for Trickle<'_> {
            fn read(&mut self, out: &mut [u8]) -> io::Result<usize> {
                self.0.read(&mut out[..1])
            }
        }
        let mut reply: ActionBatch =
            serde_json::from_str(include_str!("../fixtures/v1/ipc_action_batch.json")).unwrap();
        let first = reply.actions[0].clone();
        reply.actions.resize(200, first);
        let bytes = encode_frame(&reply).unwrap();
        assert!(bytes.len() > 16_384);
        let mut state = Buffers::default();
        assert_eq!(state.receive(&mut bytes.as_slice()).unwrap(), Some(reply));

        let mut trickle = Trickle(&bytes);
        assert!(state.receive(&mut trickle).unwrap().is_none());
        assert_eq!(state.incoming, bytes[..16]);
        assert_eq!(trickle.0, &bytes[16..]);
    }

    #[test]
    fn fragmented_and_coalesced_frames_keep_batch_identity() {
        let payload = include_bytes!("../fixtures/v1/ipc_action_batch.msgpack");
        let mut wire = u32::try_from(payload.len()).unwrap().to_be_bytes().to_vec();
        wire.extend_from_slice(payload);
        let mut state = Buffers::default();
        for chunk in wire[..wire.len() - 1].chunks(3) {
            assert!(state.receive(&mut Fragment(chunk)).unwrap().is_none());
        }
        let mut tail = vec![wire[wire.len() - 1]];
        tail.extend_from_slice(&wire);
        let mut reader = tail.as_slice();
        let first = state.receive(&mut reader).unwrap().unwrap();
        let second = state.receive(&mut reader).unwrap().unwrap();
        assert_eq!(first, second);
        assert!(matches!(state.receive(&mut reader), Err(IpcError::Closed)));
    }
}
