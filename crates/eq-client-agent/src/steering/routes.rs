//! Bounded fallback for windowless hosts without a compute pool.
use std::{
    sync::{
        Arc, Mutex, OnceLock,
        mpsc::{SyncSender, sync_channel},
    },
    thread,
};

type Job = Box<dyn FnOnce() + Send>;

pub(super) struct Routes;

impl eq_client_core::movement::Background for Routes {
    fn spawn(&self, job: Job) {
        static JOBS: OnceLock<SyncSender<Job>> = OnceLock::new();
        // Never block the simulation. If all slots already have queued work,
        // dropping the job tells Route to report a failed search on its next poll.
        let _ = JOBS.get_or_init(workers).try_send(job);
    }
}

fn workers() -> SyncSender<Job> {
    // One waiting search per headless slot. Cancelled jobs are cheap to discard.
    let (send, receive) = sync_channel::<Job>(32);
    let receive = Arc::new(Mutex::new(receive));
    let count = thread::available_parallelism().map_or(1, |n| n.get().min(4));
    for id in 0..count {
        let queue = receive.clone();
        if let Err(error) = thread::Builder::new()
            .name(format!("route-{id}"))
            .spawn(move || {
                loop {
                    let next = eq_client_core::locks::lock(&queue).recv();
                    let Ok(job) = next else { break };
                    job();
                }
            })
        {
            eprintln!("Cannot start route worker: {error}");
            break;
        }
    }
    send
}

#[cfg(test)]
mod tests {
    use super::*;
    use eq_client_core::movement::Background;

    #[test]
    fn windowless_route_work_runs_off_the_simulation_thread() {
        let (send, receive) = sync_channel(1);
        Routes.spawn(Box::new(move || send.send(thread::current().id()).unwrap()));
        assert_ne!(receive.recv().unwrap(), thread::current().id());
    }
}
