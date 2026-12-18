//! The gates of the tests' disk ([`FakeDisk`](super::testing::FakeDisk)): one that its threads
//! wait at, and one that its making of stage files waits at; and of the tests' upstream
//! ([`Tamper`](super::testing::Tamper)): one that holds a body half given, of one key or of every
//! key under a prefix, and the record of the class each of its requests carried.

use std::io;
use std::path::Path;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Condvar, Mutex, PoisonError};

use bytes::Bytes;
use futures::StreamExt as _;
use objstore_s3::s3::RequestClass;
use tokio::sync::Semaphore;

use super::{Disk as _, SystemDisk};
use crate::ReadBody;

/// A call counted in a number of calls that wait at a gate, until it passes the gate or is
/// dropped.
pub(super) struct Waiting(Arc<AtomicU64>);

impl Waiting {
    pub(super) fn arrive(count: &Arc<AtomicU64>) -> Self {
        let _ = count.fetch_add(1, Ordering::SeqCst);
        Self(Arc::clone(count))
    }
}

impl Drop for Waiting {
    fn drop(&mut self) {
        let _ = self.0.fetch_sub(1, Ordering::SeqCst);
    }
}

/// The streamed reads of one key, or of every key under a prefix, once a test sets it: each is
/// answered and gives the first half of its body, then waits for a permit of the gate before it
/// gives the rest; counted when it arrives at the gate, and among those at the gate until it
/// passes it or is dropped.
#[derive(Default)]
pub(in crate::server) struct MidBody {
    gate: Mutex<Option<(Held, Arc<Semaphore>)>>,
    parked: Arc<AtomicU64>,
    at_gate: Arc<AtomicU64>,
}

/// The keys whose reads a [`MidBody`] holds.
enum Held {
    /// This key alone.
    Key(String),
    /// Every key that starts with this.
    Under(String),
}

impl MidBody {
    /// Holds the streamed reads of `key` from now on after the first half of their body, until a
    /// permit of the gate that is returned lets each go on.
    pub(in crate::server) fn hold(&self, key: &str) -> Arc<Semaphore> {
        self.held(Held::Key(key.to_owned()))
    }

    /// Holds the streamed reads of every key under `prefix` from now on after the first half of
    /// their body, until a permit of the gate that is returned lets each go on.
    pub(in crate::server) fn hold_under(&self, prefix: &str) -> Arc<Semaphore> {
        self.held(Held::Under(prefix.to_owned()))
    }

    fn held(&self, keys: Held) -> Arc<Semaphore> {
        let gate = Arc::new(Semaphore::new(0));
        let mut held = self.gate.lock().unwrap_or_else(PoisonError::into_inner);
        *held = Some((keys, Arc::clone(&gate)));
        gate
    }

    /// How many reads have given the first half of their body and wait at the gate.
    pub(in crate::server) fn parked(&self) -> u64 {
        self.parked.load(Ordering::SeqCst)
    }

    /// How many reads wait at the gate now: one that passed it or was dropped is no longer
    /// counted.
    pub(in crate::server) fn at_gate(&self) -> u64 {
        self.at_gate.load(Ordering::SeqCst)
    }

    /// The gate of the reads of `key`, if they are held.
    pub(super) fn of(&self, key: &str) -> Option<Arc<Semaphore>> {
        let held = self.gate.lock().unwrap_or_else(PoisonError::into_inner);
        held.as_ref()
            .filter(|(keys, _)| match keys {
                Held::Key(only) => only == key,
                Held::Under(prefix) => key.starts_with(prefix.as_str()),
            })
            .map(|(_, gate)| Arc::clone(gate))
    }

    /// `body` in two pieces, the second once `gate` lets it.
    pub(super) fn split(&self, body: Bytes, gate: Arc<Semaphore>) -> ReadBody {
        let first = body.slice(..body.len() / 2);
        let rest = body.slice(body.len() / 2..);
        let (parked, at_gate) = (Arc::clone(&self.parked), Arc::clone(&self.at_gate));
        let later = async move {
            let _ = parked.fetch_add(1, Ordering::SeqCst);
            let _waiting = Waiting::arrive(&at_gate);
            gate.acquire().await.expect("the gate stays open").forget();
            Ok(rest)
        };
        futures::stream::once(std::future::ready(Ok(first)))
            .chain(futures::stream::once(later))
            .boxed()
    }
}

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

    /// Waits until the gate is open, parked meanwhile (`crate::blocking::busy::parked`): a test
    /// that waits for something while a call waits here counts its turns.
    pub(super) fn wait(&self) {
        crate::blocking::busy::parked(|| {
            let mut open = self.open.lock().unwrap_or_else(PoisonError::into_inner);
            while !*open {
                open = self
                    .changed
                    .wait(open)
                    .unwrap_or_else(PoisonError::into_inner);
            }
        });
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
            crate::blocking::busy::counted(SystemDisk.create_stage(path)).await
        };
        let _ = self.returned.fetch_add(1, Ordering::SeqCst);
        made
    }
}

/// The class ([`RequestClass::current`]) each request of the upstream carried, with its key, in
/// the order the requests came.
#[derive(Default)]
pub(in crate::server) struct Classes(Mutex<Vec<(String, RequestClass)>>);

impl Classes {
    /// Notes a request of `key`, of the class it runs in.
    pub(super) fn note(&self, key: &str) {
        let mut seen = self.0.lock().unwrap_or_else(PoisonError::into_inner);
        seen.push((key.to_owned(), RequestClass::current()));
    }

    /// How many requests of `key` came.
    pub(in crate::server) fn count(&self, key: &str) -> usize {
        let seen = self.0.lock().unwrap_or_else(PoisonError::into_inner);
        seen.iter().filter(|(asked, _)| asked == key).count()
    }

    /// The classes of the requests of `key` after its first `skip`, each once, in the order each
    /// was first seen: one class for requests all of one class, none for no request.
    pub(in crate::server) fn of(&self, key: &str, skip: usize) -> Vec<RequestClass> {
        let seen = self.0.lock().unwrap_or_else(PoisonError::into_inner);
        let of_key = seen.iter().filter(|(asked, _)| asked == key).skip(skip);
        let mut classes = Vec::new();
        for (_, class) in of_key {
            if !classes.contains(class) {
                classes.push(*class);
            }
        }
        classes
    }
}
