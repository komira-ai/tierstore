//! What a start holds before it opens anything: its turn among the starts at the same time, and
//! the instance lock of a directory hot tier.
//!
//! A `dir` hot tier's compare-and-swap is atomic among the calls of one process only, so two
//! processes over one directory must never overlap. A storage node or a node with a local cache
//! whose hot tier is `dir:<path>` therefore takes an exclusive `flock(2)` on `<path>/.instance.lock`
//! without waiting and holds it for the life of the process; the directory is made if it is not
//! there, as the start would make it, and a name that begins with a dot is never a key, so the
//! file is not an object of the tier. A start that finds the lock held by another process is
//! refused with [`InstanceLockError::Held`] (exit status 4, see [`exit_status`]) before it opens
//! or binds anything and before it asks the running instance for anything: a hand-over onto a
//! `dir` hot tier is refused and the running instance goes on serving. The update hook makes such
//! an update a restart (the old instance stops, then the new one starts).
//!
//! The lock is a [`lock`](super::lock) file, so it is refused on a network file system, where
//! `flock` is not a promise between hosts: the directory of a tier is a directory of the local
//! file system. A `dir` cold tier, a `memory` tier and an `s3` tier take no lock; several
//! instances may share a cold directory.
//!
//! [`before_opening`] is what `cli::main` calls once the settings are resolved and
//! `--check-config` has returned: first the start's turn (`handoff/turn.rs`), for a start whose
//! settings have a control socket, and then the instance lock.
//!
//! [`exit_status`]: super::cli::exit_status

use std::os::unix::fs::DirBuilderExt as _;
use std::path::{Path, PathBuf};

use super::cli::Error;
use super::config::Settings;
use super::handoff::{Handoff, Turn};
use super::lock::{LockFile, try_take};

/// The name of the lock file in the root of a `dir` hot tier.
pub(super) const LOCK_NAME: &str = ".instance.lock";

/// Why a start could not take the instance lock of its `dir` hot tier.
#[derive(Debug, thiserror::Error)]
pub(super) enum InstanceLockError {
    /// Another process holds the lock: another instance runs over the directory.
    #[error(
        "the dir hot tier {} is held by another tierstore instance (lock file {}); two \
         instances must not share a dir hot tier",
        .tier.display(),
        .lock.display()
    )]
    Held {
        /// The directory of the hot tier.
        tier: PathBuf,
        /// The lock file.
        lock: PathBuf,
    },
    /// The directory or the lock file could not be made or locked. The message names the tier as
    /// the other refusals of a hot tier do (`--hot`, which a start says as the key of the file).
    #[error("--hot \"dir:{}\": the lock file {}: {source}", .tier.display(), .lock.display())]
    Io {
        /// The directory of the hot tier.
        tier: PathBuf,
        /// The lock file.
        lock: PathBuf,
        /// What the system said.
        #[source]
        source: std::io::Error,
    },
}

/// What a start holds until it ends: its turn, until `bind_fronts` ends it or the start returns,
/// and the instance lock, until the process ends.
#[derive(Debug)]
pub(super) struct Guards {
    _turn: Option<Turn>,
    _hot: Option<LockFile>,
}

/// The hand-off of the node `settings` describe, if it has one.
fn handoff_in(settings: &Settings) -> Option<&Handoff> {
    match settings {
        Settings::Storage(cli) => cli.handoff.as_ref(),
        Settings::Cache(cache) => cache.handoff.as_ref(),
        Settings::Combined(combined) => combined.node.handoff.as_ref(),
        Settings::Cold(cold) => cold.handoff.as_ref(),
    }
}

/// The hot tier of the node `settings` describe: a storage node's and a node with a local
/// cache's own; a build node and a node over the cold tier alone have none.
fn hot_of(settings: &Settings) -> Option<&str> {
    match settings {
        Settings::Storage(cli) => Some(&cli.hot),
        Settings::Combined(combined) => Some(&combined.node.hot),
        Settings::Cache(_) | Settings::Cold(_) => None,
    }
}

/// Takes the turn of this start (not for `handed`, the start of the next image of a process that
/// handed itself over, which has no other instance to wait for) and then the instance lock of a
/// `dir` hot tier, before anything is opened.
///
/// # Errors
/// [`HandoffError::StartLock`](super::handoff::HandoffError::StartLock) when the turn's file
/// cannot be used; [`InstanceLockError`] when the `dir` hot tier is held by another instance or
/// its lock cannot be taken. A turn already taken ends with the error.
pub(super) fn before_opening(settings: &Settings, handed: bool) -> Result<Guards, Error> {
    let turn = match handoff_in(settings) {
        Some(handoff) if !handed => Some(Turn::take(&handoff.socket)?),
        _ => None,
    };
    let hot = match hot_of(settings) {
        Some(hot) => take(hot)?,
        None => None,
    };
    Ok(Guards {
        _turn: turn,
        _hot: hot,
    })
}

/// Takes the instance lock of the hot tier `spec` (`memory`, `dir:<path>` or `s3:<bucket>`): the
/// lock of a `dir` tier, `None` for the others.
///
/// # Errors
/// [`InstanceLockError::Held`] when another process holds the lock;
/// [`InstanceLockError::Io`] when the directory or the file cannot be made or locked.
fn take(spec: &str) -> Result<Option<LockFile>, InstanceLockError> {
    let Some(tier) = spec.strip_prefix("dir:").map(Path::new) else {
        return Ok(None);
    };
    let lock = tier.join(LOCK_NAME);
    let io = |source| InstanceLockError::Io {
        tier: tier.to_owned(),
        lock: lock.clone(),
        source,
    };
    std::fs::DirBuilder::new()
        .recursive(true)
        .mode(0o700)
        .create(tier)
        .map_err(io)?;
    // A lock file replaced while it was being locked is taken as held: the start is refused, and
    // the next try finds the file that is there.
    match try_take(&lock).map_err(io)? {
        Some(taken) => Ok(Some(taken)),
        None => Err(InstanceLockError::Held {
            tier: tier.to_owned(),
            lock,
        }),
    }
}

#[cfg(test)]
#[path = "instance_lock_tests.rs"]
mod tests;
