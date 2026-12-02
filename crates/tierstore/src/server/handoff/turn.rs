//! A start's turn: the order in which instances that start at the same time run their cold
//! starts.
//!
//! Two instances of one service may be started together (both units of the template are
//! enabled at boot, and a start beside a serving instance is a hand-over). If both opened the
//! cache or made the FUSE mount at once, the loser's mount would stay stacked on top of the
//! winner's, unserved. So a start whose settings have a hand-over socket takes an exclusive
//! `flock(2)` on the file `<control socket>.start` before it opens anything, waiting for the
//! holder if there is one, and ends its turn once its own control socket is bound (or its bind
//! failed): the next start then finds the control socket and takes the sockets over, as any start
//! beside a serving instance does. Two starts at once end with exactly one serving, the second.
//!
//! The lock is held by this process's registry of turns, keyed by the control socket's path, so
//! that [`end`] needs only the path, which every start that serves has (`bind_fronts`). Ending a
//! turn that was not taken, as a test that calls the serve functions directly does, is a no-op. A
//! start that fails before it ends its turn exits, and the kernel frees the lock. The file is left
//! in place, and an older release, which does not know it, ignores it.

use std::collections::BTreeMap;
use std::ffi::OsString;
use std::path::{Path, PathBuf};
use std::sync::{Mutex, PoisonError};

use crate::server::lock::{LockFile, take_waiting};

use super::HandoffError;

/// The turns this process holds, by the path of the control socket they are for.
static HELD: Mutex<BTreeMap<PathBuf, LockFile>> = Mutex::new(BTreeMap::new());

/// The file whose lock is the turn of the starts over the control socket `socket`: the socket's
/// path with `.start` after it.
pub(super) fn turn_file(socket: &Path) -> PathBuf {
    let mut name: OsString = socket.as_os_str().to_owned();
    name.push(".start");
    PathBuf::from(name)
}

/// A start's turn, taken. Dropping it ends the turn if the start has not ended it already, so
/// that a start that returns early gives the turn up.
#[derive(Debug)]
pub(crate) struct Turn {
    socket: PathBuf,
}

impl Turn {
    /// Takes the turn for the control socket `socket`, waiting for the start that holds it: says
    /// on stderr that it waits when it has to.
    ///
    /// # Errors
    /// [`HandoffError::StartLock`] when the file of the turn cannot be opened or locked.
    pub(crate) fn take(socket: &Path) -> Result<Self, HandoffError> {
        Self::take_then(socket, || {})
    }

    /// [`Turn::take`], and `waiting` runs once when the turn is found held, after the line that
    /// says so and before the wait begins.
    pub(super) fn take_then(socket: &Path, waiting: impl FnOnce()) -> Result<Self, HandoffError> {
        let file = turn_file(socket);
        let note = || {
            tracing::info!(
                "tierstore: another instance is starting and holds {}; this start waits for it \
                 to serve",
                file.display()
            );
            waiting();
        };
        let lock = take_waiting(&file, note).map_err(|source| HandoffError::StartLock {
            path: file.clone(),
            source,
        })?;
        HELD.lock()
            .unwrap_or_else(PoisonError::into_inner)
            .insert(socket.to_owned(), lock);
        Ok(Self {
            socket: socket.to_owned(),
        })
    }
}

impl Drop for Turn {
    fn drop(&mut self) {
        end(&self.socket);
    }
}

/// Ends the turn this process holds for the control socket `socket`, which lets the next start
/// go on. A turn that was never taken, or has ended, is left as it is.
pub(crate) fn end(socket: &Path) {
    let lock = HELD
        .lock()
        .unwrap_or_else(PoisonError::into_inner)
        .remove(socket);
    if let Some(lock) = lock {
        tracing::debug!("tierstore: start turn ended: {}", lock.path().display());
    }
}

#[cfg(test)]
#[path = "turn_tests.rs"]
mod tests;
