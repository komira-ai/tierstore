//! A gate that the threads of the tests' disk ([`FakeDisk`](super::testing::FakeDisk)) wait at.

use std::sync::{Condvar, Mutex, PoisonError};

/// A gate that a thread (not a task) waits at until a test opens it: the calls of `Disk` that
/// are made on threads that may block.
pub(in crate::server) struct BlockingGate {
    open: Mutex<bool>,
    changed: Condvar,
}

impl BlockingGate {
    pub(super) fn new() -> Self {
        Self {
            open: Mutex::new(false),
            changed: Condvar::new(),
        }
    }

    pub(super) fn wait(&self) {
        let mut open = self.open.lock().unwrap_or_else(PoisonError::into_inner);
        while !*open {
            open = self
                .changed
                .wait(open)
                .unwrap_or_else(PoisonError::into_inner);
        }
    }

    /// Lets every thread at the gate go, and every one that comes.
    pub(in crate::server) fn open(&self) {
        *self.open.lock().unwrap_or_else(PoisonError::into_inner) = true;
        self.changed.notify_all();
    }
}
