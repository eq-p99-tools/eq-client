//! The one way this client takes a lock a panic may have poisoned.
//!
//! A thread that panics while it holds a [`Mutex`] poisons it, and from then
//! on `lock()` answers an error. The policy is the same everywhere: take the
//! value as the panicking thread left it, say so once in the log, and carry
//! on. A feature that stopped for good because another thread once panicked
//! is worse for the player than one that works on what is there, and the
//! panic itself is already in the log.
//!
//! Skipping the work in silence, giving up with an error and unwrapping are
//! the three other answers this replaced.
use std::panic::Location;
use std::sync::{Mutex, MutexGuard};

/// Locks `mutex`. If a panic poisoned it, this takes its value as it was
/// left, clears the poison so the warning is logged once, and names the place
/// that asked.
#[track_caller]
pub fn lock<T: ?Sized>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    match mutex.lock() {
        Ok(guard) => guard,
        Err(poisoned) => {
            tracing::warn!(
                at = %Location::caller(),
                "A lock was poisoned by an earlier panic; using its value as that left it"
            );
            mutex.clear_poison();
            poisoned.into_inner()
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::Arc;

    #[test]
    fn a_poisoned_lock_gives_its_value_and_is_whole_again() {
        let kept = Arc::new(Mutex::new(vec![1]));
        let theirs = kept.clone();
        let panicked = std::thread::spawn(move || {
            let mut held = theirs.lock().unwrap();
            held.push(2);
            panic!("a panic that holds the lock");
        })
        .join();
        assert!(panicked.is_err());
        assert!(kept.is_poisoned());
        // What the panicking thread wrote is what is read.
        assert_eq!(*lock(&kept), [1, 2]);
        assert!(!kept.is_poisoned());
        lock(&kept).push(3);
        assert_eq!(*kept.lock().unwrap(), [1, 2, 3]);
    }
}
