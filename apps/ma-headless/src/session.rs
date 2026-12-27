//! SDK workers share no queues, cancellation tokens, or world state.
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
    cancel: CancellationToken,
    wake: Wake,
    worker: Option<JoinHandle<()>>,
}

impl Session {
    pub fn launch(launch: Launch, duration: Duration, now: Instant) -> Result<Self, &'static str> {
        let (tx, rx) = mpsc::sync_channel(16);
        let (events, incoming) = mpsc::sync_channel(256);
        let wake = Wake::new();
        let cancel = CancellationToken::default();
        let client = launch.client.with_wake(wake.clone());
        let stop = cancel.clone();
        let worker = thread::Builder::new()
            .name("game-session".into())
            .spawn(move || {
                let mut options = RunOptions::default();
                options.reconnect = false;
                // No raw SDK diagnostics or login details leave the worker.
                let _ = client.run_with_commands(&stop, options, &rx, |event| {
                    events
                        .send(event)
                        .map_err(|_| anyhow::anyhow!("session host stopped"))
                });
            })
            .map_err(|_| "cannot start session worker")?;
        Ok(Self {
            host: Host::new(launch.slot, launch.options, duration, tx, wake.clone(), now),
            incoming: Some(incoming),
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
                Ok(event) => self.host.receive(event, now, output),
                Err(TryRecvError::Empty) => return,
                Err(TryRecvError::Disconnected) => {
                    return self.host.fail("worker closed without logout evidence");
                }
            }
        }
        self.host.fail("session event backlog");
    }

    /// Release a blocked event sender now. Join only after all peers stop.
    pub fn stop(&mut self) {
        if self.incoming.take().is_some() {
            self.cancel.cancel();
            self.wake.wake();
        }
    }

    pub fn finish(mut self) -> Outcome {
        self.stop();
        if self
            .worker
            .take()
            .is_some_and(|worker| worker.join().is_err())
        {
            return Err("session worker stopped unexpectedly");
        }
        self.host.outcome()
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
