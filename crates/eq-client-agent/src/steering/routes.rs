//! Bounded fallback for windowless hosts without a compute pool.
use eq_client_core::{
    locks::lock,
    movement::{Background, OVER_BUDGET, SearchJob},
};
use eq_client_movement::{driver::same_place, walking::SEARCH_BUDGET};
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
    effort: Arc<Mutex<Effort>>,
    job: SearchJob,
}

// A way round a large obstacle can need more than one allowance. Searching
// again for the same place then doubles it, up to a bound. A chase of a moving
// opponent keeps the first one.
struct Effort {
    goal: [f32; 3],
    budget: usize,
}

const MOST: usize = SEARCH_BUDGET * 16;

impl Default for Effort {
    fn default() -> Self {
        Self {
            goal: [f32::INFINITY; 3],
            budget: SEARCH_BUDGET,
        }
    }
}

impl Effort {
    fn budget(&mut self, goal: [f32; 3]) -> usize {
        if !same_place(self.goal.into(), goal.into()) {
            self.budget = SEARCH_BUDGET;
        }
        self.goal = goal;
        self.budget
    }
}

impl Work {
    fn run(self, depth: usize) {
        let start = Instant::now();
        let [from, goal] = self.ends;
        let budget = lock(&self.effort).budget(goal);
        let (steps, result) = (self.job)(Some(budget));
        if result == OVER_BUDGET {
            lock(&self.effort).budget = (budget * 2).min(MOST);
        }
        eprintln!(
            "route slot={} start={from:?} goal={goal:?} queue_in={} queue_start={depth} wait_ms={} steps={steps}/{budget} run_ms={} {result}",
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
    effort: Arc<Mutex<Effort>>,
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
            effort: self.effort.clone(),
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
                    assert_eq!(budget, Some(SEARCH_BUDGET));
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
    fn a_repeated_search_for_the_same_place_gets_a_larger_allowance() {
        let (send, receive) = sync_channel(1);
        let queue = Queue {
            send,
            depth: Arc::default(),
        };
        let routes = Routes::new(1);
        let given = Arc::new(AtomicUsize::new(0));
        let search = |x: f32, result| {
            let seen = given.clone();
            routes.submit(
                &queue,
                [[0.; 3], [x, 0., 0.]],
                Box::new(move |budget| {
                    seen.store(budget.unwrap(), Ordering::Relaxed);
                    (0, result)
                }),
            );
            let ticket = receive.try_recv().unwrap();
            let work = lock(&ticket).take().unwrap();
            work.run(0);
            given.load(Ordering::Relaxed) / SEARCH_BUDGET
        };
        for allowance in [1, 2, 4, 8, 16, 16] {
            assert_eq!(search(50., OVER_BUDGET), allowance);
        }
        // A moving opponent never earns more than the first allowance.
        for x in [60., 62., 64., 66.] {
            assert_eq!(search(x, OVER_BUDGET), 1);
        }
        assert_eq!(search(66., "finished"), 2);
    }

    /// The headless queue, with its worker's turn taken at once.
    struct Worker {
        routes: Routes,
        queue: Queue,
        receive: Mutex<std::sync::mpsc::Receiver<Ticket>>,
        searches: AtomicUsize,
    }

    impl Background for Worker {
        fn spawn(&self, _: Job) {
            unreachable!()
        }
        fn spawn_search(&self, ends: [[f32; 3]; 2], job: SearchJob) {
            self.routes.submit(&self.queue, ends, job);
            let ticket = lock(&self.receive).try_recv().unwrap();
            let work = lock(&ticket).take().unwrap();
            work.run(0);
            self.searches.fetch_add(1, Ordering::Relaxed);
        }
    }

    #[test]
    fn a_walker_leaves_a_dead_end_that_takes_more_than_one_allowance() {
        use crate::actors::tests::{admitted_with, npc};
        use eq_client_core::{
            WorldEvent, WorldUpdate, movement::CollisionWorld, world::NoSpells, world_position,
        };
        use eq_client_movement::{
            PlayerBody,
            driver::{Driver, Frame},
            fixtures::{client, solid_box},
        };
        use glam::Vec3;
        use std::time::Duration;

        let mut faces = solid_box(Vec3::new(-60., -3., -60.), Vec3::new(90., 0., 60.));
        for (low, high) in [
            ([30., 0., -45.], [30.2, 12., 45.]),
            ([30., 0., 45.], [85., 12., 45.2]),
            ([30., 0., -45.2], [85., 12., -45.]),
        ] {
            faces.extend(solid_box(low.into(), high.into()));
        }
        let walls = CollisionWorld::new(faces).unwrap();
        let body = PlayerBody {
            feet_offset: 3.75,
            height: 7.5,
            size: 6.,
        };
        let (send, receive) = sync_channel(1);
        let worker = Arc::new(Worker {
            routes: Routes::new(1),
            queue: Queue {
                send,
                depth: Arc::default(),
            },
            receive: Mutex::new(receive),
            searches: AtomicUsize::new(0),
        });
        let mut driver = Driver::with_background(worker.clone());
        let goal = Vec3::X * 20.;
        let mut feet = Vec3::X * 40.;
        let stand = |feet: Vec3| world_position((feet + Vec3::Y * body.feet_offset).to_array(), 0.);
        let start = Instant::now();
        let mut world = admitted_with(vec![], |me| me.position = stand(feet));
        let mut target = npc(8);
        target.position = stand(goal);
        let spawned = WorldEvent::Spawns(vec![target]);
        world.apply(&WorldUpdate::Game(spawned), start, &NoSpells);
        let revision = world.spawn(8).unwrap().revision;
        for tick in 0..900 {
            let now = Duration::from_millis(tick * 50);
            let guide = driver
                .frame(Frame {
                    swims: None,
                    world: &world,
                    client: client(),
                    body,
                    collision: &walls,
                    mesh: None,
                    airborne: None,
                    now,
                    instant: start + now,
                })
                .stick(8, revision, 10., false)
                .unwrap();
            let Some(heading) = guide.heading.filter(|_| guide.advance) else {
                if feet.distance(goal) <= 10. {
                    let searches = worker.searches.load(Ordering::Relaxed);
                    assert!((2..=12).contains(&searches), "{searches} searches");
                    return;
                }
                continue;
            };
            let yaw = eq_client_core::render_heading(heading);
            feet += Vec3::new(yaw.sin(), 0., yaw.cos()) * guide.remaining.min(1.);
            let moved = WorldEvent::Position {
                spawn_id: 7,
                position: stand(feet),
                velocity: [0.; 3],
                forward: 0.,
                turn: 0.,
            };
            world.apply(&WorldUpdate::Game(moved), start, &NoSpells);
        }
        panic!("still in the dead end at {feet}");
    }

    #[test]
    fn windowless_route_work_runs_off_the_simulation_thread() {
        let (send, receive) = sync_channel(1);
        Routes::default().spawn(Box::new(move || send.send(thread::current().id()).unwrap()));
        assert_ne!(receive.recv().unwrap(), thread::current().id());
    }
}
