//! A single windowless test session. The SDK owns the connection and all
//! admission decisions. No controller ever receives the login configuration.
mod config;
mod generations;
mod host;
mod observe;
#[cfg(test)]
mod tests;

use clap::Parser;
use eq_client_core::ClientCommand;
use eq_client_script::control::files::{self, Writer};
use eq_network::client::{CancellationToken, Client, ClientEvent, RunOptions, Wake};
use host::Host;
use std::{
    env,
    process::ExitCode,
    sync::mpsc::{self, Receiver, SyncSender},
    thread,
    time::{Duration, Instant},
};

fn main() -> ExitCode {
    match run(&config::Args::parse()) {
        Ok(()) => ExitCode::SUCCESS,
        Err(why) => {
            eprintln!("{why}");
            ExitCode::FAILURE
        }
    }
}

fn run(args: &config::Args) -> Result<(), &'static str> {
    let client = args.client(|name| env::var(name).ok())?;
    files::prepare(&args.script_control).map_err(|_| "cannot create new control directory")?;
    let writer = Writer::new(&args.script_control);
    let (commands, queue) = mpsc::sync_channel(16);
    let (events, incoming) = mpsc::sync_channel(256);
    let wake = Wake::new();
    let cancel = CancellationToken::default();
    let mut host = Host::new(Duration::from_secs(args.seconds), commands, wake.clone());
    if let Some(path) = &args.eq_dir {
        host.load_spells(path);
        host.enable_zone(path.clone());
    }
    if args.allow_movement {
        host.enable_movement();
    }
    host.exchange(&writer, Instant::now)?;
    let worker_cancel = cancel.clone();
    let client = client.with_wake(wake.clone());
    let worker = thread::spawn(move || worker(&client, &worker_cancel, &queue, &events));
    let outcome = drive(&mut host, &writer, &incoming);
    // Release a blocked sender before waiting for the worker. No new login
    // can inherit this session's control directory or command queue.
    drop(incoming);
    cancel.cancel();
    wake.wake();
    let closed = host.close(&writer);
    worker
        .join()
        .map_err(|_| "session worker stopped unexpectedly")?;
    closed?;
    outcome
}

fn worker(
    client: &Client,
    cancel: &CancellationToken,
    queue: &Receiver<ClientCommand>,
    events: &SyncSender<ClientEvent>,
) {
    let mut options = RunOptions::default();
    options.reconnect = false;
    // Never relay raw errors to the controller. Closing the channel without
    // a logout reply is a failure, even when the worker returned Ok.
    let _result = client.run_with_commands(cancel, options, queue, |event| {
        events
            .send(event)
            .map_err(|_| anyhow::anyhow!("session host stopped"))
    });
}

fn drive(
    host: &mut Host,
    writer: &Writer,
    events: &Receiver<ClientEvent>,
) -> Result<(), &'static str> {
    const POLL: Duration = Duration::from_millis(50);
    let mut next = Instant::now();
    loop {
        let now = Instant::now();
        if now >= next {
            for _ in 0..4096 {
                match events.try_recv() {
                    Ok(event) => host.receive(event, now),
                    Err(mpsc::TryRecvError::Empty) => {
                        if let Some(result) = host.tick(now) {
                            return result;
                        }
                        host.exchange(writer, Instant::now)?;
                        next = now + POLL;
                        break;
                    }
                    Err(mpsc::TryRecvError::Disconnected) => return host.finished(),
                }
            }
            if next <= now {
                return Err("session event backlog");
            }
        }
        match events.recv_timeout(next.saturating_duration_since(Instant::now())) {
            Ok(event) => host.receive(event, Instant::now()),
            Err(mpsc::RecvTimeoutError::Timeout) => {}
            Err(mpsc::RecvTimeoutError::Disconnected) => return host.finished(),
        }
    }
}
