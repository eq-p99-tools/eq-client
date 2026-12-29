//! SDK workers share no queues, cancellation tokens, or world state.
mod diagnostics;
use crate::{Outcome, config::Launch, host::Host};
use eq_network::client::{CancellationToken, ClientEvent, RunOptions, Wake};
use std::{
    sync::mpsc::{self, Receiver, TryRecvError},
    thread::{self, JoinHandle},
    time::{Duration, Instant},
};

pub(crate) struct Session {
    pub host: Host,
    incoming: Option<Receiver<ClientEvent>>,
    progress: diagnostics::Progress,
    cancel: CancellationToken,
    wake: Wake,
    worker: Option<JoinHandle<Outcome>>,
}

impl Session {
    #[cfg(test)]
    pub fn offline(host: Host) -> Self {
        Self {
            host,
            incoming: None,
            progress: diagnostics::Progress::default(),
            cancel: CancellationToken::default(),
            wake: Wake::new(),
            worker: None,
        }
    }

    pub fn launch(launch: Launch, duration: Duration, now: Instant) -> Result<Self, &'static str> {
        let (tx, rx) = mpsc::sync_channel(16);
        let (events, incoming) = mpsc::sync_channel(256);
        let wake = Wake::new();
        let cancel = CancellationToken::default();
        let client = launch.client.with_wake(wake.clone());
        let slot = launch.slot;
        let stop = cancel.clone();
        let worker = thread::Builder::new()
            .name("game-session".into())
            .spawn(move || {
                let mut options = RunOptions::default();
                options.reconnect = false;
                let mut progress = diagnostics::Progress::default();
                let result = client.run_with_commands(&stop, options, &rx, |event| {
                    progress.observe(&event);
                    events
                        .send(event)
                        .map_err(|_| anyhow::anyhow!("session host stopped"))
                });
                progress.finish(&result, stop.is_cancelled(), |stage, reason| {
                    eprintln!("slot {slot} failed at {stage} ({reason})");
                })
            })
            .map_err(|_| "cannot start session worker")?;
        let mut host = Host::new(launch.slot, launch.options, duration, tx, wake.clone(), now);
        host.group = launch.group;
        host.arm_cast(launch.cast_gem);
        Ok(Self {
            host,
            incoming: Some(incoming),
            progress: diagnostics::Progress::default(),
            cancel,
            wake,
            worker: Some(worker),
        })
    }

    /// Drain before acting. An unbounded backlog cannot delay every peer,
    /// and a policy must never run against an incomplete event stream.
    pub fn drain(&mut self, now: Instant, output: &mut crate::run::Output) {
        let Some(incoming) = &self.incoming else {
            return;
        };
        for _ in 0..4096 {
            if self.host.done() {
                return;
            }
            match incoming.try_recv() {
                Ok(event) => {
                    self.progress.observe(&event);
                    self.host.receive(event, now, output);
                }
                Err(TryRecvError::Empty) => return,
                Err(TryRecvError::Disconnected) => {
                    return self.host.fail(diagnostics::CLOSED);
                }
            }
        }
        self.host.fail("session event backlog");
    }

    /// Release a blocked event sender now. Join only after all peers stop.
    pub fn stop(&mut self) {
        self.host.finish_cast();
        if let Some(incoming) = self.incoming.take() {
            self.cancel.cancel();
            drop(incoming);
            self.wake.wake();
            if let Some((stage, reason)) = self.progress.stopped(self.host.outcome()) {
                eprintln!("slot {} stopped at {stage} ({reason})", self.host.slot);
            }
        }
    }

    pub fn finish(mut self) -> Outcome {
        self.stop();
        let worker = self
            .worker
            .take()
            .map(JoinHandle::join)
            .transpose()
            .map_err(|_| "session worker stopped unexpectedly")?
            .unwrap_or(Ok(()));
        diagnostics::outcome(self.host.outcome(), worker)
    }
}

impl Drop for Session {
    fn drop(&mut self) {
        self.stop();
        if let Some(worker) = self.worker.take() {
            let _ = worker.join();
        }
    }
}
