//! Count retained allocations, including spare capacity. The channel itself
//! has a fixed number of slots. Serialization and file IO stay on the worker.
use crate::{AgentEvent, GoalDirective, SocialAction, TrajectoryFrame, TrajectorySource};
use std::sync::{
    Arc,
    atomic::{AtomicUsize, Ordering},
    mpsc::{self, Receiver, SyncSender, TrySendError},
};

use super::RecordingError;

// 32 sessions at 10 Hz for 10 seconds, with room for a burst of final frames.
pub(super) const QUEUE_FRAMES: usize = 4096;
pub(super) const HEAP_LIMIT: usize = 128 * 1024 * 1024;

fn allocation<T>(items: &Vec<T>) -> usize {
    items.capacity() * size_of::<T>()
}

fn names(items: &Vec<String>) -> usize {
    allocation(items) + items.iter().map(String::capacity).sum::<usize>()
}

pub(super) fn retained(frame: &TrajectoryFrame) -> usize {
    let obs = &frame.obs;
    let mut bytes = allocation(&frame.action_outcomes)
        + allocation(&frame.extra_human_actions)
        + allocation(&frame.intent.social)
        + allocation(&obs.action_outcomes)
        + allocation(&obs.events)
        + allocation(&obs.self_state.abilities)
        + allocation(&obs.self_state.buff_ids)
        + allocation(&obs.nearby)
        + allocation(&obs.group)
        + obs.zone.capacity();
    if let TrajectorySource::Model(name) = &frame.source {
        bytes += name.capacity();
    }
    if let GoalDirective::HoldCamp { filter, .. } = &obs.goal {
        bytes += names(&filter.allowed_names) + names(&filter.excluded_names);
    }
    if let Some(invite) = &obs.pending_invite {
        bytes += invite.inviter.capacity();
    }
    for actor in obs.nearby.iter().chain(&obs.target) {
        bytes += actor.name.capacity();
    }
    for row in &obs.group {
        bytes += row.name.capacity();
    }
    for event in &obs.events {
        bytes += match event {
            AgentEvent::SelfRespawned { zone } | AgentEvent::ZoneChanged { zone, .. } => {
                zone.capacity()
            }
            AgentEvent::Chat { sender, text, .. } => sender.capacity() + text.capacity(),
            _ => 0,
        };
    }
    for action in &frame.intent.social {
        if let SocialAction::Chat { target, text, .. } = action {
            bytes += text.capacity() + target.as_ref().map_or(0, String::capacity);
        }
    }
    bytes
}

pub(super) struct Queue {
    tx: SyncSender<(usize, TrajectoryFrame)>,
    heap: Arc<AtomicUsize>,
    pub(super) limit: usize,
}

pub(super) struct Frames {
    rx: Receiver<(usize, TrajectoryFrame)>,
    heap: Arc<AtomicUsize>,
}

pub(super) fn channel() -> (Queue, Frames) {
    let (tx, rx) = mpsc::sync_channel(QUEUE_FRAMES);
    let heap = Arc::new(AtomicUsize::new(0));
    (
        Queue {
            tx,
            heap: heap.clone(),
            limit: HEAP_LIMIT,
        },
        Frames { rx, heap },
    )
}

impl Queue {
    pub(super) fn send(&mut self, frame: TrajectoryFrame) -> Result<(), RecordingError> {
        // Only this producer can increase the charge. The consumer releases
        // a frame as soon as it takes ownership, before any disk wait.
        let bytes = retained(&frame);
        if bytes > self.limit.saturating_sub(self.heap.load(Ordering::Relaxed)) {
            return Err(RecordingError::Full);
        }
        self.heap.fetch_add(bytes, Ordering::Relaxed);
        if let Err(error) = self.tx.try_send((bytes, frame)) {
            self.heap.fetch_sub(bytes, Ordering::Relaxed);
            return Err(match error {
                TrySendError::Full(_) => RecordingError::Full,
                TrySendError::Disconnected(_) => RecordingError::Closed,
            });
        }
        Ok(())
    }
}

impl Iterator for Frames {
    type Item = TrajectoryFrame;

    fn next(&mut self) -> Option<Self::Item> {
        let (bytes, frame) = self.rx.recv().ok()?;
        self.heap.fetch_sub(bytes, Ordering::Relaxed);
        Some(frame)
    }
}
