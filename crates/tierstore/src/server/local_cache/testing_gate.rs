//! The gates of the tests' disk ([`FakeDisk`](super::testing::FakeDisk)): one that its threads
//! wait at, and one that its making of stage files waits at.

use std::io;
use std::path::Path;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Condvar, Mutex, PoisonError};

use tokio::sync::Semaphore;

use super::{Disk as _, SystemDisk};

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

/// The making of the stage files of the tests' disk ([`Disk::create_stage`](super::Disk)): each
/// waits at a gate once a test sets one, and fails once a test says so; counted.
#[derive(Default)]
pub(in crate::server) struct StageCreates {
    gate: Mutex<Option<Arc<Semaphore>>>,
    fail: AtomicBool,
    /// The calls made, counted when they arrive.
    calls: AtomicU64,
    /// The calls that wait at the gate, counted when they arrive.
    waiting: AtomicU64,
    /// The calls that have returned, the file made or not.
    returned: AtomicU64,
}

impl StageCreates {
    /// Holds every stage file from now on until a permit of the gate that is returned lets it
    /// through; closing the gate lets every one through.
    pub(in crate::server) fn hold(&self) -> Arc<Semaphore> {
        let gate = Arc::new(Semaphore::new(0));
        *self.gate.lock().unwrap_or_else(PoisonError::into_inner) = Some(Arc::clone(&gate));
        gate
    }

    /// Fails every stage file from now on (after the gate, if one is set).
    pub(in crate::server) fn fail(&self) {
        self.fail.store(true, Ordering::SeqCst);
    }

    /// How many stage files were asked for.
    pub(in crate::server) fn calls(&self) -> u64 {
        self.calls.load(Ordering::SeqCst)
    }

    /// How many stage files waited at the gate (those let through included).
    pub(in crate::server) fn waiting(&self) -> u64 {
        self.waiting.load(Ordering::SeqCst)
    }

    /// How many stage files were asked for and answered, made or not.
    pub(in crate::server) fn returned(&self) -> u64 {
        self.returned.load(Ordering::SeqCst)
    }

    /// Makes the stage file `path` as the machine's disk does, once the gate lets it.
    pub(super) async fn create(&self, path: &Path) -> io::Result<tokio::fs::File> {
        let _ = self.calls.fetch_add(1, Ordering::SeqCst);
        let gate = self
            .gate
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .clone();
        if let Some(gate) = gate {
            let _ = self.waiting.fetch_add(1, Ordering::SeqCst);
            // A closed gate lets the call through.
            if let Ok(permit) = gate.acquire().await {
                permit.forget();
            }
        }
        let made = if self.fail.load(Ordering::SeqCst) {
            Err(io::Error::other("the disk cannot make the stage file"))
        } else {
            SystemDisk.create_stage(path).await
        };
        let _ = self.returned.fetch_add(1, Ordering::SeqCst);
        made
    }
}
