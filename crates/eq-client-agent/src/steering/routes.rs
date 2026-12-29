//! Bounded fallback for windowless hosts without a compute pool.
use eq_client_core::{
    locks::lock,
    movement::{Background, SearchJob},
};
use std::{
    sync::{
        Arc, Mutex, OnceLock,
        atomic::{AtomicUsize, Ordering},
        mpsc::{SyncSender, sync_channel},
    },
    thread,
    time::Instant,
};

type Job = Box<dyn FnOnce() + Send>;
type Ticket = Arc<Mutex<Option<Work>>>;

struct Work {
    slot: u32,
    ends: [[f32; 3]; 2],
    queued: Instant,
    depth: usize,
    job: SearchJob,
}

impl Work {
    fn run(self, depth: usize) {
        let start = Instant::now();
        let (steps, result) = (self.job)(Some(eq_client_movement::walking::SEARCH_BUDGET));
        let [from, goal] = self.ends;
        eprintln!(
            "route slot={} start={from:?} goal={goal:?} queue_in={} queue_start={depth} wait_ms={} steps={steps} run_ms={} {result}",
            self.slot,
            self.depth,
            start.duration_since(self.queued).as_millis(),
            start.elapsed().as_millis()
        );
    }
}

struct Queue {
    send: SyncSender<Ticket>,
    depth: Arc<AtomicUsize>,
}

// One ticket per movement owner. A worker takes the most recent job,
// releasing both locks before touching the collision world.
#[derive(Default)]
pub(super) struct Routes {
    pub(super) slot: u32,
    ticket: Ticket,
}

impl Routes {
    pub(super) fn new(slot: u32) -> Self {
        Self {
            slot,
            ..Self::default()
        }
    }

    fn submit(&self, queue: &Queue, ends: [[f32; 3]; 2], job: SearchJob) {
        let mut waiting = lock(&self.ticket);
        let depth = queue.depth.load(Ordering::Relaxed);
        let slot = self.slot;
        if let Some(old) = waiting.replace(Work {
            slot,
            ends,
            queued: Instant::now(),
            depth,
            job,
        }) {
            eprintln!(
                "route slot={slot} dropped: superseded while queued {:?} by {ends:?}",
                old.ends
            );
            return;
        }
        queue.depth.fetch_add(1, Ordering::Relaxed);
        if let Err(error) = queue.send.try_send(self.ticket.clone()) {
            queue.depth.fetch_sub(1, Ordering::Relaxed);
            waiting.take();
            eprintln!("route slot={slot} dropped: {error} queue_in={depth} {ends:?}");
        }
    }
}

impl Background for Routes {
    fn spawn(&self, job: Job) {
        self.spawn_search(
            [[0.; 3]; 2],
            Box::new(move |_| {
                job();
                (0, "finished")
            }),
        );
    }

    fn spawn_search(&self, ends: [[f32; 3]; 2], job: SearchJob) {
        static JOBS: OnceLock<Queue> = OnceLock::new();
        self.submit(JOBS.get_or_init(workers), ends, job);
    }
}

fn workers() -> Queue {
    let (send, receive) = sync_channel::<Ticket>(32);
    let receive = Arc::new(Mutex::new(receive));
    let depth = Arc::new(AtomicUsize::new(0));
    let count = thread::available_parallelism().map_or(1, |n| n.get().min(4));
    for id in 0..count {
        let queue = receive.clone();
        let depth = depth.clone();
        if let Err(error) = thread::Builder::new()
            .name(format!("route-{id}"))
            .spawn(move || {
                loop {
                    let next = lock(&queue).recv();
                    let Ok(ticket) = next else { break };
                    let left = depth.fetch_sub(1, Ordering::Relaxed) - 1;
                    let work = lock(&ticket).take();
                    if let Some(work) = work {
                        work.run(left);
                    }
                }
            })
        {
            eprintln!("Cannot start route worker: {error}");
            break;
        }
    }
    Queue { send, depth }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_the_latest_search_per_slot_uses_a_queue_entry() {
        let (send, receive) = sync_channel(2);
        let queue = Queue {
            send,
            depth: Arc::default(),
        };
        let first = Routes::new(1);
        let second = Routes::new(2);
        let ends = [[0.; 3]; 2];
        first.submit(&queue, ends, Box::new(|_| panic!("stale job")));
        let (tx, rx) = sync_channel(2);
        for routes in [&second, &first] {
            let slot = routes.slot;
            let tx = tx.clone();
            routes.submit(
                &queue,
                ends,
                Box::new(move |budget| {
                    assert_eq!(budget, Some(eq_client_movement::walking::SEARCH_BUDGET));
                    tx.send(slot).unwrap();
                    (0, "finished")
                }),
            );
        }
        assert_eq!(queue.depth.load(Ordering::Relaxed), 2);
        for slot in [1, 2] {
            let ticket = receive.try_recv().unwrap();
            let work = lock(&ticket).take().unwrap();
            work.run(0);
            assert_eq!(rx.try_recv().unwrap(), slot);
        }
        assert!(receive.try_recv().is_err());
    }

    #[test]
    fn windowless_route_work_runs_off_the_simulation_thread() {
        let (send, receive) = sync_channel(1);
        Routes::default().spawn(Box::new(move || send.send(thread::current().id()).unwrap()));
        assert_ne!(receive.recv().unwrap(), thread::current().id());
    }
}
