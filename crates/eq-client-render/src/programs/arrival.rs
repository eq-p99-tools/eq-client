//! One render receipt per installed online zone.
use bevy::prelude::*;
use std::sync::{
    Arc,
    atomic::{AtomicBool, Ordering},
};

/// Lives on the player for this scene only. A late render from a previous
/// visit cannot signal the next one, even when returning to the same zone.
#[derive(Component, Default, Clone)]
pub(crate) struct Arrival(Arc<AtomicBool>);

impl Arrival {
    pub(crate) fn ready(&self) -> bool {
        self.0.load(Ordering::Relaxed)
    }

    pub(crate) fn complete(&self) {
        self.0.store(true, Ordering::Relaxed);
    }
}
